-- The whole ledger is validated separately. Inspect the real relations, active
-- Attempt indexes, and publication guards so a ledger alone cannot certify them.
WITH
tables AS (
    SELECT c.oid, c.relname::text AS name
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public' AND c.relkind = 'r' AND c.relpersistence = 'p'
),
columns(table_name, column_name, type_name) AS (VALUES
    ('research_blend_revision', 'command_id', 'uuid'),
    ('research_blend_revision', 'command_kind', 'text'),
    ('research_blend_revision', 'command_fingerprint', 'text'),
    ('research_blend_revision', 'owner', 'text'),
    ('research_blend_revision', 'blend_id', 'text'),
    ('research_blend_revision', 'revision_fingerprint', 'text'),
    ('research_blend_revision', 'payload', 'text'),
    ('market_reference_seal', 'role', 'text'),
    ('market_reference_seal', 'revision_fingerprint', 'text'),
    ('market_reference_seal', 'evidence', 'jsonb'),
    ('market_acquisition_source_origin', 'capability', 'text'),
    ('market_acquisition_source_origin', 'object_manifest', 'jsonb'),
    ('onlyalpha_schema_migration', 'migration_id', 'text'),
    ('onlyalpha_schema_migration', 'checksum_sha256', 'text'),
    ('onlyalpha_schema_migration', 'applied_at', 'timestamptz'),
    ('research_deployment_semantic_store_binding', 'singleton', 'bool'),
    ('research_deployment_semantic_store_binding', 'semantic_store_id', 'uuid'),
    ('product_command_admission', 'command_id', 'uuid'),
    ('product_command_admission', 'command_kind', 'text'),
    ('product_command_admission', 'command_fingerprint', 'text'),
    ('product_command_receipt', 'command_id', 'uuid'),
    ('product_command_receipt', 'command_kind', 'text'),
    ('product_command_receipt', 'command_fingerprint', 'text'),
    ('product_command_receipt', 'outcome_id', 'text'),
    ('research_run', 'run_id', 'uuid'),
    ('research_source_history_frontier', 'singleton', 'bool'),
    ('research_source_history_frontier', 'last_index', 'int8'),
    ('research_source_history', 'event_index', 'int8'),
    ('research_source_history', 'source_family', 'text'),
    ('research_source_history', 'native_locator', 'text'),
    ('research_source_history', 'source_row', 'jsonb'),
    ('research_source_history', 'operation', 'text'),
    ('research_source_history', 'schema_version', 'int2'),
    ('research_source_closed_cut', 'cut_fingerprint', 'text'),
    ('research_source_closed_cut', 'source_family', 'text'),
    ('research_source_closed_cut', 'frontier', 'int8'),
    ('research_source_closed_cut', 'canonical_document', 'text'),
    ('research_source_closed_cut', 'schema_version', 'int2'),
    ('backtest_run', 'run_id', 'uuid'),
    ('backtest_run', 'specification_schema_version', 'int2'),
    ('backtest_run', 'admission_resolution_schema_version', 'int2'),
    ('research_run_attempt', 'attempt_id', 'uuid'),
    ('backtest_run_attempt', 'attempt_id', 'uuid'),
    ('research_factor_study_authorization', 'payload', 'text'),
    ('research_factor_study_authorization', 'fingerprint', 'text'),
    ('job_frozen_binding', 'namespace_id', 'uuid'),
    ('job_frozen_binding', 'payload', 'text'),
    ('job_frozen_binding', 'binding_fingerprint', 'text'),
    ('job_result_member', 'block_index', 'int4'),
    ('job_result_member', 'block_count', 'int4'),
    ('job_result_member', 'content', 'text'),
    ('job_result_member', 'content_fingerprint', 'text'),
    ('job_publication', 'attempt_id', 'uuid'),
    ('job_publication', 'worker_id', 'uuid'),
    ('job_publication', 'attempt_number', 'int4'),
    ('job_publication', 'fence', 'int8'),
    ('job_publication', 'manifest_payload', 'text'),
    ('job_publication', 'publication_fingerprint', 'text')
),
keys(table_name, kind, column_names) AS (VALUES
    ('research_blend_revision', 'p', ARRAY['command_id']),
    ('research_blend_revision', 'u', ARRAY['owner','blend_id','revision_fingerprint']),
    ('research_blend_revision', 'u', ARRAY['owner','blend_id','parent_revision_fingerprint']),
    ('strategy_validation_publication', 'p', ARRAY['preparation_command_id']),
    ('strategy_freeze_record', 'u', ARRAY['freeze_record_fingerprint','preparation_command_id','strategy_fingerprint']),
    ('qualification_command_admission', 'p', ARRAY['command_id']),
    ('market_reference_seal', 'p', ARRAY['semantic_store_id','integration_id','integration_revision','role']),
    ('market_reference_seal', 'u', ARRAY['revision_fingerprint']),
    ('market_acquisition_source_origin', 'p', ARRAY['acquisition_id']),
    ('backtest_source_policy', 'p', ARRAY['semantic_store_id','type_id','descriptor_fingerprint','configuration_fingerprint','instrument_id']),
    ('backtest_deployment_issuer', 'p', ARRAY['semantic_store_id','login_oid']),
    ('backtest_release_issuance', 'p', ARRAY['semantic_store_id','purpose','release_fingerprint']),
    ('backtest_source_authorization', 'p', ARRAY['semantic_store_id','operation_id']),
    ('backtest_source_authorization', 'u', ARRAY['semantic_store_id','subject_id','integration_id','integration_revision','source_id','environment','instrument_id','purpose','revision']),
    ('onlyalpha_schema_migration', 'p', ARRAY['migration_id']),
    ('research_deployment_semantic_store_binding', 'p', ARRAY['singleton']),
    ('research_deployment_semantic_store_binding', 'u', ARRAY['semantic_store_id']),
    ('product_command_admission', 'p', ARRAY['command_id']),
    ('product_command_admission', 'u', ARRAY['command_id','command_kind','command_fingerprint']),
    ('product_command_receipt', 'p', ARRAY['command_id']),
    ('factor_build_request', 'p', ARRAY['revision_fingerprint','requested_parameters_fingerprint','request_context']),
    ('research_run', 'p', ARRAY['run_id']),
    ('research_source_history_frontier', 'p', ARRAY['singleton']),
    ('research_source_history', 'p', ARRAY['event_index']),
    ('research_source_closed_cut', 'p', ARRAY['cut_fingerprint']),
    ('backtest_run', 'p', ARRAY['run_id']),
    ('research_run_attempt', 'p', ARRAY['attempt_id']),
    ('research_run_attempt', 'u', ARRAY['run_id','attempt_number']),
    ('backtest_run_attempt', 'p', ARRAY['attempt_id']),
    ('backtest_run_attempt', 'u', ARRAY['run_id','attempt_number']),
    ('backtest_run_attempt', 'u', ARRAY['run_id','fencing_token']),
    ('job_frozen_binding', 'p', ARRAY['job_kind','run_id']),
    ('job_result_member', 'p', ARRAY['job_kind','run_id','member_key','block_index']),
    ('job_publication', 'p', ARRAY['job_kind','run_id'])
),
foreign_keys(table_name, local_columns, target_name, target_columns, deferred) AS (VALUES
    ('research_blend_revision', ARRAY['owner','blend_id','parent_revision_fingerprint'], 'research_blend_revision', ARRAY['owner','blend_id','revision_fingerprint'], false),
    ('research_blend_revision', ARRAY['command_id','command_kind','command_fingerprint'], 'product_command_admission', ARRAY['command_id','command_kind','command_fingerprint'], false),
    ('research_blend_revision', ARRAY['command_id','revision_fingerprint'], 'product_command_receipt', ARRAY['command_id','outcome_id'], false),
    ('qualification_command_admission', ARRAY['freeze_record_fingerprint','preparation_command_id','subject_strategy_fingerprint'], 'strategy_freeze_record', ARRAY['freeze_record_fingerprint','preparation_command_id','strategy_fingerprint'], false),
    ('market_reference_seal', ARRAY['semantic_store_id'], 'research_deployment_semantic_store_binding', ARRAY['semantic_store_id'], false),
    ('market_reference_seal', ARRAY['integration_id','integration_revision'], 'integration_revision', ARRAY['integration_id','revision_fingerprint'], false),
    ('market_acquisition_source_origin', ARRAY['acquisition_id'], 'market_acquisition_intent', ARRAY['acquisition_id'], false),
    ('market_acquisition_source_origin', ARRAY['integration_id','integration_revision'], 'integration_revision', ARRAY['integration_id','revision_fingerprint'], false),
    ('backtest_deployment_issuer', ARRAY['semantic_store_id'], 'research_deployment_semantic_store_binding', ARRAY['semantic_store_id'], false),
    ('backtest_release_issuance', ARRAY['semantic_store_id','issuer_oid','issuer_login','issuer_subject'], 'backtest_deployment_issuer', ARRAY['semantic_store_id','login_oid','login_name','subject_id'], false),
    ('backtest_source_authorization', ARRAY['semantic_store_id','issuer_oid','issuer_login','issuer_subject'], 'backtest_deployment_issuer', ARRAY['semantic_store_id','login_oid','login_name','subject_id'], false),
    ('backtest_source_authorization', ARRAY['integration_id','integration_revision'], 'integration_revision', ARRAY['integration_id','revision_fingerprint'], false),
    ('research_novelty_admission', ARRAY['command_id'], 'product_command_admission', ARRAY['command_id'], false),
    ('research_novelty_admission', ARRAY['run_id'], 'research_run', ARRAY['run_id'], false),
    ('research_factor_study_authorization', ARRAY['command_id'], 'product_command_receipt', ARRAY['command_id'], true),
    ('research_factor_study_authorization', ARRAY['run_id'], 'research_run', ARRAY['run_id'], false),
    ('research_run_attempt', ARRAY['run_id'], 'research_run', ARRAY['run_id'], false),
    ('backtest_run_attempt', ARRAY['run_id'], 'backtest_run', ARRAY['run_id'], false),
    ('job_frozen_binding', ARRAY['namespace_id'], 'research_deployment_semantic_store_binding', ARRAY['semantic_store_id'], false),
    ('job_frozen_binding', ARRAY['research_run_id'], 'research_run', ARRAY['run_id'], false),
    ('job_frozen_binding', ARRAY['backtest_run_id'], 'backtest_run', ARRAY['run_id'], false),
    ('job_result_member', ARRAY['job_kind','run_id'], 'job_frozen_binding', ARRAY['job_kind','run_id'], false),
    ('job_publication', ARRAY['job_kind','run_id'], 'job_frozen_binding', ARRAY['job_kind','run_id'], false)
),
-- PostgreSQL's expression printer preserves these argument types. Keep the
-- comparison to the complete SHA predicate so OR true and other rewrites fail.
digest_checks(table_name, content_column, digest_column) AS (VALUES
    ('research_blend_revision', 'payload', 'revision_fingerprint'),
    ('strategy_validation_publication', 'validation_payload', 'validation_fingerprint'),
    ('strategy_catalog', 'definition_payload', 'strategy_fingerprint'),
    ('qualification_command_admission', 'decision_payload', 'decision_fingerprint'),
    ('research_factor_study_authorization', 'payload', 'fingerprint'),
    ('job_frozen_binding', 'payload', 'binding_fingerprint'),
    ('job_result_member', 'content', 'content_fingerprint'),
    ('job_publication', 'manifest_payload', 'publication_fingerprint')
),
guard_sources(name, body) AS (
    SELECT * FROM unnest($1::text[], $2::text[])
),
-- Compare the two branches of each 0098 CHECK with the embedded migration,
-- independently of the ledger and the state of other fixture databases.
-- PostgreSQL expands BETWEEN, annotates text literals and parenthesizes
-- scalar operands. Keep the OR at the outer level under IS TRUE.
manual_checks AS (
    SELECT t.name, c.conname, c.conkey, t.oid, pg_get_expr(c.conbin,t.oid,false) AS actual,
        regexp_replace(split_part(split_part($3::text,
            'ADD CONSTRAINT ' || c.conname::text || ' CHECK ((', 2), ') IS TRUE);', 1),
            '(octet_length\([a-z_]+\)) BETWEEN 1 AND 262144',
            '\1 >= 1 AND \1 <= 262144', 'g') AS expected
    FROM tables t JOIN pg_constraint c ON c.conrelid=t.oid
    WHERE c.contype='c' AND c.convalidated AND c.conenforced AND c.conislocal
      AND c.conname IN ('manual_validation_content','manual_strategy_content',
                        'manual_qualification_content','manual_backtest_binding')
),
source_recorder AS (
    SELECT p.* FROM pg_proc p
    WHERE p.oid = to_regprocedure('public.research_source_record(text,text,jsonb,text)')
),
-- The recorder relies on 0023's row shape and default. Closed cuts share the
-- same source families and version but have a separate immutable identity.
source_checks(table_name, expression) AS (
    VALUES
        ('research_source_history_frontier', 'singleton'),
        ('research_source_history_frontier', 'last_index >= 0'),
        ('research_source_history', 'event_index > 0'),
        ('research_source_history', $$jsonb_typeof(source_row) = 'object'::text$$),
        ('research_source_history', $$operation = ANY (ARRAY['BASELINE'::text, 'INSERT'::text, 'UPDATE'::text])$$),
        ('research_source_history', 'schema_version = 1'),
        ('research_source_closed_cut', $$cut_fingerprint ~ '^[0-9a-f]{64}$'::text$$),
        ('research_source_closed_cut', 'frontier >= 0'),
        ('research_source_closed_cut', 'schema_version = 1')
    UNION ALL
    SELECT table_name, $$source_family = ANY (ARRAY['RESEARCH_RUN'::text, 'RESEARCH_ATTEMPT'::text, 'PRODUCT_COMMAND_ADMISSION'::text, 'PRODUCT_COMMAND_RECEIPT'::text, 'QUALIFICATION_DECISION'::text])$$
    FROM (VALUES ('research_source_history'), ('research_source_closed_cut')) families(table_name)
),
active_indexes(table_name, index_name) AS (VALUES
    ('research_run_attempt', 'research_run_attempt_one_active'),
    ('backtest_run_attempt', 'backtest_one_active_attempt_per_run')
),
-- pg_trigger.tgtype encodes row/before and the required DML events.
triggers(table_name, trigger_name, function_name, trigger_type, deferred, definer, argument) AS (VALUES
    ('research_blend_revision', 'research_blend_revision_immutable', 'job_content_immutable', 58, false, false, ''),
    ('strategy_validation_publication', 'strategy_validation_publication_relation', 'strategy_validation_publication_relation_guard', 5, true, true, ''),
    ('strategy_validation_publication', 'strategy_validation_publication_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('strategy_validation_publication', 'manual_validation_required', 'manual_backtest_content_guard', 7, false, false, ''),
    ('strategy_catalog', 'manual_strategy_required', 'manual_backtest_content_guard', 19, false, false, ''),
    ('strategy_catalog', 'manual_strategy_retain', 'private_asset_revision_immutable', 42, false, false, ''),
    ('qualification_command_admission', 'manual_decision_required', 'manual_backtest_content_guard', 23, false, false, ''),
    ('qualification_command_admission', 'manual_decision_retain', 'private_asset_revision_immutable', 42, false, false, ''),
    ('qualification_command_admission', 'manual_qualification_source_history', 'manual_qualification_source_capture', 5, false, false, ''),
    ('market_reference_seal', 'market_reference_seal_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('market_acquisition_source_origin', 'market_acquisition_source_origin_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('backtest_deployment_issuer', 'backtest_deployment_registration_guard', 'backtest_deployment_registration_guard', 23, false, false, ''),
    ('backtest_deployment_issuer', 'backtest_deployment_registration_retain', 'private_asset_revision_immutable', 42, false, false, ''),
    ('backtest_release_issuance', 'backtest_release_issuance_guard', 'backtest_deployment_issuance_guard', 7, false, false, ''),
    ('backtest_source_authorization', 'backtest_source_scope_guard', 'backtest_source_scope_guard', 7, false, false, ''),
    ('backtest_source_authorization', 'backtest_source_authorization_guard', 'backtest_deployment_issuance_guard', 7, false, false, ''),
    ('backtest_release_issuance', 'backtest_release_issuance_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('backtest_source_authorization', 'backtest_source_authorization_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('private_factor_revision', 'private_factor_revision_immutable_trigger', 'private_asset_revision_immutable', 58, false, false, ''),
    ('private_factor_authoring_outcome', 'private_factor_authoring_outcome_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('factor_proposal_grant', 'factor_proposal_grant_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('factor_proposal_revocation', 'factor_proposal_revocation_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('factor_proposal_snapshot', 'factor_proposal_snapshot_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('factor_proposal_operation', 'factor_proposal_operation_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('factor_proposal_confirmation', 'factor_proposal_confirmation_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('factor_proposal_withdrawal', 'factor_proposal_withdrawal_immutable', 'private_asset_revision_immutable', 58, false, false, ''),
    ('private_factor_revision', 'factor_enqueue_default_build', 'factor_enqueue_default_build', 5, false, true, ''),
    ('factor_build_request', 'factor_build_request_guard', 'factor_build_request_guard', 31, false, false, ''),
    ('factor_build_request', 'factor_build_request_no_truncate', 'job_content_immutable', 34, false, false, ''),
    ('factor_built_program', 'factor_built_program_immutable', 'job_content_immutable', 58, false, false, ''),
    ('factor_parameter_certificate', 'factor_parameter_certificate_immutable', 'job_content_immutable', 58, false, false, ''),
    ('calculation_build_proof', 'calculation_build_proof_immutable', 'job_content_immutable', 27, false, false, ''),
    ('calculation_build_proof', 'calculation_build_proof_no_truncate', 'job_content_immutable', 34, false, false, ''),
    ('job_frozen_binding', 'job_frozen_binding_immutable', 'job_content_immutable', 58, false, false, ''),
    ('job_result_member', 'job_result_member_immutable', 'job_content_immutable', 58, false, false, ''),
    ('job_publication', 'job_publication_immutable', 'job_content_immutable', 58, false, false, ''),
    ('job_frozen_binding', 'job_binding_closure', 'job_publication_closure_guard', 5, true, true, ''),
    ('job_result_member', 'job_member_closure', 'job_publication_closure_guard', 5, true, true, ''),
    ('job_publication', 'job_publication_closure', 'job_publication_closure_guard', 5, true, true, ''),
    ('research_run', 'job_research_run_closure', 'job_publication_closure_guard', 21, true, true, ''),
    ('backtest_run', 'job_backtest_run_closure', 'job_publication_closure_guard', 21, true, true, ''),
    ('research_run_attempt', 'job_research_attempt_closure', 'job_publication_closure_guard', 17, true, true, ''),
    ('backtest_run_attempt', 'job_backtest_attempt_closure', 'job_publication_closure_guard', 17, true, true, ''),
    ('research_run', 'research_run_source_history', 'job_research_source_capture', 5, false, true, ''),
    ('research_run', 'research_run_source_history_update', 'job_research_source_capture', 17, false, true, ''),
    ('research_run_attempt', 'research_attempt_source_history', 'job_research_source_capture', 21, false, true, ''),
    ('product_command_admission', 'product_admission_source_history', 'research_source_capture_change', 21, false, false, 'PRODUCT_COMMAND_ADMISSION'),
    ('product_command_receipt', 'product_receipt_source_history', 'research_source_capture_change', 21, false, false, 'PRODUCT_COMMAND_RECEIPT'),
    ('research_source_history', 'research_source_history_immutable_trigger', 'research_source_history_immutable', 58, false, false, ''),
    ('research_source_closed_cut', 'research_source_closed_cut_immutable_trigger', 'research_source_history_immutable', 58, false, false, ''),
    ('research_run', 'native_factor_research_run_guard', 'native_factor_research_relation_guard', 21, true, true, ''),
    ('research_factor_study_authorization', 'native_factor_research_authorization_guard', 'native_factor_research_relation_guard', 5, true, true, ''),
    ('research_run', 'research_run_causal_references', 'research_publication_causal_reference_guard', 21, true, true, ''),
    ('job_publication', 'research_publication_causal_references', 'research_publication_causal_reference_guard', 5, true, true, ''),
    ('job_frozen_binding', 'job_serialize_frozen_binding', 'job_serialize_successful_attempt', 7, false, true, ''),
    ('backtest_run_attempt', 'job_serialize_backtest_success', 'job_serialize_successful_attempt', 23, false, true, 'BACKTEST'),
    ('research_run_attempt', 'job_serialize_research_success', 'job_serialize_successful_attempt', 23, false, true, 'RESEARCH'),
    ('job_frozen_binding', 'job_binding_successful_attempt_publication', 'job_successful_attempt_publication_guard', 5, true, true, ''),
    ('backtest_run_attempt', 'job_backtest_successful_attempt_publication', 'job_successful_attempt_publication_guard', 21, true, true, ''),
    ('research_run_attempt', 'job_research_successful_attempt_publication', 'job_successful_attempt_publication_guard', 21, true, true, '')
)
SELECT NOT EXISTS (
    SELECT 1 FROM columns e LEFT JOIN tables t ON t.name = e.table_name
    LEFT JOIN pg_attribute a ON a.attrelid = t.oid AND a.attname = e.column_name AND a.attnum > 0 AND NOT a.attisdropped
    WHERE a.atttypid IS DISTINCT FROM to_regtype(e.type_name) OR NOT a.attnotnull
)
AND NOT EXISTS (
    SELECT 1 FROM (VALUES
        ('research_blend_revision','parent_revision_fingerprint','text'),
        ('strategy_validation_publication','validation_version','int2'),
        ('strategy_validation_publication','validation_payload','text'),
        ('strategy_validation_publication','producer_payload','text'),
        ('strategy_catalog','definition_payload','text'),
        ('strategy_catalog','source_payload','text'),
        ('qualification_command_admission','decision_payload','text'),
        ('qualification_command_admission','policy_payload','text'),
        ('qualification_command_admission','policy_fingerprint','text'),
        ('qualification_command_admission','preparation_command_id','uuid'),
        ('qualification_command_admission','freeze_record_fingerprint','text')
    ) e(table_name,column_name,type_name)
    LEFT JOIN tables t ON t.name=e.table_name
    LEFT JOIN pg_attribute a ON a.attrelid=t.oid AND a.attname=e.column_name AND a.attnum>0 AND NOT a.attisdropped
    WHERE a.atttypid IS DISTINCT FROM to_regtype(e.type_name) OR a.atthasdef OR a.attnotnull
)
AND EXISTS (
    SELECT 1 FROM tables t JOIN pg_index i ON i.indrelid=t.oid
    JOIN pg_attribute a ON a.attrelid=t.oid AND a.attname='decision_fingerprint'
    WHERE t.name='qualification_command_admission' AND i.indisunique AND i.indisvalid
        AND i.indisready AND i.indislive AND i.indimmediate AND i.indnatts=1 AND i.indkey[0]=a.attnum
        AND pg_get_expr(i.indpred,t.oid,true)='schema_version = 2'
)
AND NOT EXISTS (
    SELECT table_name, expression FROM source_checks
    EXCEPT
    SELECT t.name, pg_get_expr(c.conbin, t.oid, true)
    FROM tables t JOIN pg_constraint c ON c.conrelid = t.oid
    WHERE c.contype = 'c' AND c.conenforced AND c.convalidated
)
AND EXISTS (
    SELECT 1 FROM tables t
    JOIN pg_attribute a ON a.attrelid = t.oid AND a.attname = 'schema_version'
    JOIN pg_attrdef d ON d.adrelid = t.oid AND d.adnum = a.attnum
    WHERE t.name = 'research_source_history' AND pg_get_expr(d.adbin, t.oid, true) = '1'
)
AND EXISTS (
    SELECT 1
    FROM (SELECT singleton, last_index FROM public.research_source_history_frontier LIMIT 2) f
    HAVING count(*) = 1 AND bool_and(f.singleton AND f.last_index >= 0)
)
AND NOT EXISTS (
    SELECT 1 FROM foreign_keys e WHERE NOT EXISTS (
        SELECT 1 FROM tables t JOIN pg_constraint c ON c.conrelid = t.oid
        JOIN tables target ON target.oid = c.confrelid
        WHERE t.name = e.table_name AND target.name = e.target_name
            AND c.contype = 'f' AND c.conenforced AND c.convalidated
            AND c.condeferrable = e.deferred AND c.condeferred = e.deferred
            AND c.confmatchtype = 's' AND c.confupdtype = 'a' AND c.confdeltype = 'a'
            AND ARRAY(
                SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(attnum, position)
                JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum ORDER BY k.position
            ) = e.local_columns
            AND ARRAY(
                SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k(attnum, position)
                JOIN pg_attribute a ON a.attrelid = target.oid AND a.attnum = k.attnum ORDER BY k.position
            ) = e.target_columns
            AND 4 = (
                SELECT count(*) FROM pg_trigger f WHERE f.tgconstraint = c.oid AND f.tgisinternal
            )
            AND NOT EXISTS (
                SELECT 1 FROM pg_trigger f WHERE f.tgconstraint = c.oid AND f.tgenabled NOT IN ('O','A')
            )
    )
)
AND EXISTS (
    SELECT 1 FROM tables t JOIN pg_constraint c ON c.conrelid=t.oid
    WHERE t.name='backtest_release_issuance' AND c.conname='backtest_release_issuance_profile_check'
        AND c.contype='c' AND c.convalidated AND c.conenforced AND c.conislocal
        AND replace(replace(pg_get_expr(c.conbin,t.oid,true),'::text',''),' ','') COLLATE "C"
            = 'profile=ANY(ARRAY[''BTC_SPOT_NEXT_OPEN_BACKTEST_V1'',''BTC_SPOT_MINUTE_BACKTEST_V1'',''BTC_USDM_MINUTE_BACKTEST_V1''])'
)
AND EXISTS (
    -- 签发者只能通过原安全屏障读取候选，底层成交柱证据保持独立。
    SELECT 1 FROM pg_class outer_view JOIN pg_rewrite rewrite ON rewrite.ev_class=outer_view.oid
    JOIN pg_depend d ON d.classid='pg_rewrite'::regclass AND d.objid=rewrite.oid AND d.refclassid='pg_class'::regclass
    JOIN pg_class bar_view ON bar_view.oid=d.refobjid
    WHERE outer_view.oid=to_regclass('public.backtest_source_grant_candidate')
        AND bar_view.oid=to_regclass('public.backtest_bar_grant_candidate')
        AND outer_view.relkind='v' AND bar_view.relkind='v'
        AND outer_view.reloptions @> ARRAY['security_barrier=true']
        AND bar_view.reloptions @> ARRAY['security_barrier=true']
        AND rewrite.rulename='_RETURN' AND rewrite.ev_enabled IN ('O','A')
)
AND NOT EXISTS (
    -- The non-manual branch of manual_backtest_binding excludes (4,3).
    -- It cannot enforce the two version domains on its own.
    SELECT 1 FROM (VALUES
        ('specification_schema_version', '1,2,3,4'),
        ('admission_resolution_schema_version', '1,2,3')
    ) AS e(field,versions)
    WHERE NOT EXISTS (
        SELECT 1 FROM tables t JOIN pg_constraint c ON c.conrelid=t.oid
        WHERE t.name='backtest_run' AND c.contype='c' AND c.convalidated AND c.conenforced
            AND c.conislocal AND c.conname='backtest_run_' || e.field || '_check'
            AND replace(regexp_replace(pg_get_expr(c.conbin,t.oid,true),
                    '([0-9]+)::smallint', '\1', 'g'), ' ', '') COLLATE "C"
                = e.field || '=ANY(ARRAY[' || e.versions || '])'
    )
)
AND NOT EXISTS (
    SELECT 1 FROM (VALUES
        ('strategy_validation_publication','manual_validation_content',
            ARRAY['validation_version','validation_payload','producer_payload','preparation_command_id',
                  'validation_fingerprint','accepted_fingerprint','private_strategy_revision_fingerprint']),
        ('strategy_catalog','manual_strategy_content',
            ARRAY['definition_payload','source_payload','strategy_fingerprint','semantic_namespace_id']),
        ('qualification_command_admission','manual_qualification_content',
            ARRAY['schema_version','state','policy_id','policy_version','policy_fingerprint',
                  'preparation_command_id','freeze_record_fingerprint','decision_payload','policy_payload',
                  'subject_strategy_fingerprint','evidence_payload']),
        ('backtest_run','manual_backtest_binding',
            ARRAY['specification_schema_version','admission_resolution_schema_version','specification_payload',
                  'admission_resolution_payload','run_id','specification_fingerprint'])
    ) AS e(table_name,check_name,fields)
    WHERE NOT EXISTS (
        SELECT 1 FROM manual_checks c
        WHERE c.name=e.table_name AND c.conname=e.check_name
            AND c.actual LIKE '(((%)) IS TRUE)'
            AND length(replace(split_part(c.actual,' OR ',1),')',''))
                - length(replace(split_part(c.actual,' OR ',1),'(','')) = 2
            AND translate(replace(c.actual,'''::text',''''),'() ','') COLLATE "C"
                = translate(c.expected, E'() \n\t\r','') || 'ISTRUE'
            AND ARRAY(SELECT m[1] FROM regexp_matches(c.actual, $$'([^']*)'$$, 'g') AS m)
                = ARRAY(SELECT m[1] FROM regexp_matches(c.expected, $$'([^']*)'$$, 'g') AS m)
            AND ARRAY(SELECT a.attname::text FROM pg_attribute a
                WHERE a.attrelid=c.oid AND a.attnum=ANY(c.conkey) AND NOT a.attisdropped
                ORDER BY a.attname::text) = ARRAY(SELECT field FROM unnest(e.fields) field ORDER BY field)
    )
)
AND NOT EXISTS (
    SELECT 1 FROM digest_checks e WHERE NOT EXISTS (
        SELECT 1 FROM tables t JOIN pg_constraint c ON c.conrelid = t.oid
        WHERE t.name = e.table_name AND c.contype = 'c' AND c.conenforced AND c.convalidated
            AND pg_get_expr(c.conbin, t.oid, true) = format(
                'encode(sha256(convert_to(%I, ''UTF8''::name)), ''hex''::text) = %I',
                e.content_column, e.digest_column
            )
    )
)
AND NOT EXISTS (
    SELECT 1 FROM keys e WHERE NOT EXISTS (
        SELECT 1 FROM tables t JOIN pg_constraint c ON c.conrelid = t.oid
        JOIN pg_index i ON i.indexrelid = c.conindid
        WHERE t.name = e.table_name AND c.contype::text = e.kind AND c.conenforced AND c.convalidated
            AND i.indisunique AND i.indisvalid AND i.indisready AND i.indislive
            AND (e.table_name <> 'research_blend_revision' OR e.column_names[3] <> 'parent_revision_fingerprint'
                OR e.kind = 'p' OR i.indnullsnotdistinct)
            AND (e.table_name NOT IN ('research_source_history', 'research_source_closed_cut', 'factor_build_request')
                OR (i.indimmediate AND NOT c.condeferrable))
            AND ARRAY(
                SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k(attnum, position)
                JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum ORDER BY k.position
            ) = e.column_names
    )
)
AND NOT EXISTS (
    SELECT 1 FROM active_indexes e WHERE NOT EXISTS (
        SELECT 1 FROM tables t JOIN pg_index i ON i.indrelid = t.oid
        JOIN pg_class idx ON idx.oid = i.indexrelid
        JOIN pg_attribute a ON a.attrelid = t.oid AND a.attname = 'run_id'
        WHERE t.name = e.table_name AND idx.relname = e.index_name
            AND i.indisunique AND i.indisvalid AND i.indisready AND i.indislive
            AND i.indimmediate AND i.indnatts = 1 AND i.indkey[0] = a.attnum
            AND pg_get_expr(i.indpred, t.oid) = '(state = ''ACTIVE''::text)'
    )
)
AND NOT EXISTS (
    SELECT 1 FROM triggers e WHERE NOT EXISTS (
        SELECT 1 FROM tables s JOIN pg_trigger t ON t.tgrelid = s.oid
        JOIN pg_proc p ON p.oid = t.tgfoid JOIN pg_namespace n ON n.oid = p.pronamespace
        JOIN guard_sources g ON g.name = p.proname
        WHERE s.name = e.table_name AND t.tgname = e.trigger_name AND t.tgenabled IN ('O','A')
            AND NOT t.tgisinternal AND t.tgtype = e.trigger_type
            AND t.tgattr::text = '' AND t.tgoldtable IS NULL AND t.tgnewtable IS NULL
            AND t.tgdeferrable = e.deferred AND t.tginitdeferred = e.deferred
            AND n.nspname = 'public' AND p.proname = e.function_name AND p.prosecdef = e.definer
            AND p.proconfig IS NOT DISTINCT FROM
                CASE WHEN e.function_name IN ('research_source_history_immutable', 'private_asset_revision_immutable')
                    THEN NULL::text[] ELSE ARRAY['search_path=pg_catalog'] END
            AND p.prorettype = 'trigger'::regtype AND p.prokind = 'f'
            AND p.provolatile = 'v'
            AND p.prolang = (SELECT oid FROM pg_language WHERE lanname = 'plpgsql')
            AND p.prosrc COLLATE "C" = g.body COLLATE "C"
            AND t.tgargs = CASE WHEN e.argument = '' THEN ''::bytea ELSE convert_to(e.argument, 'UTF8') || decode('00', 'hex') END
            AND (e.function_name <> 'factor_enqueue_default_build' OR (
                has_schema_privilege(p.proowner, 'public', 'USAGE')
                AND NOT EXISTS (
                    SELECT 1 FROM (VALUES ('revision_fingerprint'), ('requested_parameters_fingerprint'),
                        ('requested_parameters_payload'), ('request_context'), ('state')) AS queue(column_name)
                    WHERE NOT has_column_privilege(p.proowner, 'public.factor_build_request', queue.column_name, 'INSERT')
                )
            ))
            AND CASE WHEN e.trigger_name IN (
                'job_serialize_backtest_success', 'job_serialize_research_success',
                'job_backtest_successful_attempt_publication', 'job_research_successful_attempt_publication'
            ) THEN t.tgqual IS NOT NULL AND split_part(
                split_part(pg_get_triggerdef(t.oid, true), ' WHEN (', 2), ') EXECUTE FUNCTION ', 1
            ) = 'new.state = ''SUCCEEDED''::text'
            WHEN e.trigger_name = 'research_run_source_history_update' THEN t.tgqual IS NOT NULL AND split_part(
                split_part(pg_get_triggerdef(t.oid, true), ' WHEN (', 2), ') EXECUTE FUNCTION ', 1
            ) = 'old.* IS DISTINCT FROM new.*'
            ELSE t.tgqual IS NULL END
    )
)
-- A second attachment would publish history twice for the same write.
AND NOT EXISTS (
    SELECT 1 FROM pg_trigger t JOIN pg_proc p ON p.oid = t.tgfoid
    JOIN pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname = 'public' AND p.proname IN ('job_research_source_capture', 'research_source_capture_change', 'manual_qualification_source_capture')
        AND NOT EXISTS (
            SELECT 1 FROM triggers e JOIN tables s ON s.name = e.table_name
            WHERE s.oid = t.tgrelid AND e.trigger_name = t.tgname AND e.function_name = p.proname
        )
)
-- Product Command invokes the recorder as the control role. The Research
-- definer invokes the same recorder under its function owner's privileges.
AND EXISTS (
    SELECT 1 FROM source_recorder r JOIN guard_sources g ON g.name = r.proname
    JOIN pg_proc f ON f.oid = to_regprocedure('public.job_research_source_capture()')
    WHERE r.prokind = 'f' AND NOT r.prosecdef AND r.prorettype = 'void'::regtype
        AND r.proargnames = ARRAY['p_family','p_locator','p_row','p_operation']
        AND r.proconfig = ARRAY['search_path=pg_catalog']
        AND r.prolang = (SELECT oid FROM pg_language WHERE lanname = 'plpgsql')
        AND r.prosrc COLLATE "C" = g.body COLLATE "C"
        AND has_function_privilege(f.proowner, r.oid, 'EXECUTE')
        AND has_schema_privilege(f.proowner, 'public', 'USAGE')
        AND has_table_privilege(f.proowner, 'public.research_source_history', 'INSERT')
        AND has_column_privilege(f.proowner, 'public.research_source_history_frontier', 'singleton', 'SELECT')
        AND has_column_privilege(f.proowner, 'public.research_source_history_frontier', 'last_index', 'SELECT')
        AND has_column_privilege(f.proowner, 'public.research_source_history_frontier', 'last_index', 'UPDATE')
);
