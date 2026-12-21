-- 原出版关联保持不变。历史行没有正文，只可按原版本观察。
ALTER TABLE public.strategy_validation_publication
    ADD COLUMN validation_version smallint,
    ADD COLUMN validation_payload text,
    ADD COLUMN producer_payload text,
    ADD CONSTRAINT manual_validation_digest CHECK (
        encode(sha256(convert_to(validation_payload,'UTF8')),'hex')=validation_fingerprint
    ),
    ADD CONSTRAINT manual_validation_content CHECK ((
        (validation_version IS NULL AND validation_payload IS NULL AND producer_payload IS NULL)
        OR (validation_version=1 AND octet_length(validation_payload) BETWEEN 1 AND 262144
           AND octet_length(producer_payload) BETWEEN 1 AND 262144
           AND validation_payload::jsonb->>'contract'='ONLYALPHA_MANUAL_VALIDATION_V1'
           AND validation_payload::jsonb->>'preparation_command_id'=preparation_command_id::text
           AND validation_payload::jsonb->>'accepted_fingerprint'=accepted_fingerprint
           AND validation_payload::jsonb->>'strategy_revision'=private_strategy_revision_fingerprint
           AND producer_payload::jsonb->>'validation_fingerprint'=validation_fingerprint
           AND producer_payload::jsonb->>'preparation_command_id'=preparation_command_id::text
           AND producer_payload::jsonb->'reaped'='true'::jsonb
           AND producer_payload::jsonb->'exit_code'='0'::jsonb)
    ) IS TRUE);

ALTER TABLE public.strategy_catalog
    ADD COLUMN definition_payload text,
    ADD COLUMN source_payload text,
    ADD CONSTRAINT manual_strategy_digest CHECK (
        encode(sha256(convert_to(definition_payload,'UTF8')),'hex')=strategy_fingerprint
    ),
    ADD CONSTRAINT manual_strategy_content CHECK ((
        (definition_payload IS NULL AND source_payload IS NULL)
        OR (octet_length(definition_payload) BETWEEN 1 AND 262144
            AND octet_length(source_payload) BETWEEN 1 AND 262144
            AND jsonb_typeof(definition_payload::jsonb)='object'
            AND source_payload::jsonb->>'strategy_fingerprint'=strategy_fingerprint
            AND source_payload::jsonb->>'namespace'=semantic_namespace_id::text)
    ) IS TRUE);

ALTER TABLE public.strategy_freeze_record
    ADD CONSTRAINT manual_freeze_identity UNIQUE
        (freeze_record_fingerprint,preparation_command_id,strategy_fingerprint);
ALTER TABLE public.qualification_command_admission
    DROP CONSTRAINT qualification_command_admission_schema_version_check,
    ADD COLUMN preparation_command_id uuid,
    ADD COLUMN freeze_record_fingerprint text,
    ADD COLUMN decision_payload text,
    ADD COLUMN policy_payload text,
    ADD COLUMN policy_fingerprint text,
    ADD CONSTRAINT manual_qualification_origin FOREIGN KEY
        (freeze_record_fingerprint,preparation_command_id,subject_strategy_fingerprint)
        REFERENCES public.strategy_freeze_record
        (freeze_record_fingerprint,preparation_command_id,strategy_fingerprint),
    ADD CONSTRAINT manual_decision_digest CHECK (
        encode(sha256(convert_to(decision_payload,'UTF8')),'hex')=decision_fingerprint
    ),
    ADD CONSTRAINT manual_qualification_content CHECK ((
        (schema_version=1 AND preparation_command_id IS NULL AND freeze_record_fingerprint IS NULL
            AND decision_payload IS NULL AND policy_payload IS NULL AND policy_fingerprint IS NULL)
        OR (schema_version=2 AND state='COMPLETED' AND policy_id='manual-backtest'
            AND policy_version='1' AND policy_fingerprint ~ '^[0-9a-f]{64}$'
            AND preparation_command_id IS NOT NULL AND freeze_record_fingerprint IS NOT NULL
            AND octet_length(decision_payload) BETWEEN 1 AND 262144
            AND octet_length(policy_payload) BETWEEN 1 AND 262144
            AND policy_payload::jsonb->>'policy_fingerprint'=policy_fingerprint
            AND policy_payload::jsonb->>'gate'='MANUAL_STRATEGY_TO_BACKTEST'
            AND decision_payload::jsonb->>'contract'='ONLYALPHA_MANUAL_QUALIFICATION_V1'
            AND decision_payload::jsonb->>'policy_fingerprint'=policy_fingerprint
            AND decision_payload::jsonb->>'strategy_fingerprint'=subject_strategy_fingerprint
            AND decision_payload::jsonb->'evidence'=evidence_payload
            AND jsonb_array_length(evidence_payload)=1
            AND evidence_payload->0->>'kind'='STRATEGY_VALIDATION'
            AND evidence_payload->0->>'preparation_command_id'=preparation_command_id::text
            AND evidence_payload->0->>'freeze_record_fingerprint'=freeze_record_fingerprint)
    ) IS TRUE);
CREATE UNIQUE INDEX manual_qualification_once ON public.qualification_command_admission(decision_fingerprint)
    WHERE schema_version=2;

