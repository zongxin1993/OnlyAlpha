-- Keep the original binding preimage when moving archived acquisitions into the source catalog.
CREATE TABLE public.market_acquisition_source_origin (
    acquisition_id text PRIMARY KEY REFERENCES public.market_acquisition_intent(acquisition_id),
    integration_id uuid NOT NULL,
    integration_revision text NOT NULL,
    capability text NOT NULL CHECK (length(capability) BETWEEN 1 AND 256),
    object_manifest jsonb NOT NULL CHECK (
        jsonb_typeof(object_manifest) IN ('array','object') AND octet_length(object_manifest::text) <= 65536),
    FOREIGN KEY (integration_id,integration_revision)
        REFERENCES public.integration_revision(integration_id,revision_fingerprint)
);
INSERT INTO public.market_acquisition_source_origin
SELECT acquisition_id,integration_id,integration_revision,'BINANCE_OFFICIAL_SPOT_DAY_IMPORT_V2',
    jsonb_build_array(archive_sha256,checksum_sha256,member_sha256,exchange_info_sha256)
FROM public.binance_spot_archive_acquisition;
DROP TABLE public.binance_spot_archive_acquisition;
CREATE TRIGGER market_acquisition_source_origin_immutable BEFORE UPDATE OR DELETE OR TRUNCATE
    ON public.market_acquisition_source_origin FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
GRANT SELECT,INSERT ON public.market_acquisition_source_origin TO onlyalpha_node_control;

-- The paired database administrator provisions the approved artifacts, config and original
-- object pins. Neither the business writer nor the deployment issuer can expand this set.
CREATE TABLE public.backtest_source_policy (
    semantic_store_id uuid NOT NULL REFERENCES public.research_deployment_semantic_store_binding(semantic_store_id),
    type_id text NOT NULL,
    descriptor_fingerprint text NOT NULL CHECK (descriptor_fingerprint ~ '^[0-9a-f]{64}$'),
    configuration_fingerprint text NOT NULL CHECK (configuration_fingerprint ~ '^[0-9a-f]{64}$'),
    source_id text NOT NULL,
    environment text NOT NULL,
    instrument_id text NOT NULL,
    capability text NOT NULL,
    object_manifest jsonb NOT NULL,
    PRIMARY KEY(semantic_store_id,type_id,descriptor_fingerprint,configuration_fingerprint,instrument_id)
);
CREATE VIEW public.backtest_source_grant_candidate WITH (security_barrier=true) AS
SELECT DISTINCT p.semantic_store_id,i.integration_id,r.revision_fingerprint AS integration_revision,
       p.source_id,p.environment,p.instrument_id
FROM public.backtest_source_policy p
JOIN public.integration i ON i.type_id=p.type_id AND i.lifecycle_state='ACTIVE'
JOIN public.integration_revision r ON r.integration_id=i.integration_id AND r.type_id=p.type_id
    AND r.revision_fingerprint=i.current_revision_fingerprint
    AND r.type_descriptor_fingerprint=p.descriptor_fingerprint
    AND r.runtime_configuration_fingerprint=p.configuration_fingerprint
JOIN public.market_acquisition_source_origin s ON s.integration_id=i.integration_id
    AND s.integration_revision=r.revision_fingerprint AND s.capability=p.capability AND s.object_manifest=p.object_manifest
JOIN public.market_acquisition_intent intent ON intent.acquisition_id=s.acquisition_id
JOIN public.market_data_acquisition_attempt a ON a.acquisition_id=s.acquisition_id
JOIN public.market_data_acquisition_attempt_outcome o ON o.attempt_id=a.attempt_id
    AND o.outcome='COMPLETE' AND o.detail='EXACT_MARKET_DATA_SEALED'
JOIN public.market_data_revision m ON m.revision_id=o.revision_id AND m.scope=intent.requested_scope
JOIN public.market_revision_seal seal ON seal.revision_id=m.revision_id AND seal.revision_fingerprint=m.revision_fingerprint
WHERE r.configuration_document->'installation'->'profile'->>'source_id'=p.source_id
    AND r.configuration_document->'installation'->'profile'->>'environment'=p.environment
    AND m.scope->>'instrument_id'=p.instrument_id;

ALTER TABLE public.backtest_source_authorization
    DROP CONSTRAINT backtest_source_authorization_source_id_check,
    DROP CONSTRAINT backtest_source_authorization_environment_check,
    DROP CONSTRAINT backtest_source_authorization_instrument_id_check;
CREATE FUNCTION public.backtest_source_scope_guard() RETURNS trigger
LANGUAGE plpgsql VOLATILE SET search_path=pg_catalog AS $$
BEGIN
    IF NEW.authorized THEN
        IF NOT EXISTS (SELECT FROM public.backtest_source_grant_candidate c WHERE
              (c.semantic_store_id,c.integration_id,c.integration_revision,c.source_id,c.environment,c.instrument_id)
            = (NEW.semantic_store_id,NEW.integration_id,NEW.integration_revision,NEW.source_id,NEW.environment,NEW.instrument_id))
        THEN RAISE EXCEPTION 'unproved backtest data source' USING ERRCODE='42501'; END IF;
    ELSIF NOT EXISTS (SELECT FROM public.backtest_source_authorization a WHERE
            (a.semantic_store_id,a.subject_id,a.integration_id,a.integration_revision,a.source_id,a.environment,a.instrument_id,a.purpose)
          = (NEW.semantic_store_id,NEW.subject_id,NEW.integration_id,NEW.integration_revision,NEW.source_id,NEW.environment,NEW.instrument_id,NEW.purpose))
    THEN RAISE EXCEPTION 'unknown backtest data source' USING ERRCODE='42501'; END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION public.backtest_source_scope_guard() FROM PUBLIC;
CREATE TRIGGER backtest_source_scope_guard BEFORE INSERT ON public.backtest_source_authorization
    FOR EACH ROW EXECUTE FUNCTION public.backtest_source_scope_guard();
DO $$
DECLARE issuer name;
BEGIN
    FOR issuer IN SELECT login_name FROM public.backtest_deployment_issuer WHERE enabled LOOP
        EXECUTE format('GRANT SELECT ON public.backtest_source_grant_candidate TO %I',issuer);
    END LOOP;
END
$$;
