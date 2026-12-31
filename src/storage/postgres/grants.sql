-- 对照原授权迁移逐项核对权限，组合修订只允许控制角色读取和追加。
-- Each row records group(s), one privilege, relation(s) and the allowed columns.
WITH
capabilities(position, role_name) AS (VALUES
    (1, 'onlyalpha_node_control'),
    (2, 'onlyalpha_factor_builder'),
    (3, 'onlyalpha_job_reader'),
    (4, 'onlyalpha_job_publisher')
),
roles AS (
    SELECT c.position, r.* FROM capabilities c JOIN pg_roles r ON r.rolname = c.role_name
),
database_row AS (
    SELECT oid, datacl FROM pg_database WHERE datname = current_database()
),
relation_policy(role_positions, privilege, relations, columns) AS (VALUES
        ('1', 'SELECT', 'research_blend_revision', ''),
        ('1', 'INSERT', 'research_blend_revision', ''),
        ('1', 'SELECT', 'market_reference_seal', ''),
        ('1', 'INSERT', 'market_reference_seal', ''),
        ('1', 'SELECT', 'market_acquisition_source_origin', ''),
        ('1', 'INSERT', 'market_acquisition_source_origin', ''),
        ('1', 'SELECT', 'backtest_release_issuance,backtest_source_authorization,backtest_deployment_issuer', ''),
        ('1', 'UPDATE', 'backtest_run', 'failure_phase,failure_code,failure_detail'),
        ('2,3,4', 'SELECT', 'research_deployment_semantic_store_binding', ''),
        ('2,3,4', 'SELECT', 'private_factor_revision', 'revision_fingerprint,source_sha256'),
        ('2,3,4', 'SELECT', 'factor_built_program,factor_parameter_certificate', ''),
        ('2', 'INSERT', 'factor_built_program,factor_parameter_certificate', ''),
        ('2,3', 'SELECT', 'calculation_build_proof', ''),
        ('2', 'INSERT', 'calculation_build_proof', ''),
        ('1', 'SELECT', 'sim_venue_log', ''),
        ('1', 'INSERT', 'sim_venue_log', 'scope_key,sequence,previous,fingerprint,document'),
        ('2', 'SELECT', 'private_factor_revision', ''),
        ('2,3', 'SELECT', 'factor_build_request', ''),
        ('2', 'INSERT', 'factor_build_request', ''),
        ('2', 'UPDATE', 'factor_build_request', 'state,build_environment_fingerprint,program_fingerprint,certificate_fingerprint,failure_code,finished_at'),
        ('3', 'SELECT', 'private_factor_revision', 'factor_id'),
        ('1', 'UPDATE', 'backtest_run', 'last_attempt_number'),
        ('4', 'UPDATE', 'research_run', 'calculation_execution_evidence_fingerprints'),
        ('3,4', 'SELECT', 'job_frozen_binding,job_result_member,job_publication,research_run,research_run_attempt,backtest_run,backtest_run_attempt', ''),
        ('4', 'INSERT', 'job_frozen_binding,job_result_member,job_publication', ''),
        ('4', 'UPDATE', 'research_run', 'revision,state,finished_at,research_result_fingerprint,artifact_content_fingerprint'),
        ('4', 'UPDATE', 'backtest_run', 'revision,state,finished_at,evidence_fingerprint,result_fingerprint,determinism_fingerprint'),
        ('4', 'UPDATE', 'research_run_attempt,backtest_run_attempt', 'state,finished_at'),
        ('1', 'SELECT', 'sim_account_revision', ''),
        ('1', 'INSERT', 'sim_account_revision', 'revision_fingerprint,document'),
        ('1', 'SELECT', 'sim_run_reservation,sim_run_admission', ''),
        ('1', 'INSERT', 'sim_run_reservation', 'command_id,command_fingerprint,intent,deployment_id,account_id,generation,kernel_artifact'),
        ('1', 'INSERT', 'sim_run_admission', 'command_id,run_id,deployment_id,account_id,scope_key,binding_fingerprint,broker_runtime_fingerprint'),
        ('1', 'SELECT', 'onlyalpha_schema_migration,research_deployment_semantic_store_binding,market_latest_sealed_revision,research_source_history,research_source_history_frontier,research_run,research_run_attempt,backtest_run,backtest_run_attempt', ''),
        ('1', 'SELECT', 'product_command_admission,product_command_receipt,research_preparation,research_novelty_admission,research_novelty_admission_subject,research_source_closed_cut,research_factor_study_authorization,research_strategy_study_authorization,private_strategy_research_composition,strategy_catalog,strategy_freeze_record,strategy_promotion_record,strategy_validation_publication,qualification_command_admission,strategy_freeze_command_admission,private_factor_asset,private_factor_draft,private_factor_revision,private_factor_authoring_outcome,private_factor_display,private_strategy_asset,private_strategy_draft,private_strategy_revision,private_strategy_authoring_outcome,integration,integration_draft,integration_draft_secret_binding,integration_revision,integration_revision_secret_binding,integration_probe_attempt,product_credential,factor_proposal_grant,factor_proposal_revocation,factor_proposal_snapshot,factor_proposal_head,factor_proposal_operation,factor_proposal_confirmation,factor_proposal_withdrawal,factor_study_grant,factor_study_snapshot,factor_study_head,factor_study_operation,factor_study_withdrawal,watchlist_revision,watchlist_head,workspace_library_revision,workspace_library_head,market_source,market_capture_session,market_ingest_segment,market_segment_state_event,market_segment_physical_proof,market_coverage_manifest,market_coverage_manifest_segment,market_data_revision,market_revision_segment,market_revision_seal,market_recovery_event,market_acquisition_intent,market_acquisition_execution_lock_key,market_data_acquisition_attempt,market_data_acquisition_attempt_outcome,market_history_prepared_scope,market_history_preparation_input', ''),
        ('1', 'INSERT', 'product_command_admission,product_command_receipt,research_preparation,research_novelty_admission,research_novelty_admission_subject,research_source_closed_cut,research_factor_study_authorization,research_strategy_study_authorization,private_strategy_research_composition,strategy_catalog,strategy_freeze_record,strategy_promotion_record,strategy_validation_publication,qualification_command_admission,strategy_freeze_command_admission,private_factor_asset,private_factor_draft,private_factor_revision,private_factor_authoring_outcome,private_factor_display,private_strategy_asset,private_strategy_draft,private_strategy_revision,private_strategy_authoring_outcome,integration,integration_draft,integration_draft_secret_binding,integration_revision,integration_revision_secret_binding,integration_probe_attempt,product_credential,factor_proposal_grant,factor_proposal_revocation,factor_proposal_snapshot,factor_proposal_head,factor_proposal_operation,factor_proposal_confirmation,factor_proposal_withdrawal,factor_study_grant,factor_study_snapshot,factor_study_head,factor_study_operation,factor_study_withdrawal,watchlist_revision,watchlist_head,workspace_library_revision,workspace_library_head,market_source,market_capture_session,market_ingest_segment,market_segment_state_event,market_segment_physical_proof,market_coverage_manifest,market_coverage_manifest_segment,market_data_revision,market_revision_segment,market_revision_seal,market_recovery_event,market_acquisition_intent,market_acquisition_execution_lock_key,market_data_acquisition_attempt,market_data_acquisition_attempt_outcome,market_history_prepared_scope,market_history_preparation_input', ''),
        ('1', 'UPDATE', 'integration', 'lifecycle_state,current_revision_fingerprint,updated_at'),
        ('1', 'UPDATE', 'integration_draft', 'base_revision_fingerprint,type_descriptor_fingerprint,type_descriptor_document,public_configuration_document,probe_configuration_document,draft_version,draft_fingerprint,updated_at'),
        ('1', 'UPDATE', 'integration_draft_secret_binding', 'credential_id,credential_generation'),
        ('1', 'DELETE', 'integration_draft_secret_binding', ''),
        ('1', 'UPDATE', 'product_credential', 'generation,ciphertext,updated_at'),
        ('1', 'UPDATE', 'private_factor_asset,private_strategy_asset', 'current_revision_fingerprint'),
        ('1', 'UPDATE', 'private_factor_draft,private_strategy_draft', 'base_revision_fingerprint,payload'),
        ('1', 'UPDATE', 'private_factor_display', 'payload,fingerprint'),
        ('1', 'UPDATE', 'factor_proposal_head,factor_study_head', 'fingerprint'),
        ('1', 'UPDATE', 'watchlist_head,workspace_library_head', 'version'),
        ('1', 'UPDATE', 'research_preparation', 'revision,state,phase,outputs_payload,detail_payload'),
        ('1', 'UPDATE', 'qualification_command_admission', 'state,decision_fingerprint,completed_at'),
        ('1', 'UPDATE', 'strategy_freeze_command_admission', 'state,strategy_fingerprint,freeze_relation_fingerprint,published_at,completed_at'),
        ('1', 'UPDATE', 'strategy_catalog', 'strategy_fingerprint'),
        ('1', 'UPDATE', 'factor_proposal_grant', 'grant_id'),
        ('1', 'UPDATE', 'market_acquisition_intent', 'acquisition_id'),
        ('1', 'INSERT', 'research_run', 'run_id,revision,state,specification_schema_version,specification_fingerprint,specification_payload,admission_resolution_fingerprint,queued_at,calculation_execution_evidence_fingerprints,origin_kind,strategy_research_composition_fingerprint'),
        ('1', 'INSERT', 'backtest_run', 'run_id,revision,state,specification_schema_version,specification_fingerprint,specification_payload,admission_resolution_schema_version,admission_resolution_fingerprint,admission_resolution_payload,queued_at'),
        ('1', 'INSERT', 'research_run_attempt', 'attempt_id,run_id,attempt_number,state,worker_instance_id,claimed_at,last_heartbeat_at,lease_expires_at'),
        ('1', 'INSERT', 'backtest_run_attempt', 'attempt_id,run_id,attempt_number,state,worker_instance_id,fencing_token,claimed_at,last_heartbeat_at,lease_expires_at'),
        ('1', 'UPDATE', 'research_run', 'revision,state,started_at,cancel_requested_at,finished_at,failure_phase,failure_code,failure_detail'),
        ('1', 'UPDATE', 'backtest_run', 'revision,state,started_at,cancel_requested_at,finished_at'),
        ('1', 'UPDATE', 'research_run_attempt', 'last_heartbeat_at,lease_expires_at,state,finished_at,failure_phase,failure_code,failure_detail'),
        ('1', 'UPDATE', 'backtest_run_attempt', 'last_heartbeat_at,lease_expires_at,state,finished_at,failure_code,failure_detail'),
        ('1', 'INSERT', 'research_source_history', ''),
        ('1', 'UPDATE', 'research_source_history_frontier', 'last_index'),
        ('1', 'SELECT', 'trading_fact_stream,trading_fact,trading_fact_ready', ''),
        ('1', 'INSERT', 'trading_fact_stream', 'scope_key,binding_fingerprint,kernel_artifact,configuration,configuration_fingerprint'),
        ('1', 'INSERT', 'trading_fact', 'scope_key,sequence,transaction_id,input_id,configuration_fingerprint,payload_fingerprint,prepared')
),
expected_grants AS (
    SELECT r.oid AS grantee, 'public' AS schema_name, t.table_name, c.column_name, p.privilege, false AS is_grantable
    FROM relation_policy p
    JOIN roles r ON r.position = ANY(string_to_array(p.role_positions, ',')::integer[])
    CROSS JOIN LATERAL unnest(string_to_array(p.relations, ',')) t(table_name)
    CROSS JOIN LATERAL unnest(CASE WHEN p.columns = '' THEN ARRAY[''] ELSE string_to_array(p.columns, ',') END) c(column_name)
),
relations AS (
    SELECT c.*, n.nspname::text AS schema_name
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
),
actual_grants AS (
    SELECT a.grantee, t.schema_name, t.relname::text, ''::text, a.privilege_type, a.is_grantable
    FROM relations t CROSS JOIN LATERAL aclexplode(t.relacl) a
    WHERE a.grantee IN (SELECT oid FROM roles) OR (a.grantee = 0 AND t.schema_name !~ '^pg_' AND t.schema_name <> 'information_schema')
    UNION ALL
    SELECT a.grantee, t.schema_name, t.relname::text, c.attname::text, a.privilege_type, a.is_grantable
    FROM relations t JOIN pg_attribute c ON c.attrelid = t.oid AND c.attnum > 0 AND NOT c.attisdropped
    CROSS JOIN LATERAL aclexplode(c.attacl) a
    WHERE a.grantee IN (SELECT oid FROM roles) OR (a.grantee = 0 AND t.schema_name !~ '^pg_' AND t.schema_name <> 'information_schema')
),
control_functions(signature) AS (VALUES
    ('public.research_source_record(text,text,jsonb,text)'),
    ('public.trading_fact_install_projection(text,bigint)')
),
closed_functions(signature) AS (VALUES
    ('public.manual_backtest_content_guard()'),
    ('public.manual_qualification_source_capture()'),
    ('public.backtest_deployment_registration_guard()'),
    ('public.backtest_source_scope_guard()'),
    ('public.backtest_deployment_issuance_guard()'),
    ('public.job_content_immutable()'),
    ('public.job_publication_closure_guard()'),
    ('public.job_research_source_capture()'),
    ('public.factor_build_request_guard()'),
    ('public.factor_enqueue_default_build()'),
    ('public.research_publication_causal_reference_guard()'),
    ('public.job_serialize_successful_attempt()'),
    ('public.job_successful_attempt_publication_guard()'),
    ('public.chart_native_context_v1(uuid,uuid,text,text,text)'),
    ('public.chart_native_claim_v1(integer,uuid,uuid,bigint,text,text,text,uuid,uuid,interval,integer,timestamptz)'),
    ('public.chart_native_heartbeat_v1(integer,uuid,uuid,bigint,text,text,text,uuid,uuid,integer,interval)')
)
SELECT
    (SELECT count(*) FROM roles) = (SELECT count(*) FROM capabilities)
    AND NOT EXISTS (
        SELECT 1 FROM roles r, database_row d
        WHERE r.rolcanlogin OR r.rolinherit OR r.rolsuper OR r.rolcreatedb OR r.rolcreaterole
            OR r.rolreplication OR r.rolbypassrls
            OR EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid)
            OR EXISTS (
                SELECT 1 FROM pg_db_role_setting s
                WHERE s.setrole = r.oid AND s.setdatabase IN (0, d.oid)
            )
            OR EXISTS (
                SELECT 1 FROM pg_shdepend dep
                WHERE dep.refclassid = 'pg_authid'::regclass AND dep.refobjid = r.oid AND dep.dbid IN (0, d.oid)
                AND NOT (
                    dep.deptype = 'a' AND dep.classid IN (
                        'pg_class'::regclass, 'pg_namespace'::regclass, 'pg_proc'::regclass
                    )
                )
            )
            OR has_database_privilege(r.oid, d.oid, 'CREATE,CONNECT WITH GRANT OPTION,TEMPORARY WITH GRANT OPTION')
            OR has_parameter_privilege(r.oid, 'session_replication_role', 'SET,ALTER SYSTEM')
    )
    AND NOT EXISTS (
        SELECT 1 FROM roles r
        WHERE NOT EXISTS (
            SELECT 1 FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a
            WHERE n.nspname = 'public' AND a.grantee = r.oid AND a.privilege_type = 'USAGE' AND NOT a.is_grantable
        )
        OR EXISTS (
            SELECT 1 FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a
            WHERE a.grantee = r.oid AND (n.nspname <> 'public' OR a.privilege_type <> 'USAGE' OR a.is_grantable)
        )
        OR EXISTS (
            SELECT 1 FROM pg_namespace n WHERE n.nspname !~ '^pg_' AND has_schema_privilege(r.oid, n.oid, 'CREATE')
        )
    )
    AND NOT EXISTS (SELECT * FROM actual_grants EXCEPT SELECT * FROM expected_grants)
    AND NOT EXISTS (SELECT * FROM expected_grants EXCEPT SELECT * FROM actual_grants)
    AND NOT EXISTS (
        SELECT 1 FROM (SELECT DISTINCT table_name FROM expected_grants) e
        LEFT JOIN relations t ON t.schema_name = 'public' AND t.relname = e.table_name
        WHERE t.oid IS NULL OR t.relkind::text <> CASE WHEN e.table_name = 'market_latest_sealed_revision' THEN 'v' ELSE 'r' END
            OR t.relpersistence <> 'p' OR t.relrowsecurity
    )
    AND NOT EXISTS (
        SELECT 1 FROM roles r CROSS JOIN control_functions f
        WHERE has_function_privilege(r.oid, to_regprocedure(f.signature), 'EXECUTE') IS DISTINCT FROM (r.position = 1)
            OR has_function_privilege(r.oid, to_regprocedure(f.signature), 'EXECUTE WITH GRANT OPTION') IS DISTINCT FROM false
    )
    AND NOT EXISTS (
        SELECT 1 FROM roles r CROSS JOIN closed_functions f
        WHERE has_function_privilege(r.oid, to_regprocedure(f.signature), 'EXECUTE') IS DISTINCT FROM false
    )
    AND NOT EXISTS (
        SELECT 1 FROM pg_proc p CROSS JOIN LATERAL aclexplode(p.proacl) a JOIN roles r ON r.oid = a.grantee
        WHERE r.position <> 1 OR a.is_grantable OR p.oid NOT IN (
            SELECT to_regprocedure(signature) FROM control_functions
        )
    )
    AND NOT EXISTS (
        SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace CROSS JOIN roles r
        WHERE n.nspname !~ '^pg_' AND p.prosecdef AND p.prorettype <> 'trigger'::regtype
            AND has_function_privilege(r.oid, p.oid, 'EXECUTE')
            AND NOT (r.position = 1 AND p.oid IN (SELECT to_regprocedure(signature) FROM control_functions))
    );