-- The existing trigger and old policy/receipt records are retained. New producers
-- cannot choose a version without original content. No additional role grants.
CREATE FUNCTION public.manual_backtest_content_guard() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    IF TG_TABLE_NAME='strategy_validation_publication' THEN
        IF NEW.validation_version IS DISTINCT FROM 1 THEN RAISE EXCEPTION 'MANUAL_VALIDATION_REQUIRED'; END IF;
    ELSIF TG_TABLE_NAME='strategy_catalog' THEN
        IF OLD.definition_payload IS DISTINCT FROM NEW.definition_payload
            OR OLD.source_payload IS DISTINCT FROM NEW.source_payload
            OR OLD.semantic_namespace_id IS DISTINCT FROM NEW.semantic_namespace_id
            OR OLD.schema_version IS DISTINCT FROM NEW.schema_version THEN
            RAISE EXCEPTION 'FROZEN_DEFINITION_IMMUTABLE';
        END IF;
    ELSIF TG_TABLE_NAME='qualification_command_admission' THEN
        IF TG_OP='UPDATE' THEN
            IF OLD.schema_version=2 OR NEW.schema_version=2 THEN RAISE EXCEPTION 'MANUAL_DECISION_IMMUTABLE'; END IF;
        ELSIF NEW.policy_id='manual-backtest' AND NEW.schema_version<>2 THEN
            RAISE EXCEPTION 'MANUAL_DECISION_REQUIRED';
        END IF;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION public.manual_backtest_content_guard() FROM PUBLIC;
CREATE TRIGGER manual_validation_required BEFORE INSERT ON public.strategy_validation_publication
    FOR EACH ROW EXECUTE FUNCTION public.manual_backtest_content_guard();
CREATE TRIGGER manual_strategy_required BEFORE UPDATE ON public.strategy_catalog
    FOR EACH ROW EXECUTE FUNCTION public.manual_backtest_content_guard();
CREATE TRIGGER manual_decision_required BEFORE INSERT OR UPDATE ON public.qualification_command_admission
    FOR EACH ROW EXECUTE FUNCTION public.manual_backtest_content_guard();
CREATE TRIGGER manual_decision_retain BEFORE DELETE OR TRUNCATE ON public.qualification_command_admission
    FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
CREATE TRIGGER manual_strategy_retain BEFORE DELETE OR TRUNCATE ON public.strategy_catalog
    FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();

ALTER TABLE public.research_source_history
    DROP CONSTRAINT research_source_history_source_family_check,
    ADD CONSTRAINT research_source_history_source_family_check CHECK (source_family IN (
        'RESEARCH_RUN','RESEARCH_ATTEMPT','PRODUCT_COMMAND_ADMISSION','PRODUCT_COMMAND_RECEIPT','QUALIFICATION_DECISION'));
ALTER TABLE public.research_source_closed_cut
    DROP CONSTRAINT research_source_closed_cut_source_family_check,
    ADD CONSTRAINT research_source_closed_cut_source_family_check CHECK (source_family IN (
        'RESEARCH_RUN','RESEARCH_ATTEMPT','PRODUCT_COMMAND_ADMISSION','PRODUCT_COMMAND_RECEIPT','QUALIFICATION_DECISION'));
CREATE FUNCTION public.manual_qualification_source_capture() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    IF NEW.schema_version=2 THEN
        PERFORM public.research_source_record('QUALIFICATION_DECISION',NEW.command_id::text,
            jsonb_build_object('command_id',NEW.command_id,'decision_fingerprint',NEW.decision_fingerprint,
                'policy_fingerprint',NEW.policy_fingerprint,'preparation_command_id',NEW.preparation_command_id,
                'freeze_record_fingerprint',NEW.freeze_record_fingerprint,'schema_version',NEW.schema_version),'INSERT');
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION public.manual_qualification_source_capture() FROM PUBLIC;
CREATE TRIGGER manual_qualification_source_history AFTER INSERT ON public.qualification_command_admission
    FOR EACH ROW EXECUTE FUNCTION public.manual_qualification_source_capture();

ALTER TABLE public.backtest_run
    DROP CONSTRAINT backtest_run_specification_schema_version_check,
    ADD CONSTRAINT backtest_run_specification_schema_version_check CHECK (specification_schema_version IN (1,2,3,4)),
    DROP CONSTRAINT backtest_run_admission_resolution_schema_version_check,
    ADD CONSTRAINT backtest_run_admission_resolution_schema_version_check CHECK (admission_resolution_schema_version IN (1,2,3)),
    ADD CONSTRAINT manual_backtest_binding CHECK ((
        (specification_schema_version<>4 AND admission_resolution_schema_version<>3)
        OR (specification_schema_version=4 AND admission_resolution_schema_version=3
            AND specification_payload->'schema_version'='4'::jsonb
            AND admission_resolution_payload->'schema_version'='3'::jsonb
            AND admission_resolution_payload->>'run_id'=run_id::text
            AND admission_resolution_payload->>'specification_fingerprint'=specification_fingerprint
            AND specification_payload->>'preparation_fingerprint'=admission_resolution_payload->>'preparation_fingerprint')
    ) IS TRUE);
