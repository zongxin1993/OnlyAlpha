-- Retain V1-V3. Accept V4 only for the explicitly selected market and recorded full day.
ALTER TABLE research_preparation DROP CONSTRAINT research_preparation_kind_contract_check;
ALTER TABLE research_preparation ADD CONSTRAINT research_preparation_kind_contract_check CHECK ((
    (preparation_kind='FACTOR_RESEARCH' AND accepted_payload::jsonb->>'contract'='ONLYALPHA_ACCEPTED_RESEARCH_PREPARATION_V1')
    OR (preparation_kind='STRATEGY_RESEARCH' AND accepted_payload::jsonb->>'contract'='ONLYALPHA_ACCEPTED_STRATEGY_RESEARCH_PREPARATION_V1')
    OR (preparation_kind='BACKTEST_PREPARATION' AND accepted_payload::jsonb->>'contract' IN ('ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V1','ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V2'))
    OR (preparation_kind='BACKTEST_PREPARATION'
        AND accepted_payload::jsonb->>'contract'='ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V3'
        AND accepted_payload::jsonb->'schema_version'='3'::jsonb
        AND accepted_payload::jsonb->'input'->'schema_version'='3'::jsonb
        AND accepted_payload::jsonb->'input'->'source'->>'kind'='RECORDED_REVISION'
        AND accepted_payload::jsonb->'input'->'source'->>'market_data_revision_fingerprint' ~ '^[0-9a-f]{64}$')
    OR (preparation_kind='BACKTEST_PREPARATION'
        AND accepted_payload::jsonb->>'contract'='ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V4'
        AND accepted_payload::jsonb->'schema_version'='4'::jsonb
        AND accepted_payload::jsonb#>'{input,schema_version}'='4'::jsonb
        AND accepted_payload::jsonb#>>'{input,source,kind}'='RECORDED_REVISION'
        AND accepted_payload::jsonb#>>'{input,source,market_data_revision_fingerprint}' ~ '^[0-9a-f]{64}$'
        AND accepted_payload::jsonb#>>'{input,origin,kind}'='MANUAL_STRATEGY'
        AND (accepted_payload::jsonb#>>'{input,market}',accepted_payload::jsonb#>>'{input,profile}',
             accepted_payload::jsonb#>>'{input,source,instrument_id}',accepted_payload::jsonb#>>'{input,source,source_id}')
          IN (('BINANCE_SPOT','BTC_SPOT_MINUTE_BACKTEST_V1','BTCUSDT.BINANCE','binance.spot.market_data.live'),
              ('BINANCE_USDM','BTC_USDM_MINUTE_BACKTEST_V1','BTCUSDT-PERP.BINANCE','binance.usdm.contract.archive'))
        AND (accepted_payload::jsonb#>>'{input,source,start_ns}')::bigint % 86400000000000=0
        AND (accepted_payload::jsonb#>>'{input,source,end_ns}')::bigint
            - (accepted_payload::jsonb#>>'{input,source,start_ns}')::bigint=86400000000000)
) IS TRUE);

CREATE OR REPLACE FUNCTION strategy_validation_publication_relation_guard() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM public.research_preparation p
        JOIN public.product_command_admission a ON a.command_id=p.command_id
        JOIN public.product_command_receipt r ON r.command_id=a.command_id
        JOIN public.private_strategy_revision v ON v.strategy_id=NEW.private_strategy_id
            AND v.revision_fingerprint=NEW.private_strategy_revision_fingerprint
        WHERE p.command_id=NEW.preparation_command_id
            AND p.preparation_kind='BACKTEST_PREPARATION'
            AND (p.accepted_payload::jsonb->>'schema_version',p.accepted_payload::jsonb->>'contract')
                IN (('2','ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V2'),
                    ('3','ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V3'),
                    ('4','ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V4'))
            AND p.accepted_fingerprint=NEW.accepted_fingerprint
            AND a.command_kind='PREPARE_BACKTEST' AND r.command_kind=a.command_kind
            AND r.command_fingerprint=a.command_fingerprint
            AND r.outcome_kind='RESEARCH_PREPARATION_OPERATION' AND r.outcome_id=p.accepted_fingerprint
            AND p.accepted_payload::jsonb->'input'->'origin'->>'kind'='MANUAL_STRATEGY'
            AND p.accepted_payload::jsonb->'input'->'origin'->>'strategy_id'=NEW.private_strategy_id
            AND p.accepted_payload::jsonb->'input'->'origin'->>'strategy_revision_fingerprint'=NEW.private_strategy_revision_fingerprint
            AND (p.accepted_payload::jsonb->>'accepted_at')::timestamptz=NEW.recorded_at
    ) THEN RAISE EXCEPTION 'STRATEGY_VALIDATION_PUBLICATION_RELATION_CORRUPT'; END IF;
    RETURN NEW;
END $$;
