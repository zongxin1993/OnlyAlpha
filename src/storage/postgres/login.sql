-- Verify the authenticated LOGIN separately from the shared capability grants.
WITH
login AS (
    SELECT * FROM pg_roles WHERE rolname = $1::text
),
capabilities AS (
    SELECT oid, rolname::text AS role_name FROM pg_roles WHERE rolname IN (
        'onlyalpha_node_control', 'onlyalpha_factor_builder', 'onlyalpha_job_reader', 'onlyalpha_job_publisher'
    )
),
expected(role_name, inherits, can_set) AS (
    SELECT role_name, inherits, can_set
    FROM (VALUES
        ('node', 'onlyalpha_node_control', true, false),
        ('node', 'onlyalpha_job_reader', false, true),
        ('node', 'onlyalpha_job_publisher', false, true),
        ('builder', 'onlyalpha_factor_builder', false, true),
        ('reader', 'onlyalpha_job_reader', false, true)
    ) profile(login_kind, role_name, inherits, can_set)
    WHERE login_kind = $2::text
),
membership(role_name, inherits, can_set, can_admin) AS (
    SELECT parent.rolname::text, m.inherit_option, m.set_option, m.admin_option
    FROM login l
    JOIN pg_auth_members m ON m.member = l.oid
    JOIN pg_roles parent ON parent.oid = m.roleid
),
database_row AS (
    SELECT oid, datacl FROM pg_database WHERE datname = current_database()
)
SELECT EXISTS (
    SELECT 1 FROM login l, database_row d
    WHERE l.rolcanlogin AND NOT l.rolsuper AND NOT l.rolcreatedb AND NOT l.rolcreaterole
      AND NOT l.rolreplication AND NOT l.rolbypassrls
      AND has_database_privilege(l.oid, d.oid, 'CONNECT')
      AND NOT has_database_privilege(l.oid, d.oid, 'CREATE,CONNECT WITH GRANT OPTION,TEMPORARY WITH GRANT OPTION')
      AND NOT has_parameter_privilege(l.oid, 'session_replication_role', 'SET,ALTER SYSTEM')
      AND NOT EXISTS (
          SELECT 1 FROM pg_db_role_setting s
          WHERE s.setrole = l.oid AND s.setdatabase IN (0, d.oid)
      )
      AND NOT EXISTS (
          SELECT 1 FROM pg_shdepend dep
          WHERE dep.refclassid = 'pg_authid'::regclass AND dep.refobjid = l.oid
            AND dep.dbid IN (0, d.oid)
            AND NOT (dep.classid = 'pg_database'::regclass AND dep.objid = d.oid AND dep.deptype = 'a')
      )
      AND NOT EXISTS (
          SELECT 1 FROM aclexplode(d.datacl) a
          WHERE a.grantee = l.oid AND (a.privilege_type <> 'CONNECT' OR a.is_grantable)
      )
      AND NOT EXISTS (
          SELECT oid FROM pg_namespace n WHERE nspname !~ '^pg_'
          AND has_schema_privilege(l.oid, n.oid, 'CREATE')
      )
)
AND NOT EXISTS (
    SELECT 1 FROM login l CROSS JOIN capabilities r LEFT JOIN expected e ON e.role_name = r.role_name
    WHERE pg_has_role(l.oid, r.oid, 'USAGE') IS DISTINCT FROM coalesce(e.inherits, false)
       OR pg_has_role(l.oid, r.oid, 'SET') IS DISTINCT FROM coalesce(e.can_set, false)
)
AND (SELECT count(*) FROM membership) = (SELECT count(*) FROM expected)
AND NOT EXISTS (
    SELECT role_name, inherits, can_set, can_admin FROM membership
    EXCEPT SELECT role_name, inherits, can_set, false FROM expected
)
AND NOT EXISTS (
    SELECT role_name, inherits, can_set, false FROM expected
    EXCEPT SELECT role_name, inherits, can_set, can_admin FROM membership
);
