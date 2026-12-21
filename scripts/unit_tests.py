"""运行 crates/ 和 plugs/ 下 Rust 库的 Cargo 单元测试。"""

from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path
from time import monotonic

ROOT = Path(__file__).resolve().parents[1]
LIBRARY_KINDS = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
# 这里只登记没有原生逻辑的 wasm32 入口。包名、目录和库目标必须同时相符。
WASM_ENTRIES = {
    f"{provider}-{role}": Path("plugs") / provider / role
    for provider, roles in {
        "onlyalpha-broker-binance": ("component", "verifier"),
        "onlyalpha-data-source-binance": ("component", "frozen-component", "frozen-verifier",
                                         "lookup-verifier", "reference-verifier"),
        "onlyalpha-data-source-local": ("frozen-component", "frozen-verifier"),
        "onlyalpha-data-source-tushare": ("component", "daily-verifier", "lookup-verifier"),
        "onlyalpha-market-cn-ashare": ("component",),
        "onlyalpha-market-crypto": ("component",),
    }.items()
    for role in roles
}
BUILD_ONLY = object()
BACKTEST_RUNTIME_CASES = {
    "tests::backtest_input::input_funding",
    "tests::backtest_input::input_prefix",
    "tests::backtest_input::input_spot_equity",
}

# 用例归属以 Cargo 包和 libtest 全名为准。一个包可被多个组选择。
TRADING_GOLDEN = {
    "order": {
        "onlyalpha-order": {
            "late_fill_tests::late_fill_across_segments_preserves_all_three_receipt_keys_after_restore",
            "order_budget_tests::quote_budget_distinguishes_one_cent_remaining_exact_and_one_cent_excess",
            "order_budget_tests::quote_budget_keeps_the_original_principal_and_exact_actual_base_fills",
            "order_budget_tests::receipt_pages_preserve_order_and_isolate_previews_after_recovery",
            "recovery::checkpoint_cache_tests::checkpoint_cache_clone_mutation_restore_and_refusal_are_isolated",
            "recovery::checkpoint_cache_tests::command_byte_limit_preserves_order_state_and_numbering_in_both_profiles",
            "recovery::checkpoint_cache_tests::finite_cash_keeps_terminal_orders_and_exact_aliases_across_segments",
        },
    },
    "position": {
        "onlyalpha-json": {
            "strict_json_tests::nested_record_encoding_preserves_bytes_nodes_and_limits",
            "strict_json_tests::borrowed_string_map_matches_record_encoding_and_limits",
            "strict_json_tests::record_fragments_enforce_absolute_container_depth",
            "strict_json_tests::record_fragments_reject_reserved_first_keys_and_nonincreasing_maps",
        },
        "onlyalpha-position": {
            "checkpoint::tests::checkpoint_budget_counts_canonical_bytes_and_nodes_across_fragments",
            "checkpoint::tests::binding_encodings_follow_immutable_entries_across_splits_and_forks",
            "finite_cash_tests::incremental_checkpoint_matches_every_version_and_isolates_forks",
            "finite_cash_tests::checkpoint2_counts_full_work_once_per_valued_version_across_segments",
            "finite_cash_tests::checkpoint2_keeps_exact_bytes_and_rejects_resealed_closed_history",
            "finite_cash_tests::finite_valuation_matches_the_complete_ordered_trade_lineage",
            "finite_cash_tests::g06_closed_cycles_do_not_consume_new_risk_capacity",
            "finite_cash_tests::g09_finite_cash_requires_single_cluster_and_whole_fills",
            "finite_cash_tests::g13_g14_position_prefix_forks_replay_and_atomic_refusal",
            "manager::current_exposure_tests::cash_position_values_round_each_marked_holding_before_summing",
            "manager::current_exposure_tests::current_exposure_avoids_complete_state_construction_as_retained_command_history_grows",
            "manager::current_exposure_tests::current_exposure_preserves_reservations_broker_caps_restrictions_and_sticky_blocks",
            "manager::current_exposure_tests::reservation_remainders_keep_order_scope_and_pending_partial_fills_after_restore",
            "recovery::checkpoint_cache_tests::restore_replays_exact_history_and_failed_candidates_cannot_replace_warm_receiver",
        },
    },
    "settlement": {
        "onlyalpha-fee": {
            "manager::finite_cash_tests::whole_fill_targets_are_exactly_once_across_segments_and_cold_replay",
            "manager::finite_cash_tests::finite_fee_keeps_typed_limits_and_original_explicit_backpressure",
        },
        "onlyalpha-settlement": {
            "authority::fill_quantum_tests::backtest_quantum_reserves_conservative_capacity_and_replays_the_exact_partial_order",
            "authority::fill_quantum_tests::quantum_manifest_rejects_bad_units_context_and_resealed_inconsistent_history",
            "authority::finite_cash_tests::whole_fill_settlement_counts_actual_instructions_and_future_demand_at_511_512_513",
            "authority::finite_cash_tests::finite_settlement_rejects_mixed_models_scope_and_resealed_conflicts",
            "authority::finite_cash_tests::only_confirmed_unfilled_order_releases_once_with_original_order_evidence",
            "authority::finite_cash_tests::cold_settlement_matches_the_single_original_trade_and_order_status",
            "authority::finite_cash_tests::closed_orders_reopen_with_complete_inventory_past_4096",
            "finite::budget_tests::pending_slot_reserves_original_checkpoint_bytes_and_nodes_before_commit",
            "spot_instructions::immediate_spot_instruction_moves_both_principal_assets_and_retains_third_asset_fee",
        },
    },
    "account": {
        "onlyalpha-account": {
            "cash_flow_performance::tests::g13_g14_trade_valuation_cold_replay_and_resealed_foreign_lineage",
            "performance::tests::performance_identity_tracks_the_replayed_account_history",
            "checkpoint6_tests::g13_segment_extension_cold_restore_and_performance_use_exact_prefixes",
            "checkpoint6_tests::g14_resealed_history_reference_and_receipt_corruption_is_atomic",
            "checkpoint6_tests::g13_exact_extension_rejects_an_independently_valid_fork_and_mixed_formats",
            "checkpoint6_tests::g16_technical_capacity_and_version_overflow_never_install_a_candidate",
            "checkpoint6_tests::g16_finite_reservation_preflight_has_no_4096_command_cutoff",
            "checkpoint6_tests::terminal_reservations_keep_order_ownership_across_pages_and_replay",
            "extension_tests::reservation_budget_counts_normalized_commands_without_array_separators",
            "extension_tests::reservation_budget_checks_count_before_accepting_another_command",
            "extension_tests::exact_extension_checks_full_target_and_errors_leave_original_owner_unchanged",
            "extension_tests::exact_extension_rejects_all_checkpoint5_dictionary_substitutions",
            "extension_tests::exact_extension_bounds_full_checkpoint5_expansion_before_replaying_any_suffix",
            "extension_tests::snapshot_counts_pending_cash_once_until_the_terminal_receipt",
            "extension_tests::snapshot_keeps_unsettled_proceeds_and_margin_separate",
            "extension_tests::receipt_pages_preserve_original_checkpoints_across_forks_and_cold_replay",
            "spot_balances_tests::spot_capacity_blocks_only_new_reservations_and_keeps_release_recoverable",
        },
    },
    "risk": {
        "onlyalpha-risk": {
            "recovery::checkpoint_tests::a_close_at_a_better_price_consumes_only_its_admitted_hold",
            "recovery::checkpoint_tests::admission::only_configured_limits_reject_excess_and_allow_the_exact_boundary",
            "recovery::checkpoint_tests::admission::explicit_limits_and_finite_cash_diverge_at_1025_reservations_and_4097_commands",
            "recovery::checkpoint_tests::admission::pending_submission_and_cancel_hold_cash_and_one_slot_until_confirmed_once",
            "recovery::checkpoint_tests::admission::partial_fill_and_terminal_aliases_never_consume_or_release_twice",
            "recovery::checkpoint_tests::admission::market_failures_and_kill_switch_preserve_only_proved_reductions",
            "recovery::checkpoint_tests::open_limits_match_full_array_and_checkpoint_for_evaluation_and_reservation",
            "recovery::checkpoint_tests::duplicate_open_preserves_the_decision_and_only_new_receipts_extend_history",
            "recovery::checkpoint_tests::counter_overflow_blocks_new_exposure_without_blocking_control_or_recovery",
            "recovery::checkpoint_tests::restores_the_cancel_path_after_exceeding_new_risk_admission_capacity",
            "recovery::checkpoint_tests::finite_cash_admission_preserves_decisions_across_segments",
        },
    },
    "execution": {
        "onlyalpha-broker": {
            "finite::finite_replay_tests::first_observation_binds_only_a_prior_dispatch_even_after_duplicates",
            "finite::finite_replay_tests::finite_replay_requires_historical_receipts_and_retains_undrained_observations",
            "finite::finite_replay_tests::finite_indexes_preserve_first_observations_and_discard_overflowing_batches",
            "finite::finite_replay_tests::conflicting_original_is_retained_while_an_unrelated_dispatch_remains_queryable",
            "protocol::external_dispatch_tests::spot_fee_acknowledgment_requires_the_applied_original_trade_receipt",
            "source::funding_source_prefix_tests::source_trace_versions_preserve_canonical_bytes_and_digest",
        },
        "onlyalpha-broker-virtual": {
            "matching_tests::next_open_keeps_request_identity_for_filled_and_rejected_commands",
            "matching_tests::netting_distinguishes_active_orders_from_positions_after_a_full_fill",
            "matching_tests::netting_checks_active_orders_past_terminal_orders_by_instrument_and_side",
            "matching_tests::finite_source_records_each_open_and_close_once_even_after_redelivery",
            "matching_tests::finite_source_budget_checks_input_and_trace_bytes_at_the_limit_and_overflow",
            "matching_tests::incomplete_or_conflicting_open_and_close_prevent_finite_completion",
        },
        "onlyalpha-domain": {
            "execution_history::tests::receipt_index_preserves_exact_order_and_isolates_forks_without_copying_keys",
            "execution_history::tests::segment_rollover_preserves_earlier_versions_and_rejects_invalid_extensions",
            "execution_history::tests::history_grows_across_segment_and_former_byte_boundaries",
        },
        "onlyalpha-strategy-ledger": {
            "recovery::extension_tests::finite_cash_extension_checks_sealed_prefix_and_tail",
            "recovery::extension_tests::finite_cash_older_alias_redelivery_preserves_runtime_sequence",
            "recovery::extension_tests::finite_cash_future_terminal_redelivery_preserves_runtime_sequence",
        },
        "onlyalpha-execution": {
            "components::position_order_view_tests::activity_query_rejects_incomplete_metadata_owner_relations_even_at_a_hash_matched_head",
            "components::position_order_view_tests::one_position_order_query_includes_complete_activity_and_keeps_unknown_active",
            "planning::admission_preview_tests::next_open_store_rejection_preserves_the_exact_preview_baseline",
            "planning::close_risk_tests::returns_holds_by_owner_and_checks_each_decimal_before_summing",
            "working::cash_position_fills::tests::completed_fills_keep_exact_book_pnl_reconciled_fees_and_same_time_reopen",
            "working::cash_position_fills::tests::completion_rejects_missing_duplicate_foreign_and_rebound_observations",
            "working::cash_position_fills::tests::pending_cash_orders::unknown_buy_and_pending_cancel_keep_unfilled_cash_and_only_charge_the_fill",
            "working::cash_position_fills::tests::pending_cash_orders::same_tick_new_intent_waits_for_confirmed_cancel_or_final_fill",
            "working::tests::cash_work_reuses_only_its_exact_settlement_prefix",
            "working::tests::finite_result_verifies_retained_economics_and_rejects_changed_body",
            "working::tests::finite_result_rejects_resealed_trade_rounding_prefix",
            "valuation_ledger_view_tests::perpetual_close_prefix::a_partial_linear_close_releases_only_after_the_original_terminal_prefix_is_applied",
            "spot::tests::full_spot_sale_consumes_only_gross_risk_quantity_and_releases_unused_base_fee",
            "spot::tests::spot_finish_keeps_unvalued_portfolio_and_its_own_checkpoint",
        },
    },
    "runtime-long": {
        "onlyalpha-runtime": {
            "trading::finite_owner::tests::finite_cash_cycles::callback_keeps_500_then_513_closed_cycles_in_one_session",
            "trading::finite_owner::tests::finite_cash_cycles::finite_cash_kernel_measures_1000_2000_4000_trades_in_one_session",
        },
    },
    "runtime": {
        "onlyalpha-wasm-host": {
            "spot_market::tests::baseline_quote_preserves_invalid_code_but_not_other_wit_error_kinds",
            "spot_market::tests::model_uses_exact_notional_and_original_quantity_precision",
            "spot_market::tests::snapshot_preserves_original_symbol_time_and_source_even_if_resealed",
            "spot_market::tests::snapshot_rejects_ambiguous_exchange_info_even_with_matching_original_digest",
        },
        "onlyalpha-runtime": {
            "session::execution_budget_tests::next_open_counts_history_without_changing_other_execution_limits",
            "session::execution_budget_tests::redelivery_is_free_and_byte_refusal_preserves_the_applied_prefix",
            "session::spot_cumulative_tests::cumulative_ten_waits_for_the_original_seven_and_its_application",
            "session::spot_cumulative_tests::a_trade_for_an_undispatched_order_cannot_explain_a_cumulative_gap",
            "session::spot_cumulative_tests::repeated_cumulative_reports_and_trade_aliases_leave_receipts_and_fees_unchanged",
            "session::spot_cumulative_tests::equal_cumulative_totals_with_conflicting_terminal_identities_require_reconciliation",
            "session::spot_cumulative_tests::regressing_totals_and_changed_trade_contents_retain_original_conflicts",
            "trading::backtest::callback_backtest::only_the_required_initial_baseline_quote_retains_the_policy_code_at_finish",
            "trading::backtest::callback_backtest::crossover_reopens_each_batch_and_finishes_at_the_next_midnight_without_an_extra_bar",
            "trading::finite_owner::tests::account_journal_capacity_rejects_without_risk_decision_or_new_facts",
            "trading::finite_owner::tests::failed_accept_after_submission_ends_the_attempt",
            "trading::finite_owner::tests::incomplete_venue_application_blocks_finish",
            "trading::finite_owner::tests::finite_cash_cycles::next_open_rejects_resealed_incomplete_execution_binding",
            "trading::finite_owner::tests::finite_cash_cycles::next_open_plain_entry_rejections_preserve_the_applied_prefix",
            "trading::finite_owner::tests::finite_cash_cycles::next_open_observation_rejects_partial_fill_before_execution",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::fresh_callbacks_preserve_prefix_and_restart_identifiers_after_other_runs_and_failure",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::next_open_cash_rejects_a_partial_observation_without_changing_the_accepted_prefix",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::next_open_rejects_analysis_before_baseline_quote",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::conflicting_market_evidence_stops_before_order_or_reservation",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::rejected_open_requires_the_bound_rules_and_unrounded_notional",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::contradictory_rejection_cannot_be_recorded_as_a_market_decision",
            "trading::finite_owner::tests::finite_cash_cycles::isolation::invalid_fill_version_preserves_only_the_accepted_order",
            "trading::backtest::callback_backtest::typed_backtest_binds_replay_broker_and_economic_results",
            "trading::backtest::callback_backtest::next_open_cash_requires_frozen_model_and_checkpoint6_in_both_passes",
            "trading::backtest::finite_playback::signal_dispatches_at_the_following_open_and_each_original_fill_is_applied_once",
            "trading::backtest::finite_playback::a_later_close_cannot_change_the_open_order_or_analytical_quote_context",
            "trading::backtest::finite_playback::opening_gap_rechecks_available_cash_before_creating_an_order",
            "trading::backtest::finite_playback::final_close_cancels_its_signal_and_preserves_marked_holdings",
            "trading::backtest::finite::verification_tests::opening_requires_the_first_observed_acceptance_and_trade_verbatim",
            "trading::backtest::finite::verification_tests::economic_fill_requires_its_own_original_even_when_both_transcripts_agree",
            "trading::backtest::finite::verification_tests::close_curve_and_equity_points_must_match_the_replayed_account",
            "trading::backtest::finite::verification_tests::next_open_completion_rejects_one_changed_fill_close_or_equity_point_with_unchanged_totals",
            "trading::backtest::finite::verification_tests::callback_completion_rejects_resealed_content_and_causality_changes",
            "trading::backtest::finite::verification_tests::callback_completion_round_trip_requires_the_original_window_and_policy",
            "trading::backtest::finite::verification_tests::callback_completion_requires_the_exact_baseline_emitted_by_playback",
            "trading::backtest::finite::verification_tests::callback_completion_charges_nested_json_work_before_playback",
            "trading::backtest::finite::verification_tests::next_open_cash_requires_whole_fill_and_rejects_fill_quantum",
            "trading::backtest::finite::verification_tests::playback_limits_require_exact_owner_errors_and_original_budgets",
            "trading::backtest::finite::verification_tests::playback_bytes_include_frozen_inputs_events_and_close_markers_before_append",
            "trading::backtest::finite::verification_tests::completion_counts_each_node_across_records_and_rejects_overflow",
            "trading::backtest::finite::verification_tests::execution_binding_charges_exact_compact_bytes_before_hashing",
            "trading::backtest::finite::verification_tests::callback_completion_enforces_exact_quote_member_limit",
            "trading::backtest::finite::verification_tests::callback_completion_enforces_exact_quote_container_depth",
            "trading::backtest::finite::verification_tests::callback_completion_enforces_exact_parser_work_budget",
            "trading::backtest::finite::verification_tests::callback_completion_requires_exact_bytes_and_eof",
            "trading::backtest::finite::verification_tests::callback_completion_charges_the_exact_encoded_length",
            "trading::backtest::finite::verification_tests::callback_completion_counts_streamed_bytes_and_refuses_overflow",
        },
    },
}


