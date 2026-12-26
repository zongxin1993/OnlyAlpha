-- A reference series is not a trade BAR. Bind each role to a separate
-- content commitment under the original, immutable integration publication.
CREATE TABLE public.market_reference_seal (
    semantic_store_id uuid NOT NULL REFERENCES public.research_deployment_semantic_store_binding(semantic_store_id),
    integration_id uuid NOT NULL,
    integration_revision text NOT NULL,
    role text NOT NULL CHECK (role IN ('MARK','INDEX','FUNDING')),
    revision_fingerprint text NOT NULL UNIQUE CHECK (revision_fingerprint ~ '^[0-9a-f]{64}$'),
    evidence jsonb NOT NULL CHECK (jsonb_typeof(evidence)='object' AND octet_length(evidence::text) <= 65536),
    PRIMARY KEY (semantic_store_id,integration_id,integration_revision,role),
    FOREIGN KEY (integration_id,integration_revision)
        REFERENCES public.integration_revision(integration_id,revision_fingerprint),
    CHECK ((evidence->>'role'=role AND evidence->>'integration_id'=integration_id::text
        AND evidence->>'integration_revision_fingerprint'=integration_revision
        AND evidence->>'semantic_store_id'=semantic_store_id::text
        AND evidence->>'source_id'='binance.usdm.' || lower(role) || '.archive'
        AND evidence->>'instrument_id'='BTCUSDT-PERP.BINANCE'
        AND evidence->>'environment'='GLOBAL'
        AND evidence->>'rows_sha256' ~ '^[0-9a-f]{64}$'
        AND evidence->>'count'=CASE WHEN role='FUNDING' THEN '3' ELSE '1440' END) IS TRUE)
);
CREATE TRIGGER market_reference_seal_immutable BEFORE UPDATE OR DELETE OR TRUNCATE
    ON public.market_reference_seal FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
GRANT SELECT, INSERT ON public.market_reference_seal TO onlyalpha_node_control;

-- The operator must approve the descriptor and original input independently
-- for EACH role. Neither a contract BAR grant nor another series suffices.
CREATE OR REPLACE VIEW public.backtest_source_grant_candidate WITH (security_barrier=true) AS
SELECT * FROM public.backtest_bar_grant_candidate
UNION ALL
SELECT s.semantic_store_id,s.integration_id,s.integration_revision,p.source_id,p.environment,p.instrument_id
FROM public.market_reference_seal s
JOIN public.integration_revision r ON r.integration_id=s.integration_id
    AND r.revision_fingerprint=s.integration_revision AND r.type_id='binance.usdm.contract.archive'
JOIN public.backtest_bar_grant_candidate b ON b.semantic_store_id=s.semantic_store_id
    AND b.integration_id=s.integration_id AND b.integration_revision=s.integration_revision
    AND b.source_id='binance.usdm.contract.archive' AND b.environment='GLOBAL'
    AND b.instrument_id='BTCUSDT-PERP.BINANCE'
JOIN public.backtest_source_policy p ON p.semantic_store_id=s.semantic_store_id
    AND p.type_id=s.evidence->>'source_id' AND p.source_id=p.type_id
    AND p.descriptor_fingerprint=r.type_descriptor_fingerprint
    AND p.configuration_fingerprint=r.runtime_configuration_fingerprint
    AND p.instrument_id=b.instrument_id AND p.environment=b.environment
    AND p.capability=s.evidence->>'world' AND p.object_manifest=s.evidence->'configuration'->'objects'
WHERE s.evidence->>'descriptor_fingerprint'=r.type_descriptor_fingerprint
    AND s.evidence->'configuration'=r.type_descriptor_document::jsonb->'references'->'configurations'->s.role
    AND s.evidence->'configuration'->>'kind'=s.role
    AND s.evidence->>'world'=r.type_descriptor_document::jsonb->'references'->>'world'
    AND s.evidence->>'verifier_world'=r.type_descriptor_document::jsonb->'references'->>'verifier_world'
    AND s.evidence->'configuration'->'objects'->>'instrument'=
        r.configuration_document->'installation'->'configuration'->'objects'->>'instrument';
