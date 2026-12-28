-- V4 允许显式有序选择。逐段修订、授权和封存由受理与消费事务核对。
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
        AND ((accepted_payload::jsonb#>>'{input,source,kind}'='RECORDED_REVISION'
            AND accepted_payload::jsonb#>>'{input,source,market_data_revision_fingerprint}' ~ '^[0-9a-f]{64}$')
          OR (accepted_payload::jsonb#>>'{input,source,kind}'='RECORDED_RANGE'
            AND jsonb_array_length(accepted_payload::jsonb#>'{input,source,parts}')>=2))
        AND accepted_payload::jsonb#>>'{input,origin,kind}'='MANUAL_STRATEGY'
        AND (accepted_payload::jsonb#>>'{input,source,start_ns}')::bigint>=0
        AND (accepted_payload::jsonb#>>'{input,source,end_ns}')::numeric
            - (accepted_payload::jsonb#>>'{input,source,start_ns}')::numeric>=180000000000
        AND (accepted_payload::jsonb#>>'{input,source,start_ns}')::bigint % 60000000000=0
        AND (accepted_payload::jsonb#>>'{input,source,end_ns}')::bigint % 60000000000=0
        AND ((accepted_payload::jsonb#>>'{input,market}'='BINANCE_SPOT'
            AND accepted_payload::jsonb#>>'{input,profile}'='BTC_SPOT_MINUTE_BACKTEST_V1'
            AND accepted_payload::jsonb#>>'{input,source,instrument_id}' ~ '^[A-Z0-9]{1,60}USDT[.]BINANCE$'
            AND accepted_payload::jsonb#>>'{input,source,instrument_id}'<>'USDTUSDT.BINANCE'
            AND accepted_payload::jsonb#>>'{input,source,source_id}'='binance.spot.market_data.live')
          OR (accepted_payload::jsonb#>>'{input,market}'='BINANCE_USDM'
            AND accepted_payload::jsonb#>>'{input,profile}'='BTC_USDM_MINUTE_BACKTEST_V1'
            AND accepted_payload::jsonb#>>'{input,source,instrument_id}'='BTCUSDT-PERP.BINANCE'
            AND accepted_payload::jsonb#>>'{input,source,source_id}'='binance.usdm.contract.archive'
            AND (accepted_payload::jsonb#>>'{input,source,start_ns}')::bigint % 86400000000000=0
            AND (accepted_payload::jsonb#>>'{input,source,end_ns}')::bigint % 86400000000000=0)))
) IS TRUE);
