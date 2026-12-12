-- The paired database operator provisions the LOGIN and its column grants.
-- Keep its registration across revocation so original receipts remain readable.
CREATE TABLE public.backtest_deployment_issuer (
    semantic_store_id uuid NOT NULL REFERENCES public.research_deployment_semantic_store_binding(semantic_store_id),
    login_oid oid NOT NULL,
    login_name name NOT NULL,
    subject_id text NOT NULL CHECK (btrim(subject_id) = subject_id AND length(subject_id) BETWEEN 1 AND 512),
    enabled boolean NOT NULL,
    PRIMARY KEY (semantic_store_id, login_oid),
    UNIQUE (semantic_store_id, login_oid, login_name, subject_id)
);
CREATE UNIQUE INDEX backtest_one_enabled_deployment_issuer
    ON public.backtest_deployment_issuer (semantic_store_id) WHERE enabled;

CREATE TABLE public.backtest_release_issuance (
    semantic_store_id uuid NOT NULL,
    purpose text NOT NULL CHECK (purpose = 'BACKTEST_PREPARATION'),
    profile text NOT NULL CHECK (profile = 'BTC_SPOT_NEXT_OPEN_BACKTEST_V1'),
    release_fingerprint text NOT NULL CHECK (release_fingerprint ~ '^[0-9a-f]{64}$'),
    generation_fingerprint text NOT NULL CHECK (generation_fingerprint ~ '^[0-9a-f]{64}$'),
    issuer_oid oid NOT NULL,
    issuer_login name NOT NULL,
    issuer_subject text NOT NULL,
    PRIMARY KEY (semantic_store_id, purpose, release_fingerprint),
    FOREIGN KEY (semantic_store_id, issuer_oid, issuer_login, issuer_subject)
        REFERENCES public.backtest_deployment_issuer(semantic_store_id, login_oid, login_name, subject_id)
);

CREATE TABLE public.backtest_source_authorization (
    semantic_store_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    subject_id text NOT NULL CHECK (btrim(subject_id) = subject_id AND length(subject_id) BETWEEN 1 AND 512),
    integration_id uuid NOT NULL,
    integration_revision text NOT NULL,
    source_id text NOT NULL CHECK (source_id = 'binance.spot.market_data.live'),
    environment text NOT NULL CHECK (environment = 'GLOBAL'),
    instrument_id text NOT NULL CHECK (instrument_id = 'BTCUSDT.BINANCE'),
    purpose text NOT NULL CHECK (purpose = 'BACKTEST_PREPARATION'),
    authorized boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    issuer_oid oid NOT NULL,
    issuer_login name NOT NULL,
    issuer_subject text NOT NULL,
    PRIMARY KEY (semantic_store_id, operation_id),
    UNIQUE (semantic_store_id, subject_id, integration_id, integration_revision,
            source_id, environment, instrument_id, purpose, revision),
    FOREIGN KEY (integration_id, integration_revision)
        REFERENCES public.integration_revision(integration_id, revision_fingerprint),
    FOREIGN KEY (semantic_store_id, issuer_oid, issuer_login, issuer_subject)
        REFERENCES public.backtest_deployment_issuer(semantic_store_id, login_oid, login_name, subject_id)
);

CREATE FUNCTION public.backtest_deployment_registration_guard() RETURNS trigger
LANGUAGE plpgsql VOLATILE SET search_path=pg_catalog AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND (NEW.semantic_store_id,NEW.login_oid,NEW.login_name,NEW.subject_id)
        IS DISTINCT FROM (OLD.semantic_store_id,OLD.login_oid,OLD.login_name,OLD.subject_id) THEN
        RAISE EXCEPTION 'immutable deployment registration identity';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-issuer:' || NEW.semantic_store_id::text, 0));
    RETURN NEW;
END
$$;

CREATE FUNCTION public.backtest_deployment_issuance_guard() RETURNS trigger
LANGUAGE plpgsql VOLATILE SET search_path=pg_catalog AS $$
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed'
        OR system_user IS NULL OR current_user <> session_user THEN
        RAISE EXCEPTION 'authenticated deployment transaction required' USING ERRCODE='42501';
    END IF;
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('onlyalpha.backtest-issuer:' || NEW.semantic_store_id::text, 0));
    SELECT r.login_oid,r.login_name,r.subject_id INTO STRICT NEW.issuer_oid,NEW.issuer_login,NEW.issuer_subject
      FROM public.backtest_deployment_issuer r JOIN pg_roles p ON p.oid=r.login_oid
      WHERE r.semantic_store_id=NEW.semantic_store_id AND r.enabled AND r.login_name=session_user
        AND p.rolname=session_user AND p.rolcanlogin AND NOT (p.rolsuper OR p.rolcreaterole OR p.rolcreatedb
            OR p.rolreplication OR p.rolbypassrls);
    IF TG_RELID = 'public.backtest_source_authorization'::regclass THEN
        PERFORM pg_advisory_xact_lock(hashtextextended(jsonb_build_array('onlyalpha.backtest-source',
            NEW.semantic_store_id,NEW.subject_id,NEW.integration_id,NEW.integration_revision,
            NEW.source_id,NEW.environment,NEW.instrument_id,NEW.purpose)::text, 0));
        SELECT coalesce(max(a.revision),0)+1 INTO NEW.revision FROM public.backtest_source_authorization a
          WHERE (a.semantic_store_id,a.subject_id,a.integration_id,a.integration_revision,
                 a.source_id,a.environment,a.instrument_id,a.purpose) =
                (NEW.semantic_store_id,NEW.subject_id,NEW.integration_id,NEW.integration_revision,
                 NEW.source_id,NEW.environment,NEW.instrument_id,NEW.purpose);
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION public.backtest_deployment_registration_guard(),
    public.backtest_deployment_issuance_guard() FROM PUBLIC;
CREATE TRIGGER backtest_deployment_registration_guard BEFORE INSERT OR UPDATE
    ON public.backtest_deployment_issuer FOR EACH ROW EXECUTE FUNCTION public.backtest_deployment_registration_guard();
CREATE TRIGGER backtest_deployment_registration_retain BEFORE DELETE OR TRUNCATE
    ON public.backtest_deployment_issuer FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
CREATE TRIGGER backtest_release_issuance_guard BEFORE INSERT ON public.backtest_release_issuance
    FOR EACH ROW EXECUTE FUNCTION public.backtest_deployment_issuance_guard();
CREATE TRIGGER backtest_source_authorization_guard BEFORE INSERT ON public.backtest_source_authorization
    FOR EACH ROW EXECUTE FUNCTION public.backtest_deployment_issuance_guard();
CREATE TRIGGER backtest_release_issuance_immutable BEFORE UPDATE OR DELETE OR TRUNCATE
    ON public.backtest_release_issuance FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
CREATE TRIGGER backtest_source_authorization_immutable BEFORE UPDATE OR DELETE OR TRUNCATE
    ON public.backtest_source_authorization FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
GRANT SELECT ON public.backtest_release_issuance, public.backtest_source_authorization,
    public.backtest_deployment_issuer TO onlyalpha_node_control;
