-- 三种签发记录独立保存。发布清单、Generation 和执行能力仍由部署入口逐项核准。
ALTER TABLE public.backtest_release_issuance
    DROP CONSTRAINT backtest_release_issuance_profile_check,
    ADD CONSTRAINT backtest_release_issuance_profile_check CHECK (profile IN (
        'BTC_SPOT_NEXT_OPEN_BACKTEST_V1', 'BTC_SPOT_MINUTE_BACKTEST_V1', 'BTC_USDM_MINUTE_BACKTEST_V1'
    ));

-- 保留 0096 的已批准配置、采集原件及签发边界。USD-M 成交柱仅来自完整合约日档。
-- 由插件定义的封存来源身份与部署用的 Integration 来源 ID 分别核对。
CREATE VIEW public.backtest_bar_grant_candidate WITH (security_barrier=true) AS
SELECT p.semantic_store_id,i.integration_id,r.revision_fingerprint AS integration_revision,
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
CROSS JOIN LATERAL (
    SELECT r.configuration_document #> '{installation,profile}' AS profile,
           r.configuration_document #> '{installation,configuration}' AS config
) installed
CROSS JOIN LATERAL (
    SELECT CASE WHEN installed.config->>'day_start_ms' ~ '^[0-9]{1,13}$'
                THEN (installed.config->>'day_start_ms')::numeric END AS day_ms
) archive
WHERE installed.profile->>'source_id'=p.source_id
    AND installed.profile->>'environment'=p.environment
    AND m.scope->>'instrument_id'=p.instrument_id
    AND m.scope->>'data_kind'='BAR'
    AND ((NOT starts_with(p.type_id,'binance.usdm.') AND NOT starts_with(p.source_id,'binance.usdm.'))
      OR (p.type_id='binance.usdm.contract.archive' AND p.source_id=p.type_id
        AND p.environment='GLOBAL' AND p.instrument_id='BTCUSDT-PERP.BINANCE'
        AND p.capability='onlyalpha:provider/frozen-source-v1@1.0.0'
        AND r.configuration_document->>'semantic_store_id'=p.semantic_store_id::text
        AND r.configuration_document->>'type_id'=p.type_id
        AND installed.profile->>'market'='USDM'
        AND installed.profile #>> '{frozen_scope,market}'='USDM'
        AND installed.profile #>> '{frozen_scope,primary_object_role}'='archive'
        AND installed.profile #>> '{frozen_scope,source_definition}'='BINANCE_USDM_1M_LAST_RAW'
        AND (installed.config->'schema_version')::jsonb='3'::jsonb
        AND installed.config->>'environment'=p.environment
        AND (installed.config->'objects')::jsonb=p.object_manifest
        AND p.object_manifest=jsonb_build_object('archive',p.object_manifest->'archive',
            'checksum',p.object_manifest->'checksum','instrument',p.object_manifest->'instrument')
        AND p.object_manifest->>'archive' ~ '^[0-9a-f]{64}$'
        AND p.object_manifest->>'checksum' ~ '^[0-9a-f]{64}$'
        AND p.object_manifest->>'instrument' ~ '^[0-9a-f]{64}$'
        AND intent.provenance='REPLAY' AND intent.identity_version=2 AND a.identity_version=2
        AND intent.source_id=installed.profile #>> '{frozen_scope,source_id}'
        AND m.scope->>'source_id'=intent.source_id AND m.scope->>'market'='USDM'
        AND m.scope->>'data_version'=installed.profile #>> '{frozen_scope,data_version}'
        AND m.scope #>> '{bar_construction,provider_semantic}'='BINANCE_USDM_1M_LAST_RAW'
        AND m.scope #>> '{bar_construction,plan,integration_revision_fingerprint}'=intent.integration_binding_fingerprint
        AND mod(archive.day_ms,86400000)=0
        AND m.scope->'start_ns'=to_jsonb(archive.day_ms*1000000)
        AND m.scope->'end_ns'=to_jsonb((archive.day_ms+86400000)*1000000)))
GROUP BY p.semantic_store_id,i.integration_id,r.revision_fingerprint,p.type_id,p.source_id,p.environment,p.instrument_id
HAVING NOT starts_with(p.type_id,'binance.usdm.') OR count(*)=1;

-- 只替换原视图定义，保留其所有者和列权限。签发方没有下层视图或政策表的权限。
CREATE OR REPLACE VIEW public.backtest_source_grant_candidate WITH (security_barrier=true) AS
SELECT semantic_store_id,integration_id,integration_revision,source_id,environment,instrument_id
FROM public.backtest_bar_grant_candidate;

-- 同一角色必须唯一命中。撤权仍允许只凭原授权范围办理，不依赖来源当前是否可用。
CREATE OR REPLACE FUNCTION public.backtest_source_scope_guard() RETURNS trigger
LANGUAGE plpgsql VOLATILE SET search_path=pg_catalog AS $$
BEGIN
    IF NEW.authorized THEN
        IF (SELECT count(*) FROM public.backtest_source_grant_candidate c WHERE
              (c.semantic_store_id,c.integration_id,c.integration_revision,c.source_id,c.environment,c.instrument_id)
            = (NEW.semantic_store_id,NEW.integration_id,NEW.integration_revision,NEW.source_id,NEW.environment,NEW.instrument_id)) <> 1
        THEN RAISE EXCEPTION 'unproved backtest data source' USING ERRCODE='42501'; END IF;
    ELSIF NOT EXISTS (SELECT FROM public.backtest_source_authorization a WHERE
            (a.semantic_store_id,a.subject_id,a.integration_id,a.integration_revision,a.source_id,a.environment,a.instrument_id,a.purpose)
          = (NEW.semantic_store_id,NEW.subject_id,NEW.integration_id,NEW.integration_revision,NEW.source_id,NEW.environment,NEW.instrument_id,NEW.purpose))
    THEN RAISE EXCEPTION 'unknown backtest data source' USING ERRCODE='42501'; END IF;
    RETURN NEW;
END
$$;