def trading_cases(group: str) -> dict[str, set[str]]:
    selected = {}
    for key, packages in TRADING_GOLDEN.items():
        if group in (key, "all"):
            if not packages or not all(packages.values()):
                raise ValueError(f"交易黄金单测组缺少用例：{key}")
            for package, cases in packages.items():
                selected.setdefault(package, set()).update(cases)
    if not selected:
        raise ValueError(f"未知交易黄金单测组：{group}")
    return selected


def clean_environment():
    """编译与无业务权限的宿主工具只继承构建所需配置。"""
    keys = ("HOME", "USER", "PATH", "TMPDIR", "CARGO_BUILD_JOBS", "CARGO_NET_OFFLINE",
            "CARGO_TARGET_DIR", "CARGO_TERM_COLOR", "NO_COLOR", "RUST_TEST_THREADS")
    return {key: os.environ[key] for key in keys if key in os.environ}


def check_local_inputs(allowed=(), *, strict=False, linux=False):
    """在准备本机无凭据目标前拒绝意外输入。错误信息不得带出环境内容。"""
    if sys.platform != "darwin" and not linux:
        return
    if strict:
        # 系统 Python 启动时可由 xcrun 补充工具链路径。这些值不传给构建或测试。
        platform_keys = {"__CF_USER_TEXT_ENCODING", "LC_CTYPE", "SDKROOT", "CPATH", "LIBRARY_PATH", "MANPATH"}
        if allowed and set(allowed) != {"ONLYALPHA_BACKTEST_MARKET_WASM"}:
            raise ValueError("严格无凭据验证只允许指定末帧组件")
        if set(os.environ) - clean_environment().keys() - platform_keys - set(allowed):
            raise ValueError("局部预检环境含额外输入")
    for key in os.environ:
        if key in allowed:
            continue
        if (key.startswith(("ONLYALPHA_", "OA_DEV_", "POSTGRES_", "CLICKHOUSE_", "PGSERVICE",
                            "PGPASS", "DYLD_", "LD_PRELOAD", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"))
                or key in ("DATABASE_URL", "PGHOST", "PGUSER", "PGDATABASE", "PGPORT", "PGOPTIONS",
                           "TOKEN", "PASSWORD", "SECRET", "DSN")
                or key.endswith(("_DSN", "_TOKEN", "_PASSWORD", "_SECRET", "_API_KEY", "_PRIVATE_KEY"))):
            raise ValueError("无凭据验证收到未登记输入")
    for name in os.listdir("/dev/fd"):
        fd = int(name)
        if fd <= 2:
            continue
        try:
            inherited = os.get_inheritable(fd)
        except OSError as error:
            # 枚举 /dev/fd 本身临时打开的目录已关闭。
            if error.errno == errno.EBADF:
                continue
            raise
        if inherited:
            raise ValueError("无凭据验证收到额外继承描述符")


def libtest_inventory(
    command: list[str], argument_separator: tuple[str, ...],
    *, env=None, cwd=ROOT, verify_target=None,
) -> tuple[set[str], set[str]]:
    """从同一目标取得完整清单和忽略清单，各列一次。"""
    def names(*flags: str) -> str:
        if verify_target is not None:
            verify_target()
        result = None
        try:
            result = subprocess.run(
                [*command, *argument_separator, "--list", "--format", "terse", *flags],
                cwd=cwd, env=env, stdout=subprocess.PIPE, text=True, check=True,
            )
            return result.stdout
        finally:
            if verify_target is not None:
                try:
                    verify_target()
                except (OSError, ValueError) as error:
                    if result is not None:
                        raise
                    print(f"发现失败后无法复核工件 {error}", file=sys.stderr)

    return parse_inventory(names(), names("--ignored"))


def parse_inventory(complete: str, excluded: str) -> tuple[set[str], set[str]]:
    def names(output):
        if output and not output.endswith("\n"):
            raise ValueError("测试发现输出被截断")
        lines = output.splitlines()
        found = {line.removesuffix(": test") for line in lines if line.endswith(": test")}
        if len(found) != len(lines) or "" in found:
            raise ValueError("测试发现包含重名或非用例行")
        return found

    discovered = names(complete)
    ignored = names(excluded)
    if not ignored <= discovered:
        raise ValueError("忽略列表与发现不一致")
    return discovered, ignored


def require_tests(discovered: set[str], ignored: set[str], required: set[str]) -> set[str]:
    if not required:
        raise ValueError("必需集合为空")
    if required - discovered:
        raise ValueError(f"缺少必需用例：{', '.join(sorted(required - discovered))}")
    if required & ignored:
        raise ValueError(f"必需用例被忽略：{', '.join(sorted(required & ignored))}")
    return discovered


def checked_discovery(complete: str, excluded: str, required: set[str]) -> set[str]:
    """宿主与 Linux 目标对发现原文采用同一规则。"""
    return require_tests(*parse_inventory(complete, excluded), required)


def discover_named_tests(
    command: list[str], required: set[str], argument_separator: tuple[str, ...] = ("--",),
    *, env=None, cwd=ROOT, verify_target=None,
) -> set[str]:
    inventory = libtest_inventory(command, argument_separator, env=env, cwd=cwd, verify_target=verify_target)
    return require_tests(*inventory, required)


def named_result(output: str, code: int, expected: set[str], discovered: set[str]) -> int:
    """Rust 成功退出、实际逐项结果和唯一汇总必须同时成立。"""
    if code:
        return code
    count = len(expected)
    lines = output.strip("\n").splitlines()
    if not expected or not expected <= discovered or not output.endswith("\n") or len(lines) < 3:
        return 1
    # 并行 libtest 对超过一分钟的用例另发一次通知。通知不能代替结果。
    pending = {f"test {name} ... ok" for name in expected}
    warnings = {f"test {name} has been running for over 60 seconds": f"test {name} ... ok"
                for name in expected}
    for line in lines[1:-1]:
        if not line:
            continue
        if line in pending:
            pending.remove(line)
        elif warnings.pop(line, None) not in pending:
            print("逐例输出有重复、额外或异常记录", file=sys.stderr)
            return 1
    summary = (
        rf"test result: ok\. {count} passed; 0 failed; 0 ignored; 0 measured; "
        rf"{len(discovered) - count} filtered out; finished in \d+(?:\.\d+)?s"
    )
    if (
        pending
        or lines[0] != f"running {count} test{'s' if count != 1 else ''}"
        or not re.fullmatch(summary, lines[-1])
    ):
        print("实际用例、数量或汇总与执行计划不符", file=sys.stderr)
        return 1
    return 0


def libtest_threads(env, filters=(), *, default=None):
    """受控运行把线程数落到 libtest 实参，禁止重复覆盖。"""
    settings = os.environ if env is None else env
    requested = settings.get("RUST_TEST_THREADS")
    if any(arg.split("=", 1)[0] == "--test-threads" for arg in filters):
        raise ValueError("测试线程数须由统一入口指定一次")
    if os.environ.get("RUST_TEST_THREADS") == "1" and requested != "1":
        raise ValueError("子进程丢失单线程验证设置")
    if requested == "1":
        return ["--test-threads=1"]
    return [] if default is None else [f"--test-threads={default}"]


def run_libtest(command, filters, cwd, env, *, default_threads=None):
    return subprocess.run(
        [*command, "--format", "pretty", "--color", "never",
         *libtest_threads(env, filters, default=default_threads), *filters],
        cwd=cwd, env=env, stdout=subprocess.PIPE, text=True, check=False,
    )


class UnitTimings:
    """入口按顺序切换阶段，同一时刻结束上一段并开始下一段。"""

    def __init__(self):
        self.started = self.since = monotonic()
        self.stage = "准备"
        self.seconds = Counter()

    def enter(self, stage: str) -> None:
        now = monotonic()
        self.seconds[self.stage] += now - self.since
        self.stage, self.since = stage, now

    def report(self) -> None:
        # 只列实际进入的阶段。失败时也保留最后一段已消耗的墙钟时间。
        self.enter("收尾")
        parts = "，".join(f"{key} {value:.6f}s" for key, value in self.seconds.items())
        print(f"单元测试分段用时 {parts}", flush=True)
        print(f"单元测试入口总用时 {self.since - self.started:.6f}s", flush=True)


def run_named_cargo_tests(
    command: list[str], required: set[str], *filters: str, argument_separator: tuple[str, ...] = ("--",),
    env=None, default_threads=None, timing: UnitTimings | None = None,
) -> int:
    # --backtest-input 保留原 Cargo 调用，构建开销随对应调用计入。功能入口不传计时器。
    if timing is not None:
        timing.enter("发现（含 Cargo）")
    try:
        discovered = discover_named_tests(command, required, argument_separator, env=env)
    except subprocess.CalledProcessError as error:
        return error.returncode
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1

    if timing is not None:
        timing.enter("执行（含 Cargo）")
    result = run_libtest([*command, *argument_separator], filters, ROOT, env, default_threads=default_threads)
    if timing is not None:
        timing.enter("核对")
    print(result.stdout, end="", flush=True)
    expected = required if "--exact" in filters else discovered
    return named_result(result.stdout, result.returncode, expected, discovered)


def cargo_executables(result: str):
    """完整核对本次 Cargo 消息流，保留可执行工件供调用方按目标筛选。"""
    if not result.endswith("\n"):
        raise ValueError("Cargo 构建输出不完整")
    executables = []
    finished = False
    for record in map(json.loads, result.splitlines()):
        if finished:
            raise ValueError("Cargo 构建结束后出现额外记录")
        if not isinstance(record, dict) or not isinstance(record.get("reason"), str):
            raise ValueError("Cargo 构建消息无效")
        if record["reason"] == "build-finished":
            if record.get("success") is not True:
                raise ValueError("Cargo 报告测试目标构建失败")
            finished = True
            continue
        if record["reason"] != "compiler-artifact":
            continue
        if "executable" not in record:
            raise ValueError("Cargo 工件消息缺少 executable 字段")
        if record["executable"] is None:
            continue
        if (not isinstance(record["executable"], str) or not Path(record["executable"]).is_absolute()
                or not isinstance(record.get("fresh"), bool) or not isinstance(record.get("target"), dict)
                or not isinstance(record["target"].get("kind"), list) or not isinstance(record.get("profile"), dict)):
            raise ValueError("Cargo 可执行工件消息无效")
        executables.append(record)
    if not finished:
        raise ValueError("Cargo 构建输出不完整")
    return executables


def test_library(package):
    libraries = [t for t in package["targets"] if LIBRARY_KINDS.intersection(t["kind"])]
    if len(libraries) != 1 or libraries[0].get("test") is not True:
        raise ValueError(f"{package['name']} 缺少唯一可测试的库目标")
    return libraries[0]


def library_requirements(kernel, root, available, *, full):
    required = trading_cases("all")
    for name in required:
        if kernel.get(name) != root / "crates" / name.removeprefix("onlyalpha-"):
            raise ValueError(f"缺少登记的单测库 {name}")
    required["onlyalpha-runtime"].update(BACKTEST_RUNTIME_CASES)
    required.update({
        "onlyalpha-wasm-guest": {"frozen_window::minute_window_checks_stride_count_and_overflow"},
        "onlyalpha-market-cn-ashare": {"reference_ranges::reference_changes_exactly_on_the_effective_day"},
        "onlyalpha-market-crypto": {"spot::quantity_tests::market_quantity_floor_is_checked_before_cash"},
    })
    if full:
        missing = (required.keys() | WASM_ENTRIES.keys()) - available
        if missing:
            raise ValueError(f"全库缺少登记的库目标：{', '.join(sorted(missing))}")
    return required


def library_selection(package, root, found, ignored, required, *, full, selected=None):
    """只有明确登记的全库空组件可返回 BUILD_ONLY，普通选择始终非空。"""
    name = package["name"]
    if name in required:
        require_tests(found, ignored, required[name])
    if full and name in WASM_ENTRIES:
        directory = root / WASM_ENTRIES[name]
        target = test_library(package)
        if (package["manifest_path"] != str(directory / "Cargo.toml")
                or target["src_path"] != str(directory / "src/lib.rs")
                or target["name"] != name.replace("-", "_")
                or target["kind"] != ["cdylib", "rlib"] or target["crate_types"] != target["kind"]):
            raise ValueError(f"{name} 的 wasm32 入口与登记不符")
        if not found and not ignored and selected is None:
            return BUILD_ONLY
    expected = found if selected is None else selected
    require_tests(found, ignored, expected)
    return expected


def library_result(output, code, expected, found):
    if expected is not BUILD_ONLY:
        return named_result(output, code, expected, found)
    if code:
        return code
    if found or not re.fullmatch(
            r"\nrunning 0 tests\n\ntest result: ok\. 0 passed; 0 failed; 0 ignored; 0 measured; "
            r"0 filtered out; finished in \d+(?:\.\d+)?s\n\n", output):
        raise ValueError("仅构建目标的原生零用例汇总不符")
    return 0


def library_request(packages):
    if not packages:
        raise ValueError("不能构建空的库测试集合")
    return ["cargo", "test", "--locked", "--lib", "--no-run", "--message-format=json-render-diagnostics",
            *(arg for name in sorted(packages) for arg in ("-p", name))]


def library_batches(packages):
    """隔离 Cargo 的特性合并，保证快组和全库用同一组根包构建 Runtime。"""
    runtime = set(trading_cases("runtime"))
    if runtime < packages:
        return (packages - runtime, runtime)
    return (packages,)


def library_targets(workspace, packages, capture, *, linux_target=None, timing):
    """每个目标只构建一次。各次 Cargo 输出独立核销，再核对整批的唯一性。"""
    targets = {}
    for group in library_batches(packages):
        timing.enter("目标构建")
        result = capture(library_request(group))
        timing.enter("核对")
        built = library_records(workspace, group, result, linux_target=linux_target)
        if targets.keys() & built.keys():
            raise ValueError("不同构建批次重复返回同一个库")
        targets.update(built)
    if targets.keys() != packages or len({path for path, _ in targets.values()}) != len(packages):
        raise ValueError("全批库测试目标缺失或路径重复")
    return targets


def library_records(workspace, packages, result, *, linux_target=None):
    by_id = {workspace[name]["id"]: name for name in packages}
    targets = {}
    for record in cargo_executables(result):
        name = by_id.get(record.get("package_id"))
        if not name or record["profile"].get("test") is not True:
            raise ValueError("构建返回了非指定包或非库测试目标")
        package = workspace[name]
        library = test_library(package)
        target = record["target"]
        if (record.get("manifest_path") != package["manifest_path"] or target.get("test") is not True
                or any(target.get(key) != library[key] for key in ("name", "kind", "crate_types", "src_path"))):
            raise ValueError(f"{name} 的库测试工件与当前工作区目标不符")
        path = Path(record["executable"])
        if linux_target is None:
            path = path.resolve(strict=True)
            if not path.is_file():
                raise ValueError(f"{name} 的库测试目标缺失")
        elif (path.parent != linux_target / "debug/deps" or str(path) != record["executable"]
              or not re.fullmatch(re.escape(library["name"]) + "-[0-9a-f]+", path.name)):
            raise ValueError(f"{name} 的库测试路径与构建不符")
        if name in targets or any(path == p for p, _ in targets.values()):
            raise ValueError(f"{name} 的库测试目标缺失或重复：{path}")
        targets[name] = path, record["fresh"]
    if packages - targets.keys():
        raise ValueError(f"缺少库测试目标：{', '.join(sorted(packages - targets.keys()))}")
    return targets


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def target_digest(path: Path, expected: str | None = None) -> str:
    if not path.is_file() or path.resolve(strict=True) != path:
        raise ValueError(f"测试目标缺失、不是常规文件或实际路径已改变：{path}")
    actual = file_sha256(path)
    if expected is not None and actual != expected:
        raise ValueError(f"测试目标摘要已改变：{path}")
    return actual


def run_library_tests(workspace, packages, required, selected, env, timing: UnitTimings, *, focused=False, case=None):
    """全库、黄金组和单包选择共用构建、发现与逐例结果核对。"""
    if selected is not None and not (packages == selected.keys() <= required.keys()):
        raise ValueError("所选包与交易黄金单测清单不符")
    def capture(command):
        return subprocess.check_output(command, cwd=ROOT, env=env, text=True)

    targets = library_targets(workspace, packages, capture, timing=timing)
    timing.enter("准备")
    print(f"构建 {len(targets)} 个库测试目标，用时 {timing.seconds['目标构建']:.6f}s", flush=True)
    for name in sorted(targets):
        timing.enter("准备")
        before = timing.seconds.copy()
        path, cached = targets[name]
        cwd = Path(workspace[name]["manifest_path"]).parent
        print(f"运行 {name}，缓存命中 {cached}，目标 {path}", flush=True)
        timing.enter("工件摘要")
        digest = target_digest(path)
        timing.enter("发现")
        found, ignored = libtest_inventory(
            [str(path)], (), cwd=cwd, env=env, verify_target=lambda: target_digest(path, digest),
        )
        timing.enter("准备")
        full = not focused and selected is None
        choice = None if selected is None else selected[name]
        if focused:
            choice = {case} if case is not None else found - ignored
        elif choice is not None and not choice <= required[name]:
            raise ValueError(f"{name} 的选择超出必需用例")
        expected = library_selection(workspace[name], ROOT, found, ignored, required, full=full, selected=choice)
        filters = [] if full else ["--exact", *sorted(expected)]
        timing.enter("工件摘要")
        target_digest(path, digest)
        timing.enter("执行")
        result = run_libtest([str(path)], filters, cwd, env)
        timing.enter("核对")
        print(result.stdout, end="", flush=True)
        status = result.returncode
        timing.enter("工件摘要")
        try:
            target_digest(path, digest)
        except (OSError, ValueError) as error:
            if not status:
                raise
            print(f"{name} 的库测试目标复核失败 {error}", file=sys.stderr)
        timing.enter("收尾")
        status = library_result(result.stdout, status, expected, found)
        if expected is BUILD_ONLY and not status:
            print(f"{name} 仅构建，原生用例 0", flush=True)
        elapsed = timing.seconds - before
        if focused and not status:
            print(f"{name} 执行 {len(expected)} 项，清单中忽略 {len(ignored)} 项", flush=True)
        prefix = f"{name} SHA-256 {digest}"
        discovery = f"发现 {len(found)} 项 {elapsed['发现']:.6f}s，"
        print(f"{prefix}，准备 {elapsed['准备']:.6f}s，{discovery}工件摘要 {elapsed['工件摘要']:.6f}s，"
              f"执行 {elapsed['执行']:.6f}s，核对 {elapsed['核对']:.6f}s", flush=True)
        if status:
            return status
    return 0


def under_directory(directory: Path, root: Path) -> bool:
    return any(root.samefile(parent) for parent in (directory, *directory.parents))


def workspace_libraries(metadata, root: Path, *, linux=False, linux_target="/tmp/target"):
    """从原 Cargo 记录核对包与依赖。Linux 的 /source 唯一对应当前只读冻结树。"""
    def source_path(raw):
        if not linux:
            return Path(raw)
        relative = Path(raw).relative_to("/source")
        path = root / relative
        if (str(Path("/source") / relative) != raw or ".." in relative.parts
                or path.resolve(strict=True) != path):
            raise ValueError("容器工作区路径不规范或指向其他来源")
        return path

    members = set(metadata["workspace_members"])
    workspace = {p["name"]: p for p in metadata["packages"] if p["id"] in members}
    if linux:
        if (metadata["workspace_root"] != "/source" or metadata["target_directory"] != linux_target
                or metadata["build_directory"] != linux_target or metadata["version"] != 1
                or not len(workspace) == len(members) == len(metadata["workspace_members"]) == len(metadata["packages"])
                or members != {p["id"] for p in workspace.values()}
                or "onlyalpha" not in workspace or workspace["onlyalpha"]["manifest_path"] != "/source/Cargo.toml"):
            raise ValueError("容器工作区、根包或成员有误")
        directories = set()
        for name, package in workspace.items():
            manifest = source_path(package["manifest_path"])
            if manifest.name != "Cargo.toml" or not manifest.is_file() or manifest.parent in directories:
                raise ValueError("容器内包清单不是唯一的原文件")
            directories.add(manifest.parent)
            prefix = Path(package["manifest_path"]).parent
            suffix = ("" if prefix.name == name else name + "@") + package["version"]
            if package["id"] != f"path+{prefix.as_uri()}#{suffix}":
                raise ValueError("容器内包身份与源码路径不符")
            for target in package["targets"]:
                code = source_path(target["src_path"])
                if not code.is_file() or not code.is_relative_to(manifest.parent):
                    raise ValueError("容器内构建目标不属于对应包")
            if manifest.parent == root / "examples/backtest" or manifest.parent == root:
                continue
            library = test_library(package)
            if (library["name"] != name.replace("-", "_")
                    or source_path(library["src_path"]) != manifest.parent / "src/lib.rs"):
                raise ValueError("库测试目标名或源码入口不属于登记的工程库")
        # 从只读源码独立反查，防止 packages 和 workspace_members 同时漏掉一个库。
        for base in (root / "crates", root / "plugs", root / "examples/backtest"):
            for manifest in base.rglob("Cargo.toml"):
                if manifest.parent not in directories:
                    raise ValueError(f"容器工作区遗漏了源码清单 {manifest.relative_to(root)}")
    crates = root / "crates"
    plugs = root / "plugs"
    test_roots = [base for base in (crates, plugs) if base.is_dir()]
    kernel_libraries = {}
    test_packages = set()
    for name, package in workspace.items():
        manifest = source_path(package["manifest_path"])
        directory = manifest.parent.resolve()
        for base in test_roots:
            inside = under_directory(directory, base)
            if manifest.is_symlink() and under_directory(manifest.resolve().parent, base) != inside:
                raise ValueError(f"{name} 的 Cargo.toml 与包目录分处 {base.name}/ 边界两侧：{manifest}")
            if not inside:
                if under_directory(manifest.parent, base):
                    raise ValueError(f"{name} 的实际目录越过 {base.name}/ 边界：{directory}")
                continue
            if base == crates:
                kernel_libraries[name] = directory
                test_packages.add(name)
            elif any(LIBRARY_KINDS.intersection(target["kind"]) for target in package["targets"]):
                test_packages.add(name)
    if not kernel_libraries:
        raise ValueError("Cargo 工作区的 crates/ 下没有可运行的包")
    approvals = (metadata["metadata"] or {}).get("approved-third-party-paths", {})
    if not isinstance(approvals, dict):
        raise ValueError("approved-third-party-paths 必须是实际包名到目录的映射")
    allowed_paths = kernel_libraries.copy()
    reserved = [base for base in (crates, root / "packages", plugs) if base.is_dir()]
    for name, relative in approvals.items():
        if not isinstance(relative, str):
            raise ValueError(f"第三方依赖 {name} 的目录必须是字符串")
        directory = (root / relative).resolve()
        manifest = directory / "Cargo.toml"
        if not manifest.is_file() or os.path.relpath(directory, root) != relative or manifest.is_symlink():
            raise ValueError(f"第三方依赖 {name} 必须登记真实 Cargo 清单所在目录的规范相对路径：{relative}")
        if directory.samefile(root) or any(under_directory(directory, base) for base in reserved):
            raise ValueError(f"第三方依赖 {name} 的目录属于工程组件：{relative}")
        if name in workspace and not source_path(workspace[name]["manifest_path"]).parent.samefile(directory):
            raise ValueError(f"第三方依赖 {name} 与其他 workspace 成员同名：{relative}")
        allowed_paths[name] = directory
    for name in kernel_libraries:
        for dep in workspace[name]["dependencies"]:
            target = dep["name"]
            path = dep.get("path")
            if path is None and (target not in workspace or target in approvals):
                continue
            if path is None or target not in allowed_paths or not allowed_paths[target].samefile(source_path(path)):
                kind = dep["kind"] or "normal"
                raise ValueError(f"{name} 的 {kind} 依赖 {target} 未匹配 crates/ 成员或已批准的第三方路径：{path or dep['source']}")
    return workspace, kernel_libraries, test_packages


def run_unit_tests(parser, args, env, timing: UnitTimings) -> int:
    try:
        timing.enter("元数据")
        metadata = json.loads(
            subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
                                    cwd=ROOT, env=env)
        )
        timing.enter("准备")
        workspace, kernel_libraries, test_packages = workspace_libraries(metadata, ROOT)
        crates = ROOT / "crates"
        if args.backtest_input:
            runtime = kernel_libraries.get("onlyalpha-runtime")
            if runtime != crates / "runtime":
                parser.error("缺少 crates/runtime 的 onlyalpha-runtime 库")
            return run_named_cargo_tests(
                ["cargo", "test", "--locked", "-p", "onlyalpha-runtime", "--lib"],
                BACKTEST_RUNTIME_CASES,
                "--exact", *sorted(BACKTEST_RUNTIME_CASES), env=env, timing=timing,
            )
        selected = trading_cases(args.trading_golden) if args.trading_golden else None
        required = library_requirements(kernel_libraries, ROOT, test_packages,
                                        full=args.package is None and selected is None)
        if args.package is not None:
            if args.package not in test_packages:
                parser.error("--package 必须是 crates/ 或 plugs/ 下可测库的完整包名")
            test_library(workspace[args.package])
            return run_library_tests(workspace, {args.package}, required, None, env, timing,
                                     focused=True, case=args.case)
        packages = set(selected) if selected is not None else test_packages
        print(f"交易黄金单测组 {args.trading_golden}" if selected else "全库单元测试", flush=True)
        return run_library_tests(workspace, packages, required, selected, env, timing)
    finally:
        timing.enter("收尾")


def main() -> int:
    timing = UnitTimings()
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--linux", action="store_true", help="仅在受控 Linux 构建环境执行")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--package", help="本地只运行一个工作区库的单元测试，使用完整 Cargo 包名")
    parser.add_argument("--case", help="在 --package 指定的库内精确运行一个未忽略的完整用例名")
    selection.add_argument("--backtest-input", action="store_true", help="只运行回测输入具名 Runtime 单测")
    selection.add_argument("--trading-golden", choices=(*TRADING_GOLDEN, "all"),
                           help="只运行指定组的交易黄金单测，all 合并全部组")
    flags = [arg.partition("=")[0] for arg in sys.argv[1:] if arg.startswith("--")]
    if len(set(flags)) != len(flags):
        parser.error("同一参数不可重复")
    args = parser.parse_args()
    if args.package is not None and (not args.package or args.linux):
        parser.error("--package 仅接受非空包名，不能与 --linux 同用")
    if args.case is not None and (args.package is None or not args.case):
        parser.error("--case 需要 --package 和非空用例全名")
    env = clean_environment()
    try:
        check_local_inputs({"ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"} if args.backtest_input else ())
        if args.linux:
            if sys.argv[-1] != "--linux":
                parser.error("--linux 必须是最后一项")
            from _backend_checks import linux_test
            if args.backtest_input:
                return linux_test("runtime-input", BACKTEST_RUNTIME_CASES, timing=timing)
            selected = trading_cases(args.trading_golden) if args.trading_golden else None
            return linux_test("unit", selected, timing=timing)
        return run_unit_tests(parser, args, env, timing)
    except subprocess.CalledProcessError as exc:
        return exc.returncode
    except ValueError as exc:
        print(exc, file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"无法构建或运行测试：{exc}", file=sys.stderr)
        return 1
    finally:
        timing.report()


if __name__ == "__main__":
    raise SystemExit(main())
