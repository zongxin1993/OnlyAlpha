-- Compare both relation and column ACLs, including privileges granted to PUBLIC.
WITH issuer AS (
    SELECT p.* FROM pg_roles p JOIN public.backtest_deployment_issuer i
        ON i.login_oid=p.oid AND i.login_name=p.rolname
    WHERE p.rolname=$1::text AND i.semantic_store_id=$2::text::uuid AND i.enabled
), expected(relation_name, privilege, column_name) AS (
    SELECT relation_name, 'SELECT', '' FROM (VALUES
        ('backtest_source_grant_candidate'), ('backtest_deployment_issuer'), ('backtest_release_issuance'), ('backtest_source_authorization'),
        ('research_deployment_semantic_store_binding')
    ) relations(relation_name)
    UNION ALL
    SELECT 'integration','SELECT',unnest(ARRAY['integration_id','type_id','lifecycle_state','current_revision_fingerprint'])
    UNION ALL
    SELECT 'integration_revision','SELECT',unnest(ARRAY['integration_id','type_id','revision_fingerprint'])
    UNION ALL
    SELECT relation_name, 'INSERT', unnest(columns) FROM (VALUES
        ('backtest_release_issuance', ARRAY['semantic_store_id','purpose','profile','release_fingerprint','generation_fingerprint']),
        ('backtest_source_authorization', ARRAY['semantic_store_id','operation_id','subject_id','integration_id',
            'integration_revision','source_id','environment','instrument_id','purpose','authorized'])
    ) writes(relation_name, columns)
), relations AS (
    SELECT c.oid,c.relacl,n.nspname,c.relname FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
    WHERE c.relkind IN ('r','p','v','m','f','S') AND n.nspname !~ '^pg_' AND n.nspname<>'information_schema'
), grants AS (
    SELECT r.nspname,r.relname,a.privilege_type,'' AS column_name,a.is_grantable,a.grantee
    FROM relations r CROSS JOIN LATERAL aclexplode(r.relacl) a, issuer i WHERE a.grantee IN (0,i.oid)
    UNION ALL
    SELECT r.nspname,r.relname,a.privilege_type,c.attname::text,a.is_grantable,a.grantee
    FROM relations r JOIN pg_attribute c ON c.attrelid=r.oid AND c.attnum>0 AND NOT c.attisdropped
    CROSS JOIN LATERAL aclexplode(c.attacl) a, issuer i WHERE a.grantee IN (0,i.oid)
)
SELECT EXISTS (SELECT 1 FROM issuer i, pg_database d WHERE d.datname=current_database()
    AND i.rolcanlogin AND NOT (i.rolsuper OR i.rolcreaterole OR i.rolcreatedb OR i.rolreplication OR i.rolbypassrls OR i.rolinherit)
    AND NOT EXISTS (SELECT FROM pg_auth_members m WHERE m.member=i.oid OR m.roleid=i.oid)
    AND has_database_privilege(i.oid,d.oid,'CONNECT')
    AND NOT has_database_privilege(i.oid,d.oid,'CREATE,TEMPORARY,CONNECT WITH GRANT OPTION')
    AND NOT has_parameter_privilege(i.oid,'session_replication_role','SET,ALTER SYSTEM')
    AND NOT EXISTS (SELECT FROM pg_db_role_setting WHERE setrole=i.oid AND setdatabase IN (0,d.oid))
    AND NOT EXISTS (SELECT FROM pg_shdepend s WHERE s.refclassid='pg_authid'::regclass AND s.refobjid=i.oid
        AND NOT (s.deptype='a' AND ((s.dbid=0 AND s.classid='pg_database'::regclass AND s.objid=d.oid)
            OR (s.dbid=d.oid AND s.classid IN ('pg_class'::regclass,'pg_namespace'::regclass)))))
    AND has_schema_privilege(i.oid,'public','USAGE') AND NOT EXISTS (SELECT FROM pg_namespace n
        WHERE n.nspname !~ '^pg_' AND (has_schema_privilege(i.oid,n.oid,'CREATE,USAGE WITH GRANT OPTION')
            OR (n.nspname NOT IN ('public','information_schema') AND has_schema_privilege(i.oid,n.oid,'USAGE'))))
    AND NOT EXISTS (SELECT FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
        WHERE n.nspname !~ '^pg_' AND has_function_privilege(i.oid,p.oid,'EXECUTE')
        AND ((p.prosecdef AND p.prorettype<>'trigger'::regtype) OR p.prokind='p'))
)
AND NOT EXISTS (SELECT FROM grants WHERE nspname<>'public' OR is_grantable OR grantee=0)
AND NOT EXISTS (SELECT relname::text,privilege_type,column_name FROM grants EXCEPT SELECT * FROM expected)
AND NOT EXISTS (SELECT * FROM expected EXCEPT SELECT relname::text,privilege_type,column_name FROM grants);
