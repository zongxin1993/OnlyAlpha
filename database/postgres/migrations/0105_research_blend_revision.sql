-- 组合配置只保存已发布研究的固定引用及权重，不能充当因子、策略或回测准入事实。
ALTER TABLE public.product_command_admission DROP CONSTRAINT product_command_admission_command_kind_check;
ALTER TABLE public.product_command_admission ADD CONSTRAINT product_command_admission_command_kind_check CHECK (command_kind IN (
    'CREATE_FACTOR_STUDY_GRANT', 'CONTINUE_FACTOR_STUDY', 'PREPARE_FACTOR_RESEARCH', 'CANCEL_FACTOR_RESEARCH_PREPARATION', 'STAGE_FACTOR_STUDY', 'WITHDRAW_FACTOR_STUDY',
    'CREATE_PROPOSAL_GRANT', 'REVOKE_PROPOSAL_GRANT', 'WITHDRAW_FACTOR_PROPOSAL', 'STAGE_FACTOR_PROPOSAL', 'CONFIRM_FACTOR_PROPOSAL', 'FACTOR_CHAT',
    'CREATE_RESEARCH_RUN', 'CANCEL_RESEARCH_RUN', 'FREEZE_STRATEGY', 'PROMOTE_STRATEGY', 'CREATE_BACKTEST_RUN', 'CANCEL_BACKTEST_RUN', 'EVALUATE_QUALIFICATION',
    'CREATE_SYMBOLIC_SEARCH_EXPERIMENT', 'CREATE_PARAMETER_SEARCH_EXPERIMENT', 'ADVANCE_SEARCH_EXPERIMENT', 'CREATE_INTEGRATION', 'UPDATE_INTEGRATION_DRAFT',
    'SET_INTEGRATION_SECRET', 'CLEAR_INTEGRATION_SECRET', 'RESET_INTEGRATION_DRAFT_CONTRACT', 'PUBLISH_INTEGRATION_REVISION', 'SET_INTEGRATION_LIFECYCLE',
    'CREATE_CHART_CALCULATION', 'SAVE_WATCHLISTS', 'SAVE_WORKSPACE', 'SAVE_PRIVATE_STRATEGY_DRAFT', 'PUBLISH_PRIVATE_STRATEGY_REVISION',
    'SAVE_PRIVATE_FACTOR_DRAFT', 'PUBLISH_PRIVATE_FACTOR_REVISION', 'UPDATE_PRIVATE_FACTOR_DISPLAY', 'PREPARE_STRATEGY_RESEARCH', 'CANCEL_STRATEGY_RESEARCH_PREPARATION',
    'PREPARE_BACKTEST', 'CANCEL_BACKTEST_PREPARATION', 'START_SIM_RUN', 'SAVE_RESEARCH_BLEND'
));
ALTER TABLE public.product_command_receipt DROP CONSTRAINT product_command_receipt_command_kind_check;
ALTER TABLE public.product_command_receipt ADD CONSTRAINT product_command_receipt_command_kind_check CHECK (command_kind IN (
    'CREATE_FACTOR_STUDY_GRANT', 'CONTINUE_FACTOR_STUDY', 'PREPARE_FACTOR_RESEARCH', 'CANCEL_FACTOR_RESEARCH_PREPARATION', 'STAGE_FACTOR_STUDY', 'WITHDRAW_FACTOR_STUDY',
    'CREATE_PROPOSAL_GRANT', 'REVOKE_PROPOSAL_GRANT', 'WITHDRAW_FACTOR_PROPOSAL', 'STAGE_FACTOR_PROPOSAL', 'CONFIRM_FACTOR_PROPOSAL', 'FACTOR_CHAT',
    'CREATE_RESEARCH_RUN', 'CANCEL_RESEARCH_RUN', 'FREEZE_STRATEGY', 'PROMOTE_STRATEGY', 'CREATE_BACKTEST_RUN', 'CANCEL_BACKTEST_RUN', 'EVALUATE_QUALIFICATION',
    'CREATE_SYMBOLIC_SEARCH_EXPERIMENT', 'CREATE_PARAMETER_SEARCH_EXPERIMENT', 'ADVANCE_SEARCH_EXPERIMENT', 'CREATE_INTEGRATION', 'UPDATE_INTEGRATION_DRAFT',
    'SET_INTEGRATION_SECRET', 'CLEAR_INTEGRATION_SECRET', 'RESET_INTEGRATION_DRAFT_CONTRACT', 'PUBLISH_INTEGRATION_REVISION', 'SET_INTEGRATION_LIFECYCLE',
    'CREATE_CHART_CALCULATION', 'SAVE_WATCHLISTS', 'SAVE_WORKSPACE', 'SAVE_PRIVATE_STRATEGY_DRAFT', 'PUBLISH_PRIVATE_STRATEGY_REVISION',
    'SAVE_PRIVATE_FACTOR_DRAFT', 'PUBLISH_PRIVATE_FACTOR_REVISION', 'UPDATE_PRIVATE_FACTOR_DISPLAY', 'PREPARE_STRATEGY_RESEARCH', 'CANCEL_STRATEGY_RESEARCH_PREPARATION',
    'PREPARE_BACKTEST', 'CANCEL_BACKTEST_PREPARATION', 'START_SIM_RUN', 'SAVE_RESEARCH_BLEND'
));
ALTER TABLE public.product_command_receipt DROP CONSTRAINT product_command_receipt_outcome_kind_check;
ALTER TABLE public.product_command_receipt ADD CONSTRAINT product_command_receipt_outcome_kind_check CHECK (outcome_kind IN (
    'PRIVATE_STRATEGY_AUTHORING', 'FACTOR_STUDY_OPERATION', 'RESEARCH_PREPARATION_OPERATION', 'FACTOR_PROPOSAL_OPERATION', 'FACTOR_CHAT_EVENT',
    'RESEARCH_RUN', 'STRATEGY', 'STRATEGY_PROMOTION', 'BACKTEST_RUN', 'QUALIFICATION_DECISION', 'SEARCH_EXPERIMENT', 'INTEGRATION', 'INTEGRATION_REVISION',
    'CHART_CALCULATION_OPERATION', 'WATCHLIST_REVISION', 'WORKSPACE_REVISION', 'PRIVATE_FACTOR_AUTHORING', 'SIM_RUN', 'RESEARCH_BLEND_REVISION'
));
ALTER TABLE public.product_command_receipt DROP CONSTRAINT product_command_receipt_outcome_id_check;
ALTER TABLE public.product_command_receipt ADD CONSTRAINT product_command_receipt_outcome_id_check CHECK (
    (outcome_kind IN ('RESEARCH_RUN', 'BACKTEST_RUN', 'INTEGRATION', 'CHART_CALCULATION_OPERATION', 'SIM_RUN') AND outcome_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$')
    OR (outcome_kind IN ('PRIVATE_STRATEGY_AUTHORING', 'FACTOR_STUDY_OPERATION', 'RESEARCH_PREPARATION_OPERATION', 'FACTOR_PROPOSAL_OPERATION', 'FACTOR_CHAT_EVENT', 'STRATEGY', 'STRATEGY_PROMOTION', 'QUALIFICATION_DECISION', 'SEARCH_EXPERIMENT', 'INTEGRATION_REVISION', 'WATCHLIST_REVISION', 'WORKSPACE_REVISION', 'PRIVATE_FACTOR_AUTHORING', 'RESEARCH_BLEND_REVISION') AND outcome_id ~ '^[0-9a-f]{64}$')
);
ALTER TABLE public.product_command_receipt ADD CONSTRAINT product_command_receipt_research_blend_binding_check
    CHECK ((command_kind = 'SAVE_RESEARCH_BLEND') = (outcome_kind = 'RESEARCH_BLEND_REVISION'));

CREATE TABLE public.research_blend_revision (
    command_id uuid PRIMARY KEY,
    command_kind text NOT NULL DEFAULT 'SAVE_RESEARCH_BLEND' CHECK (command_kind = 'SAVE_RESEARCH_BLEND'),
    command_fingerprint text NOT NULL,
    owner text NOT NULL CHECK (octet_length(owner) BETWEEN 1 AND 512),
    blend_id text NOT NULL CHECK (octet_length(blend_id) <= 512 AND blend_id ~ '^private[.]blend[.][a-z][a-z0-9]*([._-][a-z0-9]+)*$'),
    revision_fingerprint text NOT NULL,
    parent_revision_fingerprint text,
    payload text NOT NULL CHECK (octet_length(payload) <= 262144),
    CHECK (encode(sha256(convert_to(payload, 'UTF8')), 'hex') = revision_fingerprint),
    CHECK ((payload::jsonb->>'owner' = owner AND payload::jsonb->>'blend_id' = blend_id
        AND payload::jsonb ? 'parent_revision_fingerprint'
        AND (payload::jsonb->>'parent_revision_fingerprint') IS NOT DISTINCT FROM parent_revision_fingerprint) IS TRUE),
    UNIQUE (owner, blend_id, revision_fingerprint),
    -- 每个主体的同名组合只有一个根；一个父版最多产生一个直接后继。
    UNIQUE NULLS NOT DISTINCT (owner, blend_id, parent_revision_fingerprint),
    FOREIGN KEY (owner, blend_id, parent_revision_fingerprint)
        REFERENCES public.research_blend_revision (owner, blend_id, revision_fingerprint),
    FOREIGN KEY (command_id, command_kind, command_fingerprint)
        REFERENCES public.product_command_admission (command_id, command_kind, command_fingerprint),
    FOREIGN KEY (command_id, revision_fingerprint)
        REFERENCES public.product_command_receipt (command_id, outcome_id)
);

CREATE TRIGGER research_blend_revision_immutable BEFORE UPDATE OR DELETE OR TRUNCATE ON public.research_blend_revision
    FOR EACH STATEMENT EXECUTE FUNCTION public.job_content_immutable();
REVOKE ALL ON public.research_blend_revision FROM PUBLIC;
GRANT SELECT, INSERT ON public.research_blend_revision TO onlyalpha_node_control;
