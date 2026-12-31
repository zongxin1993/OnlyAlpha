use super::sha256_hex;

macro_rules! migration_files {
    ($database:literal; $($id:literal),+ $(,)?) => {
        &[$(($id, include_bytes!(concat!(
            "../../database/", $database, "/migrations/", $id, ".sql"
        )))),+]
    };
}

// Keep the inventories in ledger order. The source inventory test checks that
// each checked-in migration is embedded with its original bytes.
pub(super) const POSTGRES: &[(&str, &[u8])] = migration_files!("postgres";
    "0001_research_run_operational_authority",
    "0002_research_run_authority_hardening",
    "0003_research_run_attempt_authority",
    "0004_research_run_submission_and_read_projection",
    "0005_research_specification_v2_admission",
    "0006_research_worker_presence",
    "0007_research_deployment_semantic_store_binding",
    "0008_strategy_revision_promotion_foundation",
    "0009_strategy_freeze_evidence_and_promotion_index",
    "0010_research_and_strategy_execution_evidence",
    "0011_strategy_freeze_schema_version_convergence",
    "0012_product_command_receipt",
    "0013_market_data_catalog",
    "0014_market_data_durable_ownership",
    "0015_strategy_freeze_command_and_backtest_run",
    "0016_backtest_run_attempt_authority",
    "0017_backtest_admission_resolution_and_freeze_state",
    "0018_backtest_worker_presence",
    "0019_research_authoring_provenance",
    "0020_strategy_qualification_authority",
    "0021_product_command_admission_authority",
    "0022_product_command_admission_convergence",
    "0023_research_source_closed_cut",
    "0024_research_novelty_admission",
    "0025_multi_subject_novelty_admission",
    "0026_product_credential_authority",
    "0027_private_asset_authoring_authority",
    "0028_private_alpha_strategy_vocabulary",
    "0029_private_factor_strategy_vocabulary",
    "0030_private_strategy_research_composition",
    "0031_research_origin",
    "0032_private_asset_search_projection",
    "0033_integration_configuration_authority",
    "0034_integration_product_command_authority",
    "0035_integration_probe_attempt",
    "0036_market_data_integration_runtime_provenance",
    "0037_market_data_acquisition_attempt",
    "0038_market_data_acquisition_identity",
    "0039_market_data_acquisition_versioned_attempt_outcome",
    "0040_market_bar_construction_identity",
    "0041_market_data_range_lookup",
    "0042_market_segment_physical_proof",
    "0043_chart_calculation_admission",
    "0044_research_run_id_reservation",
    "0045_chart_calculation_input_preparation",
    "0046_chart_calculation_runtime_binding_relation",
    "0047_chart_calculation_compilation_relation",
    "0048_chart_calculation_run_admission",
    "0049_chart_native_publication_permissions",
    "0050_chart_native_execution_entry",
    "0051_watchlist_configuration",
    "0052_watchlist_member_sources",
    "0053_backtest_native_specification",
    "0054_default_workspace_configuration",
    "0055_private_factor_authoring",
    "0056_private_factor_display",
    "0057_named_workspace_configuration",
    "0058_factor_chat",
    "0059_agent_factor_proposals",
    "0060_factor_proposal_withdrawal",
    "0061_native_factor_research",
    "0062_factor_study_proposals",
    "0063_research_preparation",
    "0064_factor_study_continuation",
    "0065_private_strategy_authoring",
    "0066_native_strategy_research",
    "0067_typed_strategy_research_preparation",
    "0068_backtest_preparation",
    "0069_native_backtest_cancelled_evidence",
    "0070_manual_backtest_strategy_validation",
    "0071_manual_backtest_qualification_promotion",
    "0072_manual_backtest_freeze_origin",
    "0073_native_factor_authoring_generation",
    "0074_market_history_preparation",
    "0075_market_history_original_request",
    "0076_market_history_input_producer",
    "0077_factor_program_bindings",
    "0078_job_publication",
    "0079_factor_build_requests",
    "0080_calculation_build_proof",
    "0081_node_control_permissions",
    "0082_backtest_failure_control",
    "0083_research_publication_causal_references",
    "0084_research_result_scientific_identity",
    "0085_job_successful_attempt_publication",
    "0086_backtest_run_last_attempt",
    "0087_trading_facts",
    "0088_sim_run",
    "0089_sim_account_revision",
    "0090_sim_run_admission",
    "0091_sim_venue_log",
    "0092_sim_account_trading_policy",
    "0093_research_source_record_permissions",
    "0094_backtest_deployment_authority",
    "0095_official_spot_acquisition_source",
    "0096_market_acquisition_source",
    "0097_backtest_recorded_preparation",
    "0098_manual_backtest_evidence",
    "0099_job_result_plan",
    "0100_minute_bar_authority",
    "0101_usdm_reference_seals",
    "0102_minute_preparation",
    "0103_job_result_member_budget",
    "0104_recorded_history_window",
    "0105_research_blend_revision",
);

// Hash the original template before the deployment supplies its storage policy.
pub(super) const CLICKHOUSE: &[(&str, &[u8])] = migration_files!("clickhouse";
    "0001_market_data_foundation",
    "0002_market_data_integration_runtime_provenance",
);

pub(super) fn verify_ledger<'a>(
    expected: &[(&str, &[u8])],
    actual: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> bool {
    let mut actual = actual.into_iter();
    !expected.is_empty()
        && expected.iter().all(|&(id, bytes)| {
            actual.next().is_some_and(|(stored_id, stored_checksum)| {
                stored_id == id && stored_checksum == sha256_hex(bytes)
            })
        })
        && actual.next().is_none()
}
