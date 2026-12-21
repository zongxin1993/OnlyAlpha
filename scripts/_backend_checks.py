"""Backend 测试共用的构建、发现、隔离与执行逻辑。"""

from __future__ import annotations

import base64
import hashlib
import io
import ipaddress
import json
import os
import re
import select
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter, deque
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager, nullcontext
from dataclasses import dataclass, field
from functools import lru_cache
from pathlib import Path
from uuid import UUID, uuid4

from unit_tests import (
    BACKTEST_RUNTIME_CASES, BUILD_ONLY, TRADING_GOLDEN, WASM_ENTRIES, cargo_executables, check_local_inputs, checked_discovery,
    clean_environment, discover_named_tests, file_sha256, library_batches, library_targets, libtest_inventory,
    library_requirements, library_result, library_selection, libtest_threads, named_result, run_libtest,
    UnitTimings, target_digest, trading_cases, workspace_libraries,
)


ROOT = Path(__file__).resolve().parents[1]
LOCAL_PREFLIGHT_CASES = {
    "preflight_rejects_missing_postgres_configuration",
    "preflight_rejects_non_test_database_configuration",
}
REQUIRED_PREFLIGHT_CASES = {
    "configured_isolated_databases_pass_backend_preflight",
    "preflight_rejects_clickhouse_row_policy",
    "preflight_rejects_closed_cut_without_identity_key",
    "preflight_rejects_disabled_research_history_trigger",
    "preflight_rejects_disabled_factor_build_enqueue",
    "preflight_rejects_unprivileged_factor_build_enqueue",
    "preflight_rejects_deferrable_factor_build_request_key",
    "preflight_rejects_mismatched_postgres_migration_digest",
    "preflight_rejects_missing_postgres_configuration",
    "preflight_rejects_missing_research_history_frontier",
    "preflight_rejects_non_test_database_configuration",
    "preflight_rejects_overprivileged_postgres_login",
    "preflight_rejects_research_history_without_event_key",
    "preflight_rejects_underprivileged_postgres_login",
    "preflight_rejects_unprotected_research_source_history",
    "preflight_rejects_unreachable_clickhouse",
    "preflight_rejects_unreachable_postgres",
    "preflight_rejects_wrong_clickhouse_database",
    "preflight_rejects_wrong_postgres_store",
}
REQUIRED_CLI_CASES = {
    "backtest_help_lists_the_three_supported_invocations",
    "backtest_receipt_lookup_reports_unavailable_with_the_submission_id",
    "backtest_rejects_pairwise_conflicts_between_invocations",
    "backtest_requires_a_complete_invocation",
    "backtest_run_query_reports_unavailable_with_the_run_id",
    "backtest_submission_reports_unavailable_with_the_submission_id",
    "help_identifies_the_program_and_version_option",
    "unknown_option_fails_with_a_help_hint",
    "version_reports_the_workspace_release",
    "worker_help_and_untrusted_arguments_cannot_claim_jobs",
}
PORTABLE_CLI_CASES = REQUIRED_CLI_CASES | {
    "worker_denies_unsupported_image_before_opening_business_connections",
}
REQUIRED_CLI_CASES.update({
    "builder::mac_handoff_and_archived_elf_cannot_substitute_for_each_other",
    "research_operator_checks_both_pipes_before_credentials",
    "builder::canonical_builder_rejects_incomplete_or_noncanonical_bytes",
    "builder::builder_requires_separate_approval_and_matching_closure",
    "builder::mac_compiler_output_requires_its_own_original_and_matching_target",
    "deployment_mutations_require_isolation_but_observation_uses_the_operator",
    "unbound_executable_cannot_publish_linux_runtime_descriptor",
    "compute_pipe_replays_frozen_short_window_without_execution_authority",
    "compute_pipe_rejects_unframed_requests_and_cannot_inherit_credentials",
    "compute_pipe_stops_when_parent_watch_is_lost",
    "worker_denies_unsupported_image_before_opening_business_connections",
})
LINUX_CLI_CASES = REQUIRED_CLI_CASES | {
    "builder::linux_builder_refuses_wrong_image_target_and_noncanonical_fields",
    "builder::linux_builder_requires_independent_closure_and_compiler_originals",
}

CONTROL_CASES = {
    "generation_capabilities::execution_capabilities_require_matching_probes",
    "worker::heartbeats_and_control_work_have_reserved_deadlines",
    "worker::expired_slots_and_late_receipts_stop_the_writer",
}
SERIES = "worker::official_spot_series_respects_the_registered_family_and_tail_budget"
PROBE = "worker::spot_probe_rejects_altered_economics"
CLAIM_SCHEDULE = {
    "first_claim_reserves_the_second_slot_and_both_renewals",
    "late_second_slot_or_receipt_stops_new_work",
}
STOP_CHANNEL = {"control::stop_channel"}
READINESS = "memory-readiness"
READINESS_CASE = {"control::memory_readiness"}
READINESS_ARGS = ["--area", "worker-local", "--group", READINESS, "--linux"]
TREE = "compile-tree"
TREE_ARGS = ["--area", "worker-local", "--group", TREE, "--linux"]
TREE_CASE = {"control::compile_tree"}
TREE_CASES = ("tree_normal", "tree_queued", "tree_late", "tree_replay",
              "tree_frontend", "tree_timeout", "tree_disconnect")
TREE_EMPTY = TREE_CASES[1:4]
TREE_COMMAND = ("--edition=2024 --forbid unsafe_code --target aarch64-unknown-linux-musl "
                "-C codegen-units=1 -C linker=/usr/bin/ld -C linker-flavor=ld -C link-self-contained=yes "
                "-C link-arg=--retain-symbols-file=/proc/N/fd/R /source/stop_watch.rs -o /out/tree-probe")
LOCAL_GROUPS = {"control": CONTROL_CASES, "series": {SERIES}, "probe": {PROBE},
                "claim-schedule": CLAIM_SCHEDULE, "stop-channel": STOP_CHANNEL, READINESS: READINESS_CASE, TREE: TREE_CASE}
MARKET_WASM = "ONLYALPHA_BACKTEST_MARKET_WASM"
LOCAL_INPUTS = {SERIES: "ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR", PROBE: MARKET_WASM}
LINUX_INPUTS = {SERIES: "/inputs/day/spot/original.csv", PROBE: "/artifacts/spot-probe.wasm"}
LINUX_INPUT_DIGESTS = {
    PROBE: "0b3e233af00417c7268e75ad13fb484a2de19a4d583907084aba51d867530058",
    SERIES: "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c",
}
SPOT_HISTORY_SHA256 = "9bde1be423b8caef4f38987112d57533d93a421f652bef03ecbea143f0c858d4"
SPOT_SNAPSHOT_SHA256 = "1f7d5842984eaeb09125f95bde3f1d4c367f6187a9d600b45823e9c58116ba4b"
WORKER_SCHEDULE_CASES = CONTROL_CASES | set(LINUX_INPUTS)
MEMORY_STOP = "control::memory_stop_prevents_restart"
PREPARATION = "storage_admission_observes_exact_backtest_v2_preparation"
RECHECK = "storage_admission_rechecks_exact_backtest_v2_preparation"
PREPARATION_PAIR = {PREPARATION, RECHECK}
REQUIRED_STORAGE_ADMISSION_CASES = {
    "storage_manual_authority_preserves_ownership",
    "storage_manual_preparation_reopens_evidence",
    "storage_novelty_rechecks_manual_decision_history",
    "storage_backtest_consumes_only_original_reservation",
    "research_dataset::spot_configuration_revisions_preserve_official_minutes",
    "confirmation_commit_reply::storage_factor_confirmation_recovers_after_lost_commit_reply",
    "factor_build::storage_factor_build_certifies_exact_parameters_and_reads_ready",
    "factor_build::storage_factor_build_rejects_wrong_scope_and_uncertified_formula",
    "factor_confirmation::storage_factor_confirmation_binds_original_command_and_revision",
    "factor_confirmation::storage_factor_confirmation_rejects_superseded_input_and_revoked_agent",
    "storage_admission_denies_unprepared_original_command",
    "storage_admission_denies_held_command_without_observation_grant",
    "storage_admission_observes_absent_original_command",
    "storage_admission_observes_held_original_command",
    "storage_admission_observation_rejects_connection_failure",
    "storage_admission_concurrent_duplicate_replays_original_receipt",
    "storage_admission_rejects_identity_conflicts",
    "storage_admission_recovers_original_receipt_after_lost_commit_reply",
    "storage_admission_rejects_partial_commit_and_preserves_durability",
    *PREPARATION_PAIR,
    "storage_dataset_v2_seals_and_recovers_official_input",
    "storage_dataset_v2_rejects_inexact_source_or_content",
    "storage_generation_binds_loaded_linux_artifact_and_exact_work",
    "storage_generation_rejects_mismatched_or_released_binding",
    "storage_novelty_issues_and_rechecks_original_decision",
    "storage_novelty_rejects_incomplete_or_superseded_cut",
}
V2_ADMISSION = {
    "storage_manual_preparation_reopens_evidence",
    "storage_novelty_rechecks_manual_decision_history",
    "storage_backtest_consumes_only_original_reservation",
    "storage_admission_observes_absent_original_command",
    "storage_admission_observes_held_original_command",
    "storage_admission_concurrent_duplicate_replays_original_receipt",
    "storage_admission_rejects_identity_conflicts",
    "storage_admission_recovers_original_receipt_after_lost_commit_reply",
    "storage_admission_rejects_partial_commit_and_preserves_durability",
    PREPARATION,
    "storage_generation_binds_loaded_linux_artifact_and_exact_work",
    "storage_generation_rejects_mismatched_or_released_binding",
    "storage_novelty_issues_and_rechecks_original_decision",
    "storage_novelty_rejects_incomplete_or_superseded_cut",
}
INSTALL = "storage_novelty_rechecks_manual_decision_history"
MIGRATION = "storage_manual_authority_preserves_ownership"
OBSERVATION_DENIALS = {
    "storage_admission_denies_unprepared_original_command",
    "storage_admission_denies_held_command_without_observation_grant",
    "storage_admission_observation_rejects_connection_failure",
}
CAPABILITIES = "runtime_generation::storage_generation_verifies_worker_capabilities"
HISTORY = "attempt::storage_takeover_rechecks_research_attempt_history"
PRESSURE = "supervision::storage_takeover_survives_control_pressure"
EXIT = "supervision::storage_takeover_verifies_child_exit"
BASE_ADMISSION = REQUIRED_STORAGE_ADMISSION_CASES - V2_ADMISSION - {RECHECK}
UPGRADE_CASES = {MIGRATION, INSTALL}
CURRENT_ADMISSION = REQUIRED_STORAGE_ADMISSION_CASES - UPGRADE_CASES
ADMISSION_GROUPS = {
    "manual-backtest": {
        "storage_manual_preparation_reopens_evidence",
        "storage_backtest_consumes_only_original_reservation", *PREPARATION_PAIR,
    },
    "research": {
        "storage_novelty_issues_and_rechecks_original_decision",
        "storage_novelty_rejects_incomplete_or_superseded_cut",
        "storage_admission_concurrent_duplicate_replays_original_receipt",
    },
}


@dataclass(frozen=True)
class Scenario:
    name: str
    receipts: tuple[str, ...]
    leases: int
    children: int
    exits: int
    verified: int = 0
    stages: tuple[str, ...] = ()
    locks: int = 1
    claims: int | None = None
    counts: tuple[tuple[str, int], ...] = ()


SPOT = "attempt::storage_takeover_spot_replays_original_run"
QUEUE = "attempt::storage_takeover_isolates_queue_failures"
SIGNALS = "control::storage_takeover_drains_on_signals"
CANCEL_ACTIVE = "control::storage_takeover_cancels_active_run"
LATE_WORKER = "supervision::storage_takeover_fences_late_worker"
RECOVER = "storage_takeover_recovers_original_run"
CANCEL_QUEUED = "attempt::storage_takeover_research_cancel_without_attempt"
EXHAUSTED = "attempt::storage_takeover_rejects_a_fourth_attempt_after_reply_loss"
TAKEOVER_GROUPS = {
    "control": {SIGNALS, CANCEL_ACTIVE, PRESSURE},
    "supervision": {PRESSURE, EXIT, LATE_WORKER},
    "queue": {HISTORY, RECOVER, QUEUE, CANCEL_QUEUED, EXHAUSTED},
    "spot": {CAPABILITIES, SPOT},
}
TAKEOVER_GROUPS["process"] = TAKEOVER_GROUPS["control"] | TAKEOVER_GROUPS["supervision"]
TAKEOVER_CASES = set.union(*TAKEOVER_GROUPS.values())
REQUIRED_STORAGE_CASES = REQUIRED_STORAGE_ADMISSION_CASES | WORKER_SCHEDULE_CASES | TAKEOVER_CASES | {
    "storage_publish_resolves_uncertain_commit",
    "storage_cold_read_verifies_original_result",
}
RESEARCH = ("RESEARCH",)
SCENARIOS = {
    SPOT: (
        Scenario("attempt::spot_replay_after_lost_ownership", ("BACKTEST",), 3, 3, 4, 2, ("replay",)),
        Scenario("attempt::spot_cancel_with_duplicate_tail", ("BACKTEST", "RESEARCH"), 0, 2, 1,
                 stages=("renewed", "cancelled")),
    ),
    PRESSURE: (
        Scenario("supervision::pressure_renews_both_slots", RESEARCH * 2, 1, 2, 2, 1,
                 ("renewed", "cancelled")),
        Scenario("supervision::pressure_never_reads_output", RESEARCH, 0, 1, 1),
    ),
    EXIT: (
        Scenario("supervision::exit_stops_after_three_failures", RESEARCH, 0, 3, 4),
        Scenario("supervision::exit_interrupts_after_start", RESEARCH, 0, 1, 2, stages=("cancel_session",)),
        Scenario("supervision::exit_rejects_contradictory_response", RESEARCH, 0, 1, 1),
    ),
    QUEUE: (
        Scenario("attempt::queue_isolates_jobs_in_batch", RESEARCH * 3, 3, 3, 4, 3, ("cancel_session",)),
        Scenario("attempt::queue_dispatches_past_blocked_page", RESEARCH * 3, 1, 1, 2, 1, ("cancel_session",)),
    ),
}
DIAGNOSTICS = {item.name: suite for suite, items in SCENARIOS.items() for item in items}
# 按原受理顺序核销，一个 Run 的多次 Attempt 只对应一张创建回执。
SINGLE_CASE_RECEIPTS = {
    CAPABILITIES: (),
    HISTORY: RESEARCH * 2,
    SIGNALS: RESEARCH * 4,  # TERM、INT 各独立受理两笔
    CANCEL_ACTIVE: RESEARCH * 2,
    LATE_WORKER: RESEARCH,
    RECOVER: RESEARCH,
    CANCEL_QUEUED: RESEARCH,
    EXHAUSTED: RESEARCH,
}
OBSERVER = "attempt::storage_observes_queue_boundary"
CHECK_EXTENSION = "research_novelty::storage_checks_manual_extension"

# 专项必须完整发现，只能显式选择。不得追加到正式批次。
LAUNCH = "supervision::slot_reused_after_confirmed_launch_failure"
PREVIOUS_ATTEMPT = "attempt::spot_rejects_previous_attempt"
INCONSISTENT = "attempt::spot_rejects_inconsistent_failure"
DETERMINISTIC = "attempt::spot_deterministic_failure_is_final"
CONTROL = "attempt::spot_completion_budget_control"
LIMIT = "attempt::spot_diagnostic_completion_limit"
MISMATCH = "attempt::spot_diagnostic_budget_mismatch"
DIAGNOSTIC_ROLES = {LAUNCH: ("D", "A", "B", "C"), LIMIT: ("limit",), MISMATCH: ("mismatch",)}
FAULT_GROUPS = {
    "process-faults": (
        "supervision::launch_task_lost_before_spawn",
        "supervision::launch_task_lost_after_handoff",
        "supervision::late_child_gets_no_input",
        "supervision::wait_error_retains_child",
        "supervision::exit_waits_for_verifier",
        "supervision::interrupt_before_descriptor",
        "supervision::interrupt_after_handshake",
        "supervision::abnormal_exit_after_success",
        "supervision::wrong_exit_after_rejection",
        LAUNCH,
    ),
    "queue-faults": (
        "attempt::renewal_loses_after_lock_expiry",
        "attempt::renewal_lock_timeout",
        "attempt::mixed_queue_same_timestamp",
    ),
    "spot-faults": (PREVIOUS_ATTEMPT, INCONSISTENT, DETERMINISTIC),
    "completion-faults": (CONTROL, LIMIT, MISMATCH),
}
SPOT_SCENARIOS = {*FAULT_GROUPS["spot-faults"], *FAULT_GROUPS["completion-faults"]}
ORDERED_SCENARIOS = {LAUNCH, *SPOT_SCENARIOS}


def fault_scopes():
    scopes = {}
    if set(FAULT_GROUPS) != {"process-faults", "queue-faults", "spot-faults", "completion-faults"}:
        raise ValueError("Linux 故障专项组别不完整")
    for group, names in FAULT_GROUPS.items():
        if not names:
            raise ValueError(f"空故障组 {group}")
        scope = group.removesuffix("-faults")
        for name in names:
            if name in scopes or name in DIAGNOSTICS or name in REQUIRED_STORAGE_CASES:
                raise ValueError(f"重复登记故障专项 {name}")
            if (not re.fullmatch(r"(supervision|attempt)::[a-z_]+", name)
                    or name.startswith("supervision::") != (scope == "process")
                    or name.startswith("attempt::spot_") != (scope in ("spot", "completion"))):
                raise ValueError(f"专项与诊断空间不匹配 {name}")
            scopes[name] = scope
    return scopes


FAULT_SCOPES = fault_scopes()
TAKEOVER_GROUPS.update({group: set(names) for group, names in FAULT_GROUPS.items()})
TAKEOVER_DISCOVERY = TAKEOVER_CASES | DIAGNOSTICS.keys() | FAULT_SCOPES.keys()

# 每次独立重算后核对该子进程的末帧和退出码，不能用另一类计算的观测补齐。
TERMINAL_OBSERVATIONS = {
    "supervision::abnormal_exit_after_success": (
        "research_success", "research_exit_after_success", "spot_success", "spot_exit_after_success",
    ),
    "supervision::wrong_exit_after_rejection": (
        "research_rejected", "research_false_success", "research_exit_after_rejection",
        "spot_rejected", "spot_false_success", "spot_exit_after_rejection",
    ),
}


# 只有明确登记为共用私有逻辑的用例允许零业务作业。每一用途独立核对完整事件。
PURPOSES = ("execution", "validation")
# 同一监督用例依次观察这些事件。verify 由另一线程记录，只在对应的汇合屏障核对次数。
REAP = ("child_lifetime", "reaped")
# 生命周期用例中，槽 1 是正常对照，槽 0 是故障或复用槽。
# 同一进程的三个阶段必须一致，两个槽的整组回收与汇合记录也不能互换。
OTHER_START = ("child_started", "1")
OTHER_FINISH = ("child_lifetime", ("reaped", "1"), "verify", ("joined", "1"))
PROBE_START = ("child_started", "0")
PROBE_REAP = ("child_lifetime", ("reaped", "0"))
PROBE_JOIN = ("joined", "0")
TERMINAL_FLOW = (PROBE_START, *PROBE_REAP, "verify", PROBE_JOIN)
PROCESS_FLOWS = {
    "supervision::launch_task_lost_before_spawn": (
        OTHER_START, *TERMINAL_FLOW, "not_created", *TERMINAL_FLOW,
        "supervision_pending", "launch_lost", *OTHER_FINISH,
    ),
    "supervision::launch_task_lost_after_handoff": (
        OTHER_START, "supervision_pending", "launch_lost", PROBE_START, *OTHER_FINISH, *PROBE_REAP, PROBE_JOIN,
    ),
    "supervision::late_child_gets_no_input": (
        OTHER_START, "supervision_pending", *OTHER_FINISH, PROBE_START, "late_child", *PROBE_REAP, PROBE_JOIN,
    ),
    "supervision::wait_error_retains_child": (
        OTHER_START, PROBE_START, "wait_error", *OTHER_FINISH, *PROBE_REAP, PROBE_JOIN,
    ),
    "supervision::exit_waits_for_verifier": (
        OTHER_START, PROBE_START, *PROBE_REAP, "verify", "verifier_blocked",
        "supervision_pending", *OTHER_FINISH, PROBE_JOIN,
        PROBE_START, *PROBE_REAP, "verify", "supervision_pending", PROBE_JOIN,
        OTHER_START, PROBE_START, *PROBE_REAP, "verify", "stop_after_reap", *OTHER_FINISH, PROBE_JOIN,
    ),
}


def probe_counts(flow):
    # 逐步匹配时保留槽号，进度日志与全例汇总仍按原阶段名计数。
    return Counter(event[0] if isinstance(event, tuple) else event for event in flow)


PROCESS_PROBES = {name: probe_counts(flow) for name, flow in PROCESS_FLOWS.items()}
PRIVATE_PROBES = PROCESS_PROBES.keys() | TERMINAL_OBSERVATIONS.keys()
LOCAL_GROUPS.update(lifecycle=set(PROCESS_FLOWS), terminal=set(TERMINAL_OBSERVATIONS))
WORKER_INPUTS = {**LOCAL_INPUTS, **dict.fromkeys(TERMINAL_OBSERVATIONS, MARKET_WASM)}
WORKER_STORAGE_CASES = WORKER_SCHEDULE_CASES | PRIVATE_PROBES
FAULT_SCENARIOS = (
    *(Scenario(name, (), 0, len(PURPOSES) * counts["child_started"], 0, locks=0, claims=0)
      for name, counts in PROCESS_PROBES.items()),
    *(Scenario(name, (), 0, len(events), 0, locks=0, claims=0,
               counts=(("verify", len(events)), ("joined", len(events)), *((key, 1) for key in events)))
      for name, events in TERMINAL_OBSERVATIONS.items()),
    *(Scenario(name, ("RESEARCH", "BACKTEST"), 0, 2, 4, locks=2,
               counts=(("admit", 3), ("cancel", 2), ("cancel_session", 1), ("cancelled", 0)))
      for name in ("supervision::interrupt_before_descriptor", "supervision::interrupt_after_handshake")),
    Scenario("attempt::renewal_loses_after_lock_expiry", RESEARCH, 1, 2, 2,
             counts=(("admit", 1), ("renewal_expired", 1), ("renewed", 1), ("cancelled", 1))),
    Scenario("attempt::renewal_lock_timeout", RESEARCH, 1, 2, 2,
             counts=(("admit", 1), ("renewal_timeout", 1), ("renewed", 1), ("cancelled", 1))),
    Scenario("attempt::mixed_queue_same_timestamp", RESEARCH * 3 + ("BACKTEST",) * 2, 0, 2, 2,
             counts=(("admit", 5), ("verify", 5), ("observe", 2), ("issue", 3),
                     ("cancel", 3), ("cancel_session", 1), ("cancelled", 2))),
    Scenario(PREVIOUS_ATTEMPT, ("BACKTEST",), 1, 2, 3,
             counts=(("admit", 2), ("dispatched", 2), ("spot_response", 2), ("spot_mismatch", 1),
                     ("failure_readback", 2), ("cancelled", 0))),
    Scenario(INCONSISTENT, ("BACKTEST",), 0, 1, 2,
             counts=(("admit", 2), ("dispatched", 1), ("spot_response", 1), ("spot_contradiction", 1),
                     ("failure_readback", 2), ("cancelled", 0))),
    Scenario(DETERMINISTIC, ("BACKTEST",), 0, 1, 2,
             counts=(("admit", 2), ("dispatched", 1), ("spot_response", 1), ("failure_readback", 2),
                     ("verify", 0), ("cancel", 0), ("cancelled", 0))),
    Scenario(LAUNCH, RESEARCH * 4, 3, 3, 2, 3, ("renewed",), claims=4,
             counts=(("admit", 4), ("issue", 4), ("cancel", 4), ("cancel_session", 4),
                     ("cancelled", 0), ("not_created", 1), ("dispatched", 3), ("prepare", 4))),
    Scenario(CONTROL, ("BACKTEST",), 1, 1, 2, 1,
             counts=(("admit", 2), ("cancel", 1), ("cancelled", 0), ("dispatched", 1),
                     ("prepare", 1), ("spot_response", 0), ("not_created", 0))),
    *(Scenario(name, ("BACKTEST",), 0, 1, 2,
               counts=(("admit", 2), ("cancel", 0), ("cancelled", 0), ("dispatched", 1),
                       ("prepare", 1), ("spot_response", 1), ("failure_readback", 2),
                       ("spot_contradiction", int(name == MISMATCH)), ("not_created", 0)))
      for name in (LIMIT, MISMATCH)),
)
FAULT_RUNS = {item.name: item for item in FAULT_SCENARIOS}


def check_fault_scenarios():
    process = FAULT_GROUPS["process-faults"]
    if (tuple(name for name in process if name in PRIVATE_PROBES)
            != (*PROCESS_FLOWS, *TERMINAL_OBSERVATIONS)
            or LOCAL_GROUPS["lifecycle"] != PROCESS_FLOWS.keys()
            or LOCAL_GROUPS["terminal"] != TERMINAL_OBSERVATIONS.keys()
            or PRIVATE_PROBES & WORKER_SCHEDULE_CASES):
        raise ValueError("私有监督专项与原故障清单的名称或顺序不一致")
    if len(FAULT_RUNS) != len(FAULT_SCENARIOS) or FAULT_RUNS.keys() - FAULT_SCOPES.keys():
        raise ValueError("故障场景登记重名或超出必需集合")
    missing = FAULT_SCOPES.keys() - FAULT_RUNS.keys()
    if missing:
        raise ValueError(f"缺少故障阶段和回执核销规则：{', '.join(sorted(missing))}")
    for item in FAULT_SCENARIOS:
        expected = expected_counts(item)
        if (item.name in PRIVATE_PROBES) != (not item.receipts) or bool(item.locks) != bool(item.receipts):
            raise ValueError(f"故障专项的业务工作集与角色不符 {item.name}")
        if (expected.keys() - (DURATIONS | OFFSETS) or min(expected.values()) < 0
                or expected["claimed"] < item.children and item.receipts):
            raise ValueError(f"故障专项的阶段或认领计数无效 {item.name}")


@dataclass(frozen=True)
class Case:
    platform: str
    batch: str
    name: str


def selected_cases(area, case, group):
    if area == "worker-local" and sys.platform not in ("darwin", "linux"):
        raise ValueError("Worker 验证需要本机或 Linux 目标环境")
    if case is None and group is None:
        return None
    selectors = {
        "worker-local": (LOCAL_GROUPS, WORKER_STORAGE_CASES | {MEMORY_STOP}
                         | (CLAIM_SCHEDULE if group == "claim-schedule" else set())
                         | (STOP_CHANNEL if group == "stop-channel" else set())
                         | (READINESS_CASE if group == READINESS else TREE_CASE if group == TREE else set())),
        "storage-admission": (ADMISSION_GROUPS, CURRENT_ADMISSION),
        "storage-takeover": (TAKEOVER_GROUPS, TAKEOVER_DISCOVERY),
    }
    if area not in selectors:
        raise ValueError("定向验证只适用于本地 Worker、受理或接管")
    if case is not None and group is not None:
        raise ValueError("只能选择一个用例或组")
    groups, baseline = selectors[area]
    selected = {case} if case is not None else groups.get(group)
    if not selected or not selected <= baseline:
        raise ValueError("用例或组为空、未知、平台不符或不属于指定区域")
    if area == "storage-takeover":
        scope = diagnostic_scope(area, selected)
        if group in FAULT_GROUPS and (scope != group.removesuffix("-faults") or selected != set(FAULT_GROUPS[group])):
            raise ValueError("故障组选择与登记不一致")
    return selected


def worker_selection(selected, *, linux):
    """只展开业务选择。首次认领调度有独立目标，不能拼到 storage 中。"""
    check_fault_scenarios()
    if (CONTROL_CASES & LINUX_INPUTS.keys() or CLAIM_SCHEDULE & WORKER_STORAGE_CASES
            or not CLAIM_SCHEDULE or LINUX_INPUTS.keys() != LINUX_INPUT_DIGESTS.keys()):
        raise ValueError("Worker 业务清单重叠或输入登记不符")
    if linux and selected is None:
        return "storage", tuple(sorted(WORKER_SCHEDULE_CASES))
    if linux and selected == CLAIM_SCHEDULE:
        return "claim_schedule", tuple(sorted(CLAIM_SCHEDULE))
    allowed = WORKER_STORAGE_CASES if linux else CONTROL_CASES | PRIVATE_PROBES | {PROBE}
    if not selected or not selected <= allowed:
        raise ValueError("当前平台不支持该 Worker 业务选择")
    if len(selected) > 1 and selected not in (CONTROL_CASES, LOCAL_GROUPS["lifecycle"], LOCAL_GROUPS["terminal"]):
        raise ValueError("Worker 业务组不得混选")
    if selected & PRIVATE_PROBES:
        return "storage", tuple(name for name in FAULT_GROUPS["process-faults"] if name in selected)
    return "storage", tuple(sorted(selected))


def admission_plan(selected, fresh):
    names = CURRENT_ADMISSION if selected is None else selected
    if type(fresh) is not bool:
        raise ValueError("首次安装状态不明")
    if names == UPGRADE_CASES:
        if not fresh:
            raise ValueError("首次安装必须使用全新 V1 配对空间")
        return [Case("linux", "admission", MIGRATION), Case("linux", "install", INSTALL)]
    if not names or not names <= CURRENT_ADMISSION:
        raise ValueError("受理回归不得混入升级或未知用例")
    if fresh:
        raise ValueError("受理回归要求已启用的 V2，不自动安装")
    if names & PREPARATION_PAIR:
        names = names | PREPARATION_PAIR
    plan = [Case("linux", "admission", name) for name in sorted(names & BASE_ADMISSION)]
    plan.extend(Case("linux", "admission", name) for name in sorted(names & V2_ADMISSION))
    if PREPARATION in names:
        plan.append(Case("linux", "paired", RECHECK))
    if len(plan) != len(names) or {item.name for item in plan} != names:
        raise ValueError("受理计划缺项或全名重复")
    return plan


class PreparationContext:
    """只传递本次准备的公开请求和原回执。失败保留文件，禁止跨次续用。"""

    variable = "ONLYALPHA_STORAGE_TEST_PREPARATION_CONTEXT"

    def __init__(self, progress):
        parent = progress.path.parent
        if (parent != parent.resolve(strict=True) or parent.is_relative_to(ROOT)
                or parent.stat().st_uid != os.geteuid() or stat.S_IMODE(parent.stat().st_mode) != 0o700):
            raise ValueError("准备上下文目录不符")
        self.directory = parent / str(uuid4())
        self.directory.mkdir(mode=0o700)
        self.parent = self.directory.stat()
        self.original = None
        self.rechecked = False
        self.pending = None

    def check_directory(self, expected):
        info = self.directory.lstat()
        if (not os.path.samestat(info, self.parent) or info.st_uid != os.geteuid()
                or stat.S_IMODE(info.st_mode) != 0o700 or self.directory.resolve(strict=True) != self.directory
                or list(self.directory.iterdir()) != expected):
            raise ValueError("准备上下文目录或原件不唯一")

    def read(self, *, seal=False):
        self.check_directory([self.path])
        before = self.path.lstat()
        # Linux 已封存的文件在 Mac 共享目录中可能仍为属主可写。仅在首次
        # 交接时核验原句柄和摘要后收紧权限。复核和收尾只接受只读原件。
        mode = stat.S_IMODE(before.st_mode)
        restrict = seal and sys.platform == "darwin" and mode == 0o600
        if (not stat.S_ISREG(before.st_mode) or before.st_uid != self.parent.st_uid or before.st_nlink != 1
                or (mode != 0o400 and not restrict) or not 0 < before.st_size <= 131072):
            raise ValueError("准备上下文类型、权限或大小不符")
        with os.fdopen(os.open(self.path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
            data = stream.read(131073)
            if len(data) != before.st_size or any(
                    tool_identity(info) != tool_identity(before)
                    for info in (os.fstat(stream.fileno()), self.path.lstat())):
                raise ValueError("准备上下文读取期间发生变化")
            if hashlib.sha256(data).hexdigest() != self.path.stem:
                raise ValueError("准备上下文摘要与原件不符")
            if restrict:
                os.fchmod(stream.fileno(), 0o400)
                identity, sealed = self.read()
                if identity != tool_identity(os.fstat(stream.fileno())) or sealed != data:
                    raise ValueError("准备上下文封存期间发生变化")
                return identity, sealed
        return tool_identity(before), data

    def confirm(self, item, facts):
        if item.name != self.pending or item.name not in PREPARATION_PAIR:
            raise ValueError("准备上下文回执重复或错序")
        action = "created" if item.name == PREPARATION else "rechecked"
        prefix = f"preparation {action} {self.directory.name} "
        if len(facts) != 1 or not re.fullmatch(prefix + r"[a-f0-9]{64}", facts[0]):
            raise ValueError("缺少本次准备的唯一原件证明")
        digest = facts[0][len(prefix):]
        if item.name == PREPARATION:
            self.path = self.directory / f"{digest}.json"
            self.original = self.read(seal=True)
        elif digest != self.path.stem or self.read() != self.original:
            raise ValueError("准备上下文并非本次生成的原件")
        else:
            self.rechecked = True
        self.pending = None

    def environment(self, name, env):
        if self.variable in env or self.pending is not None or self.rechecked:
            raise ValueError("准备上下文不能继承或重复分发")
        if name == RECHECK:
            if self.original is None or self.read() != self.original:
                raise ValueError("独立复核前准备上下文缺失或已改变")
            path = self.path
        elif name == PREPARATION and self.original is None:
            self.check_directory([])
            path = self.directory
        else:
            raise ValueError("不能重复生成准备上下文")
        self.pending = name
        return {**env, self.variable: str(path)}

    def finish(self):
        if not self.rechecked or self.read() != self.original:
            raise ValueError("收尾前准备上下文未复核或已改变")
        self.path.unlink()
        self.directory.rmdir()


def takeover_plan(selected, extend):
    names = TAKEOVER_CASES if selected is None else selected
    if not names or not names <= TAKEOVER_DISCOVERY or (selected is not None and extend):
        raise ValueError("接管选择或延长验证参数无效")
    if selected is not None:
        diagnostic_scope("storage-takeover", selected)
    check_takeover_receipts()
    batches = ("diagnostic",) if selected is not None else ("first", "second")
    order = sorted(names)
    if selected == TAKEOVER_GROUPS["process"]:
        order = sorted(TAKEOVER_GROUPS["control"]) + sorted(names - TAKEOVER_GROUPS["control"])
    elif names & FAULT_SCOPES.keys():
        order = [name for name in FAULT_SCOPES if name in names]
        if names & {LIMIT, MISMATCH} and CONTROL not in names:
            order.insert(0, CONTROL)
    plan = [Case("linux", batch, name) for batch in batches for name in order]
    if extend:
        plan.extend(Case("linux", "extended", name) for name in (HISTORY, PRESSURE, EXIT))
    return plan


def storage_groups(scope, plan):
    """显式保留用例顺序。逻辑选择组和实际 Linux 配对不一定同名。"""
    groups = {}
    for item in plan:
        purpose = {LAUNCH: "launch", CONTROL: "spot"}.get(item.name, scope)
        if purpose in groups and purpose != next(reversed(groups)):
            raise ValueError("诊断配对不能交错执行")
        groups.setdefault(purpose, []).append(item)
    if len(groups) > 1 and tuple(groups) not in (("process", "launch"), ("spot", "completion")):
        raise ValueError("诊断配对切换未登记")
    return groups


REQUIRED_BINANCE_CASES = {
    "controlled_millisecond_funding_pair_revalidates_the_independent_original_row",
    "input_official_minute_day_replay",
    "input_funding_original_0800",
    "input_funding_original_1600",
    "official_funding_history_preserves_exact_times_and_neighboring_settlements",
    "retained_archive_bytes_cover_the_four_official_minute_series",
    "retained_archive_rejects_wrong_digest_missing_minutes_and_duplicate_slots",
    "retained_funding_observation_derives_a_simulation_pair_from_the_same_row",
    "retained_millisecond_observation_cannot_be_rounded_into_a_simulation_pair",
}


def test_command(*targets: str) -> list[str]:
    command = ["cargo", "test", "--locked", "-p", "onlyalpha"]
    for target in targets:
        command.extend(("--test", target))
    return command


PREFIX = "ONLYALPHA_"
def test_environment():
    return {"RUST_TEST_THREADS": "1"} if os.environ.get("RUST_TEST_THREADS") == "1" else {}


def inspect_output(command, *, timeout=15, text=False):
    return subprocess.check_output(command, cwd=ROOT, env=clean_environment(), timeout=timeout, text=text)


def role_record(path, limit=1 << 20):
    """只打开本轮明确指定的原件，拒绝别名和读取期间的替换。"""
    before = path.lstat()
    if (path.resolve(strict=True) != path or not stat.S_ISREG(before.st_mode)
            or before.st_uid != os.geteuid() or stat.S_IMODE(before.st_mode) != 0o400
            or before.st_nlink != 1 or not 0 < before.st_size <= limit):
        raise ValueError("本批配置原件的身份、权限或长度不符")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        data = stream.read(limit + 1)
        if len(data) != before.st_size or any(tool_identity(info) != tool_identity(before)
                                               for info in (os.fstat(stream.fileno()), path.lstat())):
            raise ValueError("读取本批配置期间原件发生变化")
    return data


def private_directory(directory):
    info = directory.lstat()
    if (directory.resolve(strict=True) != directory or not stat.S_ISDIR(info.st_mode)
            or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700):
        raise ValueError("配对目录来源、属主或权限不符")
    return directory


def pair_root(scope, batch, purpose):
    if not re.fullmatch(r"[A-Za-z0-9][a-zA-Z0-9._+-]{0,255}", batch):
        raise ValueError("本批配对分配名称不规范")
    allowed = ({"admission", "queue", "spot", "process", "launch", "completion"} if scope
               else {"admission", "takeover", "installation"})
    if purpose not in allowed:
        raise ValueError("本批配对用途不符")
    root = private_directory(require_isolated_role("storage") / ("diagnostics" if scope else "formal"))
    return private_directory(root / batch) / purpose


def pair_directory(scope, role):
    root = require_isolated_role("storage") / ("diagnostics" if scope else "formal")
    batch = role_record(root / "allocation", 257).decode("ascii").removesuffix("\n")
    purpose = scope if role == "diagnostic" else role
    return private_directory(private_directory(pair_root(scope, batch, purpose)) / "pair1")


def pair_variables(path):
    return parse_pair_fields(role_record(path).decode())


def parse_pair_fields(content):
    if any(c in content for c in "\r\0") or len(content.encode()) > MIB:
        raise ValueError("测试配置格式或长度不符")
    fields = {}
    for line in content.splitlines():
        name, separator, value = line.partition("=")
        if not separator or not re.fullmatch(r"ONLYALPHA_[A-Z0-9_]+", name) or name in fields or "\0" in value:
            raise ValueError("配对配置缺失或重复")
        fields[name] = value
    return fields


def postgres_fields(dsn):
    # 部署夹具使用显式的 key=value，不得将连接字符串写入异常或日志。
    if any(c in dsn for c in "'\\\r\n\0"):
        raise ValueError("配对登录必须使用无转义的显式字段")
    fields = {}
    for part in dsn.split():
        key, sep, value = part.partition("=")
        if not sep or not value or key in fields:
            raise ValueError("配对登录无法识别")
        fields[key] = value
    if not re.fullmatch(r"[a-zA-Z0-9_]+", fields.get("user", "")):
        raise ValueError("配对登录无法识别")
    return fields


def login(dsn, database):
    fields = postgres_fields(dsn)
    if fields.get("dbname") != database:
        raise ValueError("配对登录与库不一致")
    return fields["user"]


def reserve_pair_identity(inventory, local, pair, kind, value):
    key = (kind, value)
    if not value or key in local or inventory.setdefault(key, pair) != pair:
        raise ValueError(f"配对空间的 {kind} 缺失或重复")
    local.add(key)


def check_pair_inventory(active, scope, *, inventory=None, staging=None):
    """只按本批分配表核对所选空间，容器标识不参与业务身份。"""
    seen = {} if inventory is None else inventory
    roots = []
    identities = {}
    batches = set()

    def unique(kind, value):
        reserve_pair_identity(seen, local, pair, kind, value)

    for store, (role, host) in active.items():
        if staging is None:
            pair = destination = pair_directory(scope, role)
        else:
            pair, destination = staging
        local = set()
        batches.add(pair.parents[1])
        if host != pair_variables(pair / "host.env") or host.keys() != STORAGE_FIELDS:
            raise ValueError("本批用途配置有缺项、额外字段或已经更换")
        preflight_environment(host)
        require_direct_database(host)
        issuer = pair.parent / "issuer"
        root = pair / "store/owners"
        if (host["ONLYALPHA_SEMANTIC_STORE_ROOT"] != str(destination / "store/owners")
                or host["ONLYALPHA_STORAGE_TEST_ISSUER_DIRECTORY"] != str(destination.parent / "issuer")):
            raise ValueError("配对目录与登记位置不符")
        for path in (root, issuer):
            info = path.lstat()
            if (path.resolve(strict=True) != path or not stat.S_ISDIR(info.st_mode)
                    or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700
                    or any(path.is_relative_to(p) or p.is_relative_to(path) or path.samefile(p) for p in roots)):
                raise ValueError("文件根或签发目录不独立")
            roots.append(path)
        db = host["ONLYALPHA_POSTGRES_TEST_DATABASE"]
        ch = host["ONLYALPHA_CLICKHOUSE_TEST_DATABASE"]
        if (store != host["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"]
                or role_record(pair.parent / "namespace", 37).decode("ascii").removesuffix("\n") != store):
            raise ValueError("配对空间与登记的语义库不符")
        unique("PostgreSQL", db)
        unique("语义库", store)
        unique("ClickHouse", ch)
        for name in ("USER", "INGEST_USER", "POLICY_READER_USER"):
            unique("ClickHouse 登录", host["ONLYALPHA_CLICKHOUSE_" + name])
        unique("ClickHouse", host["ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_DATABASE"])
        for name in ("USER", "AUDIT_USER"):
            unique("ClickHouse 登录", host["ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_" + name])
        for key, value in host.items():
            if key.endswith("_DSN"):
                unique("PostgreSQL 登录", postgres_fields(value)["user"])
            if key.startswith("ONLYALPHA_PREFLIGHT_PG_") and key.endswith("_DATABASE"):
                unique("PostgreSQL", value)
                if "_MANUAL_" in key:
                    login(host[key.removesuffix("DATABASE") + "NODE_DSN"], value)
        # 核对部署方独立交付的公开登录与主体，业务验证不打开签发凭据。
        identity = parse_pair_fields(role_record(pair.parent / "issuer.env", 16384).decode())
        if identity.keys() != {"ONLYALPHA_ISSUER_LOGIN", "ONLYALPHA_ISSUER_SUBJECT"}:
            raise ValueError("签发身份登记必须仅含公开登录和主体")
        owner = identity["ONLYALPHA_ISSUER_LOGIN"]
        subject = identity["ONLYALPHA_ISSUER_SUBJECT"]
        if not re.fullmatch("[a-zA-Z0-9_]+", owner) or owner in ("onlyalpha", "postgres") or not subject:
            raise ValueError("配对签发身份不符")
        unique("PostgreSQL 登录", owner)
        identities[store] = hashlib.sha256((owner + "\0" + subject).encode()).hexdigest()
    if not identities or len(batches) != 1:
        raise ValueError("本次验证缺少同批配对")
    return identities


def source_files(root: Path) -> dict[str, str]:
    """核对验证源码中的文件路径、权限和原始字节。"""
    ignored = {".git", ".quality", "__pycache__", ".venv", "node_modules", "target", ".pytest_cache"}
    files = {}
    total = 0
    for directory, dirs, names in os.walk(root, followlinks=False):
        parent = Path(directory)
        if any((parent / name).is_symlink() for name in [*dirs, *names]):
            raise ValueError("冻结验证源码包含符号链接")
        dirs[:] = sorted(set(dirs) - ignored)
        for name in names:
            path = parent / name
            relative = path.relative_to(root).as_posix()
            if (
                relative == ".git"
                or relative.startswith("docs/superpowers/evidence/")
                or name.startswith(".env")
                or name.endswith((".log", ".pyc"))
            ):
                continue
            if not path.is_file():
                raise ValueError("冻结验证源码包含非普通文件")
            with path.open("rb") as stream:
                if name.startswith("._") and stream.read(4) == b"\x00\x05\x16\x07":
                    continue
                stream.seek(0)
                stat = os.fstat(stream.fileno())
                total += stat.st_size
                if total > 100_000_000 or len(files) >= 10_000:
                    raise ValueError("冻结验证源码超限")
                digest = hashlib.sha256(stream.read()).hexdigest()
            files[relative] = f"{stat.st_mode & 0o777:03o}:{digest}"
    if not files:
        raise ValueError("找不到冻结验证源码")
    return files


def verification_source_sha256(root: Path) -> str:
    files = source_files(root)
    encoded = json.dumps(files, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest()


ARTIFACTS = ("OnlyAlpha-A", "OnlyAlpha-B", "storage", "spot-probe.wasm")
CLT_SDK = Path("/Library/Developer/CommandLineTools/SDKs/MacOSX15.5.sdk")
SDK_RUBY_LINK = b"System/Library/Frameworks/Ruby.framework/Versions/2.6/Headers/ruby/ruby"


def check_sdk_selection():
    """固定观察对象。安装收据仅作定位，不能核准发行来源。"""
    if sys.platform != "darwin" or os.uname().machine != "arm64":
        raise ValueError("SDK 观察需要 Mac arm64")

    def read(*command):
        return subprocess.check_output(command, env={"LC_ALL": "C"}, timeout=15, text=True).strip()

    sdk = ("/usr/bin/xcrun", "--sdk", "macosx")
    selected = Path(read(*sdk, "--show-sdk-path"))
    version = read(*sdk, "--show-sdk-version")
    build = read(*sdk, "--show-sdk-build-version")
    link = CLT_SDK / os.fsdecode(SDK_RUBY_LINK)
    if selected.resolve(strict=True) != CLT_SDK:
        raise ValueError("SDK 真实根不符")
    verify_sdk_receipt(version, build, read("/usr/sbin/pkgutil", "--file-info", str(link)))
    return selected, tool_identity(selected.lstat())


def verify_sdk_receipt(version, build, receipt):
    if (version, build) != ("15.5", "24F74"):
        raise ValueError("当前选择的 SDK 与登记版本不一致")
    link = CLT_SDK / os.fsdecode(SDK_RUBY_LINK)
    for key, value in (("volume", "/"), ("path", str(link)), ("mode", "120755"),
                       ("pkgid", "com.apple.pkg.CLTools_SDK_macOS_NMOS"),
                       ("pkg-version", "16.4.0.0.1.1747106510")):
        if [line for line in receipt.splitlines() if line.startswith(key + ":")] != [f"{key}: {value}"]:
            raise ValueError("指定 SDK 链接的安装收据不符")


def tool_identity(info):
    return (info.st_dev, info.st_ino, info.st_mode, info.st_nlink,
            info.st_size, info.st_mtime_ns, info.st_ctime_ns)


@contextmanager
def sdk_link_parent(root):
    """按原始名称逐级打开，持有实际父目录直至整树复核结束。"""
    if not root.is_absolute() or root.resolve(strict=True) != root:
        raise ValueError("SDK 根不规范")
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open(root, flags)
    try:
        root_info = tool_identity(os.fstat(fd))
        components = SDK_RUBY_LINK.split(b"/")
        for part in components[:-1]:
            if os.fsdecode(part) not in os.listdir(fd):
                raise ValueError("SDK 目录名称不符")
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
            if os.fstat(fd).st_dev != root_info[0]:
                raise ValueError("SDK 目录跨设备")
        parent = tool_identity(os.fstat(fd))
        path = root / os.fsdecode(SDK_RUBY_LINK)
        name = components[-1]

        def verify():
            info = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if (os.fsdecode(name) not in os.listdir(fd) or not stat.S_ISLNK(info.st_mode)
                    or info.st_nlink != 1 or stat.S_IMODE(info.st_mode) != 0o755
                    or os.readlink(name, dir_fd=fd) != b"." or info.st_dev != root_info[0]
                    or tool_identity(root.lstat()) != root_info or tool_identity(os.fstat(fd)) != parent
                    or tool_identity(path.lstat()) != tool_identity(info)
                    or tool_identity(os.stat(name, dir_fd=fd)) != parent
                    or tool_identity(path.parent.lstat()) != parent or path.resolve(strict=True) != path.parent):
                raise ValueError("SDK 自引用链接或父目录不符")
            return tool_identity(info)

        original = verify()
        yield (original, parent)
        if verify() != original:
            raise ValueError("SDK 链接在核验期间被替换")
    finally:
        os.close(fd)


def observe_macos_sdk(inventory):
    """仅为独立复核者记录本机观察，不返回基线摘要。"""
    check_local_inputs(strict=True)
    check_verification_locks()
    check_tool_tree_encoding()
    selected = check_sdk_selection()
    with sdk_link_parent(CLT_SDK) as held:
        _encode_tool_tree(CLT_SDK, inventory, ruby_parent=held)
        if check_sdk_selection() != selected:
            raise ValueError("SDK 选择在读取期间改变")
    check_verification_locks()


def resolve_tool_link(base, relative, entries, links, leaf):
    """按各级目标原文展开，再与系统解析对照，不能先消去跨根的路径。"""
    active = set()

    def follow(link):
        if link in active or link == leaf:
            raise ValueError("工具树链接循环或借自引用中转")
        active.add(link)
        target = links[link]
        current = os.path.dirname(link)
        if target.startswith(b"/"):
            if not target.startswith(base + b"/"):
                raise ValueError("工具树绝对链接越根")
            current = b""
            target = target[len(base) + 1:]
        for part in target.split(b"/"):
            if not stat.S_ISDIR(entries[current][2]):
                raise ValueError("工具树链接中转对象不是目录")
            if part in (b"", b"."):
                continue
            if part == b"..":
                if not current:
                    raise ValueError("工具树链接越根")
                current = os.path.dirname(current)
                continue
            current = os.path.join(current, part)
            if current not in entries:
                raise ValueError("工具树链接缺失或别名不符")
            if current in links:
                current = follow(current)
        active.remove(link)
        if not current or link.startswith(current + b"/"):
            raise ValueError("工具树链接指向上级目录")
        return current

    actual = follow(relative)
    path = os.path.join(base, relative)
    if (os.fsencode(Path(os.fsdecode(path)).resolve(strict=True)) != os.path.join(base, actual)
            or tool_identity(os.stat(path)) != entries[actual]):
        raise ValueError("工具树链接目标身份不符")
    return actual


def tool_tree_sha256(root: Path, inventory):
    """通用树和 Rust sysroot 一律严格核验。单次离线复算不授予新构建权限。"""
    if root == CLT_SDK:
        observe_macos_sdk(inventory)
        raise ValueError("SDK 15.5 (24F74) 本机观察已记录，尚无独立核准的构建基线")
    return _encode_tool_tree(root, inventory)


def _encode_tool_tree(root, inventory, *, ruby_parent=None):
    """无授权语义的编码。自引用记录只供固定 SDK 结构对照，不跳过任何子项。"""
    if not root.is_absolute() or root.resolve(strict=True) != root or not root.is_dir():
        raise ValueError("工具根不是规范目录")

    def snapshot():
        entries = {b"": tool_identity(root.lstat())}
        links = {}
        pending = [b""]
        objects = {entries[b""][:2]}
        while pending:
            prefix = pending.pop()
            with os.scandir(os.path.join(base, prefix)) as children:
                for child in children:
                    path = os.path.join(prefix, child.name)
                    info = child.stat(follow_symlinks=False)
                    record = tool_identity(info)
                    if path in entries or record[:2] in objects or info.st_dev != entries[b""][0]:
                        raise ValueError("工具树出现重复对象、别名或不同文件系统")
                    if stat.S_ISDIR(info.st_mode):
                        pending.append(path)
                    elif info.st_nlink != 1 or not (stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode)):
                        raise ValueError("工具树包含硬链接或特殊对象")
                    elif stat.S_ISLNK(info.st_mode):
                        links[path] = os.readlink(child.path)
                    entries[path] = record
                    objects.add(record[:2])
        return entries, links

    base = os.fsencode(root)
    original, links = snapshot()
    leaf = None
    if ruby_parent is not None:
        leaf = SDK_RUBY_LINK
        if (links.get(leaf) != b"." or (original.get(leaf), original.get(os.path.dirname(leaf))) != ruby_parent
                or stat.S_IMODE(original[leaf][2]) != 0o755):
            raise ValueError("SDK 链接与原目录快照不符")
    digest = hashlib.sha256()
    children = {}
    for relative in sorted(original.keys() - {b""}):
        path = os.path.join(base, relative)
        expected = original[relative]
        mode = expected[2]
        content = hashlib.sha256()
        length = 0
        if stat.S_ISDIR(mode):
            kind = b"D"
            children.setdefault(os.path.dirname(relative), []).append(relative)
        elif stat.S_ISLNK(mode):
            kind = b"L"
            destination = links[relative]
            if relative != leaf:
                actual = resolve_tool_link(base, relative, original, links, leaf)
                if stat.S_ISDIR(original[actual][2]):
                    children.setdefault(os.path.dirname(relative), []).append(actual)
            content.update(destination)
            length = len(destination)
        else:
            kind = b"F"
            with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
                if tool_identity(os.fstat(stream.fileno())) != expected:
                    raise ValueError("工具文件已更换")
                for block in iter(lambda: stream.read(1024 * 1024), b""):
                    content.update(block)
                    length += len(block)
                if length != expected[4] or tool_identity(os.fstat(stream.fileno())) != expected:
                    raise ValueError("工具文件在读取时改变")
        record = (kind + struct.pack(">Q", len(relative)) + relative
                  + struct.pack(">HQ", mode & 0o7777, length) + content.digest())
        if inventory.write(record) != len(record):
            raise ValueError("工具目录清单写入不完整")
        digest.update(record)
    active, checked = set(), set()

    def check_directory(path):
        if path in active:
            raise ValueError("工具目录链接成环")
        if path not in checked:
            active.add(path)
            for child in children.get(path, ()):
                check_directory(child)
            active.remove(path)
            checked.add(path)

    check_directory(b"")
    if snapshot() != (original, links):
        raise ValueError("工具目录在核验期间改变")
    return digest.hexdigest()


def check_tool_tree_encoding():
    """SDK 核验前用独立字节预期检查编码和拒绝路径，不读取安装目录。"""
    def record(kind, path, mode, data):
        return (kind + len(path).to_bytes(8, "big") + path + mode.to_bytes(2, "big")
                + len(data).to_bytes(8, "big") + hashlib.sha256(data).digest())

    def reject(operation):
        try:
            operation()
        except (ValueError, OSError):
            return
        raise ValueError("工具树反例未拒绝")

    receipt = (f"volume: /\npath: {CLT_SDK / os.fsdecode(SDK_RUBY_LINK)}\nmode: 120755\n"
               "pkgid: com.apple.pkg.CLTools_SDK_macOS_NMOS\npkg-version: 16.4.0.0.1.1747106510")
    verify_sdk_receipt("15.5", "24F74", receipt)
    reject(lambda: verify_sdk_receipt("15.4", "24F74", receipt))
    reject(lambda: verify_sdk_receipt("15.5", "24F75", receipt))
    for old in ("macOS_NMOS", "1747106510", "Headers", "120755"):
        reject(lambda: verify_sdk_receipt("15.5", "24F74", receipt.replace(old, "other")))

    with tempfile.TemporaryDirectory(dir="/private/tmp") as temp:
        root = Path(temp) / "sdk"
        root.mkdir()
        leaf = root / os.fsdecode(SDK_RUBY_LINK)
        directory = root
        expected = b""
        for part in leaf.relative_to(root).parts[:-1]:
            directory /= part
            directory.mkdir()
            directory.chmod(0o700)
            expected += record(b"D", os.fsencode(directory.relative_to(root)), 0o700, b"")
        header = directory / "config.h"
        header.write_bytes(b"header")
        header.chmod(0o600)
        expected += record(b"F", os.fsencode(header.relative_to(root)), 0o600, b"header")

        def encode(stream):
            with sdk_link_parent(root) as held:
                return _encode_tool_tree(root, stream, ruby_parent=held)

        def verify(run, data):
            stream = io.BytesIO()
            if run(stream) != hashlib.sha256(data).hexdigest() or stream.getvalue() != data:
                raise ValueError("工具树记录或摘要与独立预期不符")

        verify(lambda out: tool_tree_sha256(root, out), expected)
        # 合成的外围安装收据不在已证闭包中。未知依赖及同名换件均不能沿用原件绑定。
        receipt_path = Path(temp) / "outside-receipt"
        receipt_path.write_bytes(b"5.8.5")
        approved = {header: (tool_identity(header.lstat()), file_sha256(header))}

        def compare_loaded(loaded):
            if not loaded or set(loaded) != approved.keys():
                raise ValueError("构建依赖范围未知或不一致")
            for path in loaded:
                if (tool_identity(path.lstat()), target_digest(path)) != approved[path]:
                    raise ValueError("构建依赖已被替换")

        compare_loaded([header])
        receipt_path.write_bytes(b"5.8.4")
        verify(lambda out: tool_tree_sha256(root, out), expected)
        compare_loaded([header])
        reject(lambda: compare_loaded(None))
        reject(lambda: compare_loaded([header, receipt_path]))
        replacement = Path(temp) / "replacement"
        replacement.write_bytes(b"header")
        replacement.chmod(0o600)
        replacement.replace(header)
        reject(lambda: compare_loaded([header]))
        reject(lambda: encode(io.BytesIO()))
        leaf.symlink_to(".")
        os.lchmod(leaf, 0o755)
        reject(lambda: tool_tree_sha256(root, io.BytesIO()))
        expected += record(b"L", SDK_RUBY_LINK, 0o755, b".")
        verify(encode, expected)
        header.write_bytes(b"other")
        if encode(io.BytesIO()) == hashlib.sha256(expected).hexdigest():
            raise ValueError("自引用所在目录的真实文件未计入摘要")
        os.lchmod(leaf, 0o754)
        reject(lambda: encode(io.BytesIO()))
        for target in ("./", "..", "ruby", "absent"):
            leaf.unlink()
            leaf.symlink_to(target)
            reject(lambda: encode(io.BytesIO()))
        leaf.unlink()
        changed_case = directory / "Ruby"
        changed_case.symlink_to(".")
        reject(lambda: encode(io.BytesIO()))
        changed_case.unlink()
        leaf.symlink_to(".")
        os.lchmod(leaf, 0o755)
        alias = directory / "alias"
        for target in (".", "ruby/config.h", "alias", "absent", "..", "../ruby/../ruby/ruby/config.h"):
            alias.symlink_to(target)
            reject(lambda: encode(io.BytesIO()))
            alias.unlink()
        outside = root / "alias"
        outside.symlink_to("../sdk/" + str(header.relative_to(root)))
        reject(lambda: encode(io.BytesIO()))
        outside.unlink()
        os.link(header, alias)
        reject(lambda: encode(io.BytesIO()))
        alias.unlink()
        os.mkfifo(alias)
        reject(lambda: encode(io.BytesIO()))
        alias.unlink()

        class Short(io.BytesIO):
            def write(self, data):
                return super().write(data[:-1])

        class Replace(io.BytesIO):
            def write(self, data):
                if data.startswith(b"L"):
                    leaf.unlink()
                    leaf.symlink_to(".")
                return super().write(data)

        reject(lambda: encode(Short()))
        reject(lambda: encode(Replace()))
        header.write_bytes(b"header")
        os.lchmod(leaf, 0o755)
        verify(encode, expected)

        def move_parent():
            with sdk_link_parent(root):
                directory.rename(directory.with_name("moved"))
                directory.mkdir()
                leaf.symlink_to(".")
                os.lchmod(leaf, 0o755)

        reject(move_parent)


def storage_artifacts(env):
    path = Path(env["ONLYALPHA_LINUX_RESEARCH_BIN_A"]).parent
    for slot in ("A", "B"):
        if (Path(env[PREFIX + "LINUX_RESEARCH_BIN_" + slot]) != path / f"OnlyAlpha-{slot}"
                or Path(env[PREFIX + "NATIVE_BUILD_PROOF_" + slot]) != path / f"handoff-{slot}.json"):
            raise ValueError("交接原件与映像不是同一批")
    if Path(env[MARKET_WASM]) != path / "spot-probe.wasm":
        raise ValueError("市场探针不属于本批工件")
    return path


HANDOFF_FILES = tuple(f"handoff-{slot}.{suffix}" for slot in "AB" for suffix in ("json", "closure"))


def check_handoff(approved, artifacts, originals=None):
    if {p.name for p in private_directory(approved).iterdir()} != set(HANDOFF_FILES):
        raise ValueError("本批核准目录有额外文件或缺少批准原件")
    for name in HANDOFF_FILES:
        original = role_record(approved / name, 8 * MIB)
        candidate = artifacts / name
        if ((originals is not None and originals[name] != original)
                or candidate.samefile(approved / name) or role_record(candidate, 8 * MIB) != original):
            raise ValueError("只读原件与本批交接不匹配")


def verify_linux_storage_runner(program, source_digest, purpose, env, expected_scope, descriptions):
    """实际执行只读核验，禁止在用例内建立或修补交接。"""
    check_handoff(approval_directory(program.build, env), storage_artifacts(env))
    return verify_storage_candidates(program, source_digest, purpose, env, expected_scope, descriptions)


def verify_storage_candidates(program, source_digest, purpose, env, expected_scope, descriptions=None, *, originals=None):
    artifacts = storage_artifacts(env)
    receipt = artifacts / "build-evidence.json"
    if receipt.resolve(strict=True) != receipt or receipt.stat().st_size > MIB:
        raise ValueError("缺少本批构建证据")
    record = json.loads(receipt.read_bytes())
    lock_digest = file_sha256(program.build.source / "Cargo.lock")
    if (record["source_sha256"] != source_digest or record["builder_image"] != LINUX_IMAGE
            or record["cargo_lock_sha256"] != lock_digest or set(record["artifacts"]) != set(ARTIFACTS)):
        raise ValueError("交接的源码、工具、锁文件或工件清单不符")
    actual = {name: target_digest(artifacts / name) for name in ARTIFACTS}
    if (actual != record["artifacts"] or actual["OnlyAlpha-A"] == actual["OnlyAlpha-B"]
            or actual["storage"] != program.identities[program.executable][-1]
            or actual["spot-probe.wasm"] != LINUX_INPUT_DIGESTS[PROBE]):
        raise ValueError("同批可执行程序或认证探针不符")
    if not verify_native_build_evidence(program.build, artifacts, LINUX_IMAGE, source_digest, lock_digest,
                                        record, purpose, env, expected_scope, descriptions=descriptions,
                                        originals=originals):
        raise ValueError("不能证明实际 ELF 与该用途的原生构建一致")
    return actual


def approval_directory(build, env):
    path = (Path(env[PREFIX + "SEMANTIC_STORE_ROOT"]).parents[2] / "approved"
            if build.container else Path("/run/onlyalpha-approved"))
    return private_directory(path)


def diagnostic_jobs(raw, purpose, env):
    if not isinstance(raw, str) or len(raw.encode()) > 4096:
        raise ValueError("诊断范围原文无效或过长")
    scope = json.loads(raw)
    if (not isinstance(scope, dict) or json.dumps(scope, ensure_ascii=False, sort_keys=True, separators=(",", ":")) != raw
            or set(scope) != {"version", "feature", "allocation", "purpose", "semantic_store_id", "actor", "kind", "jobs"}):
        raise ValueError("诊断范围不规范")
    batch = Path(env["ONLYALPHA_SEMANTIC_STORE_ROOT"]).parents[3].name
    store = env["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"]
    kind, roles = {"launch": ("RESEARCH", ("D", "A", "B", "C")),
                   "completion": ("BACKTEST", ("limit", "mismatch"))}[purpose]
    if (type(scope["version"]) is not int or scope["version"] != 1
            or scope["feature"] != f"worker-{purpose}-diagnostic"
            or not re.fullmatch(r"[A-Za-z0-9][a-zA-Z0-9._+-]{0,255}", batch)
            or scope["allocation"] != batch or scope["purpose"] != purpose or scope["kind"] != kind
            or scope["actor"] != "onlyalpha-storage-operator" or scope["semantic_store_id"] != store
            or not isinstance(scope["jobs"], list) or len(scope["jobs"]) != len(roles)):
        raise ValueError("诊断构建和预分配空间错配")
    ids = [store]
    for job, role in zip(scope["jobs"], roles):
        action = "COMPLETION_BYTES_65536" if kind == "BACKTEST" else (
            "ENOTDIR_FIRST_SLOT_1" if role == "B" else "NORMAL")
        if (not isinstance(job, dict) or set(job) != {"role", "command_id", "preparation_command_id", "action"}
                or job["role"] != role or job["action"] != action):
            raise ValueError("诊断角色、顺序或动作不符")
        ids.extend((job["command_id"], job["preparation_command_id"]))
    if any(not isinstance(i, str) or not re.fullmatch(UUID4_TEXT, i) for i in ids):
        raise ValueError("预分配身份必须为规范 UUID4")
    ids.extend(derived_run(kind, job["command_id"]) for job in scope["jobs"])
    if len(set(ids)) != len(ids):
        raise ValueError("分配身份缺失、重复或不规范")
    return scope["jobs"]


def graph_command(feature):
    args = ["cargo", "tree", "--locked", "--offline", "--target", "aarch64-unknown-linux-musl", "-p", "onlyalpha"]
    if feature:
        if feature not in ("worker-launch-diagnostic", "worker-completion-diagnostic"):
            raise ValueError("未登记的诊断构建特性")
        args += ["--features", feature, "--prefix", "none", "--edges", "normal,build", "--format", "{p}|{f}"]
    return args


@lru_cache(maxsize=3)
def expected_graph(source_digest, feature):
    """同一冻结源码和构建参数只解析一次。每次都与工件目录的实际原文比较。"""
    args = graph_command(feature)
    local_root = re.escape(b"(" + os.fsencode(ROOT)) + rb"(?=[/)])"
    graph = re.sub(local_root, b"(/source", inspect_output(args))
    if not graph or (not feature and b"-diagnostic" in graph):
        raise ValueError("默认构建依赖图异常")
    return graph


def check_post_link(path, label):
    """只读 ELF64 节表和关联边界。完整文件的摘要独立在实际容器内核对。"""
    if path.is_symlink() or not path.is_file() or label not in ("A", "B"):
        return False
    with path.open("rb") as elf:
        size = os.fstat(elf.fileno()).st_size

        def read(offset, length):
            if offset + length > size:
                raise ValueError("ELF 原件截断")
            elf.seek(offset)
            data = elf.read(length)
            if len(data) != length:
                raise ValueError("无法完整读取 ELF 节表")
            return data

        header = read(0, 64)
        offset, = struct.unpack_from("<Q", header, 40)
        entry, count, names = struct.unpack_from("<HHH", header, 58)
        if (header[:7] != b"\x7fELF\x02\x01\x01" or header[18:20] != b"\xb7\x00"
                or size > 256 * 1024 * 1024 or entry != 64 or offset < 64 or not 0 < names < count):
            return False
        sections = list(struct.iter_unpack("<IIQQQQIIQQ", read(offset, count * entry)))
        names_header = sections[names]
        if (names_header[1] != 3 or names_header[5] == 0 or names_header[4] + names_header[5] > size
                or read(names_header[4], 1) != b"\0" or read(names_header[4] + names_header[5] - 1, 1) != b"\0"):
            return False
        found = False
        for name, kind, _, _, start, length, link, _, _, stride in sections:
            if name >= names_header[5]:
                return False
            is_table = read(names_header[4] + name, min(8, names_header[5] - name)) == b".symtab\0"
            if is_table != (kind == 2):
                return False
            if not is_table:
                continue
            if (found or length < 48 or length % 24 or stride != 24 or start + length > size
                    or read(start, 24) != bytes(24) or link == names or not 0 < link < count):
                return False
            strings = sections[link]
            if (strings[1] != 3 or strings[5] < 2 or read(strings[4], 1) != b"\0"
                    or read(strings[4] + strings[5] - 1, 1) != b"\0"):
                return False
            # 每次只读一块符号项。符号名必须属于该表，且至少有一个非空名称。
            chunk = 4096 * stride
            for offset in range(0, length, chunk):
                block = read(start + offset, min(chunk, length - offset))
                for (index,) in struct.iter_unpack("<I20x", block):
                    if index >= strings[5]:
                        return False
                    if not found and index and read(strings[4] + index, 1) != b"\0":
                        found = True
            if not found:
                return False
        return found == (label == "A")


def runtime_mounts(artifacts, *slots):
    """描述、签发和业务执行都会从固定路径运行同批现货探针。"""
    if slots not in (("A",), ("B",), ("A", "B")):
        raise ValueError("未登记的 Runtime 映像组合")
    probe = artifacts / "spot-probe.wasm"
    target_digest(probe, LINUX_INPUT_DIGESTS[PROBE])
    mounts = linux_mount(probe, LINUX_INPUTS[PROBE])
    for slot in slots:
        binary = artifacts / f"OnlyAlpha-{slot}"
        mounts += linux_mount(binary, "/artifacts/" + binary.name)
    return mounts


def describe_native(build, artifacts, slot):
    name = "OnlyAlpha-" + slot
    if build.container:
        command = [*linux_container(), *runtime_mounts(artifacts, slot),
                   "--entrypoint", "/artifacts/" + name, LINUX_IMAGE]
    else:
        command = [str(artifacts / name)]
    descriptor = json.loads(inspect_output([*command, "--describe-native-runtime"], timeout=60))
    probe = descriptor["tested_core"]["probe"]
    if (probe != descriptor["catalog"]["installed_probe"]
            or [entry["capability"] for entry in probe["executions"]] != [
                {"kind": "RESEARCH", "contract": "onlyalpha.research.time-series-execution/1"},
                {"kind": "BACKTEST", "contract": "onlyalpha.backtest.spot-next-open-execution/2"}]):
        raise ValueError("实际加载的双探针与当前交易契约不符")
    return descriptor


def paired_description(build, artifacts, slot, descriptions, binding):
    """仅在当前配对内复用离线探针输出。部署授权、实际加载和作业状态仍各自核验。"""
    binary = artifacts / f"OnlyAlpha-{slot}"
    probe = artifacts / "spot-probe.wasm"

    def identity():
        return (binding, build.container, artifacts, tool_identity(binary.lstat()), tool_identity(probe.lstat()))

    before = identity()
    if slot in descriptions:
        previous, descriptor = descriptions[slot]
        if previous != before:
            raise ValueError("同一配对的映像、探针或构建绑定已改变")
        return descriptor
    descriptor = describe_native(build, artifacts, slot)
    if identity() != before:
        raise ValueError("读取运行描述期间工件已改变")
    descriptions[slot] = before, descriptor
    return descriptor


def compact_json(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()


def native_handoff(raw):
    """与 Backend 的 parse_line 一致，拒绝重复字段和非规范原文。"""
    value = json.loads(raw)
    if compact_json(value) + b"\n" != raw:
        raise ValueError("原生交接不是规范的单行原文")
    return value


def verify_native_build_evidence(
    build, artifacts: Path, image: str, source_digest: str, lock_digest: str, receipt: dict,
    purpose=None, env=None, expected_scope=None, *, allocation=None, descriptions=None, originals=None,
) -> bool:
    def evidence(name: str) -> bytes:
        path = artifacts / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size > 8 * 1024 * 1024:
            raise ValueError("Linux 构建证据的路径或大小无效")
        return path.read_bytes()

    snapshot = json.loads(evidence("source-snapshot.json"))
    snapshot_bytes = compact_json(snapshot["files"])
    if (set(snapshot) != {"id", "files", "exclusions"} or snapshot["files"] != build.manifest
            or snapshot["id"] != source_digest
            or hashlib.sha256(snapshot_bytes).hexdigest() != source_digest
            or hashlib.sha256(evidence("cargo-lock.txt")).hexdigest() != lock_digest):
        return False
    graph = evidence("cargo-closure.txt")
    compiler = evidence("rustc-version.txt")
    feature = f"worker-{purpose}-diagnostic" if purpose in ("completion", "launch") else None
    # 固定镜像内 rustc -vV 的完整原件，不能只核对闭包里自报的编译器版本。
    if (bool(feature) != (expected_scope is not None) or not compiler
            or hashlib.sha256(compiler).hexdigest() !=
                "400bbffa76b9d6319991c5e4b0732abe292a45eaea24b5b9dbb9476bb9c54595"
            or graph != expected_graph(source_digest, feature)):
        return False
    target = "aarch64-unknown-linux-musl"
    first, metadata = compiler.decode().split("\n", 1)
    parts = [line.split(": ", 1) for line in metadata.splitlines()]
    compiler_fields = dict(parts)
    commit = compiler_fields["commit-hash"]
    release = compiler_fields["release"]
    if (len(parts) != len(compiler_fields) or not re.fullmatch("[a-f0-9]{40}", commit)
            or compiler_fields["host"] != target or compiler_fields["binary"] != "rustc"
            or not first.startswith(f"rustc {release} ({commit[:9]} ")):
        return False
    toolchain = f"rustc-{release}-{commit[:9]}-musl"
    revision = inspect_output(["git", "rev-parse", "HEAD"], text=True).strip()
    original = None
    checked = {}
    for label, post_link in (("A", "none"), ("B", "strip--strip-all")):
        name = f"OnlyAlpha-{label}"
        if not check_post_link(artifacts / name, label):
            return False
        raw_handoff = evidence(f"handoff-{label}.json")
        handoff = native_handoff(raw_handoff)
        closure = evidence(f"handoff-{label}.closure")
        binary = artifacts / name
        source = handoff["source"]
        artifact = handoff["image"]
        fields = [line.split("=", 1) for line in closure.decode().splitlines()]
        if not closure.endswith(b"\n") or b"\r" in closure or len(fields) != 11 + int(bool(feature)):
            return False
        profile = "release"
        extra = {}
        arguments = ""
        if feature:
            raw = dict(fields)["diagnostic_scope"]
            if raw != expected_scope:
                return False
            diagnostic_jobs(raw, purpose, env if env is not None else allocation)
            extra["diagnostic_scope"] = raw
            profile = f"diag-{purpose}-v1-{hashlib.sha256(raw.encode()).hexdigest()}"
            arguments = f" --features {feature}"
        if label == "A":
            original = fields
        elif fields != [[key, post_link if key == "post_link" else value] for key, value in original]:
            return False
        if dict(fields) != {
            "image": image, "repository": "OnlyAlpha", "source_snapshot": source_digest,
            "source_revision": revision, "cargo_lock": lock_digest,
            "cargo_target_graph": hashlib.sha256(graph).hexdigest(),
            "rustc_metadata": hashlib.sha256(compiler).hexdigest(), "target": target,
            "toolchain": toolchain, "post_link": post_link, **extra,
            "cargo_arguments": f"rustc --locked --offline --target {target} --release -p onlyalpha{arguments} --bin OnlyAlpha -- -C strip=none",
        }:
            return False
        suffix = "none" if label == "A" else "symbols"
        if (handoff["schema_version"] != 2 or handoff["contract"] != "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V2"
                or source["toolchain"] != toolchain or source["build_profile"] != f"{profile}-strip-{suffix}"
                or source["repository"] != "OnlyAlpha" or source["revision"] != revision
                or source["source_sha256"] != source_digest or source["cargo_lock_sha256"] != lock_digest
                or source["closure_sha256"] != hashlib.sha256(closure).hexdigest()
                or artifact["artifact_sha256"] != receipt["artifacts"][name]
                or artifact["artifact_size"] != binary.stat().st_size or artifact["target"] != target):
            return False
        # 闭包、用途、目标或来源不符时，不为该映像启动描述进程。
        if descriptions is None:
            descriptor = describe_native(build, artifacts, label)
        else:
            # verify_linux_storage_runner 每次先重新读取四件文件并逐件核对实际摘要。
            binding = (source_digest, revision, image, lock_digest, purpose, expected_scope,
                       receipt["artifacts"][name], receipt["artifacts"]["spot-probe.wasm"])
            descriptor = paired_description(build, artifacts, label, descriptions, binding)
        generation = "ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION" + ("" if label == "A" else "_B")
        if (target_digest(binary) != receipt["artifacts"][name]
                or compact_json(descriptor["build_handoff"]) + b"\n" != raw_handoff
                or (env is not None and descriptor["runtime_generation_fingerprint"] != env[generation])):
            return False
        checked[f"handoff-{label}.json"] = raw_handoff
        checked[f"handoff-{label}.closure"] = closure
    if originals is not None:
        originals.update(checked)
    return True


def native_build_inputs(fields, slot):
    """先固定闭包，再向这一次 rustc 投递对应身份。A、B 的 Cargo 参数相同。"""
    post, suffix = {"A": ("none", "none"), "B": ("strip--strip-all", "symbols")}[slot]
    values = dict(fields, post_link=post)
    if any(not value or any(c in value for c in "\r\n\0") for value in values.values()):
        raise ValueError("原生构建闭包包含空字段或分隔符")
    raw = "".join(f"{k}={v}\n" for k, v in values.items()).encode()
    profile = "release"
    bindings = {
        "REPOSITORY": fields["repository"], "REVISION": fields["source_revision"],
        "SOURCE_SHA256": fields["source_snapshot"], "LOCK_SHA256": fields["cargo_lock"],
        "TOOLCHAIN": fields["toolchain"], "CLOSURE_SHA256": hashlib.sha256(raw).hexdigest(),
    }
    if "diagnostic_scope" in fields:
        scope = fields["diagnostic_scope"]
        purpose = json.loads(scope)["purpose"]
        bindings["DIAGNOSTIC_SCOPE"] = scope
        profile = f"diag-{purpose}-v1-{hashlib.sha256(scope.encode()).hexdigest()}"
    bindings["PROFILE"] = f"{profile}-strip-{suffix}"
    return raw, {"ONLYALPHA_NATIVE_BUILD_" + key: value for key, value in bindings.items()}


def prepare_native_candidates(destination, *, purpose=None, scope=None, allocation=None):
    """只准备无登录候选。隔离测试原件由配对准备步骤单独交付。"""
    check_local_inputs(linux=True)
    feature = None
    if purpose is not None:
        if (purpose not in ("launch", "completion") or allocation is None
                or set(allocation) != {PREFIX + "SEMANTIC_STORE_ROOT", PREFIX + "POSTGRES_SEMANTIC_STORE_ID"}):
            raise ValueError("诊断候选须先固定无登录的配对身份")
        diagnostic_jobs(scope, purpose, allocation)
        feature = f"worker-{purpose}-diagnostic"
    elif scope is not None or allocation is not None:
        raise ValueError("默认构建拒绝诊断范围")
    if (not destination.is_absolute() or destination.parent.resolve(strict=True) != destination.parent
            or "approved" in destination.parts
            or destination.is_relative_to(ROOT) or destination.is_relative_to(Path.home() / ".config")):
        raise ValueError("候选需在源码与授权配置之外的独立新目录准备")
    destination.mkdir(mode=0o700)
    artifacts = destination / "artifacts"
    artifacts.mkdir(mode=0o700)

    def record(name, data):
        path = artifacts / name
        with path.open("xb") as stream:
            stream.write(data)
        path.chmod(0o400)

    def copy(source, name, mode):
        path = artifacts / name
        digest = target_digest(source)
        with source.open("rb") as src, path.open("xb") as dst:
            shutil.copyfileobj(src, dst)
        path.chmod(mode)
        target_digest(path, digest)

    with linux_build() as build:
        source = verification_source_sha256(build.source)
        revision = inspect_output(["git", "rev-parse", "HEAD"], text=True).strip()
        lock = (build.source / "Cargo.lock").read_bytes()
        compiler = build.capture(["rustc", "-vV"])
        graph = build.capture(graph_command(feature))
        if not build.container:
            graph = graph.replace(b"(" + os.fsencode(build.source), b"(/source")
        if graph != expected_graph(source, feature):
            raise ValueError("冻结源码与工作树的依赖图不一致")
        record("source-snapshot.json", compact_json({"id": source, "files": build.manifest, "exclusions": []}))
        record("cargo-lock.txt", lock)
        record("cargo-closure.txt", graph)
        record("rustc-version.txt", compiler)
        probe = Path(LINUX_INPUTS[PROBE])
        if build.container:
            probe = Path.home() / ".config/onlyalpha/dev-33" / probe.relative_to("/")
        target_digest(probe, LINUX_INPUT_DIGESTS[PROBE])
        copy(probe, "spot-probe.wasm", 0o400)
        program = build.backend("storage")
        copy(program.files[program.executable], "storage", 0o500)
        target = "aarch64-unknown-linux-musl"
        args = ["rustc", "--locked", "--offline", "--target", target, "--release", "-p", "onlyalpha"]
        if feature:
            args += ["--features", feature]
        args += ["--bin", "OnlyAlpha", "--", "-C", "strip=none"]
        fields = dict(image=LINUX_IMAGE, repository="OnlyAlpha", source_snapshot=source,
                      source_revision=revision, cargo_lock=hashlib.sha256(lock).hexdigest(),
                      cargo_target_graph=hashlib.sha256(graph).hexdigest(),
                      rustc_metadata=hashlib.sha256(compiler).hexdigest(), target=target,
                      toolchain="rustc-1.99.1-58cf8f9c3-musl", cargo_arguments=" ".join(args))
        if feature:
            fields["diagnostic_scope"] = scope
        print("候选来源", source, "用途", purpose or "default", flush=True)
        executable = build.target / target / "release/OnlyAlpha"
        for slot in "AB":
            closure, bindings = native_build_inputs(fields, slot)
            record(f"handoff-{slot}.closure", closure)
            build.capture(["env", *(f"{k}={v}" for k, v in bindings.items()), "cargo", *args])
            original = build.artifact(executable)
            if not check_post_link(original, "A"):
                raise ValueError("编译产物缺少原符号表")
            if slot == "B":
                raw = destination / "OnlyAlpha-B.unstripped"
                shutil.copyfile(original, raw)
                raw.chmod(0o400)
                target_digest(raw, target_digest(original))
                with tempfile.TemporaryDirectory(dir=build.output) as temp:
                    stripped = build.target / Path(temp).name / "OnlyAlpha-B"
                    build.capture(["strip", "--strip-all", "-o", str(stripped), str(executable)])
                    copy(build.artifact(stripped), "OnlyAlpha-B", 0o500)
            else:
                copy(original, "OnlyAlpha-A", 0o500)
            descriptor = describe_native(build, artifacts, slot)
            record(f"handoff-{slot}.json", compact_json(descriptor["build_handoff"]) + b"\n")
            print(slot, descriptor["build_handoff"], descriptor["runtime_generation_fingerprint"], flush=True)
        receipt = {"source_sha256": source, "builder_image": LINUX_IMAGE, "cargo_lock_sha256": fields["cargo_lock"],
                   "artifacts": {name: target_digest(artifacts / name) for name in ARTIFACTS}}
        program.verify()
        build.verify()
        if (receipt["artifacts"]["OnlyAlpha-A"] == receipt["artifacts"]["OnlyAlpha-B"]
                or not verify_native_build_evidence(build, artifacts, LINUX_IMAGE, source, fields["cargo_lock"],
                                                    receipt, purpose, expected_scope=scope, allocation=allocation)):
            raise ValueError("两个原生候选未通过独立读回")
        record("build-evidence.json", compact_json(receipt) + b"\n")
        print("候选已生成，尚未交付测试空间", artifacts, flush=True)


# 数据库连接仅能由另行获准的 Linux 角色建立。旧常驻监听器不再是测试入口。


SECOND = 1_000_000_000
MIB = 1 << 20


def monitor_ns():
    # Python 3.9 on macOS offsets monotonic_ns() by each process's start time.
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC)


@dataclass(frozen=True)
class MemorySample:
    ns: int
    pressure: int
    swap_hundredths: int
    page_bytes: int
    swapins: int
    swapouts: int

    @classmethod
    def parse(cls, ns, sysctl, stats):
        # sysctl 以 MiB 保留两位小数。使用整数比较，避免临界值的浮点舍入。
        status = re.fullmatch(
            r"([0-9]+)\ntotal = \d+\.\d{2}M\s+used = (\d+)\.(\d{2})M\s+"
            r"free = \d+\.\d{2}M(?:[ \t]+\(encrypted\))?\s*", sysctl.strip(),
        )
        page = re.fullmatch(r"Mach Virtual Memory Statistics: \(page size of (\d+) bytes\)",
                            stats.partition("\n")[0].strip())
        counters = re.findall(r"^Swap(ins|outs):[ \t]+(\d+)\.[ \t]*$", stats, re.MULTILINE)
        values = dict(counters)
        if not status or not page or len(counters) != 2 or set(values) != {"ins", "outs"}:
            raise ValueError("无法核实内存压力、换页量或单位")
        return cls(ns, int(status[1]), int(status[2]) * 100 + int(status[3]), int(page[1]),
                   int(values["ins"]), int(values["outs"]))

    @classmethod
    def read(cls):
        start = monitor_ns()

        def measure(*args):
            left = SECOND - (monitor_ns() - start)
            if left <= 0:
                raise TimeoutError("内存采样超时")
            return subprocess.check_output(args, text=True, env={"LC_ALL": "C"},
                                           timeout=left / SECOND, stderr=subprocess.DEVNULL)

        info = measure("/usr/sbin/sysctl", "-n", "kern.memorystatus_vm_pressure_level", "vm.swapusage")
        pages = measure("/usr/bin/vm_stat")
        end = monitor_ns()
        if not 0 < end - start <= SECOND:
            raise TimeoutError("内存采样时间异常")
        return cls.parse(end, info, pages)

    def exchanged(self, earlier):
        return (self.swapins - earlier.swapins + self.swapouts - earlier.swapouts) * self.page_bytes


class MemoryWindow:
    """定时点和补样共用一条时间线。停止原因只记首次，后续正常样本不能恢复许可。"""

    def __init__(self):
        self.samples = deque()
        self.anchor = None
        self.stopped = None

    def stop(self, reason):
        if not self.stopped:
            self.stopped = reason
        raise ValueError(self.stopped)

    def record(self, sample, *, periodic):
        if self.stopped:
            self.stop(self.stopped)
        if sample.pressure not in (1, 2):
            self.stop("危急或未知的内存压力")
        if sample.page_bytes not in (4096, 16384) or min(
                sample.ns, sample.swapins, sample.swapouts, sample.swap_hundredths) < 0:
            self.stop("内存计数或页面单位异常")
        if self.samples:
            last = self.samples[-1]
            if (not 0 < sample.ns - last.ns <= 2 * SECOND or sample.page_bytes != last.page_bytes
                    or sample.swapins < last.swapins or sample.swapouts < last.swapouts):
                self.stop("采样失联、时钟或计数器异常")
            if (sample.exchanged(last) >= 128 * MIB
                    or sample.exchanged(self.anchor) >= 128 * MIB):
                self.stop("单个定时区间换页达到 128 MiB")
        elif not periodic:
            self.stop("缺少首个定时样本")
        self.samples.append(sample)
        cutoff = sample.ns - 5 * SECOND
        while len(self.samples) > 1 and self.samples[1].ns <= cutoff:
            self.samples.popleft()
        first = self.samples[0]
        elapsed = sample.ns - first.ns
        if elapsed >= 5 * SECOND:
            if sample.swap_hundredths - first.swap_hundredths >= 6400:
                self.stop("窗口内 Swap 净增达到 64 MiB")
            if sample.exchanged(first) * SECOND >= 32 * MIB * elapsed:
                self.stop("窗口平均换页达到 32 MiB/s")
        if periodic:
            self.anchor = sample
        return {
            "duration_ns": elapsed, "net_mib": (sample.swap_hundredths - first.swap_hundredths) / 100,
            "in_mib": (sample.swapins - first.swapins) * sample.page_bytes / MIB,
            "out_mib": (sample.swapouts - first.swapouts) * sample.page_bytes / MIB,
            "exchange_mib_s": sample.exchanged(first) * SECOND / (elapsed * MIB) if elapsed else 0,
        }

    def jobs(self, category):
        if self.stopped:
            self.stop(self.stopped)
        if not self.samples or self.samples[-1].ns - self.samples[0].ns < 5 * SECOND:
            raise ValueError("连续采样尚未满 5 秒")
        warning = any(s.pressure == 2 for s in self.samples)
        if category == "performance" and warning:
            self.stop("性能组遇到内存警告")
        if category not in ("build", "functional", "performance"):
            self.stop("未登记的验证类型")
        return 2 if category == "build" and not warning else 1


def monitor_line(channel, end, limit):
    """一帧共用绝对期限。截断、超长和慢速分片均不能延长监督心跳。"""
    line = bytearray()
    while len(line) < limit:
        left = end - monitor_ns()
        if left <= 0:
            raise TimeoutError("采样控制帧超时")
        channel.settimeout(left / SECOND)
        chunk = channel.recv(limit - len(line), socket.MSG_PEEK)
        if not chunk:
            raise EOFError("采样控制端断开或帧被截断")
        prefix, newline, _ = chunk.partition(b"\n")
        line.extend(channel.recv(len(prefix) + len(newline)))
        if line.endswith(b"\n"):
            if monitor_ns() > end:
                raise TimeoutError("采样控制帧超时")
            channel.settimeout(2)
            return bytes(line[:-1])
    raise ValueError("采样控制帧超长")


def _sample_watch(fd, category, controlled=False):
    """采样与外层看护分开。控制端关闭时只通知本次登记的独立命令组。"""
    channel = socket.socket(fileno=fd)
    leader = None
    dispatched = False
    exits = select.kqueue()
    window = MemoryWindow()
    deadline = monitor_ns()
    sample = None
    channel.settimeout(2)
    try:
        while True:
            sample = None
            delay = max(0, (deadline - monitor_ns()) / SECOND)
            raw = b"tick"
            if delay and select.select([channel], [], [], delay)[0]:
                raw = monitor_line(channel, monitor_ns() + 2 * SECOND, 96)
                if raw == b"dispatch":
                    if dispatched:
                        raise ValueError("重复派发验证命令")
                    window.jobs(category)
                    dispatched = True
                elif raw == b"exit":
                    events = exits.control(None, 1, 0)
                    if (leader is None or len(events) != 1 or events[0].ident != leader
                            or events[0].flags & select.KQ_EV_ERROR or not events[0].fflags & select.KQ_NOTE_EXIT):
                        raise ValueError("采样退出缺少原命令组长退出通知")
                    leader = None
                elif not re.fullmatch(rb"started [1-9][0-9]{0,9}", raw):
                    raise ValueError("采样阶段不符")
            if raw.startswith(b"started "):
                pid = int(raw[8:])
                if not dispatched or leader is not None or not 1 < pid < (1 << 31):
                    raise ValueError("命令组身份不符")
                event = select.kevent(pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD,
                                      fflags=select.KQ_NOTE_EXIT)
                exits.control([event], 0, 0)
                if os.getpgid(pid) != pid or exits.control(None, 1, 0):
                    raise ValueError("命令组身份不符")
                leader = pid
                channel.sendall(f'{{"bound":{pid}}}\n'.encode())
                continue
            sample_start = monitor_ns()
            sample = MemorySample.read()
            metrics = window.record(sample, periodic=raw == b"tick")
            if category == "performance" and sample.pressure == 2:
                window.stop("性能组遇到内存警告")
            if raw == b"tick":
                deadline += SECOND
            ready = metrics["duration_ns"] >= 5 * SECOND
            selected = window.jobs(category) if ready else None
            report = dict(stage=raw.decode(), sample=vars(sample), jobs=selected, **metrics)
            if controlled:
                report["sample_cost_ns"] = sample.ns - sample_start
            channel.sendall(json.dumps(report, separators=(",", ":")).encode() + b"\n")
            if raw == b"exit":
                return
    except BaseException as error:
        reason = window.stopped or type(error).__name__
        try:
            row = {"stop": reason, "sample": vars(sample) if sample else None}
            channel.sendall(json.dumps(row).encode() + b"\n")
        except OSError:
            pass
        if (not controlled and leader is not None and isinstance(error, (EOFError, BrokenPipeError, ConnectionResetError))
                and not exits.control(None, 1, 0)):
            try:
                if os.getpgid(leader) == leader and not exits.control(None, 1, 0):
                    os.killpg(leader, signal.SIGINT)
            except ProcessLookupError:
                pass
        raise SystemExit(1)
    finally:
        exits.close()
        channel.close()


def start_monitored(command, settings, stdout, stderr, gate, link=None):
    # 原进程就地 exec，监督者确认进程组之前不得执行命令。父端提前退出时读取 EOF。
    starter = (
        "import os,sys,socket; gate=socket.socket(fileno=int(sys.argv[1])); "
        "gate.settimeout(2); permit=gate.recv(1); gate.close(); "
        "os.set_inheritable(int(sys.argv[2]),True) if sys.argv[2]!='-' else None; "
        "os.execvp(sys.argv[3],sys.argv[3:]) if permit==b'1' else sys.exit(125)"
    )
    return subprocess.Popen(
        [sys.executable, "-I", "-S", "-B", "-c", starter, str(gate.fileno()),
         str(link.fileno()) if link else "-", *command],
        cwd=ROOT, env=settings, start_new_session=True,
        pass_fds=(gate.fileno(), link.fileno()) if link else (gate.fileno(),),
        stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
    )


def require_group_exit(task, *, interrupted_until=None):
    if task.returncode is None:
        raise ValueError("命令尚未回收")
    # 组长先退出时，Cargo 及其编译子进程可能还在收尾。只查存在性，绝不再次发中断。
    while True:
        try:
            os.killpg(task.pid, 0)
        except ProcessLookupError:
            return
        if interrupted_until is None:
            raise ValueError("命令组仍有未收尾进程")
        remaining = interrupted_until - monitor_ns()
        if remaining <= 0:
            raise TimeoutError("中断后命令组仍有未收尾进程")
        select.select([], [], [], min(0.05, remaining / SECOND))


def interrupt_local_group(task):
    # 仅用于已决定失败的独立命令。组长和组员共用原来的 10 秒中断预算。
    deadline = monitor_ns() + 10 * SECOND
    if task.poll() is None:
        try:
            os.killpg(task.pid, signal.SIGINT)
        except ProcessLookupError:
            pass
        task.wait(timeout=max(0, deadline - monitor_ns()) / SECOND)
    require_group_exit(task, interrupted_until=deadline)


def supervised_local(command, *, category, evidence, env, source, controlled=None, readiness=False, tree=False):
    """由持双锁的编排进程调用。仅管理独立本机命令，不持有 Worker 的业务许可。"""
    check_verification_locks()
    if verification_source_sha256(ROOT) != source or evidence.resolve().is_relative_to(ROOT):
        raise ValueError("验证源码或证据目录不符")
    if category not in ("build", "functional", "performance"):
        raise ValueError("无效任务类别")
    if any(a == "--jobs" or a.startswith(("-j", "--jobs=")) for a in command):
        raise ValueError("不允许覆盖验证并发")
    if (readiness or tree) and (not controlled or category != "functional" or readiness and tree):
        raise ValueError("就绪检查需要双锁和独立功能验证")
    evidence.mkdir(mode=0o700)
    parent, child = socket.socketpair()
    starter = ("from _backend_checks import _sample_watch; import sys; "
               "_sample_watch(int(sys.argv[1]), sys.argv[2], sys.argv[3]=='1')")
    supervisors = StopSupervisors(controlled, evidence, readiness, tree) if controlled else None
    broker, client = socket.socketpair() if controlled else (None, None)
    task = None
    parent.settimeout(2)
    with parent, child, (evidence / "memory.jsonl").open("x", buffering=1) as timeline, \
            (evidence / "stdout").open("xb") as stdout, (evidence / "stderr").open("xb") as stderr:
        watcher = subprocess.Popen(
            [sys.executable, "-B", "-c", starter, str(child.fileno()), category, str(int(bool(controlled)))],
            cwd=ROOT / "scripts", env={"LC_ALL": "C"}, pass_fds=(child.fileno(),),
            start_new_session=True,
        )
        child.close()
        last = monitor_ns()
        observed = MemoryWindow()

        def log(**row):
            timeline.write(json.dumps({"time": monitor_ns(), **row}, ensure_ascii=False) + "\n")

        def receive(expected="tick"):
            nonlocal last
            end = last + 2 * SECOND
            if readiness and supervisors.end:
                end = min(end, supervisors.end)
            raw = monitor_line(parent, end, 4096)
            now = monitor_ns()
            if not 0 <= now - last <= 2 * SECOND or readiness and now >= end:
                raise TimeoutError("采样失联或心跳超时")
            last = now
            row = json.loads(raw)
            if not isinstance(row, dict):
                raise ValueError("采样响应无效")
            log(**row)
            if "stop" in row:
                raise ValueError(row["stop"])
            if expected == "bound" and raw == f'{{"bound":{task.pid}}}'.encode():
                return row
            stage = row.get("stage")
            if stage not in ("tick", expected) or stage == "bound":
                raise ValueError("收到错序的采样响应")
            sample = MemorySample(**row["sample"])
            if any(type(v) is not int for v in vars(sample).values()) or not 0 <= now - sample.ns < 2 * SECOND:
                raise TimeoutError("采样心跳已过期")
            metrics = observed.record(sample, periodic=stage == "tick")
            if category == "performance" and sample.pressure == 2:
                observed.stop("性能组遇到内存警告")
            jobs = observed.jobs(category) if metrics["duration_ns"] >= 5 * SECOND else None
            actual = dict(stage=stage, sample=vars(sample), jobs=jobs, **metrics)
            if controlled:
                duration = row["sample_cost_ns"]
                if type(duration) is not int or not 0 < duration <= SECOND:
                    raise ValueError("监控耗时异常")
                actual["sample_cost_ns"] = duration
            if raw != json.dumps(actual, separators=(",", ":")).encode():
                raise ValueError("采样响应与原始计数或并发选择不符")
            if controlled and stage == "tick":
                supervisors.publish(sample)
            return row

        def boundary(stage):
            parent.sendall(stage.encode() + b"\n")
            while True:
                row = receive(stage)
                if row["stage"] == stage:
                    return row["jobs"]

        try:
            log(source=source, category=category, system=sys.platform, arch=os.uname().machine,
                parent=os.getpid(), monitor=watcher.pid)
            while receive()["jobs"] is None:
                pass
            check_verification_locks()
            jobs = boundary("dispatch")
            if jobs not in (1, 2) or (jobs == 2 and category != "build"):
                raise ValueError("编译作业上限不符")
            settings = dict(env, CARGO_BUILD_JOBS=str(jobs), RUST_TEST_THREADS="1")
            grant, gate = socket.socketpair()
            with grant, gate:
                if controlled:
                    command = [*command, str(client.fileno())]
                    if readiness:
                        supervisors.end = monitor_ns() + 60 * SECOND
                        command.append(str(supervisors.end))
                task = start_monitored(command, settings, stdout, stderr, gate, client)
                if controlled:
                    client.close()
                gate.close()
                parent.sendall(f"started {task.pid}\n".encode())
                while "bound" not in receive("bound"):
                    pass
                log(leader=task.pid, jobs=jobs, threads=1, executable=Path(command[0]).name)
                grant.sendall(b"1")
            listening = controlled
            while task.poll() is None:
                wait = min(0.05, time_left(supervisors.end)) if readiness else 0.05
                ready = select.select([parent, broker] if listening else [parent], [], [], wait)[0]
                if parent in ready:
                    receive()
                if monitor_ns() - last > 2 * SECOND:
                    raise TimeoutError("采样失联")
                if listening and broker in ready:
                    event = broker.recv(1)
                    if event == b"B":
                        supervisors.bind(broker, task)
                    elif event == b"E":
                        supervisors.finish(broker)
                    elif not event and not supervisors.current:
                        listening = False
                    else:
                        raise ValueError(f"启动端请求错序或在途失联，仲裁未结案。请核对启动端原始错误 {evidence / 'stderr'}")
            if controlled:
                if supervisors.current or supervisors.index != len(supervisors.names):
                    raise ValueError(f"未完成全部仲裁。请核对启动端原始错误 {evidence / 'stderr'}")
                if readiness:
                    verify_stop_locks(controlled)
                elif task.returncode != 125:
                    raise ValueError(f"末例退出码不符（要求 125）。请核对启动端原始错误 {evidence / 'stderr'}")
            require_group_exit(task)
            check_verification_locks()
            boundary("exit")
            if watcher.wait(timeout=min(2, time_left(supervisors.end)) if readiness else 2) != 0:
                raise ValueError("采样未正常结束")
            if verification_source_sha256(ROOT) != source:
                raise ValueError("执行期间验证源码发生变化")
            if readiness:
                require_group_exit(watcher)
                time_left(supervisors.end)
                # 末点单警仍须完成退出补样。其非零状态不能覆盖宿主停点，也不能按正常结果放行。
                if task.returncode != 0:
                    raise ValueError(f"就绪检查未通过（要求 0）。请核对启动端原始错误 {evidence / 'stderr'}")
            log(exit=task.returncode)
            return task.returncode
        except BaseException as error:
            aborted = None
            try:
                if controlled:
                    broker.close()
                    aborted = supervisors.close()
                    if task is not None:
                        # 原仲裁连接先撤销。独立看护负责排空，不向 Docker 客户端广播信号。
                        task.wait(timeout=min(10, time_left(supervisors.end)) if readiness else 10)
                        require_group_exit(task)
                elif task is not None:
                    interrupt_local_group(task)
            except (OSError, ValueError, subprocess.TimeoutExpired) as cleanup:
                log(interrupted=type(error).__name__, exit=None if task is None else task.returncode,
                    group_exit="unconfirmed", cleanup_error=type(cleanup).__name__, aborted_supervisor=aborted)
                raise error from cleanup
            log(interrupted=type(error).__name__, exit=None if task is None else task.returncode,
                group_exit="not_started" if task is None else "confirmed", aborted_supervisor=aborted)
            raise
        finally:
            if controlled:
                client.close()
                broker.close()
            parent.close()
            remaining = (supervisors.end - monitor_ns()) / SECOND if readiness and supervisors.end else 2
            try:
                watcher.wait(timeout=max(0, min(remaining, 2)))
            except subprocess.TimeoutExpired:
                log(watcher=watcher.pid, group_exit="unconfirmed")
                raise


class Progress:
    """仅记录固定字段。文件无 suite_end 就是未完成，不能用于恢复执行。"""

    def __init__(self, scope):
        self.start = time.monotonic_ns()
        parent = Path(tempfile.gettempdir()).resolve(strict=True)
        if parent.is_relative_to(ROOT):
            raise ValueError("进度目录必须在源码外")
        self.path = Path(tempfile.mkdtemp(prefix="onlyalpha-func-", dir=parent)) / "progress.jsonl"
        self.stream = os.fdopen(os.open(self.path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w")
        print(f"本次进度 {self.path}", flush=True)
        self.failed = False
        self.write("suite_start", scope=scope, status="INCOMPLETE")

    def write(self, event, case=None, **fields):
        record = dict(event=event, elapsed_us=(time.monotonic_ns() - self.start) // 1000, **fields)
        if case:
            record.update(platform=case.platform, batch=case.batch, name=case.name)
        try:
            self.stream.write(json.dumps(record, ensure_ascii=False) + "\n")
            self.stream.flush()
        except (OSError, ValueError):
            if not self.failed:
                print("进度记录中断，计时缺证", file=sys.stderr, flush=True)
            self.failed = True

    def require(self):
        if self.failed:
            raise ValueError("进度记录缺证")

    def finish(self, code, passed, planned):
        self.write("suite_end", code=code or int(self.failed), passed=passed, planned=planned)
        try:
            self.stream.close()
        except OSError:
            self.failed = True
            print("进度文件收尾失败，计时缺证", file=sys.stderr)


FAULT_DURATIONS = {"renewal_expired", "renewal_timeout", "failure_readback", "spot_response",
                   "spot_mismatch", "spot_contradiction"}
DURATIONS = {
    "import", "publish", "prepare", "ready", "issue", "admit", "cancel", "reopen", "operator",
    "extension", "install", "observe", "lock", "lease", "cancel_session", "worker", "worker_exit",
    "replay", "pressure", "child_exit", "late_worker", "issuance", "child_lifetime", "verify",
    *FAULT_DURATIONS, *PURPOSES,
}
SUPERVISION_OFFSETS = {
    "stop_after_reap",
    "not_created", "launch_lost", "supervision_pending", "joined", "late_child", "wait_error", "verifier_blocked",
    *(key for events in TERMINAL_OBSERVATIONS.values() for key in events),
}
OFFSETS = {"claimed", "renewed", "child_started", "dispatched", "verified", "cancelled", "reaped", "worker_ready"} | SUPERVISION_OFFSETS
UUID_TEXT = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
UUID4_TEXT = r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}"
JOB = rf"(RESEARCH|BACKTEST) ({UUID4_TEXT}) ({UUID4_TEXT})"


def scenario_plan(name):
    if name in FAULT_SCOPES:
        if name not in FAULT_RUNS:
            raise ValueError(f"缺少故障阶段和回执核销规则 {name}")
        return (FAULT_RUNS[name],)
    if name in DIAGNOSTICS:
        return tuple(item for item in SCENARIOS[DIAGNOSTICS[name]] if item.name == name)
    return SCENARIOS.get(name, ())


def expected_receipts(name):
    if name in SINGLE_CASE_RECEIPTS:
        return SINGLE_CASE_RECEIPTS[name]
    scenarios = scenario_plan(name)
    if not scenarios:
        raise ValueError("接管用例没有登记原始回执")
    return tuple(kind for item in scenarios for kind in item.receipts)


def check_takeover_receipts():
    if (len(TAKEOVER_CASES) != 12 or SINGLE_CASE_RECEIPTS.keys() & SCENARIOS.keys()
            or (SINGLE_CASE_RECEIPTS.keys() | SCENARIOS.keys()) != TAKEOVER_CASES
            or len(DIAGNOSTICS) != 9 or sum(map(len, SCENARIOS.values())) != 9
            or DIAGNOSTICS.keys() & TAKEOVER_CASES):
        raise ValueError("接管用例或原场景重名、缺失或分类不符")
    for name in TAKEOVER_DISCOVERY:
        kinds = expected_receipts(name)
        if ((not kinds) != (name == CAPABILITIES or name in PRIVATE_PROBES)
                or set(kinds) - {"RESEARCH", "BACKTEST"}):
            raise ValueError("接管用例的作业类型或无作业归属错误")
    batch = Counter(kind for name in TAKEOVER_CASES for kind in expected_receipts(name))
    if (batch != {"RESEARCH": 25, "BACKTEST": 2}
            or tuple(len(expected_receipts(name)) for name in (HISTORY, PRESSURE, EXIT)) != (2, 3, 3)):
        raise ValueError("正式接管批次或延长验证的工作量不符")


def expected_counts(item):
    # 持续不读输出时只能从进程退出与原数据库核实收尾，管道收不到 stopped。
    observed = 0 if item.name == "supervision::pressure_never_reads_output" else item.children
    required = {"lock": item.locks, "lease": item.leases,
                "claimed": item.children if item.claims is None else item.claims,
                "child_started": item.children, "child_lifetime": observed, "reaped": observed,
                "worker_ready": item.exits, "worker_exit": item.exits, "verified": item.verified}
    if item.name in PROCESS_PROBES:
        required.update({key: count * len(PURPOSES) for key, count in PROCESS_PROBES[item.name].items()})
        required.update(dict.fromkeys(PURPOSES, 1))
    for key, count in item.counts:
        if key in required or key not in DURATIONS | OFFSETS or count < 0:
            raise ValueError(f"故障场景阶段登记无效 {item.name} {key}")
        required[key] = count
    return required


def diagnostic_sequence(name, observations):
    """Worker 退出时逐帧报告原观测。重启不能补前一宿主缺失的回收或交接。"""
    start = ("claimed", "child_started", "dispatched")
    restart = ("worker_ready", "worker_exit")
    if name == LAUNCH:
        prepare = ("import", "publish", "ready", "ready", "prepare", "issue", "admit", "receipt", "reopen")
        prefix = ("lock", *prepare * 4, "worker_ready", *start, *start, *REAP, "verified",
                  "claimed", "not_created", *start, *REAP)
        # C 回收后恢复 D。此后 D 的进程退出与 C 的候选交接可先后到达。
        tails = (("verified", *REAP, "verified"), (*REAP, "verified", "verified"))
        end = ("worker_exit", *("cancel", "cancel_session") * 4, *("lease",) * 3, *restart)
    elif name in SPOT_SCENARIOS:
        # 两份因子、策略描述与草稿正反例、发布和两个主体的查回。验柱另计一次。
        prefix = ("lock", "ready", "ready", *("operator",) * 8, "publish", "operator", "operator",
                  "prepare", "reopen", "operator", "ready", "reopen", "reopen", "ready",
                  "admit", "reopen", "admit", "receipt")
        # 拒绝帧由测试端实时取证，宿主的计时缓冲在进程退出后才写入观察管道。
        if name == PREVIOUS_ATTEMPT:
            prefix += ("spot_response", "worker_ready", *start, *REAP, "worker_exit", "lease")
        if name != CONTROL:
            prefix += ("spot_response",)
        if name in (MISMATCH, INCONSISTENT):
            prefix += ("spot_contradiction",)
        prefix += ("worker_ready", *start, *REAP)
        if name == CONTROL:
            tails = (("verified", "worker_exit", "cancel", "lease"),)
            end = restart
        else:
            prefix += ("worker_exit",)
            tails = (("spot_mismatch",),) if name == PREVIOUS_ATTEMPT else ((),)
            end = ("failure_readback", *restart, "failure_readback")
    else:
        return True
    observed = []
    offset = None
    renewals = Counter()
    active = 0
    reaped = 0
    response = None
    for stage, micros in observations:
        # 子进程原帧按毫秒记录。矛盾帧在派发取证窗口内生成，不能超过整个窗口实耗。
        if stage == "child_lifetime" and (not 0 <= micros < 120_000_000 or micros % 1000):
            return False
        if stage == "spot_response":
            if not 0 <= micros < 5_000_000:
                return False
            response = micros
        elif stage == "spot_contradiction" and (response is None or not 0 <= micros <= response):
            return False
        if stage == "worker_ready":
            if offset is not None:
                return False
            offset = micros
        elif stage in OFFSETS or stage == "worker_exit":
            if offset is None or micros < offset:
                return False
            offset = None if stage == "worker_exit" else micros
        if stage == "renewed":
            if not active or observed[-1] == "child_lifetime":
                return False
            if name == LAUNCH and "dispatched" in observed and reaped < 2:
                # D 派发前的握手续租和 C 回收后的续租都不能补齐暂停期心跳。
                # 原 Attempt 和实际暂停时刻由 Rust 端对照提交回执、pidfd 和数据库。
                renewals["not_created" in observed] += 1
        else:
            if stage == "claimed":
                active += 1
            elif stage == "worker_exit":
                active = 0
            elif stage in ("not_created", "verified"):
                active -= 1
            elif stage == "reaped":
                reaped += 1
            observed.append(stage)
    return ((name != LAUNCH or (renewals[False] and renewals[True] and sum(renewals.values()) >= 3))
            and any(tuple(observed) == prefix + tail + end for tail in tails))


def scenario_complete(item, counts, receipts, observations):
    required = expected_counts(item)
    if not all(counts.get(key, 0) == value for key, value in required.items()):
        return False
    if item.name in PRIVATE_PROBES:
        return not receipts and not counts.keys() - required.keys()
    if not item.receipts:
        return False
    return (tuple(receipts) == item.receipts and counts["admit"] >= len(item.receipts)
            and all(counts[key] for key in item.stages) and diagnostic_sequence(item.name, observations))


def probe_step(flow, index, stage, verified):
    # verify 可早于 child_started 或晚于 reaped，必须先于相应 joined 或 verifier_blocked。
    if stage == "verify":
        return index
    if index < len(flow) and flow[index] == "verify":
        index += 1
        if verified != flow[:index].count("verify"):
            return -1
    if index >= len(flow) or flow[index] != stage:
        return -1
    return index + 1


WINDOW_TRACE = "45360fe49b5d01ee06b98defe295ba36ac1881d2afa081a33e68658e23ff3241"
COMPLETION_FIELDS = {
    "SPOT_COMPLETION_CONTROL": (
        "run attempt child worker generation number fence exit_code signal reaped child_lifetime "
        "bytes content_sha256 economic_sha256 economic_trace_v1_sha256 candidate_b64"
    ),
    "SPOT_REJECTION_FRAMES": ("parent child run attempt request_sha256 original_sha256 forwarded_sha256 "
                              "original_b64 forwarded_b64"),
    "SPOT_COMPLETION_RECOMPUTED": ("parent request_sha256 header_b64 expected_sha256 received_sha256 "
                                   "matches maximum"),
    "SPOT_COMPLETION_REQUEST": "parent child run attempt number worker generation binding input_sha256",
    "SPOT_COMPLETION_NEGATIVES": "request_sha256 maximum checked",
}


def collect_completion(line, name, observations, records):
    # 只在本次场景内配对。父端恢复后可先于测试进程输出复算结果。
    if name not in SPOT_SCENARIOS or not observations or len(line) > 32 * 1024:
        return False
    tag, *fields = line.decode("ascii").removesuffix("\n").split(" ")
    if not line.endswith(b"\n") or tag not in COMPLETION_FIELDS:
        return False
    if tag != "SPOT_REJECTION_FRAMES" and (tag in records or name in FAULT_GROUPS["spot-faults"]):
        return False
    if (name == CONTROL) != (tag == "SPOT_COMPLETION_CONTROL"):
        return False
    stage = observations[-1][0]
    if tag == "SPOT_COMPLETION_RECOMPUTED":
        if stage not in ("receipt", "spot_response", "spot_contradiction"):
            return False
    elif tag == "SPOT_REJECTION_FRAMES":
        if stage != ("spot_contradiction" if name in (MISMATCH, INCONSISTENT) else "spot_response"):
            return False
        # 每次响应只能留存一对帧。旧响应场景的第二份必须来自再次认领。
        index = len(records.get(tag, ()))
        if (index >= (2 if name == PREVIOUS_ATTEMPT else 1)
                or sum(key == "spot_response" for key, _ in observations) != index + 1
                or sum(key == "worker_exit" for key, _ in observations) != index):
            return False
    else:
        # 原件只在首次 Worker 收尾后输出，重启退出不能补证。
        if stage != "worker_exit" or any(key == "worker_exit" for key, _ in observations[:-1]):
            return False
        if tag == "SPOT_COMPLETION_NEGATIVES" and "SPOT_COMPLETION_REQUEST" not in records:
            return False
    record = {}
    for field in fields:
        key, separator, value = field.partition("=")
        if not separator or not value or key in record:
            return False
        # 与宿主使用的有符号 pid_t 对齐。
        if key in ("parent", "child") and (
                not re.fullmatch(r"[1-9][0-9]{0,9}", value) or int(value) > 2_147_483_647):
            return False
        if key in ("run", "attempt", "worker") and not re.fullmatch(UUID4_TEXT, value):
            return False
        if (key.endswith("_sha256") or key in ("generation", "binding")) and not re.fullmatch("[0-9a-f]{64}", value):
            return False
        record[key] = value
    if list(record) != COMPLETION_FIELDS[tag].split():
        return False
    if tag == "SPOT_REJECTION_FRAMES":
        records.setdefault(tag, []).append(record)
        return True
    if tag == "SPOT_COMPLETION_CONTROL":
        lifetimes = [str(us) for key, us in observations if key == "child_lifetime"]
        if lifetimes != [record["child_lifetime"]]:
            return False
    records[tag] = record
    return True


def completion_bytes(text, maximum):
    raw = base64.b64decode(text, validate=True)
    if not 0 < len(raw) <= maximum or base64.b64encode(raw).decode("ascii") != text:
        raise ValueError("非规范或超长的诊断原件")
    return raw


def spot_record(**fields):
    return json.dumps(dict(protocol="ONLYALPHA_SPOT_PIPE_V2", purpose="BACKTEST_EXECUTION", **fields),
                      sort_keys=True, separators=(",", ":")).encode("ascii")


def completion_limit_error(maximum):
    return dict(category="RESOURCE_LIMIT", stage="ENCODE", resource="COMPLETION", unit="BYTES",
                maximum=maximum, measurement="LOWER_BOUND", required=maximum + 1)


def rejection_digest(frames, side, error):
    body = spot_record(request_sha256=frames["request_sha256"], parts=[], end=True, error=error)
    wire = completion_bytes(frames[side + "_b64"], 4096)
    digest = hashlib.sha256(wire).hexdigest()
    if wire != len(body).to_bytes(4, "big") + body or frames[side + "_sha256"] != digest:
        raise ValueError("拒绝帧与本次请求、预期错误或留存摘要不符")
    return digest


def verify_spot_rejections(name, pairs, run):
    if len(pairs) != (2 if name == PREVIOUS_ATTEMPT else 1):
        return False
    if any(len({pair[key] for pair in pairs}) != len(pairs) for key in ("attempt", "request_sha256")):
        return False
    original = dict(category="EXECUTION_REJECTED", stage="FINISH", code="SPOT_SIMULATION_NOTIONAL")
    forwarded = dict(original, code="SPOT_SIMULATION_MIN_NOTIONAL") if name == INCONSISTENT else original
    for pair in pairs:
        if pair["run"] != run or pair["attempt"] == run or pair["parent"] == pair["child"]:
            return False
        rejection_digest(pair, "original", original)
        rejection_digest(pair, "forwarded", forwarded)
    return True


def verify_completion(name, records, facts, generation):
    """用独立查回的作业身份重建请求头和完整拒绝帧，不能仅比对自报摘要。"""
    if len(facts) != 1:
        return False
    receipt = re.fullmatch(rf"receipt BACKTEST ({UUID4_TEXT}) ({UUID4_TEXT})", facts[0])
    if not receipt or receipt[1] != derived_run("BACKTEST", receipt[2]):
        return False
    if name == CONTROL:
        control = records["SPOT_COMPLETION_CONTROL"]
        if (control["run"] != receipt[1] or control["generation"] != generation
                or len({control[key] for key in ("run", "attempt", "worker")}) != 3
                or control["number"] != "1" or control["fence"] != "1"
                or control["exit_code"] != "0" or control["signal"] != "null" or control["reaped"] != "true"
                or not re.fullmatch(r"[1-9][0-9]*", control["bytes"])
                or not 65_536 < int(control["bytes"]) < 1 << 64
                or control["economic_trace_v1_sha256"] != WINDOW_TRACE):
            return False
        # stopped 的独立计时与候选原帧必须相符。按字节核对，拒绝重复键和数值类型替换。
        candidate = completion_bytes(control["candidate_b64"], 2047)
        expected = {
            "event": "candidate_verified",
            "kind": "BACKTEST",
            "run_id": control["run"],
            "attempt_id": control["attempt"],
            "worker_id": control["worker"],
            "generation": control["generation"],
            "attempt_number": 1,
            "fencing_token": 1,
            "pid": int(control["child"]),
            "elapsed_ms": int(control["child_lifetime"]) // 1000,
            "exit_code": 0,
            "signal": None,
            "reaped": True,
            "body_bytes": int(control["bytes"]),
            "economic_sha256": control["economic_sha256"],
            "content_sha256": control["content_sha256"],
            "economic_trace_v1_sha256": control["economic_trace_v1_sha256"],
        }
        return candidate == json.dumps(expected, sort_keys=True, separators=(",", ":")).encode("ascii")

    pairs = records["SPOT_REJECTION_FRAMES"]
    if name in FAULT_GROUPS["spot-faults"]:
        return verify_spot_rejections(name, pairs, receipt[1])
    frames, = pairs
    proof = records["SPOT_COMPLETION_RECOMPUTED"]
    request = records["SPOT_COMPLETION_REQUEST"]
    negatives = records["SPOT_COMPLETION_NEGATIVES"]
    header = completion_bytes(proof["header_b64"], 16 * 1024)
    digest = hashlib.sha256(header).hexdigest()
    if (request["run"] != receipt[1] or request["number"] != "1" or request["generation"] != generation
            or len({request[key] for key in ("run", "attempt", "worker")}) != 3
            or any(frames[key] != request[key] for key in ("run", "attempt", "parent", "child"))
            or frames["parent"] != proof["parent"] or frames["parent"] == frames["child"]
            or any(row["request_sha256"] != digest for row in (proof, frames, negatives))
            or proof["maximum"] != "65536" or negatives["maximum"] != "65536"
            or negatives["checked"] != "request,unit,measurement,lower_bound,unproven,truncation,trailing,success_bytes,exit,unresolved"):
        return False
    parts = json.loads(header)["parts"]
    limits = (("history", 16 << 20), ("configuration", 4096), ("snapshot", 128 << 10),
              ("execution", 16 << 20), ("input", 8 << 20))
    if not isinstance(parts, list) or len(parts) != len(limits):
        return False
    for part, (label, maximum) in zip(parts, limits):
        if (not isinstance(part, dict) or part.keys() != {"name", "length", "sha256"}
                or part["name"] != label or type(part["length"]) is not int or not 0 < part["length"] <= maximum
                or not re.fullmatch("[a-f0-9]{64}", part["sha256"])):
            return False

    scope = {key: request[key] for key in ("run", "attempt", "worker", "generation", "binding")}
    scope["number"] = 1
    if parts[-1]["sha256"] != request["input_sha256"] or header != spot_record(scope=scope, parts=parts):
        return False
    for side, expected in (("original", "expected"), ("forwarded", "received")):
        maximum = 65_537 if side == "forwarded" and name == MISMATCH else 65_536
        if rejection_digest(frames, side, completion_limit_error(maximum)) != proof[expected + "_sha256"]:
            return False
    return proof["matches"] == ("true" if name == LIMIT else "false")


def probe_child(children, seen, stage, slot, pid, micros):
    if stage == "child_started":
        if slot in children or pid in seen:
            return False
        seen.add(pid)
        children[slot] = (pid, stage, micros)
        return True
    current = children.get(slot)
    if current is None or current[0] != pid or micros < current[2]:
        return False
    if stage == "reaped" and current[1] == "child_started":
        children[slot] = (pid, stage, micros)
    elif stage == "joined" and current[1] == "reaped":
        del children[slot]
    else:
        return False
    return True

def probe_owner(platform, owner, private_init):
    if type(owner) is not int or platform not in ("mac", "linux"):
        return False
    if private_init:
        return platform == "linux" and owner == 1
    return 1 < owner <= 2_147_483_647


def read_observations(stream, progress, case, generation=None, *, owner=None, private_init=False, sensitive=False):
    facts = []
    stages = set()
    invalid = False
    plan = scenario_plan(case.name)
    outer = {PRESSURE: "pressure", EXIT: "child_exit"}.get(case.name)
    completed = 0
    active = None
    counts = Counter()
    receipts = []
    observations = []
    completion = {}
    purpose_counts = Counter()
    purpose_index = 0
    step = 0
    prefix = b"ONLYALPHA_TEST "
    private = case.name in PRIVATE_PROBES
    if private and not probe_owner(case.platform, owner, private_init):
        invalid = True
    children = {}
    seen_pids = set()
    for line in stream:
        if not line.startswith(prefix):
            if line and (prefix.startswith(line) or private and (prefix in line or not line.endswith(b"\n"))):
                invalid = True
            if b"SPOT_COMPLETION_" in line or b"SPOT_REJECTION_FRAMES" in line:
                try:
                    if not active or not collect_completion(line, active.name, observations, completion):
                        invalid = True
                except ValueError:
                    invalid = True
            if not sensitive:
                sys.stderr.buffer.write(line)
                sys.stderr.buffer.flush()
            continue
        fields = line[len(prefix):].decode("ascii", errors="replace").removesuffix("\n")
        child_event = None
        if private:
            binding = f"probe {owner} {case.name} "
            progress.write("probe", case, owner=owner, record=fields)
            if not owner or not fields.startswith(binding):
                invalid = True
                continue
            fields = fields[len(binding):]
            child = re.fullmatch(r"offset (child_started|reaped|joined) ([0-9]{1,18}) ([01]) ([1-9][0-9]{0,9})", fields)
            if child:
                stage, micros, slot, pid = child.groups()
                child_event = (stage, slot)
                if (not active or int(pid) == owner or not 1 < int(pid) <= 2_147_483_647
                        or not probe_child(children, seen_pids, stage, slot, int(pid), int(micros))):
                    invalid = True
                fields = f"offset {stage} {micros}"
            elif fields.startswith(("offset child_started ", "offset reaped ", "offset joined ")):
                invalid = True
        timing = re.fullmatch(r"(duration|offset) ([a-z_]+) ([0-9]{1,18})", fields)
        if not line.endswith(b"\n"):
            invalid = True
        elif fields.startswith("scenario "):
            if completed >= len(plan):
                invalid = True
                continue
            item = plan[completed]
            label = item.name.split("::")[1]
            if active is None and fields == f"scenario start {label}":
                active = item
                counts.clear()
                receipts.clear()
                observations.clear()
                completion.clear()
                purpose_counts.clear()
                purpose_index = 0
                step = 0
                progress.write("scenario_start", case, scenario=item.name, expected=expected_counts(item),
                               receipts=item.receipts, required_stages=item.stages)
            elif active and fields == f"scenario end {label}":
                valid = not invalid and scenario_complete(item, counts, receipts, observations)
                if item.name in PROCESS_PROBES:
                    valid &= purpose_index == len(PURPOSES) and not purpose_counts
                elif item.name in TERMINAL_OBSERVATIONS:
                    valid &= purpose_index == len(TERMINAL_OBSERVATIONS[item.name]) and not purpose_counts
                elif item.name in SPOT_SCENARIOS:
                    try:
                        valid = valid and verify_completion(item.name, completion, facts, generation)
                    except (KeyError, TypeError, ValueError, RecursionError):
                        # 继续排空 stderr，保留原进程退出结果与后续的收尾证据。
                        valid = False
                    progress.write("completion_evidence", case, records=sorted(completion),
                                   frame_pairs=len(completion.get("SPOT_REJECTION_FRAMES", ())), complete=valid)
                invalid |= not valid
                progress.write("scenario_end", case, scenario=item.name, stages=dict(counts),
                               receipts=list(receipts), complete=valid)
                active = None
                completed += 1
            else:
                invalid = True
        elif timing:
            kind, stage, micros = timing.groups()
            if stage not in (DURATIONS if kind == "duration" else OFFSETS):
                invalid = True
                continue
            if plan and stage in ("pressure", "child_exit"):
                if stage != outer or stage in stages or completed != len(plan):
                    invalid = True
            elif plan and not active:
                invalid = True
            stages.add(stage)
            if active:
                counts[stage] += 1
                if active.name in ORDERED_SCENARIOS:
                    observations.append((stage, int(micros)))
            if active and active.name in PRIVATE_PROBES:
                terminal = active.name in TERMINAL_OBSERVATIONS
                flow = TERMINAL_FLOW if terminal else PROCESS_FLOWS[active.name]
                markers = TERMINAL_OBSERVATIONS[active.name] if terminal else PURPOSES
                if stage in markers:
                    valid = (not invalid and not children and purpose_index < len(markers) and stage == markers[purpose_index]
                             and step == len(flow) and purpose_counts == probe_counts(flow))
                    invalid |= not valid
                    progress.write("terminal_observed" if terminal else "purpose_end", case, scenario=active.name,
                                   stages=dict(purpose_counts), complete=valid,
                                   **({"decision": stage} if terminal else {"purpose": stage}))
                    purpose_counts.clear()
                    purpose_index += 1
                    step = 0
                else:
                    purpose_counts[stage] += 1
                    if not invalid:
                        step = probe_step(flow, step, child_event or stage, purpose_counts["verify"])
                        invalid |= step < 0
            elif stage in PURPOSES:
                invalid = True
            elif stage in SUPERVISION_OFFSETS or stage in FAULT_DURATIONS:
                if not active or stage not in dict(active.counts):
                    invalid = True
            progress.write(kind, case, stage=stage, us=int(micros), scenario=active.name if active else None)
        else:
            if plan:
                receipt = re.fullmatch(rf"receipt {JOB}", fields)
                if not active or not receipt:
                    invalid = True
                else:
                    receipts.append(receipt[1])
                    if active.name in ORDERED_SCENARIOS:
                        observations.append(("receipt", None))
                    progress.write("receipt", case, scenario=active.name, kind=receipt[1],
                                   run=receipt[2], command=receipt[3])
            facts.append(fields)
    return facts, stages, invalid or completed != len(plan) or (outer is not None and outer not in stages)


def exact(command, env, discovered, case, progress, *, generation=None, private_init=False,
          payload=None, sensitive=False, deployment=None):
    """stderr 实时接收阶段数据，stdout 单独保留给 libtest 逐项核销。"""
    if case.name not in discovered:
        raise ValueError("实际目标未发现所选用例")
    if private_init:
        # 测试程序本身是独立 PID 空间的入口。不得把 Docker 客户端或 init 的 PID 当作测试身份。
        if (sys.platform != "darwin" or case.platform != "linux" or case.name not in PRIVATE_PROBES
                or command[:2] != ["docker", "run"] or "--init=false" not in command
                or command[-3] != "--entrypoint" or command[-1] != LINUX_IMAGE):
            raise ValueError("Linux 私有测试的原进程绑定错误")
    elif case.platform != "mac" and case.name in PRIVATE_PROBES | {MEMORY_STOP} and sys.platform != "linux":
        raise ValueError("跨虚拟机监督禁止使用宿主客户端 PID")
    progress.write("start", case)
    progress.require()
    print(f"开始 {case.platform} {case.batch} {case.name}", flush=True)
    started = time.monotonic_ns()
    args = [*command, *libtest_threads(env, default=1), "--exact", case.name, "--format", "pretty", "--color", "never"]
    if payload is not None and (not sensitive or command[:2] != ["docker", "run"]
                                or any(key.startswith(PREFIX) for key in env)):
        raise ValueError("不能向未隔离的进程分发本例输入")
    with subprocess.Popen(args, cwd=ROOT, env=env, stdin=subprocess.PIPE if payload else subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        stream = child.stderr
        if deployment is not None:
            if not payload or case.name != RECHECK:
                raise ValueError("签发屏障只允许配对准备复核")
            child.stdin.write(payload + b"\n")
            child.stdin.flush()
            stream = deployment.observations(child)
        elif payload:
            with child.stdin:
                child.stdin.write(payload)
        with ThreadPoolExecutor(max_workers=1) as pool:
            output = pool.submit(child.stdout.read)
            observations = read_observations(stream, progress, case, generation,
                                             owner=1 if private_init else child.pid, private_init=private_init,
                                             sensitive=sensitive)
            stdout = output.result().decode(errors="replace")
        code = child.wait()
    if not sensitive:
        print(stdout, end="", flush=True)
    facts, stages, invalid = observations
    progress.write("exit", case, code=code, us=(time.monotonic_ns() - started) // 1000,
                   stages=sorted(stages), timing="observed" if stages else "no_completed_stage")
    status = named_result(stdout, code, {case.name}, discovered)
    if status:
        if sensitive:
            # 不输出请求、断言值和登录。只记录已知测试源码中的失败位置。
            for filename, line, column in re.findall(
                    r"panicked at (test/storage/[a-zA-Z0-9_/]+\.rs):([0-9]+):([0-9]+):", stdout):
                if (ROOT / filename).is_file():
                    print(f"失败位置 {filename}:{line}:{column}", file=sys.stderr)
                    break
        raise subprocess.CalledProcessError(status, [case.name])
    if sensitive:
        print(stdout, end="", flush=True)
    if invalid:
        raise ValueError("用例计时、场景顺序或工作回执不完整或不匹配")
    required = {
        OBSERVER: {"observe", "lock"}, CHECK_EXTENSION: {"extension"}, INSTALL: {"install", "issue"},
        PRESSURE: {"pressure", "renewed", "worker_exit"}, EXIT: {"child_exit", "worker_exit"},
        "supervision::storage_takeover_fences_late_worker": {"late_worker"},
        SPOT: {"replay", "child_lifetime", "verified"},
    }.get(case.name, set())
    if case.batch == "paired":
        required.add("issuance")
    if case.name in TAKEOVER_DISCOVERY - {CAPABILITIES} - PRIVATE_PROBES:
        required.update(("lock", "admit"))
    if case.name in PRIVATE_PROBES:
        required.update(TERMINAL_OBSERVATIONS.get(case.name, PURPOSES))
        if facts:
            raise ValueError("无作业监督专项产生了业务记录")
    if case.name in V2_ADMISSION or case.name == RECHECK:
        required.add("verify")
    if required - stages:
        progress.write("missing_timing", case, missing=sorted(required - stages))
        raise ValueError("关键阶段计时缺失")
    progress.require()
    return facts


def history_snapshot(facts, store, jobs=()):
    rows = {}
    commands = set()
    runs = set()
    used = set()
    size = len(facts) - len(jobs) - 2
    if size < 0 or facts[0] != f"snapshot {store} {size}" or facts[-1] != f"end {store} {size}":
        raise ValueError("队列快照缺失、截断或来自其他库")
    for job, line in zip(jobs, facts[1:]):
        prefix = f"allocation {job['role']} {job['command_id']} "
        if line == prefix + "1":
            used.add(job["command_id"])
        elif line != prefix + "0":
            raise ValueError("命令使用记录与预分配不符")
    for line in facts[1 + len(jobs):-1]:
        match = re.fullmatch(rf"row {JOB} ([a-f0-9]{{64}})", line)
        if not match:
            raise ValueError("队列快照行无效")
        kind, run, command, digest = match.groups()
        if run != derived_run(kind, command):
            raise ValueError("历史 Run 与原命令派生身份不符")
        if run in runs or command in commands:
            raise ValueError("队列身份重复")
        rows[kind, run, command] = digest
        runs.add(run)
        commands.add(command)
    if list(rows) != sorted(rows):
        raise ValueError("队列快照顺序无效")
    for job in jobs:
        command = job["command_id"]
        kind = "BACKTEST" if job["role"] in ("limit", "mismatch") else "RESEARCH"
        run = derived_run(kind, command)
        preparation = job["preparation_command_id"]
        if (not isinstance(preparation, str) or not re.fullmatch(UUID4_TEXT, preparation)
                or preparation == command or preparation in commands
                or (command in used) != ((kind, run, command) in rows)
                or (command not in used and (command in commands or run in runs))):
            raise ValueError("预分配命令已有未决操作或与队列历史冲突")
    return rows, used


def derived_run(kind, command):
    if kind not in ("RESEARCH", "BACKTEST"):
        raise ValueError("未知作业类型")
    if not isinstance(command, str) or not re.fullmatch(UUID4_TEXT, command):
        raise ValueError("作业命令不是规范 UUID4")
    domain = {"RESEARCH": b"ONLYALPHA_NOVELTY_GATED_RESEARCH_RUN_ID_V4",
              "BACKTEST": b"ONLYALPHA_NEXT_OPEN_BACKTEST_RUN_ID_V1"}[kind]
    digest = hashlib.sha256(domain + b"\x1f" + command.encode("ascii")).digest()
    return str(UUID(bytes=digest[:16], version=4))


def verify_change(before, after, facts, name, jobs=()):
    expected = expected_receipts(name)
    if not expected:
        if facts or jobs or before != after:
            raise ValueError("无作业用例产生了回执或队列历史变化")
        return
    receipts = set()
    kinds = []
    if tuple(j["role"] for j in jobs) != DIAGNOSTIC_ROLES.get(name, ()):
        raise ValueError("缺少预分配作业或角色顺序错误")
    for index, line in enumerate(facts):
        match = re.fullmatch(rf"receipt {JOB}", line)
        if not match or match.groups() in receipts:
            raise ValueError("本例回执缺失或重复")
        receipts.add(match.groups())
        kinds.append(match[1])
        if match[2] != derived_run(match[1], match[3]):
            raise ValueError("回执 Run 与原命令派生身份不符")
        if jobs and (index >= len(jobs) or match[3] != jobs[index]["command_id"]):
            raise ValueError("诊断回执与预分配命令或派生 Run 不符")
    if tuple(kinds) != expected:
        raise ValueError("本例回执与预期工作集不符")
    if not before.items() <= after.items() or after.keys() - before.keys() != receipts:
        raise ValueError("旧历史变化或新增作业与原回执不符")


def executable_identity(path):
    before = path.stat()
    digest = target_digest(path)
    after = path.stat()
    if (not os.access(path, os.X_OK) or before.st_nlink != 1 or not os.path.samestat(before, after)
            or before.st_size != after.st_size or before.st_mode != after.st_mode
            or before.st_ctime_ns != after.st_ctime_ns or before.st_mtime_ns != after.st_mtime_ns):
        raise ValueError("宿主测试工件读取时发生变化或不可执行")
    return after.st_dev, after.st_ino, after.st_ctime_ns, after.st_mtime_ns, digest


def build_settings(name):
    return ([*test_command(name), "--no-run", "--message-format=json-render-diagnostics"],
            clean_environment())


@contextmanager
def backend_output(directory=None):
    """Cargo 构建不同 Backend 测试目标时也会更新同一个 debug/OnlyAlpha。"""
    import fcntl

    directory = directory or ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
    directory.mkdir(parents=True, exist_ok=True)
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("等待同一 Cargo 输出目录的 Backend 快测结束", flush=True)
            fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def backend_artifacts(records, name, root, directory):
    """从本次锁定构建中绑定测试程序及其同包的实际 Backend，不接受仅按文件名查找。"""
    tests = [r for r in records if r["target"]["kind"] == ["test"]]
    if len(tests) != 1:
        raise ValueError("测试目标不唯一")
    record = tests[0]
    path = Path(record["executable"])
    if (record["target"].get("name") != name or record["profile"].get("test") is not True
            or record.get("manifest_path") != str(root / "Cargo.toml")
            or record["target"].get("src_path") != str(root / "test" / name / "main.rs")
            or path.parent != directory / "debug/deps" or str(path) != record["executable"]
            or not re.fullmatch(rf"{re.escape(name)}-[a-f0-9]+", path.name)):
        raise ValueError("测试工件与当前源码或目标不符")
    binary = None
    if name in ("storage", "cli"):
        binaries = [r for r in records if r["target"]["kind"] == ["bin"] and r["target"].get("name") == "OnlyAlpha"]
        if (len(binaries) != 1 or not record.get("package_id")
                or binaries[0].get("package_id") != record["package_id"]
                or binaries[0]["profile"].get("test") is not False
                or binaries[0].get("manifest_path") != str(root / "Cargo.toml")
                or binaries[0]["target"].get("src_path") != str(root / "src/main.rs")
                or binaries[0]["executable"] != str(directory / "debug/OnlyAlpha")):
            raise ValueError("实际 Backend 工件不唯一或与当前构建不符")
        binary = Path(binaries[0]["executable"])
    return path, record["fresh"], binary


class HostTarget:
    """只复用本次锁定构建的目标，不缓存运行角色、夹具或测试结果。"""

    def __init__(self, name, required, *, local=False):
        self.name = name
        self.local = local
        self.source_checks = 0
        self.source = self.read_source()
        self.settings = build_settings(name)
        command, settings = self.settings
        start = time.monotonic()
        output = subprocess.check_output(command, cwd=ROOT, env=settings, text=True)
        built = time.monotonic()
        if local:
            self.verify_source()
        records = cargo_executables(output)
        directory = ROOT / settings.get("CARGO_TARGET_DIR", "target")
        self.path, self.cached, self.binary = backend_artifacts(records, name, ROOT, directory)
        self.identity = executable_identity(self.path)
        if self.binary:
            self.binary_identity = executable_identity(self.binary)
        self.found = discover_named_tests([str(self.path)], required, (), env=test_environment(),
                                          verify_target=self.verify)
        if name == "preflight" and self.found != required:
            raise ValueError("独立预检出现未登记用例")
        print(f"{name} 源码 {self.source}，工件 {self.path}，SHA-256 {self.identity[-1]}，"
              f"构建 {built-start:.3f}s，缓存 {self.cached}，发现与复核 {time.monotonic()-built:.3f}s，"
              f"共 {len(self.found)} 项", flush=True)
        self.build_us = int((built - start) * 1e6)

    def read_source(self):
        self.source_checks += 1
        return verification_source_sha256(ROOT)

    def verify_source(self, *, final=False):
        if self.read_source() != self.source:
            raise ValueError("宿主测试源码已改变，本批结果无效")
        if final and self.local:
            print(f"{self.name} 源码全树核对 {self.source_checks} 次", flush=True)

    def verify_file(self):
        if executable_identity(self.path) != self.identity:
            raise ValueError("宿主测试目标已更换")
        if self.binary and executable_identity(self.binary) != self.binary_identity:
            raise ValueError("Backend 实际工件已更换")

    def verify(self, *, final=False):
        # 快测在构建前后和整组结束核对源码。受控目标仍逐次重读。
        if not self.local or final:
            self.verify_source(final=final)
        if build_settings(self.name) != self.settings:
            raise ValueError("宿主测试构建配置已改变")
        self.verify_file()

    def run(self, env, *, selected=None, threads=None):
        if selected is not None and (not selected or not selected <= self.found):
            raise ValueError("指定用例不属于实际测试目标")
        filters = () if selected is None else ("--exact", *sorted(selected))
        started = time.monotonic()
        self.verify()
        ready = time.monotonic()
        status = None
        try:
            result = run_libtest([str(self.path)], filters, ROOT, env, default_threads=threads)
            finished = time.monotonic()
            print(result.stdout, end="", flush=True)
            status = named_result(result.stdout, result.returncode, selected or self.found, self.found)
            return status
        finally:
            try:
                self.verify(final=True)
                if status is not None:
                    print(f"{self.name} 工件前检 {ready-started:.3f}s，执行 {finished-ready:.3f}s，"
                          f"结果与工件复核 {time.monotonic()-finished:.3f}s，退出码 {status}", flush=True)
            except STORAGE_ERRORS:
                if status == 0:
                    raise
                print("用例失败后无法核实原宿主工件", file=sys.stderr)


def schedule_case(target, inputs, discovered, item, progress, *, verify_target):
    env = test_environment()
    key = WORKER_INPUTS.get(item.name)
    if key:
        if not inputs.get(key):
            raise ValueError(f"缺少 {key}")
        env[key] = inputs[key]
    try:
        facts = exact([str(target)], env, discovered, item, progress)
    except STORAGE_ERRORS:
        # 原执行错误优先，收尾复核失败单列，不能覆盖原退出码。
        try:
            verify_target()
        except STORAGE_ERRORS as cleanup:
            print(f"调度探针目标复核失败 {cleanup}", file=sys.stderr)
        raise
    verify_target()
    if facts:
        raise ValueError("调度探针产生了非预期工作")
    progress.write("result", item, status="PASS")
    progress.require()


STOP_SCENARIOS = (
    "wrong_binding", "late_grant", "queued", "normal", "front_exit", "broken", "missed",
    "paused", "refuse", "replay", "reconnect", "log_failure",
)


def read_control(stream, size):
    deadline = monitor_ns() + 3 * SECOND
    data = bytearray()
    while len(data) < size:
        remaining = deadline - monitor_ns()
        if remaining <= 0:
            raise TimeoutError("停验专项缺少看护请求")
        stream.settimeout(remaining / SECOND)
        chunk = stream.recv(size - len(data))
        if not chunk:
            raise ValueError("停验专项请求被截断")
        data.extend(chunk)
    return bytes(data)


def observe_owned_child(exits, pid, leader):
    if pid <= 1 or pid == leader:
        raise ValueError("停验专项未给出原子进程")
    event = select.kevent(pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD,
                          fflags=select.KQ_NOTE_EXIT)
    exits.control([event], 0, 0)
    owner = inspect_output(["/bin/ps", "-o", "ppid=,pgid=,uid=", "-p", str(pid)], text=True, timeout=1)
    if list(map(int, owner.split())) != [leader, leader, os.geteuid()] or exits.control(None, 1, 0):
        raise ValueError("停验专项子进程不归原测试进程所有")


def stop_exchange(stream, exits, scenario, identity, leader, progress, item, front):
    # 只应答当前序号和随机挑战。通道只允许登记一次无业务启动，心跳不携带授权。
    version, uid = struct.unpack_from("=II", stream.getsockopt(0, socket.LOCAL_PEERCRED, 128))
    if (version, uid, stream.getsockopt(0, 2), os.getpgid(leader)) != (0, os.geteuid(), leader, leader):
        raise ValueError("看护对端不是原 libtest")
    binding = hashlib.sha256(identity.encode()).digest()
    if read_control(stream, 32) != binding:
        raise ValueError("看护批次或工件不符")
    previous = None
    child = 0
    granted = False
    beats = 0
    for seq in range(32):
        request = read_control(stream, 25)
        kind, number, pid = struct.unpack_from(">cII", request)
        if number != seq or (seq == 0) != (kind == b"H") or (kind != b"B" and pid != child):
            raise ValueError("看护请求错序或子进程漂移")
        if kind == b"H":
            if scenario == "wrong_binding":
                binding = hashlib.sha256((identity + " other").encode()).digest()
            stream.sendall(request[:9] + hashlib.sha256(binding + request).digest()[:16])
            if scenario == "wrong_binding":
                break
            continue
        elif kind == b"P" and not granted and not child:
            if scenario == "late_grant":
                break
            if scenario == "front_exit":
                front.stdin.write(request)
                front.stdin.flush()
                if not select.select([front.stdout], [], [], 1)[0] or front.stdout.read(25) != request:
                    raise ValueError("前端未转交原请求")
            granted = True
            progress.write("permit", item, scenario=scenario, seq=seq)
            progress.require()
        elif kind == b"B" and granted and not child and scenario != "queued":
            observe_owned_child(exits, pid, leader)
            child = pid
            progress.write("bound", item, scenario=scenario, child=pid)
            progress.require()
            if scenario == "front_exit":
                front.stdin.close()
                if front.wait(timeout=1) != 0 or exits.control(None, 1, 0):
                    raise ValueError("未观察到前端先退且子进程仍在")
                progress.write("front_exit", item, scenario=scenario, pid=front.pid)
                break
        elif kind == b"T" and granted:
            if scenario == "queued":
                break
            if child:
                beats += 1
                if scenario != "normal" or beats == 2:
                    break
        else:
            raise ValueError("看护未按就绪、唯一许可、原进程顺序登记")
        stream.sendall(request)
        previous = request
    else:
        raise ValueError("未观察到预期停验边界")

    if scenario not in ("wrong_binding", "late_grant", "queued") and (not child or not granted):
        raise ValueError("未观察到在途进程")
    progress.write("revoke", item, scenario=scenario, seq=seq, child=child, beats=beats)
    progress.require()
    if scenario == "log_failure":
        print("受控反例开始，关闭独立进度流以验证缺证拒绝", file=sys.stderr, flush=True)
        failed = Progress("无业务收尾故障")
        failed.stream.close()
        failed.finish(0, 1, 1)
        try:
            failed.require()
        except ValueError:
            progress.write("log_failure", item, scenario=scenario, accepted=False)
            progress.require()
            print("受控反例结束，已拒绝缺证结果", file=sys.stderr, flush=True)
        else:
            raise ValueError("收尾日志失败被接纳")
    if scenario == "broken":
        stream.shutdown(socket.SHUT_WR)
    elif scenario == "replay":
        stream.sendall(previous)
    elif scenario in ("late_grant", "missed"):
        # 保持连接，直到看护自己宣布超时。迟到的原帧不能恢复许可。
        if read_control(stream, 1) != b"!":
            raise ValueError("超时后继续派发")
        stream.sendall(request)
    elif scenario != "wrong_binding":
        stream.sendall(b"X" + request[1:])
    if child:
        events = exits.control(None, 1, 5)
        if (len(events) != 1 or events[0].ident != child or events[0].flags & select.KQ_EV_ERROR
                or not events[0].fflags & select.KQ_NOTE_EXIT):
            raise ValueError("缺少原子进程退出通知")
        progress.write("child_exit", item, scenario=scenario, child=child)
        progress.require()
    if read_control(stream, 5) != struct.pack(">cI", b"R", child) or stream.recv(1):
        raise ValueError("撤销后继续派发或缺少原回收确认")
    return child


def memory_stop_case(host, item, progress):
    """独立会话，无凭据。先关许可端，等待原所有者排空，再核对逐例回收记录。"""
    progress.write("start", item)
    progress.require()
    batch = str(uuid4())
    with tempfile.TemporaryDirectory(prefix="oa-stop-", dir="/private/tmp") as directory, \
            tempfile.TemporaryFile(dir=directory) as stdout, tempfile.TemporaryFile(dir=directory) as stderr:
        root = Path(directory)
        root.chmod(0o700)
        nonce = os.urandom(16).hex()
        env = dict(test_environment(), OA_STOP_DIR=directory, OA_STOP_BATCH=batch, OA_STOP_NONCE=nonce,
                   OA_STOP_PARENT=str(os.getpid()), OA_STOP_TARGET=host.identity[-1])
        args = [str(host.path), *libtest_threads(env, default=1), "--exact", item.name,
                "--format", "pretty", "--color", "never"]
        observations = []
        with ExitStack() as stack:
            listeners = {}
            for scenario in STOP_SCENARIOS:
                listener = stack.enter_context(socket.socket(socket.AF_UNIX))
                listener.bind(str(root / scenario))
                listener.listen(1)
                listener.settimeout(30 if not listeners else 5)
                listeners[scenario] = listener
            front = stack.enter_context(subprocess.Popen(
                ["/bin/cat"], env={}, cwd="/", stdin=subprocess.PIPE, stdout=subprocess.PIPE))
            bystander = stack.enter_context(subprocess.Popen(
                ["/bin/cat"], env={}, cwd="/", stdin=subprocess.PIPE, stdout=subprocess.PIPE))
            task = subprocess.Popen(args, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                    stdout=stdout, stderr=stderr, start_new_session=True)
            try:
                for scenario, listener in listeners.items():
                    with listener.accept()[0] as stream, closing(select.kqueue()) as exits:
                        listener.close()
                        (root / scenario).unlink()
                        identity = f"{item.name} {batch} {nonce} {os.getpid()} {task.pid} {host.identity[-1]} {scenario}"
                        pid = stop_exchange(stream, exits, scenario, identity, task.pid, progress, item, front)
                        observations.append(f"ONLYALPHA_TEST stopped {scenario} {pid}")
                        if bystander.poll() is not None:
                            raise ValueError("停验波及旁观进程")
                bystander.stdin.close()
                if bystander.wait(timeout=2) != 0:
                    raise ValueError("旁观进程收尾异常")
                progress.write("bystander_exit", item, pid=bystander.pid)
            finally:
                for listener in listeners.values():
                    listener.close()
                try:
                    task.wait(timeout=10)
                    require_group_exit(task)
                finally:
                    stdout.seek(0)
                    stderr.seek(0)
                    output = stdout.read().decode(errors="replace")
                    records = stderr.read().decode(errors="replace")
                    print(output, end="", flush=True)
                    print(records, file=sys.stderr, end="", flush=True)
                    progress.write("exit", item, code=task.returncode)
        if named_result(output, task.returncode, {item.name}, host.found):
            raise subprocess.CalledProcessError(task.returncode or 1, args)
        if records.splitlines() != observations:
            raise ValueError("看护回收记录缺失、错绑或包含其他工作")


def terminal_component():
    raw = os.environ.get(MARKET_WASM)
    if not raw:
        raise ValueError(f"缺少 {MARKET_WASM}")
    path = Path(raw)
    if (str(path.resolve(strict=True)) != raw or path.name != "spot-probe.wasm"
            or path.name not in os.listdir(path.parent)):
        raise ValueError("末帧专项需要规范的只读 spot-probe.wasm")
    parent = tool_identity(path.parent.lstat())
    before = path.lstat()
    if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_size != 2_281_870
            or (before.st_mode | path.parent.stat().st_mode) & 0o222):
        raise ValueError("末帧专项组件或目录不符合只读要求")
    digest = target_digest(path, LINUX_INPUT_DIGESTS[PROBE])
    if tool_identity(before) != tool_identity(path.lstat()) or parent != tool_identity(path.parent.lstat()):
        raise ValueError("读取末帧组件期间原件发生变化")
    return raw, parent, tool_identity(before), digest


def run_worker_local(selected):
    supervised = selected == {MEMORY_STOP}
    if supervised:
        check_fault_scenarios()
        target_name, ordered = "storage", (MEMORY_STOP,)
    else:
        target_name, ordered = worker_selection(selected, linux=False)
    names = set(ordered)
    special = bool(names & (PRIVATE_PROBES | {MEMORY_STOP, PROBE}))
    allowed = {WORKER_INPUTS[name] for name in names & WORKER_INPUTS.keys()}
    check_local_inputs(allowed, strict=special)
    if special and (sys.platform != "darwin" or os.uname().machine != "arm64"):
        raise ValueError("本机专项需要 Mac arm64")
    if supervised:
        if os.environ.get("CARGO_BUILD_JOBS") != "1" or os.environ.get("RUST_TEST_THREADS") != "1":
            raise ValueError("本机监督专项必须在 Mac arm64 上单作业、单线程执行")
        check_verification_locks()
    component = terminal_component() if MARKET_WASM in allowed else None
    with nullcontext() if supervised else backend_output():
        return run_worker_cases(target_name, ordered, allowed, component, supervised)


def run_worker_cases(target_name, ordered, allowed, component, supervised):
    plan = [Case("mac", "local", name) for name in ordered]
    print("局部验证 worker-local", ordered, flush=True)
    progress = Progress("worker-local")
    completed = 0
    current = None
    status = 1
    host = None
    target_blocked = False

    def verify_target():
        nonlocal target_blocked
        target_blocked = True
        host.verify()
        if supervised:
            check_verification_locks()
        if component and terminal_component() != component:
            raise ValueError("末帧专项组件已更换")
        target_blocked = False

    try:
        progress.require()
        for key in allowed:
            if not os.environ.get(key):
                raise ValueError(f"缺少 {key}")
        started = time.monotonic_ns()
        host = HostTarget(target_name, WORKER_STORAGE_CASES | set(ordered), local=not supervised)
        target, found = host.path, host.found
        discovered = time.monotonic_ns()
        progress.write("discovery_end", source=host.source, host_target=host.identity[-1],
                       cached=host.cached, build_us=host.build_us,
                       discovery_us=(discovered - started) // 1000 - host.build_us, count=len(found))
        for item in plan:
            verify_target()
            current = item
            if item.name == MEMORY_STOP:
                memory_stop_case(host, item, progress)
                verify_target()
                check_verification_locks()
                progress.write("result", item, status="PASS")
                progress.require()
            else:
                schedule_case(target, os.environ, found, current, progress, verify_target=verify_target)
            completed += 1
            current = None
        status = 0
    except STORAGE_ERRORS as error:
        if isinstance(error, subprocess.CalledProcessError):
            status = error.returncode
        print(f"本地 Worker 验证失败 {error}", file=sys.stderr)
        if host is not None and current is None and not target_blocked:
            try:
                verify_target()
            except STORAGE_ERRORS as cleanup:
                print(f"本地 Worker 目标复核失败 {cleanup}", file=sys.stderr)
        for item in plan[completed:]:
            progress.write("result", item, status=unstarted_state(item, current, target_blocked))
    if host is not None and host.local:
        try:
            host.verify_source(final=True)
        except STORAGE_ERRORS as error:
            print(f"本地 Worker 源码收尾失败 {error}", file=sys.stderr)
            status = status or 1
    progress.finish(status, completed, len(plan))
    return status or int(progress.failed)


DEV_BRIDGES = ("onlyalpha-dev-database", "onlyalpha-dev-host")
DEV_DATABASES = {
    "postgres": ("postgres:18.6@sha256:4ef4dbc939d61acea57712655ddb4b4ab27419c913f94cca0cd57cb3ea3c2280",
                 25433, 5432, "/var/lib/postgresql"),
    "clickhouse": ("clickhouse/clickhouse-server:26.3@sha256:ad76fddfd4f1787b03cdc0045e0ccdf23a7508e1bc0301295f024389de323568",
                   28133, 8123, "/var/lib/clickhouse"),
}


def verify_database_topology(bridges, services):
    """交叉核对两库与各自网络端点。原内部网络可有留存端点，新桥仅允许两库。"""
    if len(bridges) != 2 or len(services) != 2:
        raise ValueError("开发库或网络数量不符")
    networks = {n["Name"]: n for n in bridges}
    if set(networks) != set(DEV_BRIDGES):
        raise ValueError("开发库网络名称不符")
    for name, bridge in networks.items():
        internal = name == DEV_BRIDGES[0]
        labels = bridge["Labels"]
        if (not re.fullmatch("[0-9a-f]{64}", bridge["Id"]) or bridge["Driver"] != "bridge"
                or bridge["Internal"] is not internal or bridge["EnableIPv6"] is not False
                or labels["com.docker.compose.project"] != "onlyalpha-dev"
                or labels["com.docker.compose.network"] != ("database" if internal else "host")):
            raise ValueError("开发库网络身份或隔离设置不符")
    host = networks[DEV_BRIDGES[1]]
    options = dict(host["Options"])
    if (host["Id"] == networks[DEV_BRIDGES[0]]["Id"]
            or options.pop("com.docker.network.enable_ipv4", "true") != "true"
            or options.pop("com.docker.network.enable_ipv6", "false") != "false"
            or options != {"com.docker.network.bridge.host_binding_ipv4": "127.0.0.1"}
            or len(host["Containers"]) != 2):
        raise ValueError("开发库专用网络有其他端点或未知路由配置")
    identity = []
    for (name, (image, local, port, target)), service in zip(DEV_DATABASES.items(), services):
        cid, configured, labels, health, attached, requested, active, mounts = service
        bindings = {f"{port}/tcp": [{"HostIp": "127.0.0.1", "HostPort": str(local)}]}
        if (not re.fullmatch("[0-9a-f]{64}", cid) or configured != image or health != "healthy"
                or labels["com.docker.compose.project"] != "onlyalpha-dev"
                or labels["com.docker.compose.service"] != name or set(attached) != set(networks)
                or requested != bindings or active != bindings):
            raise ValueError("开发库身份、健康、网络或实际回环端口不符")
        if (len(mounts) != 1 or mounts[0]["Type"] != "volume" or mounts[0]["Destination"] != target
                or mounts[0]["Name"] != f"onlyalpha-dev-{name}-data" or mounts[0]["RW"] is not True):
            raise ValueError("开发库卷或挂载位置不符")
        for network in DEV_BRIDGES:
            bridge = networks[network]
            endpoint = attached[network]
            member = bridge["Containers"][cid]
            if (endpoint["NetworkID"] != bridge["Id"] or not endpoint["EndpointID"]
                    or endpoint["EndpointID"] != member["EndpointID"]
                    or ipaddress.IPv4Address(endpoint["IPAddress"]) != ipaddress.IPv4Interface(member["IPv4Address"]).ip
                    or endpoint.get("GlobalIPv6Address") or member.get("IPv6Address")):
                raise ValueError("开发库网络端点不符")
            identity.append((cid, bridge["Id"], endpoint["EndpointID"], member["IPv4Address"]))
    if set(host["Containers"]) != {s[0] for s in services}:
        raise ValueError("开发库专用网络成员不符")
    return tuple(identity)


def database_endpoints():
    bridges = json.loads(inspect_output(["docker", "network", "inspect", *DEV_BRIDGES]))
    fields = ("Id", "Config.Image", "Config.Labels", "State.Health.Status", "NetworkSettings.Networks",
              "HostConfig.PortBindings", "NetworkSettings.Ports", "Mounts")
    # 仅读取公开元数据，禁止把含凭据的 Config.Env 和健康检查正文带入诊断。
    template = "[" + ",".join("{{json ." + field + "}}" for field in fields) + "]"
    rows = inspect_output(["docker", "inspect", "--type", "container", "--format", template,
                           *(f"onlyalpha-dev-{name}-1" for name in DEV_DATABASES)], text=True)
    identity = verify_database_topology(bridges, [json.loads(line) for line in rows.splitlines()])
    for _, port, _, _ in DEV_DATABASES.values():
        listeners = inspect_output(["lsof", "-nP", f"-iTCP:{port}", "-sTCP:LISTEN", "-Fn"], text=True)
        if [s for s in listeners.splitlines() if s.startswith("n")] != [f"n127.0.0.1:{port}"]:
            raise ValueError("开发库监听地址未限定为唯一 IPv4 回环")
    return identity


def require_direct_database(env, *, paired=True):
    if env.get("ONLYALPHA_CLICKHOUSE_URL") not in ("http://127.0.0.1:28133", "http://127.0.0.1:28133/"):
        raise ValueError("ClickHouse 未连接已验开发库")
    keys = ("USER", "POLICY_READER_USER") + (("INGEST_USER",) if paired else ())
    require_clickhouse_logins([env.get("ONLYALPHA_CLICKHOUSE_" + key, "") for key in keys])
    database = env.get("ONLYALPHA_POSTGRES_TEST_DATABASE", "")
    if not re.fullmatch("[a-z][a-z0-9_]*_test", database):
        raise ValueError("缺少独立 PostgreSQL 测试库")
    roles = set()
    for suffix in ("DSN", "BUILDER_DSN", "READER_DSN"):
        roles.add(login(env.get("ONLYALPHA_POSTGRES_" + suffix, ""), database))
    if len(roles) != 3:
        raise ValueError("PostgreSQL 测试登录未分离")
    for key, dsn in env.items():
        if not key.startswith("ONLYALPHA_") or not key.endswith("_DSN"):
            continue
        fields = postgres_fields(dsn)
        if (fields.get("host") != "127.0.0.1" or fields.get("port") != "25433"
                or fields.keys() - {"host", "port", "user", "password", "dbname", "sslmode"}
                or fields.get("sslmode", "disable") != "disable"
                or not re.fullmatch("[a-z][a-z0-9_]*_test", fields.get("dbname", ""))
                or fields["user"] in ("onlyalpha", "postgres")):
            raise ValueError("PostgreSQL 必须使用已验开发库的独立测试登录")


def require_clickhouse_logins(users):
    if len(set(users)) != len(users) or any(not re.fullmatch("[a-zA-Z0-9_]+", user)
                                            or user in ("onlyalpha", "default") for user in users):
        raise ValueError("ClickHouse 必须使用独立的测试登录")


PREFLIGHT_PG_DATABASES = (
    "BAD_LEDGER", "DISABLED_HISTORY", "DISABLED_FACTOR_ENQUEUE", "UNPRIVILEGED_FACTOR_ENQUEUE",
    "DEFERRABLE_FACTOR_REQUEST", "UNPROTECTED_HISTORY", "MISSING_HISTORY_FRONTIER",
    "HISTORY_WITHOUT_KEY", "CLOSED_CUT_WITHOUT_KEY",
)
PREFLIGHT_FIELDS = {
    "POSTGRES_DSN", "POSTGRES_BUILDER_DSN", "POSTGRES_READER_DSN",
    "POSTGRES_TEST_DATABASE", "POSTGRES_SEMANTIC_STORE_ID",
    "CLICKHOUSE_URL", "CLICKHOUSE_TEST_DATABASE", "CLICKHOUSE_USER", "CLICKHOUSE_PASSWORD",
    "CLICKHOUSE_ROLES", "CLICKHOUSE_STORAGE_POLICY",
    "CLICKHOUSE_POLICY_READER_USER", "CLICKHOUSE_POLICY_READER_PASSWORD",
    "PREFLIGHT_PG_UNDERPRIVILEGED_DSN", "PREFLIGHT_PG_OVERPRIVILEGED_DSN",
    "PREFLIGHT_CH_ROW_POLICY_DATABASE", "PREFLIGHT_CH_ROW_POLICY_USER", "PREFLIGHT_CH_ROW_POLICY_PASSWORD",
    "PREFLIGHT_CH_ROW_POLICY_AUDIT_USER", "PREFLIGHT_CH_ROW_POLICY_AUDIT_PASSWORD",
} | {f"PREFLIGHT_PG_{case}_{field}" for case in PREFLIGHT_PG_DATABASES
     for field in ("DATABASE", "NODE_DSN", "BUILDER_DSN", "READER_DSN")}

MANUAL_FIXTURES = {f"PREFLIGHT_PG_MANUAL_{case}_{field}" for case in ("FRESH", "ROLLBACK")
                   for field in ("DATABASE", "NODE_DSN")}
DATABASE_FIELDS = {key for key in PREFLIGHT_FIELDS if not key.startswith("PREFLIGHT_")}
BUSINESS_FIELDS = DATABASE_FIELDS | {
    "STORAGE_TEST_RUNTIME_GENERATION", "STORAGE_TEST_RUNTIME_GENERATION_B",
    "LINUX_RESEARCH_BIN_A", "LINUX_RESEARCH_BIN_B", "NATIVE_BUILD_PROOF_A", "NATIVE_BUILD_PROOF_B",
    "BACKTEST_PREPARATION_FIXTURE", "SOURCE_INSTALLATIONS", "BINANCE_SPOT_EXCHANGE_INFO_PATH",
    "BACKTEST_DAY_EVIDENCE_DIR", "SEMANTIC_STORE_ROOT", "OPERATOR_SUBJECT_ID",
}
INGEST_FIELDS = {"CLICKHOUSE_INGEST_USER", "CLICKHOUSE_INGEST_PASSWORD"}
STORAGE_FIELDS = {PREFIX + key for key in BUSINESS_FIELDS | INGEST_FIELDS | MANUAL_FIXTURES
                  | PREFLIGHT_FIELDS | {"STORAGE_TEST_ISSUER_DIRECTORY", "BACKTEST_MARKET_WASM"}}


def preflight_environment(config):
    """从当次只读配置投影出预检的精确字段，不继承整组环境。"""
    env = test_environment()
    for field in sorted(PREFLIGHT_FIELDS):
        key = PREFIX + field
        if key not in config or (field != "CLICKHOUSE_ROLES" and not config[key].strip()):
            raise ValueError(f"缺少预检配置 {key}")
        env[key] = config[key]
    require_direct_database(env, paired=False)
    if not re.fullmatch(UUID4_TEXT, env["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"]):
        raise ValueError("预检语义库标识不符")
    base = env["ONLYALPHA_POSTGRES_TEST_DATABASE"]
    databases = {base}
    logins = [login(env[PREFIX + field], base) for field in (
        "POSTGRES_DSN", "POSTGRES_BUILDER_DSN", "POSTGRES_READER_DSN",
        "PREFLIGHT_PG_UNDERPRIVILEGED_DSN", "PREFLIGHT_PG_OVERPRIVILEGED_DSN",
    )]
    for case in PREFLIGHT_PG_DATABASES:
        prefix = f"ONLYALPHA_PREFLIGHT_PG_{case}_"
        database = env[prefix + "DATABASE"]
        databases.add(database)
        logins.extend(login(env[prefix + role + "_DSN"], database) for role in ("NODE", "BUILDER", "READER"))
    if len(databases) != len(PREFLIGHT_PG_DATABASES) + 1 or len(set(logins)) != len(logins):
        raise ValueError("PostgreSQL 预检夹具库或登录重复")
    ch = {env[PREFIX + key] for key in ("CLICKHOUSE_TEST_DATABASE", "PREFLIGHT_CH_ROW_POLICY_DATABASE")}
    require_clickhouse_logins([env[PREFIX + key] for key in (
        "CLICKHOUSE_USER", "CLICKHOUSE_POLICY_READER_USER",
        "PREFLIGHT_CH_ROW_POLICY_USER", "PREFLIGHT_CH_ROW_POLICY_AUDIT_USER",
    )])
    if len(ch) != 2 or any(not re.fullmatch("[a-zA-Z_][a-zA-Z0-9_]*_test", db) for db in ch):
        raise ValueError("ClickHouse 预检夹具库不独立")
    return env


def verify_desktop_loopback(version, settings):
    # 仅接受已由管理方与设置界面核过的有效字段。旧键或冲突值不能单独授权。
    if (not re.fullmatch(r"\d+\.\d+\.\d+", version)
            or tuple(map(int, version.split("."))) < (4, 34, 0)
            or settings.get("HostNetworkingEnabled") is not True
            or "EnableHostNetworking" in settings
            or any(value is not False for key, value in settings.items()
                   if "enhancedcontainerisolation" in key.lower())):
        raise ValueError("无法确认 Docker Desktop 本机网络与隔离状态，未投递登录")


def require_development_loopback():
    """先核对现有服务。容器回环未明确启用时不向测试进程交付任何登录。"""
    if sys.platform == "darwin":
        path = Path.home() / "Library/Group Containers/group.com.docker/settings-store.json"
        platform = inspect_output(["docker", "version", "--format",
                                   "{{.Server.Platform.Name}} {{.Server.Os}}/{{.Server.Arch}}"], text=True)
        match = re.fullmatch(r"Docker Desktop (\d+\.\d+\.\d+) \(\d+\) linux/arm64\n", platform)
        verify_desktop_loopback(match[1] if match else "", json.loads(path.read_bytes()))
    elif sys.platform != "linux":
        raise ValueError("不能核实本机开发库的回环端点")
    return database_endpoints()


def new_connection(before, active):
    if not before < active or len(active) != len(before) + 1:
        raise ValueError("未观察到唯一新增的服务端连接")
    return next(iter(active - before))


def service_connections(endpoints):
    """仅由外层读取已验容器的连接表，不使用数据库登录或运行测试程序。"""
    connections = []
    for index, (_, _, port, _) in enumerate(DEV_DATABASES.values()):
        cid = endpoints[index * len(DEV_BRIDGES)][0]
        rows = inspect_output(["docker", "exec", cid, "cat", "/proc/net/tcp", "/proc/net/tcp6"], text=True)
        established = set()
        for line in rows.splitlines():
            fields = line.split()
            if not fields or fields[0] == "sl":
                continue
            if len(fields) < 10 or not fields[0].endswith(":"):
                raise ValueError("服务端连接记录不完整")
            if fields[3] == "01" and fields[1].endswith(f":{port:04X}") and int(fields[9]) > 0:
                established.add((fields[1], fields[2], fields[9]))
        connections.append(established)
    return connections


def verify_linux_endpoints(launcher, verify):
    launcher.verify()
    command = ([*linux_container(loopback=True), "-i",
                *linux_mount(launcher.files[launcher.executable], "/tests/launch"),
                "--entrypoint", "/tests/launch", LINUX_IMAGE] if launcher.build.container else launcher.command())
    endpoints = verify()
    before = service_connections(endpoints)
    with subprocess.Popen([*command, "check-endpoints"], env=clean_environment(), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0) as process:
        try:
            if fixture_line(process.stdout) != b"CONNECTED":
                raise ValueError("Linux 两库回环连接未就绪")
            active = service_connections(endpoints)
            observed = [new_connection(old, current) for old, current in zip(before, active, strict=True)]
            output, errors = process.communicate(b"CHECK\n", timeout=15)
            if process.returncode or output or errors:
                raise ValueError("Linux PostgreSQL 协议或 ClickHouse 健康响应不符")
        finally:
            if process.poll() is None:
                process.stdin.close()
                process.wait(timeout=15)
    if any(item in remaining for item, remaining in zip(observed, service_connections(endpoints), strict=True)):
        raise ValueError("本次核对的服务端连接未关闭")
    launcher.verify()
    verify()
    print("Linux 两库回环协议、服务端连接及关闭已核实", flush=True)


def require_isolated_role(purpose):
    """仅定位本批明确交付的用途。无配置时不搜索历史目录。"""
    if purpose not in ("preflight", "storage"):
        raise ValueError("验证用途未登记")
    root = Path.home() / ".config/onlyalpha/dev-33/current"
    path = root / ("preflight.env" if purpose == "preflight" else "storage")
    if not path.exists():
        raise ValueError(f"缺少本批 {purpose} 配置入口 {path}，未读取旧配对")
    for member in (root, path):
        info = member.lstat()
        if (member.resolve(strict=True) != member or info.st_uid != os.geteuid()
                or (member == root or purpose == "storage")
                and (not stat.S_ISDIR(info.st_mode) or stat.S_IMODE(info.st_mode) != 0o700)):
            raise ValueError("本批配置目录身份或权限不符")
    if purpose == "preflight" and (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                                   or stat.S_IMODE(info.st_mode) != 0o400 or info.st_size > MIB):
        raise ValueError("本批预检只接受独占只读原件")
    return path


def preflight_payload(config):
    expected = {PREFIX + key for key in PREFLIGHT_FIELDS}
    if config.keys() != expected or any(any(c in v for c in "\r\n\0") for v in config.values()):
        raise ValueError("预检输入字段缺失、越权或格式不符")
    projected = preflight_environment(config)
    return case_payload({key: projected[key] for key in expected})


def case_payload(settings):
    if not settings or any(not re.fullmatch("ONLYALPHA_[A-Z_0-9]+", key)
                           or any(c in value for c in "\r\n\0") for key, value in settings.items()):
        raise ValueError("本例输入包含非法字段")
    data = "".join(f"{key}={settings[key]}\n" for key in sorted(settings)).encode()
    if len(data) > MIB:
        raise ValueError("本例输入长度超限")
    return data


@contextmanager
def selected_space(purpose, *, mac_preflight=False):
    """仅对本批可变测试空间互斥，无库检查与普通构建不依赖此锁。"""
    import fcntl
    if mac_preflight and (purpose != "preflight" or sys.platform != "darwin" or os.uname().machine != "arm64"):
        raise ValueError("本机实库快测仅允许 Mac arm64 独立预检")
    check_local_inputs(linux=not mac_preflight)
    endpoints = database_endpoints if mac_preflight else require_development_loopback
    path = require_isolated_role(purpose)
    parent = path.parent
    fd = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        endpoint = endpoints()
        identity = tool_identity(path.lstat())

        def verify():
            if (require_isolated_role(purpose) != path or tool_identity(path.lstat()) != identity
                    or not os.path.samestat(parent.lstat(), os.fstat(fd))
                    or endpoints() != endpoint):
                raise ValueError("本批配置或开发库端点已经更换")
            return endpoint

        verify()
        yield path, verify
        verify()
    finally:
        os.close(fd)


def mac_preflight():
    """开发机直接访问已发布的两库回环端口。结果只归属 Mac。"""
    print("Mac 原生开发预检，独立于 Linux 正式验收", flush=True)
    with selected_space("preflight", mac_preflight=True) as (path, verify), backend_output():
        host = HostTarget("preflight", REQUIRED_PREFLIGHT_CASES)

        def unchanged():
            verify()
            host.verify()

        unchanged()
        return run_preflight([str(host.path)], host.found, pair_variables(path), unchanged)


def linux_preflight():
    """完整发现后才读取一组原件。编译和测试发现从不继承配置。"""
    with selected_space("preflight") as (path, verify), linux_build() as build:
        program = build.backend("preflight")
        found = program.discover(REQUIRED_PREFLIGHT_CASES)
        launcher = build.preflight_launcher()
        verify_linux_endpoints(launcher, verify)
        fields = pair_variables(path)
        return preflight(program, launcher, found, fields, verify)


def preflight(program, launcher, found, fields, verify):
    if program.build.container:
        command = [*linux_container(loopback=True), "-i",
                   *linux_mount(program.files[program.executable], "/tests/preflight"),
                   *linux_mount(launcher.files[launcher.executable], "/tests/launch"),
                   "--entrypoint", "/tests/launch", LINUX_IMAGE]
    else:
        command = program.command()

    def unchanged():
        verify()
        program.verify()
        if launcher:
            launcher.verify()

    return run_preflight(command, found, fields, unchanged, container=program.build.container)


def run_preflight(command, found, fields, unchanged, *, container=False):
    if found != REQUIRED_PREFLIGHT_CASES or len(found) != 19:
        raise ValueError("完整预检目标必须精确包含登记的 19 项")
    data = preflight_payload(fields)
    if container:
        env = clean_environment()
    else:
        command = [*command, "--format", "pretty", "--color", "never", "--test-threads=1"]
        env = {**fields, "RUST_TEST_THREADS": "1"}
    unchanged()
    try:
        result = subprocess.run(command, env=env, input=data if container else None,
                                stdin=None if container else subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300, check=False)
    finally:
        unchanged()
    # 失败时 libtest 可能包含驱动错误和输入，不能直接转发。
    output = result.stdout.decode()
    status = named_result(output, result.returncode, found, found)
    if status == 0 and not result.stderr:
        print(output, end="", flush=True)
        return 0
    for name in sorted(found):
        if f"test {name} ... FAILED" in output.splitlines():
            print("预检失败", name, file=sys.stderr)
    return status or 1


def run_local_preflight():
    """始终只运行配置解析反例。缺少正式授权时不从其他入口降级到此处。"""
    started = time.monotonic()
    if sys.platform != "darwin" or os.uname().machine != "arm64":
        raise ValueError("局部预检需要 Mac arm64 宿主")
    check_local_inputs(strict=True)
    if (len(REQUIRED_PREFLIGHT_CASES) != 19 or len(LOCAL_PREFLIGHT_CASES) != 2
            or not LOCAL_PREFLIGHT_CASES < REQUIRED_PREFLIGHT_CASES):
        raise ValueError("局部预检登记与完整预检不符")
    ready = time.monotonic()
    print(f"局部预检，前置核对 {ready-started:.3f}s", flush=True)
    with backend_output():
        host = HostTarget("preflight", REQUIRED_PREFLIGHT_CASES, local=True)
        # 内层反例也据此把单线程约束传给隔离的预检进程。
        status = host.run({"RUST_TEST_THREADS": "1"}, selected=LOCAL_PREFLIGHT_CASES)
    print(f"局部预检 2 项，退出码 {status}，其余 17 项未执行", flush=True)
    return status


def diagnostic_scope(area, selected):
    if not selected:
        return None
    if area == "storage-admission":
        return "admission"
    if area == "storage-takeover":
        if selected & FAULT_SCOPES.keys():
            for group, names in FAULT_GROUPS.items():
                if selected == set(names) or (len(selected) == 1 and selected <= set(names)):
                    return group.removesuffix("-faults")
            raise ValueError("故障专项只接受登记全组或单项")
        suites = {DIAGNOSTICS.get(name, name) for name in selected}
        for scope in ("queue", "spot", "process"):
            if suites <= TAKEOVER_GROUPS[scope]:
                return scope
    raise ValueError("诊断用例不属于同一接管空间")


def darwin_exclusive_lock(path):
    """Darwin 的 lsof 可能不显示 BSD flock。用 F_GETLK 只读核对整文件独占锁。"""
    import fcntl

    if sys.platform != "darwin" or path.resolve(strict=True) != path:
        raise ValueError("无法核实 Mac 验证锁路径")
    # Darwin struct flock: off_t start, len, pid_t pid, short type, whence.
    layout = struct.Struct("@qqihh")
    request = layout.pack(0, 0, 0, fcntl.F_WRLCK, os.SEEK_SET)
    with path.open("rb") as stream:
        info = os.fstat(stream.fileno())
        result = fcntl.fcntl(stream, fcntl.F_GETLK, request)
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                or layout.unpack(result) != (0, 0, -1, fcntl.F_WRLCK, os.SEEK_SET)):
            raise ValueError("未核实整文件独占验证锁")
        return info.st_dev, info.st_ino


STOP_LOCKS = (Path.home() / ".cache/onlyalpha/dev-verification.lock",
              Path.home() / ".config/onlyalpha/dev-33/lifecycle.lock")


def verify_stop_locks(locks, supervisor=None):
    expected = set()
    for path, fd in locks:
        st = os.fstat(fd)
        if (st.st_uid != os.geteuid() or (st.st_dev, st.st_ino) != darwin_exclusive_lock(path)
                or os.get_inheritable(fd)):
            raise ValueError("锁的路径、持有者或传递方式异常")
        for pid in (os.getpid(), supervisor):
            if pid is not None:
                expected.add((pid, fd, st.st_dev, st.st_ino, str(path)))
    rows = inspect_output(["/usr/sbin/lsof", "-nP", "-FpfDin", *(str(path) for path, _ in locks)],
                          text=True, timeout=2)
    actual = []
    pid = fd = dev = ino = None
    for field in rows.splitlines():
        if field.startswith("p"):
            pid = int(field[1:])
        elif field.startswith("f"):
            fd = int(field[1:])
            dev = ino = None
        elif field.startswith("D"):
            dev = int(field[1:], 0)
        elif field.startswith("i"):
            ino = int(field[1:])
        elif field.startswith("n"):
            actual.append((pid, fd, dev, ino, field[1:]))
    if (len(locks) != 2 or len(expected) != (4 if supervisor else 2)
            or len(actual) != len(expected) or set(actual) != expected):
        raise ValueError("持锁进程集合、原描述符或文件身份错误")
    return actual


@contextmanager
def hold_stop_locks(paths):
    with ExitStack() as stack:
        locks = []
        for path in paths:
            if path.parent.resolve(strict=True) != path.parent or path.parent.stat().st_uid != os.geteuid():
                raise ValueError("双锁目录来源不符")
            fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
            stack.callback(os.close, fd)
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != os.geteuid():
                raise ValueError("锁文件来源不符")
            subprocess.run(["/usr/bin/lockf", "-t", "0", str(fd)], pass_fds=(fd,), check=True, env={}, timeout=2)
            locks.append((path, fd))
        verify_stop_locks(locks)
        yield locks


def check_verification_locks():
    """只观察外层持有的锁，不在子进程再次申请或释放。"""
    paths = (Path.home() / ".cache/onlyalpha/dev-verification.lock",
             Path.home() / ".config/onlyalpha/dev-33/lifecycle.lock")
    expected = {str(path): darwin_exclusive_lock(path) for path in paths}
    parents = set()
    pid = os.getpid()
    while pid > 1 and pid not in parents:
        parents.add(pid)
        pid = int(inspect_output(["/bin/ps", "-o", "ppid=", "-p", str(pid)], text=True))
    # flock 的 l_pid 为 -1。排除打开同一原件的其他进程和来源不明的第二个描述符。
    records = inspect_output(["/usr/sbin/lsof", "-nP", "-FpfDin", *expected], text=True)
    held = {}
    owner = descriptor = device = inode = None
    for field in records.splitlines():
        if field.startswith("p"):
            owner = int(field[1:])
            descriptor = device = inode = None
        elif field.startswith("f"):
            descriptor = int(field[1:])
            device = inode = None
        elif field.startswith("D"):
            device = int(field[1:], 0)
        elif field.startswith("i"):
            inode = int(field[1:])
        elif field.startswith("n"):
            name = field[1:]
            if (owner not in parents or descriptor is None or expected.get(name) != (device, inode)
                    or held.setdefault(name, descriptor) != descriptor):
                raise ValueError("验证锁存在其他打开者或原件不匹配")
    if held.keys() != expected.keys() or any(darwin_exclusive_lock(p) != expected[str(p)] for p in paths):
        raise ValueError("未核实当前验证进程或其上级持有开发验证和生命周期双锁")


def allocation(scope, *, inventory=None):
    roles = ("admission", "takeover", "installation") if not scope else (
        ("diagnostic",) if scope == "admission" else ("admission", "diagnostic")
    )
    active = {}
    for role in roles:
        env = pair_variables(pair_directory(scope, role) / "host.env")
        store = env["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"]
        if store in active:
            raise ValueError("本批语义库重复")
        active[store] = (role, env)
    return active, check_pair_inventory(active, scope, inventory=inventory)


def image_scope(purpose, env):
    if purpose not in ("launch", "completion"):
        return None
    path = Path(env["ONLYALPHA_LINUX_RESEARCH_BIN_A"]).parent / "handoff-A.closure"
    if path.is_symlink() or not path.is_file() or path.stat().st_size > 8 * 1024 * 1024:
        raise ValueError("诊断闭包路径或大小无效")
    values = [line.partition("=")[2] for line in path.read_text().splitlines()
              if line.startswith("diagnostic_scope=")]
    if len(values) != 1:
        raise ValueError("诊断闭包范围不唯一")
    return values[0]


def verify_artifacts(purpose, actual, reference):
    if purpose in ("launch", "completion"):
        if not {actual["OnlyAlpha-A"], actual["OnlyAlpha-B"]}.isdisjoint(
            {reference["OnlyAlpha-A"], reference["OnlyAlpha-B"]}
        ) or any(actual[key] != reference[key] for key in ("storage", "spot-probe.wasm")):
            raise ValueError("诊断映像未隔离或公共工件不一致")
    elif actual != reference:
        raise ValueError("默认配对之间的验证工件不同")


@dataclass
class StoragePair:
    purpose: str | None
    runner: str
    active: dict
    identities: dict
    artifacts: dict
    raw: str | None
    jobs: tuple
    programs: StoragePrograms
    descriptions: dict = field(default_factory=dict, init=False, repr=False)

    @property
    def env(self):
        return self.active[self.runner][1]

    def verify_runner(self, runner, source_digest):
        group, env = self.active[runner]
        purpose = self.purpose if group == "diagnostic" else group
        expected = self.raw if runner == self.runner else None
        descriptions = self.descriptions.get(runner, {}).copy()
        actual = verify_linux_storage_runner(self.programs.storage, source_digest, purpose, env, expected,
                                             descriptions)
        if not actual or self.artifacts.setdefault(runner, actual) != actual:
            raise ValueError("配对、配置、源码、诊断范围或工件无法核实")
        self.descriptions[runner] = descriptions

    def verify(self, source_digest, *, all_runners):
        if self.identities != check_pair_inventory(self.active, self.purpose):
            raise ValueError("配对或签发身份已改变")
        for runner in self.active if all_runners else (self.runner,):
            self.verify_runner(runner, source_digest)

    def observe(self, boundary, progress):
        facts = self.programs.run(self.env, Case("linux", boundary, OBSERVER), progress)
        return history_snapshot(facts, self.env["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"], self.jobs)


def storage_pairs(groups, role, progress, source_digest, programs):
    pairs = {}
    inventory = {}
    reference_id = None
    reference_artifacts = None
    reference_original = None
    for purpose in groups:
        active, identities = allocation(purpose, inventory=inventory)
        runner = next(cid for cid, (group, _) in active.items() if group == role)
        reference = runner if purpose == "admission" else next(
            cid for cid, (group, _) in active.items() if group == "admission"
        )
        env = active[runner][1]
        raw = image_scope(purpose, env)
        jobs = tuple(diagnostic_jobs(raw, purpose, env)) if raw is not None else ()
        artifacts = {}
        pair = StoragePair(purpose, runner, active, identities, artifacts, raw, jobs, programs)
        if reference_id is None:
            pair.verify_runner(reference, source_digest)
            reference_id, reference_artifacts = reference, artifacts[reference]
            reference_original = (active[reference], identities[reference])
        elif reference_id != reference or reference_original != (active[reference], identities[reference]):
            raise ValueError("组间受理参考配对已改变")
        else:
            artifacts[reference] = reference_artifacts
        for cid, (group, _) in active.items():
            if cid == reference:
                continue
            pair.verify_runner(cid, source_digest)
            verify_artifacts(purpose if group == "diagnostic" else group, artifacts[cid], reference_artifacts)
        pairs[purpose] = pair
        progress.write("environment", purpose=purpose, artifacts=artifacts[runner], space=runner[:12],
                       scope_sha256=hashlib.sha256(raw.encode()).hexdigest() if raw else None)
    if len({pair.runner for pair in pairs.values()}) != len(pairs):
        raise ValueError("诊断组复用了同一语义库")
    return pairs


def check_versions(active, identities, programs, role, progress):
    """在写入前核实所有配对的实际库和部署身份。诊断空间不参与正式轮次。"""
    fresh = {}
    for runner, (group, env) in active.items():
        store = env["ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"]
        extension = Case("linux", group, CHECK_EXTENSION)
        facts = programs.run(env, extension, progress)
        issuer = identities[runner]
        fresh[group] = facts == [f"extension {store} V1 {issuer}"]
        if not fresh[group] and facts != [f"extension {store} V2 {issuer}"]:
            raise ValueError("无法核对签发身份或手工政策")
        if group == "installation" and not fresh[group]:
            raise ValueError("第二次首次安装要求独立全新 V1")
        if group == "takeover" and fresh[group]:
            raise ValueError("接管要求已启用的 V2")
        if group == "admission" and role in ("takeover", "installation", "diagnostic") and fresh[group]:
            raise ValueError("正式受理组尚未完成首次安装")
    return fresh[role]


def fixture_line(stream, limit=4096):
    if not select.select([stream], [], [], 30)[0]:
        raise ValueError("独立执行方未在原时限内到达屏障")
    line = stream.readline(limit + 1)
    if not line.endswith(b"\n") or len(line) > limit:
        raise ValueError("独立执行方的屏障回执不完整")
    return line[:-1]


def fixture_integer(value, bound=2147483647):
    if type(value) is not int or not 0 < value <= bound:
        raise ValueError("夹具的会话或登记标识无效")
    return value


class IssuerRegistration:
    """只有外层能在已核对的测试库上锁、撤权和恢复。只接收具名动作和被阻塞会话的编号。"""

    def __init__(self, database, namespace, login, subject):
        if (not re.fullmatch("[a-z][a-z0-9_]*_test", database)
                or not re.fullmatch(UUID4_TEXT, namespace) or not re.fullmatch("[a-zA-Z0-9_]+", login)
                or login in ("postgres", "onlyalpha") or not subject):
            raise ValueError("签发登记目标不属于隔离测试空间")
        self.database, self.namespace = database, namespace
        # 使用 UTF-8 字节比较主体，禁止插入外部 SQL 片段。
        self.selector = (f"semantic_store_id='{namespace}'::uuid AND login_name='{login}' "
                         f"AND convert_to(subject_id,'UTF8')=decode('{subject.encode().hex()}','hex')")
        self.connection = None
        self.lock = None
        self.disabled = False
        self.oid = None

    def send(self, instruction):
        self.connection.stdin.write((instruction + "\n").encode())
        self.connection.stdin.flush()
        return fixture_line(self.connection.stdout)

    def begin(self, purpose):
        if self.connection is not None or purpose not in ("registration_lock", "publication_lock"):
            raise ValueError("管理夹具屏障冲突")
        cid = require_development_loopback()[0][0]
        self.connection = subprocess.Popen([
            "docker", "exec", "-i", "--user", "postgres", cid, "sh", "-ec",
            'PGPASSWORD="${POSTGRES_PASSWORD:?}" exec psql -XqAtw -v ON_ERROR_STOP=1 -U "${POSTGRES_USER:?}" -d "$1"',
            "onlyalpha-storage-fixture", self.database,
        ], env=clean_environment(), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, bufsize=0)
        self.lock = purpose
        lock = ("LOCK TABLE public.backtest_release_issuance IN SHARE MODE;"
                if purpose == "publication_lock" else
                f"DO $$ BEGIN PERFORM pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-issuer:{self.namespace}',0)); END $$;")
        line = self.send(f"""BEGIN; SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='8s';
            {lock}
            SELECT pg_backend_pid(),login_oid,enabled FROM public.backtest_deployment_issuer
            WHERE {self.selector} AND login_oid=(SELECT oid FROM pg_roles WHERE rolname=login_name) AND current_database()='{self.database}'
              AND EXISTS (SELECT FROM public.research_deployment_semantic_store_binding
                          WHERE semantic_store_id='{self.namespace}'::uuid);
            \\echo checked""")
        if not re.fullmatch(rb"[0-9]+\|[0-9]+\|[tf]", line) or fixture_line(self.connection.stdout) != b"checked":
            raise ValueError("未确认唯一的原签发登记")
        pid, oid, enabled = line.split(b"|")
        oid = fixture_integer(int(oid), 4294967295)
        if self.oid is not None and self.oid != oid:
            raise ValueError("签发登录的实际身份已改变")
        self.oid = oid
        if (enabled == b"t") == self.disabled:
            raise ValueError("签发登记与本次观察不一致")
        return fixture_integer(int(pid))

    def close(self):
        if self.connection is not None:
            process, self.connection = self.connection, None
            self.lock = None
            process.stdin.close()
            process.stdout.close()
            if process.wait(timeout=10):
                raise ValueError("管理夹具退出异常，须查证原操作")

    def change(self, enabled):
        if self.lock != "registration_lock" or self.disabled != enabled:
            raise ValueError("签发登记更新顺序不符")
        if not enabled:
            self.disabled = True
        if self.send(f"""DO $$ BEGIN UPDATE public.backtest_deployment_issuer SET enabled={enabled}
            WHERE {self.selector} AND login_oid={self.oid}::oid AND enabled IS {not enabled};
            IF NOT FOUND THEN RAISE EXCEPTION 'missing original issuer'; END IF; END $$;
            COMMIT;
            SELECT enabled FROM public.backtest_deployment_issuer WHERE {self.selector} AND login_oid={self.oid}::oid;"""
                     ) != (b"t" if enabled else b"f"):
            raise ValueError("撤权或恢复的提交结果无法查证")
        self.disabled = not enabled
        self.close()

    def interrupt(self, pid):
        fixture_integer(pid)
        if self.lock != "publication_lock":
            raise ValueError("缺少本次发布事务屏障")
        if self.send(f"""SELECT pg_terminate_backend(pid,5000) FROM pg_stat_activity
            WHERE datname=current_database() AND pid={pid} AND usesysid={self.oid}::oid
            AND pg_backend_pid()=ANY(pg_blocking_pids(pid))
            AND EXISTS (SELECT FROM pg_locks WHERE pid={pid} AND NOT granted
                        AND relation='public.backtest_release_issuance'::regclass);
            ROLLBACK;""") != b"t":
            raise ValueError("不能证明被中断的是本次阻塞的签发事务")
        self.close()

    def restore(self):
        if not self.disabled:
            raise ValueError("没有本次撤权记录")
        self.begin("registration_lock")
        self.change(True)


NEGATIVE_LOGINS = {PREFIX + "POSTGRES_" + key for key in ("DSN", "READER_DSN", "BUILDER_DSN")}
INVALID_INSTALLATIONS = ("swapped", "incomplete", "fuel", "product", "fee", "period", "imprecise", "extra")
DEPLOYMENT_VIEW = "/run/onlyalpha-deployment"
ROLE_INPUTS = "storage_deployment_role_inputs"
ISSUER_SNAPSHOTS = "storage_deployment_revoked_snapshots"
COMMIT_RELAY = "storage_deployment_commit_reply_relay"


def deployment_choice(original, version, variant):
    """变异只在本次隔离副本中发生，所有尝试使用同一新规则版本。"""
    choice = json.loads(original)
    settings = choice["configuration"]
    settings["rule_version"] = version
    market = choice["execution_market"]
    match variant:
        case "swapped":
            market["artifact_sha256"], choice["artifact_sha256"] = choice["artifact_sha256"], market["artifact_sha256"]
        case "incomplete":
            del market["budget"]["max_tables"]
        case "fuel":
            market["budget"]["max_fuel_per_call"] = 49_999_999
        case "product":
            market["selected_product"] = "CRYPTO_USDM"
        case "fee":
            choice["simulation"]["fee_rate"] = "0"
        case "period":
            settings["period_minutes"] = 3
        case "imprecise":
            settings["captured_at_ns"] += 1
        case "extra":
            market["source_ref"] = "exchangeInfo#another"
        case _:
            if variant not in NEGATIVE_LOGINS | {"issuer", "withhold"}:
                raise ValueError("签发反例未登记")
    return choice


def fixture_record(path, value):
    data = compact_json(value)
    if len(data) > 16384:
        raise ValueError("隔离签发配置过长")
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o400), "wb") as output:
        output.write(data)


def deployment_mounts(directory, issuer):
    # 父目录以只读方式投递，必须提前留出子挂载点。登录内容只来自单独的只读原件。
    (directory / "issuer.json").touch(mode=0o400, exist_ok=False)
    return linux_mount(directory, DEPLOYMENT_VIEW) + linux_mount(issuer, DEPLOYMENT_VIEW + "/issuer.json")


def source_arguments(context, generation, variant, args):
    if not isinstance(args, list) or not all(isinstance(s, str) and 0 < len(s) <= 256 for s in args):
        raise ValueError("签发操作参数不完整")
    if args == ["issue-backtest-release", generation]:
        return
    if (variant not in NEGATIVE_LOGINS | {"issuer"} or len(args) != 8
            or args[0] not in ("grant-backtest-source", "revoke-backtest-source")
            or not re.fullmatch(UUID4_TEXT, args[1]) or not re.fullmatch(UUID4_TEXT, args[3])
            or not re.fullmatch("[0-9a-f]{64}", args[4]) or args[2] not in (
                "onlyalpha-storage-operator", context["peer_subject"])):
        raise ValueError("签发操作超出本次准备范围")
    local = context["local"]
    if args[3:] == [local[k] for k in ("integration_id", "integration_revision_fingerprint",
                                       "source_id", "environment", "instrument_id")]:
        return
    if args[5:] != ["binance.spot.market_data.live", "GLOBAL", "BTCUSDT.BINANCE"]:
        raise ValueError("签发来源与本次现货用例不符")


def market_rule_inputs(directory):
    """只按已认证的两件 WASM 与同一份官方快照取原件，无需读取任何登录或签发配置。"""
    inputs = {}
    for digest, ext, size in ((SPOT_HISTORY_SHA256, "wasm", 1_189_672),
                              (LINUX_INPUT_DIGESTS[PROBE], "wasm", 2_281_870),
                              (SPOT_SNAPSHOT_SHA256, "json", 5_428)):
        name = f"{digest}.{ext}"
        data = role_record(directory / name, size)
        if len(data) != size or hashlib.sha256(data).hexdigest() != digest:
            raise ValueError("签发安装输入与认证的内容不符")
        inputs[name] = data
    return inputs


def development_rule(namespace):
    """本期 BTCUSDT 单日样本的 V2 部署选择。实际签发仍由 Rust 宿主验证组件。"""
    if not re.fullmatch(UUID4_TEXT, namespace):
        raise ValueError("规则选择缺少本批语义库")
    plugin = dict(plugin_id="onlyalpha-market-crypto", plugin_version="0.11.1")
    budget = dict(max_memory_bytes=16777216, max_table_elements=10000, max_instances=16,
                  max_tables=16, max_memories=4, max_fuel_per_call=50000000,
                  max_certification_fuel=50000000, max_artifact_bytes=16777216,
                  max_host_lift_bytes=16777216, max_snapshot_bytes=262144, max_output_items=100000)
    product = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN"
    return dict(
        **plugin, schema_version=2, semantic_store_id=namespace, profile="BTC_SPOT_NEXT_OPEN_BACKTEST_V1",
        world="onlyalpha:provider/market-history-provider@1.0.0", artifact_sha256=SPOT_HISTORY_SHA256,
        snapshot_sha256=SPOT_SNAPSHOT_SHA256,
        configuration=dict(schema_version=1, rule_version="spot-2026-12-01", market="CRYPTO_SPOT",
                           instrument="BTCUSDT.BINANCE", calendar="UTC_CONTINUOUS", basis="FROZEN_SIMULATION",
                           period_minutes=1, from_ns=1796083200000000000, until_ns=1796169600000000000,
                           captured_at_ns=1797675174874000000, snapshot_sha256=SPOT_SNAPSHOT_SHA256),
        execution_market=dict(**plugin, implementation="rust-component", host_runtime_version="onlyalpha-wasm-host/3.0.0",
                              products=["CRYPTO_SPOT", "CRYPTO_USDM", product], selected_product=product,
                              world="onlyalpha:provider/market-provider@1.0.0", component_handles=16,
                              artifact_sha256=LINUX_INPUT_DIGESTS[PROBE], budget=budget),
        simulation=dict(basis="FROZEN_SIMULATION", reference_policy="MODEL_NEXT_OPEN", initial_cash="10000",
                        currency="USDT", positions=[], buy_multiplier="1.0002", sell_multiplier="0.9998",
                        fee_rate="0.001", fee_currency="USDT"),
    )


def selected_market_inputs(directory, namespace):
    choice = role_record(directory / "backtest-market-rule.json", 16384)
    if choice != compact_json(development_rule(namespace)):
        raise ValueError("验柱、执行与官方规则原件未配套")
    return choice, market_rule_inputs(directory / "market-rule-inputs")


@contextmanager
def preparation_lock():
    """按原顺序取得开发库生命周期锁和 current 互斥。未公布分配也可准备。"""
    import fcntl
    path = STOP_LOCKS[1]
    with os.fdopen(os.open(path, os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK), "r+b") as stream:
        info = os.fstat(stream.fileno())
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_uid != os.geteuid()
                or path.resolve(strict=True) != path):
            raise ValueError("开发生命周期锁来源不符")
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with selected_space("storage") as (_, verify):
            def unchanged():
                if not os.path.samestat(path.lstat(), info):
                    raise ValueError("开发生命周期锁已更换")
                return verify()

            yield unchanged
            unchanged()


def preparation_directory(lane, batch, purpose):
    if lane not in ("diagnostics", "formal"):
        raise ValueError("本机测试分配范围不符")
    target = pair_root(lane == "diagnostics", batch, purpose)
    allocation = target.parents[1] / "allocation"
    staging = target
    if os.path.lexists(allocation):
        if (role_record(allocation, 257).decode("ascii").removesuffix("\n") != batch
                or os.path.lexists(target)):
            raise ValueError("本批用途已有分配或与在用批次冲突")
        staging = target.with_name("." + purpose + ".preparing")
    return private_directory(staging), target


def write_development_handoff(lane, batch, purpose, artifacts, originals):
    """仅写入未启用空间。失败保留已写内容，不尝试补写或公布 allocation。"""
    staging, _ = preparation_directory(lane, batch, purpose)
    if set(originals) != set(HANDOFF_FILES):
        raise ValueError("测试原件必须是完整的两套交接")
    for name, data in originals.items():
        if role_record(artifacts / name, 8 * MIB) != data:
            raise ValueError("核验后的交接原件发生变化")
    flags = os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW
    with ExitStack() as handles:
        parent = os.open(staging, flags)
        handles.callback(os.close, parent)
        os.mkdir("approved", mode=0o700, dir_fd=parent)
        directory = os.open("approved", flags, dir_fd=parent)
        handles.callback(os.close, directory)
        for name in HANDOFF_FILES:
            fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o400, dir_fd=directory)
            with os.fdopen(fd, "wb") as output:
                output.write(originals[name])
                output.flush()
                os.fsync(output.fileno())
        check_handoff(staging / "approved", artifacts, originals)
        if (preparation_directory(lane, batch, purpose)[0] != staging
                or not os.path.samestat(os.fstat(parent), staging.lstat())
                or not os.path.samestat(os.fstat(directory), (staging / "approved").lstat())):
            raise ValueError("交接期间测试空间被替换")


def prepare_development_handoff(lane, batch, purpose, *, scope=None):
    """外层显式调用。构建、发现、运行用例均不调用本入口。"""
    with preparation_lock() as verify, linux_build() as build:
        staging, target = preparation_directory(lane, batch, purpose)
        pair = private_directory(staging / "pair1")
        if os.path.lexists(staging / "approved"):
            raise ValueError("已有测试交接现场，须先查证原操作")
        program = build.backend("storage")
        verify_linux_endpoints(build.preflight_launcher(), verify)
        config = pair_variables(pair / "host.env")
        namespace = config[PREFIX + "POSTGRES_SEMANTIC_STORE_ID"]
        active = {namespace: (purpose, config)}
        identity = check_pair_inventory(active, None, staging=(pair, target / "pair1"))
        artifacts = storage_artifacts(config)
        source = verification_source_sha256(build.source)
        originals = {}
        actual = verify_storage_candidates(program, source, purpose, config, scope, originals=originals)
        selected_market_inputs(staging / "rule-choice-A", namespace)
        public = pair_variables(staging / "issuer.env")
        issuer = IssuerRegistration(config[PREFIX + "POSTGRES_TEST_DATABASE"], namespace,
                                    public[PREFIX + "ISSUER_LOGIN"], public[PREFIX + "ISSUER_SUBJECT"])
        program.verify()
        build.verify()
        verify()
        try:
            issuer.begin("registration_lock")
            if (identity != check_pair_inventory(active, None, staging=(pair, target / "pair1"))
                    or preparation_directory(lane, batch, purpose) != (staging, target)
                    or any(target_digest(artifacts / name) != digest for name, digest in actual.items())):
                raise ValueError("本批测试空间或工件已改变")
            write_development_handoff(lane, batch, purpose, artifacts, originals)
        finally:
            issuer.close()
        print("本机测试交接已复核，尚未启用", lane, batch, purpose, source, flush=True)


class DeploymentCases:
    """单次受理复核。命令、挂载、测试角色和管理操作由外层根据本次分配确定。"""

    def __init__(self, programs, config):
        if not programs.storage.build.container or programs.launcher is None:
            raise ValueError("缺少与业务分离的部署文件视图")
        self.programs = programs
        self.config = config
        require_direct_database(config)
        self.namespace = config[PREFIX + "POSTGRES_SEMANTIC_STORE_ID"]
        self.database = config[PREFIX + "POSTGRES_TEST_DATABASE"]
        self.generation = config[PREFIX + "STORAGE_TEST_RUNTIME_GENERATION"]
        self.owners = Path(config[PREFIX + "SEMANTIC_STORE_ROOT"])
        self.artifacts = storage_artifacts(config)
        self.approved = approval_directory(programs.storage.build, config)
        self.issuer = Path(config[PREFIX + "STORAGE_TEST_ISSUER_DIRECTORY"]) / "issuer.json"
        rule_dir = self.approved.parent / "rule-choice-A"
        identity = pair_variables(self.issuer.parents[1] / "issuer.env")
        self.login = identity[PREFIX + "ISSUER_LOGIN"]
        self.subject = identity[PREFIX + "ISSUER_SUBJECT"]
        self.admin = IssuerRegistration(self.database, self.namespace, self.login, self.subject)
        self.roles = {"issuer": self.issuer, "withhold": self.issuer.with_name("withhold.json"),
                      PREFIX + "POSTGRES_DSN": self.issuer.with_name("node.json"),
                      PREFIX + "POSTGRES_BUILDER_DSN": self.issuer.with_name("builder.json"),
                      PREFIX + "POSTGRES_READER_DSN": self.issuer.with_name("reader.json")}
        self.identities = self.role_identities()
        self.choice, self.inputs = selected_market_inputs(rule_dir, self.namespace)
        self.version = "issuance-" + str(uuid4())
        if not {COMMIT_RELAY, ROLE_INPUTS, ISSUER_SNAPSHOTS} <= programs.found:
            raise ValueError("缺少独立部署辅助目标")
        self.pending = self.relay = self.scratch = None
        self.started = False

    def role_identities(self):
        result = {}
        for path in self.roles.values():
            info = path.lstat()
            if (path.resolve(strict=True) != path or not stat.S_ISREG(info.st_mode)
                    or info.st_uid != os.getuid() or info.st_nlink != 1 or stat.S_IMODE(info.st_mode) != 0o400
                    or not 0 < info.st_size <= 16384):
                raise ValueError("签发角色原件缺失、可写或归属不符")
            result[path] = tool_identity(info)
        return result

    def preflight(self):
        mounts = []
        logins = {}
        for role, path in self.roles.items():
            mounts += linux_mount(path, DEPLOYMENT_VIEW + "/" + path.name)
            logins[path.stem] = login(self.config[role], self.database) if role in NEGATIVE_LOGINS else self.login
        # 非签发反例必须与实际完成业务登录的原件逐字节一致，不能把密码错误当成撤权。
        bindings = {path.stem: hashlib.sha256(self.config[role].encode()).hexdigest()
                    for role, path in self.roles.items() if role in NEGATIVE_LOGINS}
        data = dict(semantic_store_id=self.namespace, database=self.database, subject=self.subject,
                    logins=logins, bindings=bindings)
        with self.helper(ROLE_INPUTS, mounts) as child:
            child.stdin.write(json.dumps(data, separators=(",", ":")).encode() + b"\n")
            line = fixture_line(child.stderr)
            if not re.fullmatch(rb"ROLE_INPUTS [0-9]{5}", line):
                raise ValueError("未确认签发原件相互独立")
            self.port = fixture_integer(int(line.split()[1]), 65535)
            self.completed_helper(child, ROLE_INPUTS, b"")
        if self.role_identities() != self.identities:
            raise ValueError("签发原件在核验期间被替换")
        try:
            self.admin.begin("registration_lock")
        finally:
            self.admin.close()

    def bind_context(self, path):
        data = role_record(path, 131072)
        context = json.loads(data)
        if (path.name != hashlib.sha256(data).hexdigest() + ".json" or context["context_id"] != path.parent.name
                or not re.fullmatch(UUID4_TEXT, path.parent.name) or context["semantic_store_id"] != self.namespace
                or context["generation"] != self.generation or not re.fullmatch(
                    "onlyalpha-storage-observer-" + UUID4_TEXT, context["peer_subject"])):
            raise ValueError("来源签发与本批准备上下文不一致")
        self.context = context

    def helper(self, name, mounts=()):
        program = self.programs.storage
        if name not in (ISSUER_SNAPSHOTS, COMMIT_RELAY, ROLE_INPUTS) or name not in self.programs.found:
            raise ValueError("缺少部署专项辅助目标")
        return subprocess.Popen([
            *linux_container(loopback=name != ROLE_INPUTS), "-i", *mounts,
            *linux_mount(program.files[program.executable], "/tests/storage"),
            "--entrypoint", "/tests/storage", LINUX_IMAGE,
            "--ignored", "--exact", name, "--format", "pretty", "--color", "never", "--test-threads=1",
        ], env=clean_environment(), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, bufsize=0)

    def completed_helper(self, process, name, expected):
        stdout, stderr = process.communicate(timeout=30)
        if stderr != expected or named_result(stdout.decode(), process.returncode, {name}, self.programs.found):
            raise ValueError("签发专项未收到完整证明")

    def snapshots(self, fingerprint, first, second):
        if self.role_identities() != self.identities:
            raise ValueError("撤权前签发原件已更换")
        if (not re.fullmatch("[0-9a-f]{64}", fingerprint) or first == second
                or not all(re.fullmatch(UUID4_TEXT, op) for op in (first, second))):
            raise ValueError("撤权旧快照缺少原操作")
        path = self.owners / "runtime/backtest-release-manifests" / (fingerprint + ".json")
        candidate = json.loads(role_record(path, 131072))
        if (candidate["release_manifest_fingerprint"] != fingerprint
                or candidate["semantic_store_id"] != self.namespace
                or candidate["runtime_generation_fingerprint"] != self.generation
                or candidate["market_rule"]["rule_version"] != self.version):
            raise ValueError("未提交的发布正文与本次签发不符")
        data = dict(namespace=self.namespace, database=self.database, login=self.login, candidate=candidate,
                    source=self.context["query"], operations=[first, second])
        with self.helper(ISSUER_SNAPSHOTS, linux_mount(self.issuer, DEPLOYMENT_VIEW + "/issuer.json")) as child:
            child.stdin.write(json.dumps(data, separators=(",", ":")).encode() + b"\n")
            line = fixture_line(child.stderr)
            if not re.fullmatch(rb"SNAPSHOTS [1-9][0-9]* [1-9][0-9]*", line):
                raise ValueError("未确认两种隔离级别的原签发快照")
            sessions = {int(pid) for pid in line.split()[1:]}
            if len(sessions) != 2 or self.admin.begin("registration_lock") in sessions:
                raise ValueError("撤权和签发共用会话")
            self.admin.change(False)
            child.stdin.write(b'"DISABLED"\n')
            self.completed_helper(child, ISSUER_SNAPSHOTS, b"")
            self.admin.restore()
        return "SNAPSHOTS"

    def ready(self, variant, args):
        source_arguments(self.context, self.generation, variant, args)
        if self.pending is not None or self.admin.connection is not None:
            raise ValueError("上一签发操作尚未完成")
        self.can_lock = ("registration_lock" if args[0] == "grant-backtest-source" else
                         "publication_lock" if args[0] == "issue-backtest-release" else None) if variant == "issuer" else None
        choice = deployment_choice(self.choice, self.version, variant)
        if self.role_identities() != self.identities:
            raise ValueError("本次签发凭据已改变")
        runtime = runtime_mounts(self.artifacts, "A")
        self.scratch = tempfile.TemporaryDirectory()
        directory = Path(self.scratch.name).resolve(strict=True)
        fixture_record(directory / "backtest-market-rule.json", choice)
        inputs = directory / "market-rule-inputs"
        inputs.mkdir(mode=0o700)
        for name, data in self.inputs.items():
            with os.fdopen(os.open(inputs / name, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o400), "wb") as output:
                output.write(data)
        mounts = deployment_mounts(directory, self.roles.get(variant, self.issuer))
        if variant == "withhold":
            self.relay = self.helper(COMMIT_RELAY)
            self.relay.stdin.write(f"{self.port}\n".encode())
            if fixture_line(self.relay.stderr) != f"release relay listening {self.port}".encode():
                raise ValueError("未能核实本例回环代理")
        launcher = self.programs.launcher
        self.pending = subprocess.Popen([
            *linux_container(loopback=True), "-i", *mounts,
            *linux_mount(self.approved, "/run/onlyalpha-approved"),
            *linux_mount(self.owners, "/owners", writable=True),
            *runtime,
            *linux_mount(launcher.files[launcher.executable], "/tests/launch"),
            "--entrypoint", "/tests/launch", LINUX_IMAGE, "deployment", *args,
        ], env=clean_environment(), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, bufsize=0)
        if fixture_line(self.pending.stdout) != b"READY":
            raise ValueError("部署入口未到达启动屏障")
        return "READY"

    def finish(self):
        stdout, stderr = self.pending.communicate(timeout=30)
        code = self.pending.returncode
        self.pending = None
        self.started = False
        if self.relay is not None:
            self.completed_helper(self.relay, COMMIT_RELAY, b"release COMMIT withheld\n")
            self.relay = None
        self.scratch.cleanup()
        self.scratch = None
        if code == 0 and not stderr and 0 < len(stdout) <= 131072:
            return {"code": code, "receipt": json.loads(stdout)}
        if code == 1 and not stdout and re.fullmatch(rb"[A-Z_]{1,100}\n?", stderr):
            return {"code": code, "error": stderr.strip().decode()}
        raise ValueError("未取得正式部署命令的唯一回执或拒绝码")

    def dispatch(self, message):
        match message:
            case ["ready", str(variant), list(args)]:
                return self.ready(variant, args)
            case ["start"] if self.pending is not None and not self.started:
                self.pending.stdin.write(b"START\n")
                self.pending.stdin.close()
                self.pending.stdin = None
                self.started = True
                return "STARTED"
            case ["finish"] if self.started and self.admin.connection is None:
                return self.finish()
            case ["registration", oid, login, subject] if self.pending is None:
                if (fixture_integer(oid, 4294967295), login, subject) == (self.admin.oid, self.login, self.subject):
                    return "MATCH"
            case ["registration_lock" | "publication_lock" as action] if (
                    self.pending is not None and not self.started and self.can_lock == action):
                return self.admin.begin(action)
            case ["disable"] if self.started:
                self.admin.change(False)
                return "DISABLED"
            case ["restore"] if self.pending is None:
                self.admin.restore()
                return "RESTORED"
            case ["interrupt", pid] if self.started:
                self.admin.interrupt(pid)
                return "INTERRUPTED"
            case ["snapshots", str(fp), str(first), str(second)] if self.pending is None:
                return self.snapshots(fp, first, second)
        raise ValueError("签发或管理动作未登记、错配或错序")

    def observations(self, child):
        marker = b"ONLYALPHA_ISSUANCE "
        try:
            for line in child.stderr:
                if not line.startswith(marker):
                    yield line
                    continue
                if len(line) > 16384 or not line.endswith(b"\n"):
                    raise ValueError("独立执行方收到不完整请求")
                reply = self.dispatch(json.loads(line[len(marker):]))
                child.stdin.write(json.dumps(reply, separators=(",", ":")).encode() + b"\n")
                child.stdin.flush()
            if (self.pending is not None or self.admin.connection is not None or self.admin.disabled
                    or self.role_identities() != self.identities):
                raise ValueError("签发操作或撤权尚未收尾")
        finally:
            child.stdin.close()
            try:
                self.admin.close()
            finally:
                if self.admin.disabled:
                    self.admin.restore()
            for process in (self.pending, self.relay):
                if process is not None:
                    process.communicate(timeout=30)
            if self.scratch is not None:
                self.scratch.cleanup()


def case_fields(env, name, *, deployment=None):
    if name not in REQUIRED_STORAGE_ADMISSION_CASES | TAKEOVER_DISCOVERY | {OBSERVER, CHECK_EXTENSION}:
        raise ValueError("未登记的配对验证用途")
    if name in PRIVATE_PROBES | WORKER_SCHEDULE_CASES:
        raise ValueError("无库用例禁止接收业务配置")
    if name == RECHECK:
        if deployment is None or deployment.admin.oid is None or env != {
                **deployment.config, PreparationContext.variable: env.get(PreparationContext.variable)}:
            raise ValueError("准备复核需要本次独立签发及撤权执行方")
        deployment.bind_context(Path(env[PreparationContext.variable]))
    if name in OBSERVATION_DENIALS:
        return {PREFIX + key: env[PREFIX + key] for key in DATABASE_FIELDS if key.startswith("POSTGRES_")}
    if name == MIGRATION:
        return {PREFIX + key: env[PREFIX + key] for key in DATABASE_FIELDS | MANUAL_FIXTURES}
    fields = set(BUSINESS_FIELDS)
    if ((name in TAKEOVER_DISCOVERY and name != CAPABILITIES)
            or name in V2_ADMISSION | {RECHECK} or name.startswith(("storage_dataset_v2_", "research_dataset::"))):
        fields.update(INGEST_FIELDS)
    if name == OBSERVER:
        # Queue::open 同样执行双库只读预检。诊断队列还要从 A 的实际能力重建作用域。
        fields = DATABASE_FIELDS | {"LINUX_RESEARCH_BIN_A", "STORAGE_TEST_RUNTIME_GENERATION"}
    if name in PREPARATION_PAIR:
        fields.add("STORAGE_TEST_PREPARATION_CONTEXT")
    return {PREFIX + field: env[PREFIX + field] for field in fields}


def case_inputs(build, config, values, name, fixtures):
    """只映射程序和选定输入。配对文件、签发目录、构建源码、工具和引擎均不投递。"""
    if name in OBSERVATION_DENIALS or name == MIGRATION:
        return []
    artifacts = storage_artifacts(config)
    owners = Path(config[PREFIX + "SEMANTIC_STORE_ROOT"])
    approved = approval_directory(build, config)
    fixed = {
        "LINUX_RESEARCH_BIN_A": "/artifacts/OnlyAlpha-A",
        "LINUX_RESEARCH_BIN_B": "/artifacts/OnlyAlpha-B",
        "NATIVE_BUILD_PROOF_A": "/artifacts/handoff-A.json",
        "NATIVE_BUILD_PROOF_B": "/artifacts/handoff-B.json",
    }
    mounts = []
    if build.container:
        mounts += linux_mount(approved, "/run/onlyalpha-approved")
        mounts += runtime_mounts(artifacts, "A") if name == OBSERVER else runtime_mounts(artifacts, "A", "B")
        if name != OBSERVER:
            mounts += linux_mount(owners, "/owners", writable=True)
            values[PREFIX + "SEMANTIC_STORE_ROOT"] = "/owners"
    names = ("handoff-A.closure",) if name == OBSERVER else (
        "handoff-A.closure", "handoff-B.closure", "handoff-A.json",
        "handoff-B.json", "source-snapshot.json", "cargo-lock.txt", "cargo-closure.txt", "rustc-version.txt",
    )
    for member in names:
        path = artifacts / member
        if build.container:
            mounts += linux_mount(path, "/artifacts/" + member)
        elif artifacts != Path("/artifacts"):
            raise ValueError("原生 Linux 的测试输入与固定工件目录不符")
    for key, target in fixed.items():
        if PREFIX + key in values:
            values[PREFIX + key] = target
    for suffix, destination in (
        ("BACKTEST_PREPARATION_FIXTURE", "/selection/fixture.json"),
        ("SOURCE_INSTALLATIONS", "/sources"),
        ("BINANCE_SPOT_EXCHANGE_INFO_PATH", "/rules/exchange.json"),
        ("BACKTEST_DAY_EVIDENCE_DIR", "/inputs/day"),
        ("STORAGE_TEST_PREPARATION_CONTEXT", None),
    ):
        key = PREFIX + suffix
        if key not in values:
            continue
        path = Path(values[key])
        if path.resolve(strict=True) != path or any(
                path.is_relative_to(p) or p.is_relative_to(path)
                for p in (require_isolated_role("storage").parent, ROOT, Path.home() / ".cargo")):
            raise ValueError("配对原件与受保护输入交叠或路径不规范")
        if suffix == "BINANCE_SPOT_EXCHANGE_INFO_PATH":
            target_digest(path, SPOT_SNAPSHOT_SHA256)
        if suffix == "BACKTEST_DAY_EVIDENCE_DIR":
            files = day_originals(path)
            if build.container:
                for member in files:
                    mounts += linux_mount(path / member, Path(destination) / member)
        elif build.container:
            if key == PreparationContext.variable:
                directory = path.parent if name == RECHECK else path
                destination = "/context/" + directory.name
                mounts += linux_mount(directory, destination, writable=name == PREPARATION)
                if name == RECHECK:
                    destination += "/" + path.name
            else:
                mounts += linux_mount(path, destination)
        if build.container:
            values[key] = destination
    for fixture in fixtures:
        target = "/artifacts/" + fixture.executable.name
        if (name == PREPARATION and target.endswith("/fail-sync")
                or name == "factor_build::storage_factor_build_certifies_exact_parameters_and_reads_ready"
                and target.endswith("/storage-second")):
            original = fixture.files[fixture.executable]
            if build.container:
                mounts += linux_mount(original, target)
            elif target_digest(Path(target)) != fixture.identities[fixture.executable][-1]:
                raise ValueError("辅助程序与同批实际构建不符")
    return mounts


@dataclass
class StoragePrograms:
    storage: LinuxProgram
    checks: LinuxProgram
    launcher: LinuxProgram | None
    fixtures: tuple
    found: set
    preflight_cases: set

    def verify(self):
        for program in (self.storage, self.checks, self.launcher, *self.fixtures):
            if program is not None:
                program.verify()

    def run(self, config, item, progress, *, deployment=None):
        program = self.storage
        self.verify()
        if item.name in PRIVATE_PROBES | WORKER_SCHEDULE_CASES:
            private = item.name in PRIVATE_PROBES
            inputs = []
            for key in linux_worker_inputs([item.name]):
                path = (Path(config[MARKET_WASM]) if key == PROBE else
                        Path(config[PREFIX + "BACKTEST_DAY_EVIDENCE_DIR"]) / "spot/original.csv")
                target_digest(path, LINUX_INPUT_DIGESTS[key])
                inputs.append((path, LINUX_INPUTS[key]))
            command = program.command(private=private, inputs=inputs)
            facts = exact(command, clean_environment(), self.found, item, progress,
                          private_init=private and program.build.container)
        else:
            values = case_fields(config, item.name, deployment=deployment)
            mounts = case_inputs(program.build, config, values, item.name, self.fixtures)
            payload = case_payload(values)
            if program.build.container:
                command = [*linux_container(loopback=True), "-i", *mounts,
                           *linux_mount(program.files[program.executable], "/tests/storage"),
                           *linux_mount(self.launcher.files[self.launcher.executable], "/tests/launch")]
                for target, path in program.files.items():
                    if target != program.executable:
                        command += linux_mount(path, target)
                command += ["--entrypoint", "/tests/launch", LINUX_IMAGE]
                env = clean_environment()
            else:
                command, env, payload = program.command(), {**values, "RUST_TEST_THREADS": "1"}, None
            facts = exact(command, env, self.found, item, progress, payload=payload, sensitive=True,
                          deployment=deployment,
                          generation=config[PREFIX + "STORAGE_TEST_RUNTIME_GENERATION"])
        self.verify()
        return facts


def discover_storage(build, progress):
    progress.write("discovery_start")
    check_fault_scenarios()
    command = [*test_command("storage", "preflight"), "--no-run", "--message-format=json-render-diagnostics"]
    records = cargo_executables(build.capture(command).decode())
    programs = {}
    for name in ("storage", "preflight"):
        selected = [record for record in records if record["target"]["name"] in ("OnlyAlpha", name)]
        executable, cached, binary = backend_artifacts(selected, name, build.root, build.target)
        programs[name] = LinuxProgram(build, executable, binary)
        progress.write("built", name=name, cached=cached, digest=programs[name].identities[executable][-1])
    storage, checks = programs["storage"], programs["preflight"]
    found = storage.discover(REQUIRED_STORAGE_ADMISSION_CASES | WORKER_STORAGE_CASES
                             | TAKEOVER_DISCOVERY | {OBSERVER, CHECK_EXTENSION})
    preflight_cases = checks.discover(REQUIRED_PREFLIGHT_CASES)
    if preflight_cases != REQUIRED_PREFLIGHT_CASES:
        raise ValueError("完整预检目标与本批清单不符")
    fixtures = build.storage_fixtures(storage)
    if fixtures[1].discover(REQUIRED_STORAGE_ADMISSION_CASES) != found:
        raise ValueError("第二份因子构建测试程序与本批清单不符")
    launcher = build.preflight_launcher()
    build.verify()
    progress.write("discovery_end", storage=len(found), preflight=len(preflight_cases))
    return StoragePrograms(storage, checks, launcher, fixtures, found, preflight_cases)


def unstarted_state(item, current, shared_blocked):
    if item == current:
        return "FAILED"
    if (current is None or shared_blocked or current.batch.startswith("schedule")
            or (current.name == CONTROL and item.name in (LIMIT, MISMATCH))
            or (current.name == MIGRATION and item.name == INSTALL)
            or (current.name == PREPARATION and item.name == RECHECK)):
        return "BLOCKED"
    return "NOT_RUN"


STORAGE_ERRORS = (OSError, ValueError, KeyError, IndexError, TypeError, subprocess.SubprocessError)


def run_storage(area, selected, extend=False):
    with selected_space("storage") as (_, verify_space), linux_build() as build:
        return run_paired_cases(area, selected, extend, build, verify_space)


def run_paired_cases(area, selected, extend, build, verify_space):
    takeover = area == "storage-takeover"
    scope = diagnostic_scope(area, selected)
    upgrade = area in ("storage-admission-upgrade", "storage-installation")
    if (upgrade and selected is not None) or (extend and not takeover):
        raise ValueError("升级与业务回归不能混选")
    role = "diagnostic" if scope else area.removeprefix("storage-").removesuffix("-upgrade")
    names = UPGRADE_CASES if upgrade else selected
    plan = takeover_plan(selected, extend) if takeover else admission_plan(names, upgrade)
    groups = storage_groups(scope, plan)
    schedules = {
        purpose: [Case("linux", f"schedule-{purpose}" if len(groups) > 1 else "schedule", name)
                  for name in sorted(WORKER_SCHEDULE_CASES)] if takeover else []
        for purpose in groups
    }
    schedule = [item for cases in schedules.values() for item in cases]
    progress = Progress(scope or role)
    completed = set()
    current = None
    reason = "environment"
    status = 1
    batch = None
    batch_start = None
    shared_blocked = False
    if scope:
        print("局部验证", scope, sorted(selected), flush=True)
    try:
        progress.require()
        verify_space()
        source = verification_source_sha256(build.source)
        progress.write("source", source=source)
        reason = "discovery"
        programs = discover_storage(build, progress)
        verify_linux_endpoints(programs.launcher, verify_space)
        pairs = storage_pairs(groups, role, progress, source, programs)
        pair = next(iter(pairs.values()))
        previous = {}
        formal_total = 0 if takeover and selected is None else None

        def unchanged(*, all_runners=False):
            verify_space()
            programs.verify()
            build.verify()
            pair.verify(source, all_runners=all_runners)

        def prepare_pair():
            nonlocal current, reason
            unchanged(all_runners=True)
            progress.write("pair_start", purpose=pair.purpose, space=pair.runner[:12])
            reason = "schedule"
            for probe in schedules[pair.purpose]:
                current = probe
                if programs.run(pair.env, probe, progress):
                    raise ValueError("调度探针产生了业务事实")
                progress.write("result", probe, status="PASS")
                completed.add(probe)
                current = None
            return versions[pair.runner]

        # 所有空间先各自核验预检、实际登录与在用状态，再运行第一项可能写入的测试。
        versions = {}
        validated = {}
        for candidate in pairs.values():
            for store, (group, config) in candidate.active.items():
                if store in validated:
                    if validated[store] != config:
                        raise ValueError("不同诊断用途的参考配对不一致")
                    continue
                reason = "preflight"
                progress.write("preflight_start", group=group, purpose=candidate.purpose)
                progress.require()
                fields = {PREFIX + key: config[PREFIX + key] for key in PREFLIGHT_FIELDS}
                code = preflight(programs.checks, programs.launcher, programs.preflight_cases, fields, verify_space)
                progress.write("preflight_end", group=group, purpose=candidate.purpose, code=code)
                if code:
                    raise subprocess.CalledProcessError(code, ["preflight"])
                validated[store] = config
            reason = "extension"
            versions[candidate.runner] = check_versions(candidate.active, candidate.identities, programs, role, progress)
            if takeover and versions[candidate.runner]:
                raise ValueError("接管要求已启用的 V2")
            if takeover and candidate.jobs:
                reason = "allocation"
                snapshot = candidate.observe("allocation", progress)
                if snapshot[1]:
                    raise ValueError("预分配命令已经消费")
                previous[candidate.runner] = snapshot
        fresh = prepare_pair()
        if not takeover:
            plan = admission_plan(names, fresh)
            groups = storage_groups(scope, plan)
        if not plan or len(set(plan)) != len(plan):
            raise ValueError("用例计划为空或重复")
        progress.write("plan", cases=[vars(item) for item in schedule + plan],
                       selected=sorted(selected or []), fresh=fresh)
        deployment = None
        if any(item.name == RECHECK for item in plan):
            reason = "issuance"
            deployment = DeploymentCases(programs, pair.env)
            deployment.preflight()
        for item in schedule + plan:
            print("补入" if scope and item.name not in selected else "计划", item, flush=True)
        context = None
        purpose_by_case = {case: key for key, cases in groups.items() for case in cases}
        for item in plan:
            reason = "boundary"
            if pair.purpose != purpose_by_case[item]:
                unchanged()
                progress.write("pair_end", purpose=pair.purpose, space=pair.runner[:12])
                pair = pairs[purpose_by_case[item]]
                prepare_pair()
            runner, env = pair.runner, pair.env
            if batch != item.batch:
                now = time.monotonic_ns()
                if batch:
                    progress.write("batch_end", batch=batch, us=(now - batch_start) // 1000)
                batch, batch_start = item.batch, now
                progress.write("batch_start", batch=batch)
            unchanged()
            if takeover:
                reason = "queue"
                before = pair.observe("before", progress)
                if formal_total is not None and len(before[0]) != formal_total:
                    raise ValueError("正式接管队列的起点或累计终态 Run 数不符")
                if runner in previous and previous[runner] != before:
                    raise ValueError("两次执行间队列历史已改变")
                if runner not in previous and before[1]:
                    raise ValueError("预分配命令已经消费")
                jobs = tuple(job for job in pair.jobs if job["role"] in DIAGNOSTIC_ROLES.get(item.name, ()))
                commands = {job["command_id"] for job in jobs}
                if tuple(job["role"] for job in jobs) != DIAGNOSTIC_ROLES.get(item.name, ()) or commands & before[1]:
                    raise ValueError("当前用例的预分配命令缺失、错序或已消费")
            child_env = env
            if item.name in PREPARATION_PAIR:
                if item.name == PREPARATION and context is None:
                    context = PreparationContext(progress)
                if context is None or item.platform != "linux":
                    raise ValueError("准备与复核必须由本次原生目标按序执行")
                child_env = context.environment(item.name, env)
            reason = "execution"
            current = item
            facts = programs.run(child_env, item, progress, deployment=deployment if item.name == RECHECK else None)
            reason = "cleanup"
            unchanged()
            if takeover:
                after = pair.observe("after", progress)
                verify_change(before[0], after[0], facts, item.name, jobs)
                if formal_total is not None:
                    formal_total += len(expected_receipts(item.name))
                    if len(after[0]) != formal_total:
                        raise ValueError("正式接管后终态 Run 数不符")
                if after[1] != before[1] | commands:
                    raise ValueError("消耗的诊断命令与本例分配不符")
                previous[runner] = after
                progress.write("verified", item, prior=len(before[0]), added=len(facts), total=len(after[0]),
                               purpose=pair.purpose, consumed=sorted(commands))
            elif item.name in PREPARATION_PAIR:
                context.confirm(item, facts)
            elif facts:
                raise ValueError("受理返回非预期的接管记录")
            progress.write("result", item, status="PASS")
            progress.require()
            completed.add(item)
            current = None
        progress.write("batch_end", batch=batch, us=(time.monotonic_ns() - batch_start) // 1000)
        progress.write("pair_end", purpose=pair.purpose, space=pair.runner[:12])
        if completed != set(schedule + plan):
            raise ValueError("必需用例未完整核销")
        progress.require()
        if context is not None:
            context.finish()
        status = 0
    except STORAGE_ERRORS as error:
        if isinstance(error, subprocess.CalledProcessError):
            status = error.returncode
        print(f"停止执行 {reason} {type(error).__name__}", file=sys.stderr)
        if type(error) is ValueError:
            print(error, file=sys.stderr)
        if current is not None and current in plan and reason in ("execution", "cleanup"):
            progress.write("failure", current, reason=reason, code=status)
            try:
                # 失联后只观察。仍有执行进程或读端不可用时，保留原现场。
                verify_space()
                if takeover:
                    if reason == "cleanup" or progress.failed:
                        shared_blocked = True
                    else:
                        unchanged()
                        final = pair.observe("after_failure", progress)
                        shared_blocked = before != final
                        progress.write("after_failure", current, unchanged=not shared_blocked)
            except STORAGE_ERRORS as cleanup:
                shared_blocked = True
                progress.write("cleanup_failure", current, error=type(cleanup).__name__)
                print("原失败后收尾无法确认", type(cleanup).__name__, file=sys.stderr)
    except BaseException:
        # 未捕获的中断或宿主失联不能生成正常收尾。未见 suite_end 时保留最后位置。
        progress.write("interrupted", current, reason=reason, status="INCOMPLETE")
        progress.stream.close()
        raise
    for item in schedule + plan:
        if item in completed:
            continue
        state = unstarted_state(item, current, shared_blocked)
        cause = "unconfirmed_boundary" if shared_blocked and state == "BLOCKED" else reason
        progress.write("result", item, status=state, reason=cause)
        print(state, item, cause, flush=True)
    progress.finish(status, len(completed), len(schedule + plan))
    return status or int(progress.failed)


REMAINING = REQUIRED_STORAGE_CASES - REQUIRED_STORAGE_ADMISSION_CASES - TAKEOVER_CASES - WORKER_SCHEDULE_CASES


LINUX_CHECKS = {
    "build": ("cargo", "build", "--locked", "-p", "onlyalpha", "--bin", "OnlyAlpha"),
    "metadata": ("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"),
    "example": ("cargo", "check", "--locked", "-p", "onlyalpha-backtest-example", "--bins"),
}

def linux_build_request(area):
    if area not in LINUX_CHECKS:
        raise ValueError("未登记的 Linux 构建用途")
    return LINUX_CHECKS[area]


def linux_worker_inputs(names):
    if not names or not set(names) <= WORKER_STORAGE_CASES | CLAIM_SCHEDULE:
        raise ValueError("Worker 输入用途无效")
    inputs = set(names).intersection(LINUX_INPUTS)
    if not TERMINAL_OBSERVATIONS.keys().isdisjoint(names):
        inputs.add(PROBE)
    return inputs


def day_originals(root):
    """只交付登记的行情原件。宿主独立解包，Linux 测试仍逐份核对归档和回放输入。"""
    import zipfile
    if not root.is_absolute() or root.resolve(strict=True) != root or not root.is_dir():
        raise ValueError("缺少规范的 ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR")
    catalog = ROOT / "test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"
    target_digest(catalog, "8804440f249ede9c75fcdb7bad992f031b23351b281b94c2c12f26a7da2b4da1")
    pins = json.loads(catalog.read_bytes())
    files = {}

    def original(series, filename, expected=None):
        name = Path(series, filename)
        path = root / name
        if not path.is_file() or path.stat().st_size > 16 * MIB:
            raise ValueError(f"缺少原件或超出归档预算 {name}")
        files[name] = target_digest(path, expected)
        return path

    for series in ("spot", "contract", "mark", "index"):
        pinned = pins["archives"][series]
        csv = original(series, "original.csv", pinned["csv_sha256"])
        for kind in ("zip", "checksum"):
            original(series, f"official-{kind}.capture.json", pinned[f"{kind}_receipt_sha256"])
            original(series, f"official-{kind}.headers")
        original(series, "official-checksum.body", pinned["checksum_sha256"])
        archive = original(series, "official-zip.body", pinned["zip_sha256"])
        try:
            with zipfile.ZipFile(archive) as source:
                member = pins["csv_member"]
                if (source.namelist() != [member] or source.getinfo(member).file_size != csv.stat().st_size
                        or source.read(member) != csv.read_bytes()):
                    raise ValueError("归档成员与官方分钟 CSV 不一致")
        except zipfile.BadZipFile as error:
            raise ValueError("官方分钟归档损坏") from error
    for page in ("www-funding-rate", "funding-paged-1", "funding-paged-2", "funding-paged-3",
                 "funding-after-right", "funding-exact-slot"):
        for suffix in ("body", "json"):
            original("funding", f"{page}.{suffix}")
    return files


LINUX_IMAGE = "docker.io/library/rust@sha256:0a555e8b51945db91fd7b8411b4272bb5b8bfa04261d31eaeb2ada564bc02632"
LINUX_TOOLCHAIN = "1.99.1-aarch64-unknown-linux-musl"
# 容器内存与证据盘分别核定。None 表示该用途保留原有磁盘检查。
OFFLINE_BUDGETS = {
    "metadata": (384 * MIB, None),
    "graph": (384 * MIB, None),
    "schedule": (768 * MIB, None),
    "bootstrap": (640 * MIB, 1280 * MIB),
    TREE: (640 * MIB, 1280 * MIB),
    "channel": (384 * MIB, 768 * MIB),
}
WATCH_SOURCE = "test/storage/control/stop_watch.rs"


def freeze_linux_source(destination: Path):
    """连未提交的新源码一起冻结。工作树、Git 路径清单和实际副本必须一致。"""
    listed = inspect_output(["/usr/bin/git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"])
    names = {name for name in listed.decode().split("\0") if name and (ROOT / name).exists()}
    manifest = source_files(ROOT)
    if names != manifest.keys() or any(
        not re.fullmatch(r"[A-Za-z0-9./_+-]+", name) or name.startswith((".cargo/", ".git/"))
        or not record.startswith("644:") for name, record in manifest.items()
    ):
        raise ValueError("工作树与冻结来源不一致或包含未核实输入")
    destination.mkdir()
    for name in sorted(names):
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, target, follow_symlinks=False)
        if target.is_symlink():
            raise ValueError("冻结过程中发现替换")
        target.chmod(0o644)
    if source_files(destination) != manifest or source_files(ROOT) != manifest:
        raise ValueError("冻结前后源码发生变化")
    return manifest


def reuse_cargo_source_times(source, manifest, output):
    """冻结复制不应使 Cargo 把未变文件判为新输入。只在持有同一输出锁时调用。"""
    cache = output.parent / "cargo-source-times.json"
    previous = {}
    if cache.exists():
        previous = json.loads(role_record(cache, 4 * MIB))
        if not isinstance(previous, dict):
            raise ValueError("Cargo 源码时间缓存格式不符")
    current = {}
    for name, digest in manifest.items():
        path = source / name
        stamp = path.stat().st_mtime_ns
        old = previous.get(name)
        if (isinstance(old, list) and len(old) == 2 and old[0] == digest
                and type(old[1]) is int and 0 < old[1] < stamp):
            stamp = old[1]
            os.utime(path, ns=(stamp, stamp), follow_symlinks=False)
        current[name] = [digest, stamp]
    # 先记本批再交给 Cargo。即使中途失败，下次回改源码也不会套用更早的时间。
    pending = source.parent / cache.name
    with pending.open("x", encoding="ascii") as stream:
        json.dump(current, stream, separators=(",", ":"))
    pending.chmod(0o400)
    pending.replace(cache)


def preserve_registry_times(source, registry):
    """只处理本批已按锁文件逐包验过的展开副本，保留 Cargo 的变更检测。"""
    # 构建脚本可能监听一个文件，也可能监听整个目录。冻结锁文件仅在内容和
    # 权限一致时沿用时间，换锁或回改都会取得新时间。不能修改宿主 Cargo 缓存。
    stamp = (source / "Cargo.lock").stat().st_mtime_ns
    for directory, _, files in os.walk(registry / "src", topdown=False):
        for name in files:
            os.utime(Path(directory) / name, ns=(stamp, stamp), follow_symlinks=False)
        os.utime(directory, ns=(stamp, stamp), follow_symlinks=False)


def stage_cargo_registry(source, destination):
    """只接受原锁中的 crates.io 原件。只读缓存和源码分开，不导入 Cargo 配置或现有解包目录。"""
    import tarfile
    if sys.version_info < (3, 11):
        raise ValueError("离线依赖核验需要带 tomllib 的 Python 3.11 或更高版本")
    import tomllib

    lock = tomllib.loads((source / "Cargo.lock").read_text())
    if lock.get("version") != 4:
        raise ValueError("未识别的 Cargo 锁格式")
    index = "index.crates.io-1949cf8c6b5b557f"
    registry = Path.home() / ".cargo/registry"
    destination.mkdir()
    hashes = {}
    packages = {}
    metadata = {}
    workspace_version = tomllib.loads((source / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    local = {}
    for manifest in source.rglob("Cargo.toml"):
        package = tomllib.loads(manifest.read_text())["package"]
        name, version = package["name"], package["version"]
        if version == {"workspace": True}:
            version = workspace_version
        if name in local or not isinstance(version, str):
            raise ValueError("冻结工作区包含重名包或版本不明确")
        local[name] = version, str(Path("/source") / manifest.parent.relative_to(source))

    def save(path, data, mode=0o644):
        target = destination / path
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open("xb") as out:
            out.write(data)
        target.chmod(mode)
        hashes[str(path)] = hashlib.sha256(data).hexdigest()

    def cached(path, limit):
        original = registry / path
        if original.resolve(strict=True) != original or not original.is_file() or original.stat().st_size > limit:
            raise ValueError("Cargo 缓存条目不是规范原件")
        return original.read_bytes()

    config = Path("index", index, "config.json")
    raw = cached(config, 4096)
    if hashlib.sha256(raw).hexdigest() != "5b943a2c6f7eb743f7308aba07bdbb47d9ae44aafecd832d7f15df186afbafb3":
        raise ValueError("crates.io 索引配置与固定来源不符")
    save(config, raw)
    for item in lock["package"]:
        name, version = item["name"], item["version"]
        if (not re.fullmatch("[a-z0-9_-]+", name) or not re.fullmatch("[0-9A-Za-z.+-]+", version)
                or (name, version) in packages):
            raise ValueError("Cargo 锁中的包身份重复或不规范")
        if "source" not in item:
            declared, path = local.pop(name)
            if declared != version:
                raise ValueError("工作区包版本与锁文件不符")
            packages[name, version] = path
            continue
        expected = item["checksum"]
        if (item["source"] != "registry+https://github.com/rust-lang/crates.io-index"
                or not re.fullmatch("[0-9a-f]{64}", expected)):
            raise ValueError("Cargo 来源或归档摘要不符")
        if name not in metadata:
            prefix = str(len(name)) if len(name) <= 2 else "3/" + name[0] if len(name) == 3 else name[:2] + "/" + name[2:4]
            path = Path("index", index, ".cache", prefix, name)
            data = cached(path, 16 * MIB)
            save(path, data)
            metadata[name] = data.split(b"\0")
        fields = metadata[name]
        records = [json.loads(fields[i + 1]) for i, field in enumerate(fields[:-1]) if field == version.encode()]
        if len(records) != 1 or any(records[0].get(k) != v for k, v in
                                    (("name", name), ("vers", version), ("cksum", expected))):
            raise ValueError("锁文件与离线索引不一致")
        slug = name + "-" + version
        path = Path("cache", index, slug + ".crate")
        if not (registry / path).exists() and not (registry / path).is_symlink():
            # 锁包含其他平台的包。当前目标若需要缺失归档，必须由离线 Cargo 拒绝。
            packages[name, version] = False
            continue
        archive = cached(path, 64 * MIB)
        if hashlib.sha256(archive).hexdigest() != expected:
            raise ValueError("Cargo 依赖归档与锁定摘要不一致")
        packages[name, version] = expected
        save(path, archive)
        # 只读挂载不能由 Cargo 就地展开。按锁定归档逐项写新文件，不接受链接或重名。
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as bundle:
            for member in bundle:
                entry = Path(member.name)
                if (not member.isfile() or member.size > 64 * MIB or len(entry.parts) < 2
                        or entry.parts[0] != slug or ".." in entry.parts or str(entry) != member.name):
                    raise ValueError("Cargo 归档包含非普通文件或越界路径")
                with bundle.extractfile(member) as stream:
                    save(Path("src", index, entry), stream.read(), 0o755 if member.mode & 0o111 else 0o644)
        save(Path("src", index, slug, ".cargo-ok"), b'{"v":1}')
    if local:
        raise ValueError("工作区与锁文件的本地包不一致")
    return packages, hashes


def verify_registry(directory, hashes):
    seen = set()
    for path in directory.rglob("*"):
        if path.is_symlink():
            raise ValueError("只读 Cargo 输入出现链接")
        if path.is_dir():
            continue
        name = str(path.relative_to(directory))
        if name not in hashes or not path.is_file() or file_sha256(path) != hashes[name]:
            raise ValueError("离线依赖内容发生变化")
        seen.add(name)
    if seen != hashes.keys():
        raise ValueError("离线依赖输入缺失")


def verify_spot_graph(raw, packages):
    """核实原命令选择到的包均有本次锁定原件。目标解析不代替构建。"""
    root = "onlyalpha-backtest-example"
    lines = raw.decode().splitlines()
    if not lines or not lines[0].startswith(root + " v") or not raw.endswith(b"\n"):
        raise ValueError("未取得完整的回测示例依赖树")
    seen = set()
    for line in lines:
        if line in ("[build-dependencies]", "[dev-dependencies]"):
            continue
        m = re.fullmatch(r"([a-z0-9_-]+) v([0-9A-Za-z.+-]+)(?: \(proc-macro\))?(?: \((/source[/a-zA-Z0-9_-]*)\))?(?: \(\*\))?", line)
        if not m:
            raise ValueError("依赖树输出包含未登记的来源或格式")
        key = m[1], m[2]
        origin = packages.get(key)
        if not origin or (origin if origin.startswith("/source") else None) != m[3]:
            raise ValueError("所需包未锁定、原件不可用或来源不符")
        seen.add(key)
    if (("wit-component", "0.263.0") not in seen or not {
            root, "onlyalpha-runtime", "onlyalpha-data-source-binance", "onlyalpha-wasm-host", "wasmtime", "serde_json"
    } <= {n for n, _ in seen}):
        raise ValueError("未覆盖 spot_day 必需依赖")
    # 固定工具链、目标和路径的 tree 原文。包集合相同也可能漏报某条边或截断末行。
    if hashlib.sha256(raw).hexdigest() != "99517288f7169344256a9f48fb8531c114ac20c9b5da5ea3bdca0a83f025a1c9":
        raise ValueError("回测依赖树与已核对的 Linux 离线原文不一致")
    print("回测依赖图", len(seen), "个包，外部包", sum(not packages[k].startswith("/") for k in seen),
          "个，未命中本地归档的锁定版本", sum(v is False for v in packages.values()), file=sys.stderr, flush=True)


def offline_mounts(profile):
    mounts = ["/tmp:rw,noexec,nosuid,nodev,size=16m,mode=1777"]
    if profile in ("schedule", "bootstrap", TREE):
        mounts.append("/out:rw,exec,nosuid,nodev,size=16m,mode=1777")
    return mounts


def offline_budget(purpose, scenario, service, limit):
    profile = "bootstrap" if purpose in (READINESS, TREE) and scenario is None else purpose
    if (profile not in OFFLINE_BUDGETS or profile == TREE and scenario not in TREE_CASES
            or profile == "channel" and scenario not in STOP_CASES
            or profile not in ("channel", TREE) and scenario is not None):
        raise ValueError("未登记的离线用途或阶段")
    memory, disk = OFFLINE_BUDGETS[profile]
    env = service["environment"]
    if (service["profiles"] != ["offline" if profile == "metadata" else profile]
            or limit != memory or service["mem_limit"] != str(memory) or service["memswap_limit"] != str(memory)
            or service["pids_limit"] != 32 or service["tmpfs"] != offline_mounts(profile)
            or env["CARGO_BUILD_JOBS"] != "1" or env["RUST_TEST_THREADS"] != "1"
            or not service["volumes"] or any(v["read_only"] is not True for v in service["volumes"])):
        raise ValueError("离线任务资源预算不符")
    return disk


def metadata_service(batch, source, digest, purpose="metadata", *, binding=None):
    if purpose not in OFFLINE_BUDGETS:
        raise ValueError("未登记的离线装配")
    profile = "offline" if purpose == "metadata" else purpose
    limit, _ = OFFLINE_BUDGETS[purpose]
    volumes = [{"type": "bind", "source": str(source), "target": "/source", "read_only": True,
                "bind": {"create_host_path": False}}]
    if purpose == "graph":
        volumes.append({**volumes[0], "source": str(source.parent / "registry"), "target": "/tmp/registry"})
    tmpfs = offline_mounts(purpose)
    service = {
        "profiles": [profile], "image": LINUX_IMAGE, "platform": "linux/arm64", "pull_policy": "never",
        "network_mode": "none", "restart": "no", "user": "65534:65534", "read_only": True,
        "cap_drop": ["ALL"], "security_opt": ["no-new-privileges:true"], "pids_limit": 32,
        "mem_limit": str(limit), "memswap_limit": str(limit),
        "init": True, "stdin_open": True, "entrypoint": ["/usr/bin/timeout"], "command": ["60", "/usr/bin/head", "-c", "32"],
        "working_dir": "/source", "tmpfs": tmpfs,
        "environment": {"HOME": "/tmp", "CARGO_HOME": "/tmp" if purpose == "graph" else "/tmp/cargo",
                        "CARGO_TARGET_DIR": "/tmp/target",
                        "CARGO_BUILD_JOBS": "1", "RUST_TEST_THREADS": "1", "CARGO_NET_OFFLINE": "true",
                        "CARGO_TERM_COLOR": "never", "RUSTUP_TOOLCHAIN": LINUX_TOOLCHAIN},
        "volumes": volumes,
        "labels": {"onlyalpha.verify.batch": batch, "onlyalpha.verify.source": digest},
    }
    if purpose in ("bootstrap", TREE):
        volumes[0].update(source=str(source / WATCH_SOURCE), target="/source/stop_watch.rs")
    if purpose == TREE:
        if not binding or not re.fullmatch("[0-9a-f]{64}", binding):
            raise ValueError("未绑定编译进程树")
        service.update(entrypoint=["/stop-watch"], command=["tree"])
        service["environment"]["OA_TREE_BINDING"] = binding
        volumes.append({**volumes[0], "source": str(source.parent / "stop-watch"), "target": "/stop-watch"})
    if purpose == "channel":
        if not binding or not re.fullmatch("[0-9a-f]{64}", binding):
            raise ValueError("未绑定停验用途")
        service.update(entrypoint=["/stop-watch"], command=["watch"])
        service["environment"]["OA_STOP_BINDING"] = binding
        volumes[0].update(source=str(source.parent / "stop-watch"), target="/stop-watch")
    return service


def check_metadata_container(info, cid, name, service, status, *, exit_code=0):
    config, host, state = info["Config"], info["HostConfig"], info["State"]
    image = LINUX_IMAGE.split("@")[1]
    descriptor = info["ImageManifestDescriptor"]
    mounts = [(m["Type"], m["Source"], m["Destination"], m["RW"]) for m in info["Mounts"]]
    expected = {"PATH": "/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "RUSTUP_HOME": "/usr/local/rustup", "RUST_VERSION": "1.99.1", **service["environment"]}
    if (info["Id"] != cid or info["Name"] != "/" + name or info["Image"] != image
            or descriptor["digest"] != image or descriptor["platform"] != {
                "os": "linux", "architecture": "arm64", "variant": "v8"}
            or info["Path"] != service["entrypoint"][0] or info["Args"] != service["command"]
            or config["User"] != service["user"] or config["WorkingDir"] != "/source"
            or not host["Init"] or config["Tty"] or not config["OpenStdin"] or config.get("Healthcheck")
            or sorted(config["Env"]) != sorted(f"{k}={v}" for k, v in expected.items())
            or any(config["Labels"].get(k) != v for k, v in service["labels"].items())
            or sorted(mounts) != sorted(("bind", v["source"], v["target"], False) for v in service["volumes"])
            or host["Tmpfs"] != dict(item.split(":", 1) for item in service["tmpfs"])
            or host["Binds"] or host["AutoRemove"] or host["DeviceRequests"] or host["GroupAdd"]
            or host["CgroupnsMode"] != "private" or host["Runtime"] != "runc" or host["UTSMode"]
            or any(m["Propagation"] != "rprivate" for m in info["Mounts"]) or state["Restarting"] or state["Dead"]
            or set(info["NetworkSettings"]["Networks"]) != {"none"} or info["NetworkSettings"]["Ports"]
            or host["Privileged"] or not host["ReadonlyRootfs"] or host["SecurityOpt"] != service["security_opt"]
            or host["CapDrop"] != ["ALL"] or host["CapAdd"] or host["Devices"] or host["VolumesFrom"]
            or host["NetworkMode"] != "none" or host["PortBindings"] or host["PublishAllPorts"]
            or host["PidMode"] or host["IpcMode"] != "private" or host["RestartPolicy"]["Name"] != "no"
            or host["PidsLimit"] != 32 or not host["Memory"] == host["MemorySwap"] == int(service["mem_limit"])
            or info["RestartCount"] or state["Status"] != status or state["Running"] != (status == "running")
            or (state["Pid"] > 0) != state["Running"] or state["OOMKilled"] or state["Error"]
            or state["ExitCode"] != exit_code
            or exit_code != 0 and (service["profiles"] not in (["channel"], [TREE]) or status != "exited" or exit_code != 125)):
        raise ValueError("断网容器的身份、权限、资源或实际状态不符")


def check_database_usage(raw, limit):
    """同一 VM 上的原两库必须各有一条有效读数。Docker stats 的数值经过舍入。"""
    units = {"B": 1, "KiB": 1024, "MiB": MIB, "GiB": 1024 * MIB}
    seen = set()
    limits = set()
    used = 0
    for line in raw.decode("ascii").splitlines():
        match = re.fullmatch(r"onlyalpha-dev-(postgres|clickhouse)-1 (\d+(?:\.\d+)?)([KMG]?i?B)"
                             r" / (\d+(?:\.\d+)?)([KMG]?i?B)", line)
        if not match or match[1] in seen or match[3] not in units or match[5] not in units:
            raise ValueError("无法核实原两库占用")
        seen.add(match[1])
        size = float(match[2]) * units[match[3]]
        total = float(match[4]) * units[match[5]]
        if not 0 < size < total <= 2**63:
            raise ValueError("开发库或 VM 用量无效")
        limits.add(total)
        used += size
    if len(seen) != 2 or len(limits) != 1 or used + limit >= min(limits):
        raise ValueError("开发库与当前轻量验证没有足够余量")


DB_NAMES = ("onlyalpha-dev-postgres-1", "onlyalpha-dev-clickhouse-1")


def time_left(end):
    remaining = end - monitor_ns()
    if remaining <= 0:
        raise TimeoutError("已超过原截止时间")
    return remaining / SECOND


def engine_time(value):
    # 保留引擎给出的纳秒。仅在同一个引擎内比较。
    from datetime import datetime

    match = re.fullmatch(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?Z", value)
    if not match or match[1][:4] == "0001":
        raise ValueError("引擎时间无效")
    return datetime.fromisoformat(match[1]), int((match[2] or "").ljust(9, "0"))


def database_rows(raw):
    rows = raw.decode("ascii").splitlines()
    if len(rows) != 2:
        raise ValueError("原数据库数量不符")
    result = []
    for name, row in zip(DB_NAMES, rows):
        match = re.fullmatch("/" + name + r" ([0-9a-f]{64}) running healthy (\S+) (\d+)", row)
        if not match:
            raise ValueError("两库名称、身份或健康状态不符")
        result.append((match[1], engine_time(match[2]), int(match[3])))
    if result[0][0] == result[1][0]:
        raise ValueError("两库身份重复")
    return tuple(result)


ENGINE_HEADERS = b" HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
INFO_REQUEST = b"GET /v1.56/info" + ENGINE_HEADERS


def stats_request(cid):
    if not re.fullmatch("[0-9a-f]{64}", cid):
        raise ValueError("统计请求必须绑定完整容器 ID")
    return f"GET /v1.56/containers/{cid}/stats?stream=false&one-shot=true".encode("ascii") + ENGINE_HEADERS


def stats_exchange(stream, request, end):
    stream.settimeout(time_left(end))
    stream.sendall(request)
    raw = bytearray()
    while len(raw) <= MIB + 65536:
        stream.settimeout(time_left(end))
        chunk = stream.recv(min(16384, MIB + 65537 - len(raw)))
        if not chunk:
            time_left(end)
            return bytes(raw)
        raw.extend(chunk)
    raise ValueError("引擎统计响应超量")


def engine_payload(raw):
    from http.client import HTTPResponse

    class ResponseBuffer(io.BytesIO):
        def makefile(self, mode):
            return self

        def close(self):
            # HTTPResponse 读完会关闭流，保留游标核对是否有尾随字节。
            pass

    def unique(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError("统计响应字段重复")
        return obj

    def invalid(value):
        raise ValueError("统计响应数值无效")

    head, separator, _ = raw.partition(b"\r\n\r\n")
    if (not separator or len(raw) > MIB + 65536 or len(head) + 4 > 32768
            or not head.startswith(b"HTTP/1.1 200 ")
            or any(b"\n" in line or b"\r" in line or b"\0" in line or line.startswith((b" ", b"\t"))
                   for line in head.split(b"\r\n"))):
        raise ValueError("统计 HTTP 状态或头部异常")
    buffer = ResponseBuffer(raw)
    response = HTTPResponse(buffer)
    response.begin()
    headers = response.headers
    sizes = headers.get_all("Content-Length", [])
    encodings = headers.get_all("Transfer-Encoding", [])
    if (response.status != 200 or headers.defects or headers.get_content_type() != "application/json"
            or headers.get_all("Content-Encoding") or len(headers.get_all("Content-Type", [])) != 1
            or not ((not sizes and encodings == ["chunked"])
                    or (not encodings and len(sizes) == 1 and re.fullmatch("[0-9]{1,7}", sizes[0])
                        and 0 < int(sizes[0]) <= MIB))):
        raise ValueError("统计响应类型或长度不符")
    if encodings:
        # HTTPResponse 默认忽略块末两字节的内容，还允许附加尾部字段。固定端点只接受完整分块。
        body = bytearray()
        while True:
            line = buffer.readline(16)
            if not re.fullmatch(rb"[0-9a-fA-F]{1,8}\r\n", line):
                raise ValueError("引擎响应分块长度无效")
            size = int(line, 16)
            if len(body) + size > MIB:
                raise ValueError("引擎响应正文超量")
            body.extend(buffer.read(size))
            if buffer.read(2) != b"\r\n":
                raise ValueError("引擎响应分块不完整")
            if size == 0:
                break
    else:
        body = response.read(MIB + 1)
    if (len(body) > MIB or buffer.read(1) or sizes and len(body) != int(sizes[0])
            or encodings and not raw.endswith(b"\r\n0\r\n\r\n")):
        raise ValueError("统计响应截断、过长或存在额外内容")
    obj = json.loads(body.decode("utf-8"), object_pairs_hook=unique, parse_constant=invalid, parse_float=invalid)
    if not isinstance(obj, dict):
        raise ValueError("统计响应不是单项记录")
    return obj


def engine_identity(raw):
    info = engine_payload(raw)
    engine, total = info.get("ID"), info.get("MemTotal")
    if (not isinstance(engine, str) or not re.fullmatch("[a-zA-Z0-9:-]+", engine)
            or info.get("OSType") != "linux" or info.get("CgroupVersion") != "2"
            or type(total) is not int or not 0 < total <= 2**63):
        raise ValueError("统计引擎字段无效")
    return engine, total


def cli_size(value):
    for unit in ("B", "KiB", "MiB", "GiB"):
        if value < 1024:
            return f"{value:.4g}{unit}"
        value /= 1024
    raise ValueError("双库数值超出旧判定范围")


def check_stats_pair(rows, original, previous, total, limit):
    if len(rows) != 2 or len(original) != 2 or len(previous) != 2:
        raise ValueError("统计样本不成对")
    used = 0
    projection = []
    reads = []
    for name, obj, (cid, started, _), prior in zip(DB_NAMES, rows, original, previous):
        read = engine_time(obj["read"])
        if (obj["id"] != cid or obj["name"] != "/" + name or obj["os_type"] != "linux"
                or read < started or prior is not None and read <= prior):
            raise ValueError("统计样本身份或时间不符")
        reads.append(read)
        memory = obj["memory_stats"]
        usage, cap = memory["usage"], memory["limit"]
        inactive = memory["stats"]["inactive_file"]
        if ("total_inactive_file" in memory["stats"]
                or any(type(n) is not int for n in (usage, cap, inactive, total))
                or not 0 <= inactive < usage <= cap == total <= 2**63 or usage - inactive >= cap):
            raise ValueError("数据库统计口径或上限不符")
        used += usage - inactive
        projection.append(f"{name} {cli_size(usage - inactive)} / {cli_size(cap)}")
    if used + limit >= total:
        raise ValueError("精确字节余量不足")
    check_database_usage("\n".join(projection).encode(), limit)
    return tuple(reads), total - used, projection


class DatabaseMonitor:
    """仅由同一批无凭据引导与样本的宿主启动端持有。每个检查点独立取数。"""

    def __init__(self, *, readiness=False, tree=False):
        self.tree = tree
        self.readiness = readiness
        self.path = Path.home() / ".docker/run/docker.sock"
        self.socket_id = self.engine = self.original = None
        self.reads = (None, None)
        self.pairs = []
        self.pressure = LinuxPressure(readiness=readiness)
        self.cgroup = []
        self.objects = set()
        self.failed = False
        self.batches = {}
        self.source = None

    def bind_case(self, case, batch, source):
        if self.source is None:
            self.source = source
        if (self.source != source or case in self.batches and self.batches[case] != batch
                or case not in self.batches and batch in self.batches.values()):
            raise ValueError("检查点与原场景批次或源码不符")
        self.batches[case] = batch

    def report(self, root, *, completed=False):
        from statistics import median

        def stats(intervals):
            costs = sorted(b - a for a, b in intervals)
            if not costs or costs[0] < 0:
                raise ValueError("采样区间缺失或时钟异常")
            return dict(count=len(costs), total_ns=sum(costs), mean_ns=sum(costs) / len(costs),
                        median_ns=median(costs), p95_ns=costs[(95 * len(costs) - 1) // 100], max_ns=costs[-1])

        samples = [json.loads(row) for row in (root / "host/memory.jsonl").read_text().splitlines()]
        host = [(r["sample"]["ns"] - r["sample_cost_ns"], r["sample"]["ns"]) for r in samples
                if r.get("stage") in ("tick", "dispatch", "exit")]
        self.pressure.check(work=True)
        count = 2 if self.readiness else 4 + 2 * len(TREE_CASES if self.tree else STOP_CASES)
        if self.failed or len(self.pairs) != count:
            raise ValueError("双库采样未完整结束")
        merged = []
        for start, end in sorted(host + self.cgroup + self.pairs):
            if not merged or merged[-1][1] < start:
                merged.append([start, end])
            else:
                merged[-1][1] = max(merged[-1][1], end)
        groups = {}
        if self.tree:
            groups.update(bootstrap=stats(self.pairs[:4]), scenarios=stats(self.pairs[4:]))
        elif not self.readiness:
            groups.update(previous=stats(self.pairs[:56]), additional=stats(self.pairs[56:]))
        report = dict(**groups, all=stats(self.pairs), cgroup=stats(self.cgroup), host=stats(host),
                      union_ns=sum(end - start for start, end in merged),
                      synchronous_pair_ns=sum(end - start for start, end in self.pairs))
        if completed:
            if (samples[-2].get("stage") != "exit" or samples[-1].get("exit") != (0 if self.readiness else 125)
                    or any("interrupted" in r for r in samples)):
                raise ValueError("缺少完整的宿主退出采样")
            if (samples[0]["source"] != self.source or not samples[0]["time"] <= self.pairs[0][0]
                    < self.pairs[-1][1] <= host[-1][1] <= samples[-1]["time"]):
                raise ValueError("原采样时间线与批次不符")
            report["timeline_ns"] = samples[-1]["time"] - samples[0]["time"]
            return report
        print("双库监控成本", json.dumps(report), flush=True)
        with (root / "monitor-cost.json").open("x") as log:
            print(json.dumps(dict(report, cgroup_intervals=self.cgroup, cases=list(self.batches.items()))), file=log)

    @classmethod
    def finish_cost(cls, root, purpose, source):
        # 持锁父端只重读原时间线。子进程结案后才会产生最后一个宿主采样。
        batch = cls(readiness=purpose == READINESS, tree=purpose == TREE)
        original = json.loads((root / "monitor-cost.json").read_bytes())
        batch.cgroup = [(a, b) for a, b in original["cgroup_intervals"]]
        cases = TREE_CASES if batch.tree else STOP_CASES
        order = [(None, "prepare"), (None, "exit")]
        if not batch.readiness:
            order[1:1] = [(None, "compile"), (None, "artifact")]
            order.extend((name, stage) for name in cases for stage in ("prepare", "exit"))
        identity = info = statistics = 0
        for index, (case, stage) in enumerate(order, 1):
            folder = (root / case if case else root) / f"pair-{index:02}"
            row = json.loads((folder / "measurement.json").read_bytes())
            end = int((folder / "end").read_text())
            batch.bind_case(case, row["batch"], row["source"])
            start = row["start"]
            steps = [row["before"], *row["statistics"], row["after"]]
            expected = "channel" if case and purpose == "bootstrap" else purpose
            if (row["purpose"] != expected or row["source"] != source or row["index"] != index or row["scenario"] != case
                    or row["phase"] != stage or len(steps) != 4 or not 0 < end - start < 2 * SECOND
                    or batch.pairs and start < batch.pairs[-1][1]):
                raise ValueError("监控成本记录错批、错序或缺失")
            if batch.engine is None:
                batch.engine = row["engine"]
            if batch.engine != row["engine"] or any(
                    (item["request"], item["ID"], item["OSType"], item["CgroupVersion"], item["MemTotal"])
                    != ("GET /v1.56/info", batch.engine[2], "linux", "2", batch.engine[3])
                    for item in (steps[0], steps[3])):
                raise ValueError("引擎成本记录与原身份不符")
            cursor = start
            for i, step in enumerate(steps):
                if (step["result"] != "ok" or not cursor <= step["start"] <= step["sent"]
                        <= step["received"] <= step["end"] <= end):
                    raise ValueError("引擎请求证据缺失或错序")
                cursor = step["end"]
                if i in (0, 3):
                    info += cursor - step["start"]
                else:
                    statistics += step["received"] - step["start"]
            if len(row["requests"]) != 2:
                raise ValueError("原统计请求不成对")
            for request, step in zip(row["requests"], steps[1:3]):
                if request[:3] != [step["cid"], step["start"], step["received"]] or request[3] < step["end"]:
                    raise ValueError("原统计请求身份或读数时间不一致")
            last = row["requests"][-1][-1]
            if not steps[0]["end"] <= row["checked"] <= steps[1]["start"] or not (
                    steps[2]["end"] <= last <= steps[3]["start"] <= steps[3]["end"]
                    <= row["rechecked"] <= row["decided"] <= end):
                raise ValueError("双库身份核对计时错序")
            identity += row["checked"] - start + row["rechecked"] - last
            batch.pairs.append((start, end))
        report = batch.report(root, completed=True)
        if (original["cases"] != [[case, key] for case, key in batch.batches.items()]
                or any(report[key] != original[key] for key in ("all", "cgroup", "synchronous_pair_ns"))):
            raise ValueError("退出复算与原批次成本不一致")
        report.update(identity_ns=identity, info_ns=info, statistics_ns=statistics,
                      info_get=2 * len(order), statistics_get=2 * len(order))
        report["host_log_bytes"] = sum((root / "host" / k).stat().st_size for k in ("stdout", "stderr", "memory.jsonl"))
        print("含退出采样的监控成本", purpose, json.dumps(report), "提效未证实", flush=True)
        return report

    def check_socket(self):
        info = self.path.lstat()
        if (not stat.S_ISSOCK(info.st_mode) or info.st_uid != os.getuid()
                or self.path.resolve(strict=True) != self.path):
            raise ValueError("Docker 套接字身份不符")
        identity = info.st_dev, info.st_ino
        if self.socket_id is not None and identity != self.socket_id:
            raise ValueError("Docker 套接字发生变化")
        self.socket_id = identity

    def read_engine(self, probe, entry, cid=None):
        request = INFO_REQUEST if cid is None else stats_request(cid)
        entry.update(start=monitor_ns(), result="blocked")
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
                self.check_socket()
                probe.check_readiness()
                stream.settimeout(time_left(probe.deadline))
                stream.connect(str(self.path))
                self.check_socket()
                probe.check_readiness()
                entry.update(sent=monitor_ns(), result="exchange_failed")
                raw = stats_exchange(stream, request, probe.deadline)
            self.check_socket()
            probe.check_readiness()
            entry.update(received=monitor_ns(), length=len(raw), result="invalid")
            return raw
        finally:
            entry["end"] = monitor_ns()

    def endpoint(self, probe, entry):
        self.check_socket()
        probe.check_readiness()
        endpoint = probe.run("context", "inspect", "desktop-linux", "--format", "{{.Endpoints.docker.Host}}")
        probe.check_readiness()
        version = probe.run("version", "--format", "{{.Client.Version}} {{.Server.Version}} "
                            "{{.Server.Arch}} {{.Server.APIVersion}}")
        if endpoint != f"unix://{self.path}\n".encode() or version != b"29.8.0 29.8.0 arm64 1.56\n":
            raise ValueError("统计引擎或 API 身份不符")
        # 不保留 info 原文。离开异常处理后再报告固定原因，避免异常链带出响应内容。
        entry["request"] = "GET /v1.56/info"
        try:
            engine, total = engine_identity(self.read_engine(probe, entry))
        except TimeoutError:
            entry["result"] = "timeout"
        except Exception:
            entry.setdefault("result", "invalid")
        else:
            identity = (*self.socket_id, engine, total)
            if self.engine is not None and identity != self.engine:
                entry["result"] = "changed"
                raise ValueError("Docker 引擎或套接字发生变化")
            entry.update(result="ok", ID=engine, OSType="linux", CgroupVersion="2", MemTotal=total)
            return identity
        if entry["result"] == "timeout":
            raise TimeoutError("引擎身份读取超期")
        raise ValueError("引擎身份读取或解析失败")

    def sample(self, probe, phase):
        self.pressure.check(work=phase == "prepare")
        if self.failed:
            raise ValueError("双库采样已锁停")
        self.failed = True
        minimum = offline_budget(probe.purpose, probe.scenario, probe.service, probe.limit)
        start = monitor_ns()
        index = len(self.pairs)
        if self.readiness:
            if (probe.purpose != READINESS or probe.scenario is not None
                    or index >= 2 or phase != ("prepare", "exit")[index]):
                raise ValueError("内存就绪检查仅核对准备和退出")
        else:
            expected = ("prepare", "compile", "artifact", "exit") if index < 4 else ("prepare", "exit")
            cases = TREE_CASES if self.tree else STOP_CASES
            if (index >= 4 + 2 * len(cases) or phase != expected[index if index < 4 else index % 2]
                    or probe.purpose != (TREE if self.tree else "bootstrap" if index < 4 else "channel")
                    or probe.scenario != (None if index < 4 else cases[(index - 4) // 2])):
                raise ValueError("统计检查点顺序不符")
        self.bind_case(probe.scenario, probe.batch, probe.service["labels"]["onlyalpha.verify.source"])
        folder = probe.evidence / f"pair-{index + 1:02}"
        folder.mkdir(mode=0o700)
        evidence = dict(index=index + 1, start=start, phase=phase, batch=probe.batch, purpose=probe.purpose,
                        scenario=probe.scenario, source=probe.service["labels"]["onlyalpha.verify.source"],
                        before={}, statistics=[])
        previous_deadline = probe.deadline
        probe.deadline = min(start + 2 * SECOND, previous_deadline, probe.frame_end or previous_deadline)
        try:
            engine = self.endpoint(probe, evidence["before"])
            self.engine = engine
            self.pressure.vm_total = engine[-1]
            probe.check_readiness()
            before = probe.database_identity()
            if self.original is not None and before != self.original:
                raise ValueError("原两库身份变更")
            self.original = before
            evidence.update(engine=engine, checked=monitor_ns(), requests=[])
            samples = []
            for name, (cid, _, _) in zip(DB_NAMES, before):
                request = stats_request(cid)
                (folder / (name + ".request")).write_bytes(request)
                entry = dict(cid=cid)
                evidence["statistics"].append(entry)
                raw = self.read_engine(probe, entry, cid)
                (folder / (name + ".response")).write_bytes(raw)
                samples.append(engine_payload(raw))
                entry["result"] = "ok"
                evidence["requests"].append([cid, entry["start"], entry["received"], monitor_ns()])
            probe.check_readiness()
            if probe.database_identity() != before:
                raise ValueError("统计期间原两库身份变更")
            evidence["after"] = {}
            self.endpoint(probe, evidence["after"])
            evidence["rechecked"] = monitor_ns()
            reads, free, projection = check_stats_pair(samples, before, self.reads, engine[-1], probe.limit)
            disk = shutil.disk_usage(probe.evidence).free
            evidence["disk"] = disk
            if minimum is None or disk <= minimum:
                raise ValueError("验证目录空间不足")
            evidence.update(free=free, projection=projection, decided=monitor_ns())
            self.reads = reads
        finally:
            cutoff, probe.deadline = probe.deadline, previous_deadline
            (folder / "measurement.json").write_text(json.dumps(evidence) + "\n")
        finish = monitor_ns()
        (folder / "end").write_text(str(finish) + "\n")
        probe.check_readiness()
        if not start < finish < cutoff or monitor_ns() >= cutoff:
            raise TimeoutError("统计检查点超期")
        self.pairs.append((start, finish))
        self.failed = False


def log_schedule_memory(raw):
    """记录此时的构成。shmem 已包含在 file 中，分项不能相加推算峰值。"""
    rows = [line.split() for line in raw.decode("ascii").splitlines()]
    values = dict(rows)
    keys = ("anon", "file", "shmem", "kernel") + tuple(k for k in ("pgscan", "pgsteal") if k in values)
    if (len(values) != len(rows) or not all(values.get(k, "").isdecimal() for k in keys)
            or int(values["shmem"]) > int(values["file"])):
        raise ValueError("调度容器内存分项缺失、重复或无效")
    print("容器内存分项（字节，pgscan 和 pgsteal 按页）", *(f"{k}={values[k]}" for k in keys),
          file=sys.stderr, flush=True)
    return {k: int(values[k]) for k in keys if k.startswith("pg")}


class FinalPressure(ValueError):
    """末点告警，必须完成原对象独立收尾，不能判定本例通过。"""


class LinuxPressure:
    """同批共用首因。锁内只判定，控制通信、命令与日志都在锁外。"""

    def __init__(self, *, readiness=False):
        self.readiness = readiness
        self.vm_total = None
        self.stopped = None
        self.previous = {}
        self.first_low = self.last_low = self.last_interval = None
        self.lock = threading.Lock()

    @property
    def low(self):
        return self.first_low is not None

    def stop(self, reason):
        with self.lock:
            self.stopped = self.stopped or reason

    def check(self, *, work=False):
        with self.lock:
            if work and self.low and not self.stopped:
                self.stopped = "余量未恢复，停止派发"
            if self.stopped:
                raise ValueError(self.stopped)

    def record(self, cid, expected, raw, *, interval=None, final=False):
        values = None
        try:
            with self.lock:
                if self.stopped:
                    raise ValueError(self.stopped)
                try:
                    values = self.parse(raw, host=interval is not None)
                    return self._decide(cid, expected, *values, interval=interval, final=final)
                except ValueError as error:
                    self.stopped = str(error) or "缺少有效 Linux 采样"
                    raise
        except ValueError:
            print("Linux 内存停派", monitor_ns(), cid, expected, interval, self.stopped,
                  "上限、当前、峰值、事件、可用量", values, file=sys.stderr, flush=True)
            raise

    def parse(self, raw, *, host):
        lines = raw.decode("ascii").splitlines()
        if len(lines) < 4 or not all(line.isdecimal() for line in lines[:3]):
            raise ValueError("缺少有效 Linux 采样")
        cap, current, peak = map(int, lines[:3])
        pairs = [s.split() for s in lines[3:] if ":" not in s]
        events = dict(pairs)
        if (len(events) != len(pairs) or not {"low", "high", "max", "oom", "oom_kill", "oom_group_kill"} <= events.keys()
                or any(not v.isdecimal() for v in events.values())):
            raise ValueError("内存事件缺失、重复或无效")

        def read_kib(key):
            values = [s for s in lines[3:] if s.lstrip().startswith(key)]
            if len(values) != 1 or not (value := re.fullmatch(key + r":\s+([0-9]+)\s+kB", values[0])):
                raise ValueError(f"{key} 缺失、重复或单位异常")
            return int(value[1]) * 1024

        available = read_kib("MemAvailable")
        # 停派样本的短帧没有 MemTotal。宿主完整读数与编译树帧必须和同批引擎一致。
        full = host or self.readiness or b"MemTotal:" in raw
        if self.vm_total is not None and (available > self.vm_total or full and read_kib("MemTotal") != self.vm_total):
            raise ValueError("VM 总量或可用内存与引擎不符")
        return cap, current, peak, {k: int(v) for k, v in events.items()}, available

    def _decide(self, cid, expected, cap, current, peak, events, available, *, interval, final):
        prior, names, limit, last = self.previous.get(cid, (0, events.keys(), expected, None))
        reasons = [f"{k}={v}" for k, v in events.items() if v]
        if cap != expected or not 0 < current <= peak < cap:
            reasons.append("容器上限、当前值或峰值异常")
        if peak < prior or names != events.keys():
            reasons.append("峰值回退或事件计数项变化")
        if available <= expected:
            reasons.append("VM 可用量达到停验线")
        if interval is not None:
            start, end = interval
            if (type(start) is not int or type(end) is not int or not 0 < start < end
                    or self.last_interval and start < self.last_interval[1]):
                reasons.append("Linux 采样时钟或区间异常")
            self.last_interval = interval
        if reasons:
            raise ValueError("；".join(reasons))
        warning = available <= 2 * expected
        row = dict(cid=cid, available=available, warning=warning, limit=cap, current=current, peak=peak,
                   events=events, interval=interval, delta=None if last is None else available - last)
        if self.low:
            obj, budget, first = self.first_low
            if (obj, budget) != (cid, expected):
                raise ValueError("持续性未证，保守停派（对象或额度变更）")
            if warning:
                if self.readiness:
                    raise ValueError("连续两次 VM 低余量，未就绪")
                reason = None
                if interval is None or self.last_low is None or end - self.last_low[0] > 2 * SECOND:
                    reason = "持续性未证，保守停派"
                else:
                    row.update(span_lower_ns=start - first[1], gap_upper_ns=end - self.last_low[0])
                    if row["span_lower_ns"] >= SECOND:
                        reason = "持续低余量"
                if reason:
                    if final:
                        raise FinalPressure(reason + "，末点告警未解除，整批未通过")
                    raise ValueError(reason)
        if limit != expected:
            raise ValueError("同一对象内存上限变更")
        if warning:
            if not self.low:
                self.first_low = cid, expected, interval
            self.last_low = interval
            if final and not self.readiness:
                raise FinalPressure("末点告警未解除，整批未通过")
        else:
            self.first_low = self.last_low = None
        self.previous[cid] = peak, events.keys(), expected, available
        return row


def check_linux_memory(raw, expected_limit):
    lines = raw.decode("ascii").splitlines()
    limit, current, peak = map(int, lines[:3])
    events = [row.split() for row in lines[3:] if ":" not in row]
    values = dict(events)
    if len(values) != len(events) or any(not v.isdecimal() for v in values.values()):
        raise ValueError("Linux 内存事件重名或无效")
    available = [int(row.split()[1]) * 1024 for row in lines if row.startswith("MemAvailable:")]
    if (limit != expected_limit or not 0 < current <= peak < limit
            or not {"high", "max", "oom", "oom_kill"} <= values.keys() or any(int(v) for v in values.values())
            or len(available) != 1 or available[0] <= limit):
        raise ValueError("Linux 虚拟机或容器内存余量不足或监控缺失")
    print("Linux 可用内存、容器当前值和峰值（字节）", available[0], current, peak, file=sys.stderr, flush=True)


# 仅无凭据看护使用。动作、方向、序号、用途摘要、完整容器 ID、会话随机数、当次挑战、两级 PID。
STOP_FRAME = struct.Struct(">4sccI32s32s16s16sII")
STOP_CASES = (
    "normal", "wrong_batch", "wrong_object", "wrong_digest", "wrong_case",
    "no_hello", "wrong_sequence", "duplicate", "oversized", "unsolicited",
    "permit", "queued", "creating", "created", "late", "replay", "wrong_child",
    "frontend", "timeout", "output", "half_close", "silence", "sample_loss",
    "log_loss", "pressure", "disconnected", "read_block", "write_block",
    "no_stdout_eof", "no_stderr_eof", "missing_wait", "trace_cut", "client_pid", "false_reap",
    "still_live", "memory_conflict", "state_conflict", "supervisor_exit",
)
RESULT_CASES = frozenset(("no_stdout_eof", "no_stderr_eof", "missing_wait", "trace_cut",
                          "client_pid", "false_reap", "memory_conflict", "state_conflict"))
NO_CHILD = frozenset(("wrong_batch", "wrong_object", "wrong_digest", "wrong_case", "no_hello",
                      "wrong_sequence", "duplicate", "oversized", "unsolicited", "permit", "queued",
                      "creating", "late", "replay"))
SAMPLE_BYTES = b"sample ready\nsample eof\n"


def stop_binding(batch, digest, image, scenario):
    if scenario not in STOP_CASES or not re.fullmatch("[a-f0-9]{32}", batch) or any(
            not re.fullmatch("[a-f0-9]{64}", value) for value in (digest, image)):
        raise ValueError("未登记的停验操作或工件")
    return hashlib.sha256(f"control::stop_channel {batch} {digest} {image} {scenario}".encode()).hexdigest()


class StopSession:
    """单连接、单向递增。准备应答和确认已写分开，二者之间不接收下一条。"""

    def __init__(self, binding, cid, *, tree=False):
        self.tree = tree
        self.released = False
        if not all(re.fullmatch("[a-f0-9]{64}", s) for s in (binding, cid)):
            raise ValueError("停验身份不全")
        self.session = bytes.fromhex(binding), bytes.fromhex(cid), os.urandom(16)
        self.initial = STOP_FRAME.pack(b"OA01", b"M", b"I", 0, *self.session, os.urandom(16), 0, 0)
        self.seen = set()
        self.next = b"H"
        self.owner = self.child = 0
        self.deadline = monitor_ns() + 2 * SECOND
        self.pending = None
        self.stopped = self.sending = False
        self.recovered = False

    def accept(self, raw):
        if self.pending or self.sending or self.stopped or monitor_ns() >= self.deadline or len(raw) != STOP_FRAME.size:
            self.stopped = True
            raise ValueError("控制帧截断、迟到、重入或已停派")
        magic, direction, action, seq, binding, cid, token, challenge, owner, child = STOP_FRAME.unpack(raw)
        if (magic != b"OA01" or direction != b"L" or action != self.next
                or seq != len(self.seen) + 1 or seq > 128 or (binding, cid, token) != self.session
                or challenge in self.seen or not any(challenge)
                or not 1 < owner < 2**31 or owner != (self.owner or owner)
                or (action == b"B" and not (1 < child < 2**31 and child != owner))
                or (action != b"B" and child != self.child)):
            self.stopped = True
            raise ValueError("控制帧错序、错绑或 PID 漂移")
        self.owner, self.child = owner, child
        self.seen.add(challenge)
        self.pending = raw
        return action

    def reply(self, decision):
        if self.stopped or not self.pending or monitor_ns() >= self.deadline:
            self.stopped = True
            raise ValueError("停验许可已失效")
        raw = self.pending
        action = self.next
        if decision == b"X":
            self.stopped = True
        elif action == b"T" and decision == b"F" and not self.released:
            self.released = True
            self.next = b"T" if self.tree else b"R"
        elif self.tree and action == b"T" and self.released and decision == b"D":
            self.next = b"R"
        elif decision != action:
            self.stopped = True
            raise ValueError("非预期的许可响应")
        else:
            self.next = {b"H": b"P", b"P": b"A", b"A": b"C", b"C": b"B",
                         b"B": b"T", b"T": b"T", b"R": None}[action]
        self.pending = False
        self.sending = True
        return raw[:4] + b"M" + decision + raw[6:]

    def delivered(self):
        if not self.sending or self.pending or monitor_ns() >= self.deadline:
            self.stopped = True
            raise TimeoutError("控制应答未在原期限内完成")
        self.sending = False
        self.deadline = monitor_ns() + 2 * SECOND
        if self.next is None and not self.stopped:
            self.recovered = True
            self.stopped = True


def stop_io(stream, deadline, data=None, *, permit=None):
    """只读一帧或写一帧，短读和背压不能重启定时。"""
    buf = bytearray()
    fd = stream.fileno()
    while True:
        left = (deadline - monitor_ns()) / SECOND
        if left <= 0:
            raise TimeoutError("停验控制流超期")
        reads, writes, _ = select.select([fd] if data is None else [], [] if data is None else [fd], [], left)
        if monitor_ns() >= deadline:
            raise TimeoutError("停验控制流超期")
        if reads:
            chunk = os.read(fd, STOP_FRAME.size - len(buf))
            if not chunk:
                raise EOFError("停验控制流提前退出")
            buf.extend(chunk)
            if len(buf) == STOP_FRAME.size:
                if select.select([fd], [], [], 0)[0]:
                    raise ValueError("停验控制帧多发或断流")
                return bytes(buf)
        if writes:
            if permit is not None:
                permit(data)
                time_left(deadline)
            if len(data) != STOP_FRAME.size or os.write(fd, data) != len(data):
                raise ValueError("停验控制帧写入不完整")
            return


def watch_elf(raw):
    """仅核对本批测试辅助文件的静态 ELF 格式，不替代发行验收。"""
    if not 64 <= len(raw) <= 16 * MIB or raw[:7] != b"\x7fELF\x02\x01\x01":
        raise ValueError("看护不是普通 ELF64")
    kind, arch, version, entry, offset = struct.unpack_from("<HHIQQ", raw, 16)
    header, size, count = struct.unpack_from("<HHH", raw, 52)
    if (kind not in (2, 3) or arch != 183 or version != 1 or not entry or header != 64 or size != 56
            or offset < header or not count or offset + size * count > len(raw)):
        raise ValueError("看护的目标、入口或程序头错误")
    code = False
    for i in range(count):
        tag, flags, start, address, _, length, memory, _ = struct.unpack_from("<IIQQQQQQ", raw, offset + i * size)
        if tag == 3 or start + length > len(raw) or (tag == 1 and (memory < length or flags & 3 == 3)):
            raise ValueError("看护包含外部解释器、残缺或可写代码段")
        if tag == 1 and flags & 1 and address <= entry < address + length:
            code = True
    if not code:
        raise ValueError("看护入口不在实际代码内")
    return hashlib.sha256(raw).hexdigest()


def supervisor_main(fd, feeds, leader, launcher, scenario, logdir, *descriptors):
    """一例一名持锁仲裁者。启动端没有锁描述符，独立外层只供给真实采样。"""
    locks = tuple(zip(STOP_LOCKS, map(int, descriptors)))
    for _, descriptor in locks:
        os.set_inheritable(descriptor, False)
    if os.getppid() != leader or os.getpgid(launcher) != launcher or os.getpgid(0) != os.getpid():
        raise ValueError("监督者父级或分组错误")
    authority = StopAuthority(readiness=scenario == READINESS)
    window = MemoryWindow()
    with socket.socket(fileno=fd) as port, socket.socket(fileno=feeds) as feed, \
            (Path(logdir) / "decisions").open("xb", buffering=0) as output:
        def sample():
            row = json.loads(monitor_line(feed, monitor_ns() + SECOND, 4096))
            window.record(MemorySample(**row), periodic=True)

        def emit(reason):
            print(json.dumps([monitor_ns(), reason, authority.sequence]), flush=True)

        def stop(reason):
            authority.stop = True
            emit(reason)
            return 125

        sample()
        emit(verify_stop_locks(locks, leader))
        port.sendall(b"ready")
        while True:
            cutoff = window.samples[-1].ns + 2 * SECOND
            ready = select.select([feed, port], [], [], time_left(cutoff))[0]
            if feed in ready:
                sample()
                continue
            if port not in ready or os.getppid() != leader:
                raise TimeoutError("监督采样不连续")
            end = min(cutoff, monitor_ns() + 2 * SECOND)
            raw = monitor_line(port, end, 512)
            record = json.loads(raw)
            kind = record[0]
            if scenario == READINESS and kind not in ("start", "closed"):
                raise ValueError("就绪检查禁止工作派发、心跳及故障请求")
            if kind == "fault" and record[1:] == [authority.active[0], scenario]:
                if authority.active[1] != "dispatched" or scenario in ("bootstrap", "normal", *TREE_CASES):
                    raise ValueError("未授权的故障位置")
                if scenario == "log_loss":
                    output.close()
                    try:
                        output.write(raw)
                    except ValueError:
                        return stop("log_loss")
                elif scenario == "sample_loss":
                    feed.shutdown(socket.SHUT_RD)
                    try:
                        sample()
                    except EOFError:
                        return stop("sample_loss")
                elif scenario == "pressure":
                    # 只替换被测支路的一段判定输入。相同的 window.record，外层实时采样不变。
                    window = MemoryWindow()
                    for i in range(5):
                        window.record(MemorySample(i * SECOND, 1, 0, 16384, 0, 0), periodic=True)
                    try:
                        window.record(MemorySample(5 * SECOND, 1, 6400, 16384, 0, 0), periodic=True)
                    except ValueError:
                        if window.stopped == "窗口内 Swap 净增达到 64 MiB":
                            emit(window.stopped)
                            return stop("pressure")
                elif scenario == "supervisor_exit":
                    return stop("supervisor_exit")
                raise ValueError("故障未到达相应的受测分支")
            if kind == "reject":
                if record != ["reject", authority.active[0], scenario] or scenario in ("bootstrap", "normal", "tree_normal"):
                    raise ValueError("拒绝请求身份错误")
                return stop(scenario)
            authority.decide(record)
            if kind in ("start", "dispatch") or scenario == READINESS:
                emit(verify_stop_locks(locks, leader))
            if select.select([feed], [], [], 0)[0]:
                sample()
            output.write(raw + b"\n")
            if scenario == READINESS and select.select([feed], [], [], 0)[0]:
                sample()
            if (monitor_ns() >= end or select.select([port], [], [], 0)[0]
                    or os.getppid() != leader or os.getpgid(launcher) != launcher):
                raise ValueError("仲裁到期、撤销或原进程失联")
            port.settimeout(time_left(end))
            port.sendall(raw + b"\n")
            if kind == "closed":
                emit(kind)
                return 0


class StopSupervisors:
    """外层逐一登记启动端的同级进程，直接 wait；绝不代答控制帧。"""

    def __init__(self, locks, evidence, readiness=False, tree=False):
        self.locks = locks
        self.root = evidence.parent
        self.current = self.feed = self.sample = None
        self.index = 0
        self.names = (READINESS,) if readiness else ("bootstrap", *(TREE_CASES if tree else STOP_CASES))
        self.end = None

    def publish(self, sample):
        self.sample = sample
        if self.current is not None and self.current.poll() is None:
            try:
                self.feed.sendall(json.dumps(vars(sample)).encode() + b"\n")
            except BrokenPipeError:
                # 子进程的原退出通知、原因和句柄一并在 finish 核对。
                wait = min(1, time_left(self.end)) if self.names == (READINESS,) else 1
                if self.current.wait(timeout=wait) not in (0, 125):
                    raise

    def bind(self, broker, launcher):
        if self.current is not None or self.index >= len(self.names):
            raise ValueError("交叠或超出登记场景")
        scenario = self.names[self.index]
        self.directory = self.root if not self.index else self.root / scenario
        trusted = [fd for _, fd in self.locks]
        self.feed, reads = socket.socketpair()
        self.feed.setblocking(False)
        outer, inner = socket.socketpair()
        entry = ("import sys;sys.path.insert(0,'scripts');from _backend_checks import supervisor_main;"
                 "sys.exit(supervisor_main(*map(int,sys.argv[1:5]),*sys.argv[5:]))")
        with outer, inner, reads, (self.directory / "supervisor").open("xb") as output:
            self.current = subprocess.Popen(
                [sys.executable, "-I", "-B", "-c", entry, str(inner.fileno()), str(reads.fileno()),
                 str(os.getpid()), str(launcher.pid), scenario, str(self.directory), *map(str, trusted)],
                env={"LC_ALL": "C"}, start_new_session=True, stdin=subprocess.DEVNULL,
                pass_fds=(inner.fileno(), reads.fileno(), *trusted), stdout=output, stderr=output, cwd=ROOT)
            self.publish(self.sample)
            if socket.send_fds(broker, [struct.pack(">I", self.current.pid)], [outer.fileno()]) != 4:
                raise ValueError("仲裁端转交不完整")
        if scenario != READINESS:
            self.end = monitor_ns() + 60 * SECOND

    def finish(self, broker):
        if self.current is None:
            raise ValueError("没有在途的仲裁进程")
        name = self.names[self.index]
        pid = self.current.pid
        code = self.current.wait(timeout=min(2, time_left(self.end)))
        require_group_exit(self.current)
        self.feed.close()
        self.current = None
        locks = verify_stop_locks(self.locks)
        records = (self.directory / "supervisor").read_text().splitlines()
        when, reason, sequence = json.loads(records[-1])
        print("监督者收尾", name, pid, code, reason, sequence, locks, flush=True)
        expected = name not in ("normal", "bootstrap", READINESS, "tree_normal")
        if name == READINESS:
            decisions = (self.directory / "decisions").read_text().splitlines()
            if len(decisions) != 2 or sequence != 2:
                raise ValueError("就绪检查缺少两次独立仲裁")
            proof = StopAuthority(readiness=True)
            for line in decisions:
                proof.decide(json.loads(line))
        if (code != (125 if expected else 0) or reason != (name if expected else "closed")
                or not 0 < when <= monitor_ns() < self.end or sequence < 1):
            raise ValueError("原监督者未按预期结案")
        with (self.directory / "supervisor.exit").open("x") as target:
            print(pid, code, when, reason, sequence, file=target)
        self.index += 1
        broker.sendall(b"done")

    def close(self):
        if self.feed:
            self.feed.close()
        if self.current:
            wait = min(10, time_left(self.end)) if self.names == (READINESS,) else 10
            code = self.current.wait(timeout=wait)
            require_group_exit(self.current)
            verify_stop_locks(self.locks)
            # 只记原句柄退出。中断路径没有正常结案所需的仲裁回执。
            return dict(scenario=self.names[self.index], pid=self.current.pid, exit=code)


class SupervisedCase:
    def __init__(self, fd, end=None):
        self.parent = socket.socket(fileno=fd)
        self.end = end
        self.port = None

    def remaining(self):
        return min(2, time_left(self.end)) if self.end else 2

    def begin(self):
        if self.port is not None:
            raise ValueError("上个仲裁者未结案")
        self.parent.settimeout(self.remaining())
        self.parent.sendall(b"B")
        data, descriptors, flags, _ = socket.recv_fds(self.parent, 4, 1)
        if len(descriptors) != 1 or len(data) != 4 or flags & socket.MSG_CTRUNC:
            raise ValueError("缺原仲裁进程或控制连接")
        self.pid, = struct.unpack(">I", data)
        self.link = LockLink(descriptors[0])
        self.port = self.link.port
        self.port.settimeout(self.remaining())
        if self.port.recv(5, socket.MSG_WAITALL) != b"ready":
            raise ValueError("独立持锁仲裁未就绪")
        return self.link

    def finish(self):
        self.port.close()
        self.port = None
        self.parent.settimeout(self.remaining())
        self.parent.sendall(b"E")
        if self.parent.recv(4, socket.MSG_WAITALL) != b"done":
            raise ValueError("原仲裁者未获独立结案")



class StopAuthority:
    """持锁监督端逐次仲裁。只收固定事件和摘要，拒绝第二次启动或交叠操作。"""

    def __init__(self, *, readiness=False):
        self.readiness = readiness
        self.active = None
        self.sequence = 0
        self.used = set()
        self.stop = False

    def decide(self, record):
        if self.stop:
            raise ValueError("监督已锁停")
        self.stop = True
        action, seq, obj, challenge = record
        if self.readiness and (self.sequence, action) not in ((0, "start"), (1, "closed")):
            raise ValueError("就绪检查仲裁越权或错序")
        if (not re.fullmatch("[0-9a-f]{64}", obj) or not re.fullmatch("[0-9a-f]{32}", challenge)
                or type(seq) is not int or seq != self.sequence + 1 or challenge in self.used):
            raise ValueError("宿主许可请求未绑定")
        if action == "start" and self.active is None and obj not in self.used:
            self.used.add(obj)
            self.active = (obj, "started")
        elif action == "dispatch" and self.active == (obj, "started"):
            self.active = (obj, "dispatched")
        elif action == "beat" and self.active in ((obj, "started"), (obj, "dispatched")):
            pass
        elif action == "closed" and self.active and self.active[0] == obj:
            self.active = None
        else:
            raise ValueError("错序、重复或交叠的容器请求")
        self.used.add(challenge)
        self.sequence = seq
        self.stop = False


class LockLink:
    def __init__(self, fd):
        self.port = socket.socket(fileno=fd)
        self.port.set_inheritable(False)
        self.exchange_lock = threading.RLock()
        self.seq = 0
        self.cid = None
        self.receipts = []

    def check(self):
        with self.exchange_lock:
            if select.select([self.port], [], [], 0)[0]:
                raise ValueError("双锁监督端断流或预发")

    def ask(self, kind, end):
        deadline = min(end, monitor_ns() + 2 * SECOND)
        with self.exchange_lock:
            self._exchange(kind, deadline)

    def _exchange(self, kind, deadline):
        self.check()
        request = json.dumps([kind, self.seq + 1, self.cid, os.urandom(16).hex()]).encode()
        self.port.settimeout(time_left(deadline))
        self.port.sendall(request + b"\n")
        self.seq += 1
        if monitor_line(self.port, deadline, 256) != request or monitor_ns() >= deadline:
            raise ValueError("未取得本次双锁监督许可")
        if kind in ("start", "closed"):
            self.receipts.append(request + b"\n")

    def reject(self, scenario, end, *, inject=False):
        deadline = min(end, monitor_ns() + 2 * SECOND)
        self.check()
        self.port.settimeout(time_left(deadline))
        self.port.sendall(json.dumps(["fault" if inject else "reject", self.cid, scenario]).encode() + b"\n")
        self.port.settimeout(time_left(deadline))
        if self.port.recv(1) or monitor_ns() >= deadline:
            raise ValueError("拒绝后仍然存在授权")


def register_exit(exits, pid, parent, group, executable):
    event = select.kevent(pid, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD, fflags=select.KQ_NOTE_EXIT)
    exits.control([event], 0, 0)
    record = inspect_output(["/bin/ps", "-ww", "-p", str(pid), "-o", "ppid=,pgid=,uid=,comm="],
                            text=True, timeout=1).split(maxsplit=3)
    if executable == sys.executable:
        # CLT 的 python3 启动器最终 exec 同一 Framework 内的 Python.app。
        executable = Path(sys.executable).resolve(strict=True).parents[1] / "Resources/Python.app/Contents/MacOS/Python"
        if Path(inspect_output(["/bin/ps", "-ww", "-p", str(os.getpid()), "-o", "comm="],
                               text=True, timeout=1).strip()).resolve(strict=True) != executable:
            raise ValueError("观察者自身解释器与固定框架不符")
    if (len(record) != 4 or list(map(int, record[:3])) != [parent, group, os.geteuid()]
            or not os.path.samefile(record[3].strip(), executable)):
        raise ValueError("独立观察的进程身份不符")
    print(json.dumps([monitor_ns(), pid, record]), flush=True)


def observe_stop_container(descriptor, cid, leader, parent, arbiter, deadline=None):
    """只持退出通知和观察通道，不能写客户控制流或补发许可。"""
    if not re.fullmatch("[0-9a-f]{64}", cid) or os.getppid() != leader:
        raise ValueError("观察者未绑定原进程或容器")
    with socket.socket(fileno=descriptor) as link, closing(select.kqueue()) as exits:
        register_exit(exits, leader, parent, leader, sys.executable)
        register_exit(exits, arbiter, parent, arbiter, sys.executable)
        event = select.kevent(parent, filter=select.KQ_FILTER_PROC, flags=select.KQ_EV_ADD,
                             fflags=select.KQ_NOTE_EXIT)
        exits.control([event], 0, 0)
        if exits.control(None, 3, 0):
            raise ValueError("原进程绑定前退出")
        link.sendall(b"ready")
        end = deadline if deadline is not None else monitor_ns() + 60 * SECOND
        raw = monitor_line(link, end, 512)
        client, front, witness, binding = json.loads(raw)
        if not re.fullmatch("[0-9a-f]{64}", binding) or len({client, front, witness}) != 3:
            raise ValueError("本例身份或前端绑定错误")
        for pid, exe in ((client, "/usr/local/bin/docker"), (front, "/bin/cat"), (witness, "/bin/cat")):
            register_exit(exits, pid, leader, leader if pid == client else pid, exe)
        if exits.control(None, 6, 0):
            raise ValueError("启动观察未完成即退出")
        print(json.dumps([cid, binding]), flush=True)
        link.sendall(b"bound")
        changes = [select.kevent(link.fileno(), filter=select.KQ_FILTER_READ, flags=select.KQ_EV_ADD)]
        gone = set()
        done = False
        while not done or client not in gone or arbiter not in gone:
            for event in exits.control(changes, 7, time_left(end)):
                if event.filter == select.KQ_FILTER_READ:
                    if done or link.recv(1) != b"D":
                        raise ValueError("观察通道中断")
                    done = True
                elif (event.ident not in (client, front, arbiter) or event.ident in gone
                      or event.flags & select.KQ_EV_ERROR or not event.fflags & select.KQ_NOTE_EXIT):
                    raise ValueError("原监督外层、旁观进程或启动端异常退出")
                else:
                    gone.add(event.ident)
                    print(json.dumps([monitor_ns(), "exit", event.ident]), flush=True)
            changes = []
        command = ["/usr/local/bin/docker", "--context", "desktop-linux", "inspect", "--type", "container",
                   "--format", "{{.Id}} {{.State.Status}} {{.State.Pid}} {{.State.ExitCode}} "
                   "{{.State.OOMKilled}} {{.RestartCount}}", cid]
        result = subprocess.run(command, capture_output=True, timeout=min(12, time_left(end)))
        print(json.dumps([monitor_ns(), command, result.returncode, result.stdout.decode(),
                          result.stderr.decode(), sorted(gone)]), flush=True)
        if (result.returncode or result.stderr or not re.fullmatch(
                cid + r" exited 0 (0|125) false 0\n", result.stdout.decode())):
            raise ValueError("未独立确认原容器退出")


@contextmanager
def stop_observer(probe):
    start = ("import sys; sys.path.insert(0, 'scripts'); from _backend_checks import observe_stop_container; "
             "observe_stop_container(int(sys.argv[1]),sys.argv[2],*map(int,sys.argv[3:]))")
    readiness = getattr(probe, "purpose", None) == READINESS
    a, b = socket.socketpair()
    with a, b, (probe.evidence / "observer.log").open("xb") as log, \
            subprocess.Popen(["/bin/cat"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env={},
                             start_new_session=True) as witness, \
            subprocess.Popen(["/bin/cat"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env={},
                             start_new_session=True) as front:
        observer = subprocess.Popen(
            [sys.executable, "-I", "-B", "-c", start, str(b.fileno()), probe.cid, str(os.getpid()),
             str(os.getppid()), str(probe.cases.pid), str(probe.deadline)],
            env=probe.env, cwd=ROOT, start_new_session=True, pass_fds=(b.fileno(),),
            stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        b.close()
        a.settimeout(min(2, time_left(probe.deadline)))
        probe.observe = a
        probe.front, probe.witness = front, witness
        try:
            if a.recv(5, socket.MSG_WAITALL) != b"ready":
                raise ValueError("只读观察者未就绪")
            if readiness:
                probe.check_readiness(observer)
            probe.control.cid = probe.cid
            probe.check_dispatch(work=True)
            probe.control.ask("start", probe.deadline)
            pending = None
            try:
                yield observer
            except FinalPressure as error:
                # 末点已锁停。保留原退出与独立观察，绝不进入下一检查点。
                pending = error
            if readiness:
                probe.check_readiness(observer)
                if probe.control.seq != 1 or len(probe.control.receipts) != 1:
                    raise ValueError("未取得唯一的原启动回执")
            if probe.scenario in (None, "normal", "tree_normal"):
                probe.control.ask("closed", probe.deadline)
            elif not probe.revoked:
                probe.control.reject(probe.scenario, probe.deadline)
            probe.cases.finish()
            if readiness:
                if (probe.control.seq != 2 or len(probe.control.receipts) != 2
                        or (probe.evidence / "decisions").read_bytes() != b"".join(probe.control.receipts)):
                    raise ValueError("就绪检查原仲裁记录与启动端回执不一致")
                a.settimeout(min(2, time_left(probe.deadline)))
            a.sendall(b"D")
            if observer.wait(timeout=min(12, time_left(probe.deadline))) or witness.poll() is not None:
                raise ValueError("未取得独立的原对象退出证明")
            observed = [json.loads(line) for line in (probe.evidence / "observer.log").read_text().splitlines()]
            expected = 0 if probe.scenario in (None, "normal", "tree_normal") or probe.scenario in RESULT_CASES else 125
            if (observed[-1][3] != f"{probe.cid} exited 0 {expected} false 0\n"
                    or (front.pid in observed[-1][-1]) != (probe.scenario in ("frontend", "output", "tree_frontend"))):
                raise ValueError("独立退出通知或原容器终态不一致")
            if readiness:
                probe.verify_observation(observed)
            if pending is not None:
                raise pending
        finally:
            a.close()
            if observer.poll() is None:
                observer.wait(timeout=min(12, time_left(probe.deadline)))
            for child in (front, witness):
                child.stdin.close()
                wait = min(2, time_left(probe.deadline))
                if child.wait(timeout=wait) != (-signal.SIGPIPE if child is front and probe.scenario == "output" else 0):
                    raise ValueError("前端或旁观者退出异常")
                if readiness:
                    require_group_exit(child)
            if readiness:
                require_group_exit(observer)
            if observer.returncode:
                print("独立观察未结案", probe.cid, observer.pid, observer.returncode, file=sys.stderr, flush=True)


def memory_record(line, stage):
    key, label, cap, current, peak, kib, encoded = line.split()
    if key != "memory" or label != stage or len(encoded) > 1024:
        raise ValueError("看护内存证据错位")
    return ("\n".join([cap, current, peak]) + "\n").encode() + bytes.fromhex(encoded) + (
        "MemAvailable: " + kib + " kB\n").encode()


def tree_status(row):
    fields = row.split(":")
    if len(fields) != 7 or not all(v.isdecimal() and str(int(v)) == v for v in fields):
        raise ValueError("进程身份格式不符")
    pid, parent, group, start, uid, dev, inode = map(int, fields)
    if not (1 < pid < 10_000_000 and 0 < group < 10_000_000 and 0 < start < 2**64 and uid == 65534
            and dev < 2**64 and 0 < inode < 2**64):
        raise ValueError("缺少进程启动或程序身份")
    return pid, parent, group, start, uid, dev, inode


# 固定 Linux ARM64 目标。宿主的 O_CLOEXEC 取值不同。
TREE_CLOEXEC = 0o2000000


def tree_edges(actors, fd, raw):
    owner, _, rust, ld = [s[0] for s in actors]
    rows = [tuple(map(int, item.split(":"))) for item in raw.split(",")]
    by_fd, holders = {}, {}
    if (len(rows) not in (11, 13) or rows != sorted(rows)
            or raw != ",".join(":".join(map(str, row)) for row in rows)):
        raise ValueError("管道记录非规范或数量异常")
    for pid, n, flags, ino in rows:
        if ((pid, n) in by_fd or not 0 < n < 256 or not 0 < ino < 2**64
                or not 0 <= flags < 2**32 or flags & 3 > 1 or flags & 0o10000000):
            raise ValueError("管道描述符重复或无法确定方向")
        by_fd[pid, n] = ino
        holders.setdefault(ino, []).append((pid, n, flags))

    def take(pid, n, expected):
        # 从全表扣除整个 inode 的持有者，不能复用读端或遗漏第三份引用。
        group = holders.pop(by_fd.get((pid, n)), [])
        actual = [(p, k if k <= 2 or (p, k) == (pid, n) else None, f & 3) for p, k, f in group]
        if Counter(actual) != Counter(expected):
            raise ValueError("管道原端点、方向或唯一持有者不符")

    for writer, reader in ((rust, owner), (ld, rust)):
        for n in (1, 2):
            take(writer, n, [(writer, n, 1), (reader, None, 0)])
    if not 2 < fd < 256:
        raise ValueError("符号管道复用标准流")
    take(owner, fd, [(owner, fd, 0), (owner, None, 1), (ld, None, 0)])
    if holders:
        pair = next(iter(holders.values()))
        if (len(holders) != 1 or sorted(f & 3 for _, _, f in pair) != [0, 1]
                or any(p != rust or n <= 2 or not f & TREE_CLOEXEC for p, n, f in pair)):
            raise ValueError("额外端点并非独占且不可继承的编译器管道")
    return rows


def tree_fdinfo(data, descriptors, marker):
    # 每个 fdinfo 从 pos 开始，逐件读取，避免跨记录拼接 flags 和 ino。
    blocks = data.split(b"pos:")
    if blocks[0] or len(blocks) != len(descriptors) + 1 or not data.endswith(b"\n"):
        raise ValueError("描述符原件缺失或错位")
    for i, (block, (_, _, flags, inode)) in enumerate(zip(blocks[1:], descriptors)):
        fields = {}
        for line in block.splitlines()[1:]:
            name, _, value = line.partition(b":")
            if name in (b"flags", b"ino"):
                if name in fields or not re.fullmatch(rb"[0-7]+" if name == b"flags" else rb"[0-9]+", value.strip()):
                    raise ValueError("描述符原件字段异常")
                fields[name] = value.strip()
        mode, ino = int(fields[b"flags"], 8), int(fields[b"ino"])
        if i == 0:
            if not ino or mode & (3 | 0o10000000) or marker is not None and marker != ino:
                raise ValueError("原始标记发生变化")
            marker = ino
        elif (mode, ino) != (flags, inode):
            raise ValueError("管道标志或 inode 发生变化")
    return marker


def tree_commands(data, compiler, owner, fd):
    path = f"/{owner}/fd/{fd}"
    args = TREE_COMMAND.replace("/N/fd/R", path)
    command = ("\0".join([compiler, *args.split()]) + "\0").encode()
    if not data.startswith(command) or not data.endswith(b"\0") or len(data) - len(command) > 65536:
        raise ValueError("原编译命令不符")
    linker = data[len(command):-1].split(b"\0")
    symbols = [s for s in linker if s.lstrip(b"-").split(b"=", 1)[0] == b"retain-symbols-file"]
    if linker[0] != b"/usr/bin/ld" or symbols != [f"--retain-symbols-file=/proc{path}".encode()]:
        raise ValueError("原链接器或符号参数不符")


def tree_identity(observer, link=None):
    name, witness, original, marker = observer.split()
    owner, other = tree_status(original), tree_status(witness)
    if (observer != " ".join(observer.split()) or marker != str(int(marker))
            or name != "observer" or owner[1] != 1 or other[1] or owner[0] == other[0]
            or owner[3] > other[3] or owner[5:] != other[5:] or not 2 < int(marker) < 256):
        raise ValueError("观察者或标记未绑定原看护")
    actors = [owner, other]
    if link is None:
        return actors, []
    stage, child, descendant, fd, raw = link.split()
    rust, ld = tree_status(child), tree_status(descendant)
    actors.extend((rust, ld))
    if (link != " ".join(link.split()) or fd != str(int(fd))
            or stage != "live" or len({p[0] for p in actors}) != 4 or len({p[5:] for p in actors}) != 3
            or rust[1:3] != (owner[0], rust[0]) or ld[1:3] != (rust[0], rust[0])
            or not other[3] <= rust[3] <= ld[3]):
        raise ValueError("后代身份、启动时序或进程组不符")
    edges = tree_edges(actors, int(fd), raw)
    if any(pid == owner[0] and n == int(marker) for pid, n, _, _ in edges):
        raise ValueError("原标记被复用")
    return actors, edges


def tree_recovery(actual, received):
    scenario = actual["case"]
    empty = scenario in TREE_EMPTY
    code = 0 if scenario == "tree_normal" else 125
    actors, _ = tree_identity(actual["observer"], actual["link"])
    common = {"kind", "case", "observer", "link", "cid", "binding", "reaped", "live", "ld", "rust"}
    if (actual["kind"] != TREE or scenario not in TREE_CASES or type(actual["live"]) is not bool or not isinstance(received, dict)
            or any(type(v) is not int for key in ("rust", "ld") for v in (actual[key] or []))
            or not all(re.fullmatch("[0-9a-f]{64}", actual[k]) for k in ("cid", "binding"))
            or empty != (len(actors) == 2)
            or actual["rust"] != (None if empty else list(actors[2]))
            or actual["ld"] != (None if empty else list(actors[3]))):
        raise ValueError("进程树或对象身份缺证")
    if actual["live"]:
        if (set(actual) == common and not code and actual["reaped"] is False
                and json.dumps(received, sort_keys=True) == json.dumps(dict(actual, reaped=True), sort_keys=True)):
            return "tree_live"
        raise ValueError("在场早报未命中")
    fields = {"wait", "stdout_eof", "stderr_eof", "clear", "exits", "records", "trigger", "closed", "originals"}
    if (set(actual) != common | fields or actual["reaped"] is not True or actual["closed"] is not True
            or actual["trigger"] != (scenario if code else None)
            or actual["exits"] != [code, code, code, 0, 0]
            or any(type(v) is not int for v in actual["exits"])
            or actual["wait"] != (None if empty else [actors[2][0], 0])
            or any(type(v) is not int for v in (actual["wait"] or []))
            or actual["stdout_eof"] is not (not empty) or actual["stderr_eof"] is not (not empty)
            or not isinstance(actual["originals"], dict) or set(actual["originals"]) != {"diagnostic", "independent"}
            or not isinstance(actual["records"], dict)
            or any(not isinstance(row, list) for row in actual["records"].values())
            or set(actual["records"]) != {"frames", "diagnostic", "independent", "authority", "host", "decisions"}
            or any(not (type(n) is int and 0 < n <= (131072 if key in ("frames", "decisions") else 16384)
                        and re.fullmatch("[0-9a-f]{64}", digest))
                   for key, (n, digest) in actual["records"].items())):
        raise ValueError("原件、原退出或回收证据异常")
    raw = {}
    for key, value in actual["originals"].items():
        if not isinstance(value, str) or not value.isascii():
            raise ValueError("进程树原文编码不符")
        data = raw[key] = value.encode("ascii")
        if actual["records"][key] != [len(data), hashlib.sha256(data).hexdigest()]:
            raise ValueError("进程树原文长度或摘要不符")
    clear, samples, _ = tree_exit_records(scenario, actual["observer"], actual["link"], **raw)
    verify_tree_samples(samples, normal=not code)
    if actual["clear"] != clear:
        raise ValueError("独立退出记录未绑定原文")
    if received == actual and json.dumps(received, sort_keys=True) == json.dumps(actual, sort_keys=True):
        return "complete"
    if not code:
        for key, reason in (("wait", "tree_wait"), ("stdout_eof", "tree_stdout_eof"),
                            ("stderr_eof", "tree_stderr_eof"), ("ld", "tree_identity")):
            change = actual.copy()
            if key == "ld":
                change[key] = actual["rust"]
            else:
                del change[key]
            if json.dumps(change, sort_keys=True) == json.dumps(received, sort_keys=True):
                return reason
    raise ValueError("收尾证据异常或存在复合故障")


def tree_bytes(path, limit=16384):
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if not data or len(data) > limit or not data.endswith(b"\n"):
        raise ValueError("编译进程树证据缺失、截断或超量")
    return data


def tree_output(line, name):
    if line == f"{name} 0  eof":
        return 0, b"", True
    match = re.fullmatch(r"(stdout|stderr) (0|[1-9][0-9]{0,19}) ([01]) ([A-Za-z0-9+/=]{0,5464}) "
                         r"(eof|unknown:(?:0|[1-9][0-9]{0,9}))", line)
    if not match or match[1] != name:
        raise ValueError("编译输出路别或字段不符")
    count, encoded, eof = int(match[2]), match[4], match[5] == "eof"
    prefix = base64.b64decode(encoded, validate=True)
    if (count >= 2**64 or not count and eof or len(prefix) != min(count, 4096)
            or int(match[3]) != int(count > 4096) or base64.b64encode(prefix).decode() != encoded):
        raise ValueError("编译输出长度、超限位或原文不符")
    return count, prefix, eof


def tree_diagnostic(raw, empty):
    if not raw.endswith(b"\n") or b"\r" in raw or len(raw) > 16384:
        raise ValueError("编译诊断缺失、截断或超量")
    lines = raw[:-1].decode("ascii").split("\n")
    streams = [line for line in lines if line.startswith(("stdout ", "stderr "))]
    if len(streams) != (0 if empty else 2):
        raise ValueError("编译输出缺失或重复")
    totals = [tree_output(line, name) for line, name in zip(streams, ("stdout", "stderr"))]
    if len(raw) - sum(4 * ((len(data) + 2) // 3) for _, data, _ in totals) > 5456:
        raise ValueError("诊断非原文字段超量")
    if (any(n or not eof for n, _, eof in totals) or any(line.startswith("fault ") for line in lines)
            or not empty and sum(line.startswith("wait ") for line in lines) != 1):
        raise ValueError("编译、输出或收尾存在异常")
    return lines


def tree_line(path, index, end):
    # 在同一文件上先注册再读取，防止丢失已到达的通知。
    with path.open("rb") as stream, closing(select.kqueue()) as changes:
        event = select.kevent(stream.fileno(), filter=select.KQ_FILTER_VNODE,
                              flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR, fflags=select.KQ_NOTE_WRITE)
        changes.control([event], 0, 0)
        data = b""
        while True:
            data += stream.read(16385 - len(data))
            time_left(end)
            if len(data) > 16384:
                raise ValueError("独立诊断超量")
            if any(s.startswith(b"fault ") for s in data.split(b"\n")):
                raise ValueError("编译树原记录已报错")
            if data.count(b"\n") > index:
                return data.split(b"\n")[index].decode("ascii")
            if not changes.control(None, 1, time_left(end)):
                raise TimeoutError("未取得独立诊断")


def tree_proc(data, actors, init=None):
    rows = data.splitlines()
    end = next(i for i, line in enumerate(rows) if b"(" in line)
    current = rows[end].split()
    ids = [1, *(a[0] for a in actors)]
    stats = [line.split() for line in rows[end + 1:end + 1 + len(ids)]]
    if (current[1] != b"(cat)" or int(current[0]) in ids
            or sorted(map(int, rows[:end])) != sorted([*ids, int(current[0])])
            or [row.split()[1:] for row in rows if row.startswith(b"Uid:")] != [[b"65534"] * 4] * len(ids)
            or len(stats) != len(ids) or stats[0][1] != b"(docker-init)" or int(stats[0][3]) != 0):
        raise ValueError("进程清点或所属用户异常")
    for pid, row in zip(ids, stats):
        if int(row[0]) != pid or row[2] in (b"Z", b"X", b"x") or len(row) < 22:
            raise ValueError("进程退出、复用或僵尸")
    if [tuple(int(row[i]) for i in (0, 3, 4, 21)) for row in stats[1:]] != [a[:4] for a in actors]:
        raise ValueError("父进程、组或启动刻度发生变化")
    identity = stats[0][4], stats[0][21]
    if init and identity != init:
        raise ValueError("init 被替换")
    return identity


def tree_memory(line, stage):
    fields = line.split(" ")
    if len(fields) != 8 or fields[:2] != ["memory", stage] or not line.isascii():
        raise ValueError("编译树内存记录错位")
    _, _, cap, current, peak, kib, encoded, total = fields
    if (any(not re.fullmatch(r"[1-9][0-9]{0,15}", n) for n in (kib, total))
            or any(not re.fullmatch(r"[1-9][0-9]{0,19}", n) for n in (cap, current, peak))
            or not 0 < len(encoded) <= 684):
        raise ValueError("编译树内存数值或长度异常")
    events = completion_bytes(encoded, 512)
    if not re.fullmatch(rb"(?:[a-zA-Z0-9_]+ (?:0|[1-9][0-9]*)\n)+", events):
        raise ValueError("编译树内存事件原文异常")
    raw = f"memory {stage} {cap} {current} {peak} {kib} {events.hex()}"
    return memory_record(raw, stage) + f"MemTotal: {total} kB\n".encode()


def tree_exit_records(scenario, observation, link, diagnostic, independent, *, before_read=False):
    """按实际收尾次序重读两路原件。取工件时 D/R 尚未发出，不能等退出采样。"""
    empty = scenario in TREE_EMPTY
    normal = scenario == "tree_normal"
    if (scenario not in TREE_CASES or before_read and not normal or empty != (link is None)
            or not 0 < len(independent) <= 16384 or not independent.endswith(b"\n")):
        raise ValueError("编译树场景或观察记录不符")
    actors, _ = tree_identity(observation, link)
    _, witness, owner, marker = observation.split()
    lines = tree_diagnostic(diagnostic, empty)
    seen = independent[:-1].decode("ascii").split("\n")
    expected = [observation] if empty else [observation, link]
    xy = "-" if empty else "[23]{2}"
    if (seen[:-1] != expected or not re.fullmatch(f"clear {owner} {marker} {xy}", seen[-1])
            or len(lines) != (6 if empty else 13 if normal else 14) + (0 if before_read else 2)
            or lines[0] != f"owner {actors[0][0]} {marker}" or lines[2] != f"bound {witness}"):
        raise ValueError("观察原件、标记或看护身份不符")
    end = len(lines) if before_read else len(lines) - 2
    if not re.fullmatch(f"s[23] {actors[1][0]}", lines[end - 1]):
        raise ValueError("缺少原观察者退出读数")
    samples = [("ready", lines[1])]
    times = None
    if empty:
        target = {"tree_queued": ["revoked A", "empty 3"], "tree_late": ["expired C", "empty 4"],
                  "tree_replay": ["replay C", "empty 4"]}[scenario]
        if lines[3:5] != target:
            raise ValueError("未证实零创建或拒绝位置错误")
    else:
        pid, ld = actors[2][0], actors[3][0]
        if lines[3] != f"spawn {pid}" or lines[5] != link or not normal and lines[7] != "input_closed T":
            raise ValueError("未命中原在场屏障或 T 断流")
        samples.extend([("bound", lines[4]), ("link", lines[6])])
        release, out, err, wait, gone = lines[end - 6:end - 1]
        if (out != "stdout 0  eof" or err != "stderr 0  eof"
                or not re.fullmatch(f"released {pid} [1-9][0-9]{{0,10}}", release)
                or not re.fullmatch(f"wait {pid} 0 [1-9][0-9]{{0,10}}", wait)
                or not re.fullmatch(f"g[23][23] {pid} {ld}", gone)):
            raise ValueError("原 wait、输出、EOF 或原进程去向异常")
        start, elapsed = int(release.split()[-1]), int(wait.split()[-1])
        if not 0 < start <= elapsed < 12 * SECOND:
            raise ValueError("编译或排空超期")
        times = (start, elapsed - start)
    if not before_read:
        if lines[-1] != ("end ok" if normal else "end rejected"):
            raise ValueError("看护退出阶段不符")
        samples.append(("exit", lines[-2]))
    return seen[-1], dict(samples), times


def verify_tree_samples(samples, *, normal=False):
    # 原帧只证明这几个采样点。持续压力仍由宿主结合夹查和实际时钟判断。
    prior = total = None
    point = LinuxPressure()
    for stage, sample in samples.items():
        raw = tree_memory(sample, stage)
        if total is None:
            total = int(sample.split(" ")[-1]) * 1024
        # 就绪后、正常 R 前另有宿主实读。B 与链接之间没有其他采样点。
        if stage == "bound":
            point = LinuxPressure()
        point.vm_total = total
        row = point.record(TREE, OFFLINE_BUDGETS[TREE][0], raw, final=stage == "exit")
        if normal and stage == "link":
            point.check(work=True)
        if prior and (row["peak"] < prior["peak"] or row["events"].keys() != prior["events"].keys()):
            raise ValueError("编译树内存峰值回退或事件项变化")
        prior = row


def verify_recovery(actual, received):
    """早报、缺项或错绑均不能替代原始记录。仅用已实读的字段核对。"""
    if actual.get("kind") == TREE:
        return tree_recovery(actual, received)
    if "observer" in actual or "link" in actual or "kind" in actual:
        raise ValueError("拒绝以其他用途核对进程树")
    if actual.get("live"):
        if (actual["waited"] is False and actual["reaped"] is False and received.get("reaped") is True
                and received == dict(actual, reaped=True)):
            return "still_live"
        raise ValueError("原样本尚未退出")
    for field, reason in (("stdout_eof", "no_stdout_eof"), ("stderr_eof", "no_stderr_eof"),
                          ("wait", "missing_wait"), ("trace", "trace_cut"), ("client", "client_pid"),
                          ("gone", "false_reap"), ("events", "memory_conflict"), ("state", "state_conflict")):
        if field not in received or received[field] != actual[field]:
            return reason
    if received != actual:
        raise ValueError("收尾证据包含非预期变化")
    return "complete"


def tree_payload(payload):
    # 只接受发送端同一份 JSON 字节。重复键、额外元素和非规范编码均不能往返。
    pair = json.loads(payload)
    if json.dumps(pair, allow_nan=False).encode() != payload:
        raise ValueError("编译树接收记录编码或字段重复")
    return pair


def receive_recovery(*, tree=False):
    payload = sys.stdin.buffer.read(32769)
    if len(payload) > 32768:
        raise ValueError("接收输入超量")
    if tree:
        actual, received = tree_payload(payload)
        reason = tree_recovery(actual, received)
    else:
        actual, received = json.loads(payload)
        if actual.get("kind") == TREE or received.get("kind") == TREE:
            raise ValueError("编译树须独立核对两份原文")
        reason = verify_recovery(actual, received)
    print(reason, flush=True)
    return 0 if reason == "complete" else 125


def challenge_early_recovery(probe, child):
    """只在首次未确认心跳时注入早报。原样本随后仍须正常回收。"""
    if probe.scenario != "still_live" or child != probe.owned[1][0] or probe.early_receiver is not None:
        raise ValueError("早报重复或与原样本不符")
    live = dict(live=True, waited=False, reaped=False, child=child)
    probe.early_receiver = check_recovery_receipt(probe, "early", live, dict(live, reaped=True), "still_live")


def challenge_recovery(probe, actual):
    scenario = probe.scenario
    received = actual.copy()
    if scenario == "still_live":
        # 同一原样本必须先拒绝早报，再接受完备原件。收尾时禁止二次注入。
        early, reported = json.loads((probe.evidence / "early").read_bytes())
        receipt = json.loads((probe.evidence / "early.exit").read_bytes())
        if (probe.early_receiver is None or receipt != [probe.early_receiver, 125, "still_live\n", ""]
                or early != dict(live=True, waited=False, reaped=False, child=actual["gone"])
                or verify_recovery(early, reported) != "still_live"):
            raise ValueError("早报拒绝与最终回收不匹配")
    elif scenario in ("no_stdout_eof", "no_stderr_eof", "missing_wait"):
        del received[{"no_stdout_eof": "stdout_eof", "no_stderr_eof": "stderr_eof", "missing_wait": "wait"}[scenario]]
    elif scenario == "trace_cut":
        received["trace"] = actual["trace"][:-3]
    elif scenario == "client_pid":
        if probe.witness.poll() is not None:
            raise ValueError("替换身份已经退出")
        received["client"] = probe.witness.pid
    elif scenario == "false_reap":
        received["gone"] = probe.owned[0][0]
    elif scenario == "memory_conflict":
        received["events"] = dict(actual["events"], max=1)
    elif scenario == "state_conflict":
        received["state"] = "running"
    expected = scenario if scenario in RESULT_CASES else "complete"
    check_recovery_receipt(probe, "result", actual, received, expected)


def check_recovery_receipt(probe, stage, actual, received, expected):
    payload = json.dumps([actual, received]).encode()
    if len(payload) > 32768:
        raise ValueError("结果记录越界")
    original = probe.evidence / stage
    with original.open("xb") as record:
        record.write(payload)
    args = "tree=True" if actual.get("kind") == TREE else ""
    command = ("import sys;sys.path.insert(0,'scripts');from _backend_checks import receive_recovery;"
               f"sys.exit(receive_recovery({args}))")
    with subprocess.Popen([sys.executable, "-I", "-B", "-c", command], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, cwd=ROOT, env=probe.env) as process:
        out, err = process.communicate(payload, timeout=min(2, time_left(probe.frame_end or probe.deadline)))
        with original.with_suffix(".exit").open("x") as receipt:
            json.dump([process.pid, process.returncode, out.decode(), err.decode()], receipt)
        if err or out != (expected + "\n").encode() or process.returncode != (0 if expected == "complete" else 125):
            raise ValueError("收尾拒绝的原因或退出码不符合预登记")
        if args and (tree_original(original, 32768)[0] != payload
                     or tree_original(original.with_suffix(".exit"), 1024)[0]
                     != json.dumps([process.pid, process.returncode, out.decode(), err.decode()]).encode()):
            raise ValueError("接收请求或回执已变化")
        return process.pid


class RelayBlocked(TimeoutError):
    pass


def relay_frame(frame, deadline, block, trace, revoke):
    """每方向仅一条在途记录。注入只改变同一收发路径的就绪条件。"""
    read, write = os.pipe()
    with os.fdopen(read, "rb", buffering=0) as source, os.fdopen(write, "wb", buffering=0) as target:
        os.set_blocking(write, False)
        if block == "write_block":
            count = 0
            try:
                while count <= MIB:
                    count += os.write(write, bytes(4096))
            except BlockingIOError:
                pass
            if not 0 < count <= MIB:
                raise ValueError("转交管道容量异常")
            try:
                os.write(write, frame)
            except BlockingIOError:
                trace("backpressure", str(count).encode())
            else:
                raise ValueError("未命中真实写背压")
        elif block == "read_block":
            if os.write(write, frame[:1]) != 1:
                raise ValueError("分片未写入")
            trace("partial", frame[:1])
        try:
            if block != "read_block":
                stop_io(target, deadline, frame)
            result = stop_io(source, deadline)
        except TimeoutError:
            if block not in ("write_block", "read_block") or monitor_ns() < deadline:
                raise
            revoke()
            trace("expired", block.encode())
            if block == "write_block":
                if source.read(count) != bytes(count):
                    raise ValueError("占位字节未完全隔离")
            trace("discard", frame[1:] if block == "read_block" else frame)
            raise RelayBlocked(block)
        if block or result != frame:
            raise ValueError("控制帧转交错误或未命中阻塞")
        return result


def watch_diagnostics(probe, raw, code, client, info):
    if len(raw) > 16384 or not raw.endswith(b"\n"):
        raise ValueError("看护证据超量或截断")
    rows = raw.decode("ascii").splitlines()
    end = "end ok" if code == 0 else "end rejected"
    if len(rows) < 3 or rows[-1] != end or rows[0] != probe.ready:
        raise ValueError("看护起止记录缺失")
    memory = probe.monitor.pressure.record(probe.cid, probe.limit, memory_record(rows[-2], "exit"), final=True)
    middle = rows[1:-2]
    if probe.scenario in NO_CHILD:
        if middle != (["expired P"] if probe.scenario == "late" else []) or probe.sample_seen:
            raise ValueError("预期未创建但存在样本或额外证据")
        return
    pid = probe.owned[1][0]
    if not probe.sample_seen or middle[:1] != [f"spawn {pid}"]:
        raise ValueError("原样本创建未核实")
    lines = middle[1:]
    if probe.scenario == "silence":
        if lines.pop(0) != "expired T":
            raise ValueError("看护静默截止未命中")
    elif probe.scenario in ("half_close", "disconnected", "supervisor_exit", "output", "sample_loss",
                           "frontend", "timeout", "pressure", "log_loss", "still_live"):
        if lines.pop(0) != "input_closed T":
            raise ValueError("未观察到原看护输入断开")
    elif probe.scenario in ("read_block", "write_block"):
        if lines.pop(0) not in ("expired T", "input_closed T"):
            raise ValueError("阻塞未导致原看护停派")
    if lines != [f"stdin_closed {pid}", f"wait {pid} 0", "stdout 13 73616d706c652072656164790a eof",
                 "stderr 11 73616d706c6520656f660a eof", f"gone {pid}"]:
        raise ValueError("样本两路原文、关闭、EOF 或原句柄回收不符")
    challenge_recovery(probe, dict(stdout_eof=True, stderr_eof=True, wait=[pid, 0], gone=pid, client=client,
                                   events=memory["events"], state=info["State"]["Status"], trace=raw.decode()))



# 启动登记由获准的外层独占创建。入口只消费，不签发、不清理、不改用其他目录。
READINESS_ROOT = Path("/private/tmp") / f"oa33-memory-readiness-{os.geteuid()}"


TREE_PLAN = "f9ad3e11539d253cfc264ef8694d6c02c300615ac2906c509b147166665ae3f3"
TREE_ROOT = Path("/private/tmp") / f"oa33-compile-tree-{os.geteuid()}-{TREE_PLAN}"
TREE_RUN_ROOT = Path("/private/tmp") / f"oa33-tree-run-{os.geteuid()}-{TREE_PLAN}"
TREE_SESSION = "01a268a2-56a1-7e42-96fa-5884ebc2312c"
# 仅本次已批修复，旧调用和未决对象均不得由换目录消除。
TREE_SPENT = {
    "2f6cac72f66647078d60b341e7b6279b", "af0eda84393d4f8da67df38d33e24a4c",
    "4b5024120e2e4728958d6c1e6ebcd4f9", "45f457194a6543edbb5cbc7bb0fe95fb",
}
TREE_PENDING = {
    "120885c1de6fff542099b530cd8efebd50021e9b7cf45e6973936bf7024e4c09":
        "/oa-compile-tree-02e29b84cb5646189bc8ac49d2914d4b",
    "c8ca8199b72db6c55b9322dfd26b08cec3c00021a3a8828c82c560ac166c6b17":
        "/oa-compile-tree-5efe118fab0042cd92ff8cd1e32cd3bf",
}


def tree_json(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False) + "\n").encode()


def tree_directory(path):
    st = path.lstat()
    if (st.st_mode != stat.S_IFDIR | 0o700 or st.st_uid != os.geteuid()
            or path.resolve(strict=True) != path):
        raise ValueError("编译树登记目录身份不符")
    return st.st_dev, st.st_ino


def tree_original(path, limit):
    def identity(st):
        if (st.st_mode != stat.S_IFREG | 0o600 or st.st_uid != os.geteuid()
                or st.st_nlink != 1 or not 0 < st.st_size <= limit):
            raise ValueError("编译树原件类型、权限或大小不符")
        return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns

    before = identity(path.lstat())
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as stream:
        if identity(os.fstat(stream.fileno())) != before:
            raise ValueError("编译树原件打开时被替换")
        data = stream.read(limit + 1)
        if (len(data) != before[2] or identity(os.fstat(stream.fileno())) != before
                or identity(path.lstat()) != before):
            raise ValueError("编译树原件读取期间发生变化")
    return data, (*before, hashlib.sha256(data).hexdigest())


def tree_precheck(record, registration, originals):
    """只复核外层已封存的原始字节。授权消息来源和时间顺序由外层独立核准。"""
    pre = originals["precheck"]
    source = originals["source"]
    check = {k: record[k] for k in ("prior", "pids")}
    previous = pre["previous"]
    prior = record["prior"]
    binding = {k: v for k, v in record.items() if k not in
               ("authorization", "authorization_text", "batch", "prior", "pids", "databases")}
    if (set(pre) != {"check", "previous", "clock", "pressure", "disk", "socket", "dbsha", "source", "locks"}
            or set(source) != {"binding", "check", "expected", "files", "guard", "head", "previous"}
            or tree_json(source["binding"]) != tree_json(binding)
            or tree_json(source["expected"]) != tree_json(registration["expected"])
            or not re.fullmatch("[0-9a-f]{64}", source["guard"]) or source["guard"] != registration["guard_source"]
            or type(source["files"]) is not int or source["files"] <= 0 or not re.fullmatch("[a-f0-9]{40}", source["head"])
            or pre["source"] != record["source"] or pre["dbsha"] != record["databases"]
            or tree_json(source["previous"]) != tree_json(previous) or sorted(previous) != prior
            or not TREE_PENDING.keys() <= set(prior)
            or any(tree_json(obj["check"]) != tree_json(check) for obj in (source, pre))
            or any(type(v) is not int or v <= 0 for v in
                   [pre["clock"], registration["clock"], pre["pressure"], pre["disk"], *pre["socket"]])
            or not pre["clock"] < registration["clock"] <= monitor_ns()
            or len(pre["socket"]) != 2 or pre["pressure"] not in (1, 2) or pre["disk"] <= OFFLINE_BUDGETS[TREE][1]):
        raise ValueError("来源、旧现场核对或授权次序不符")
    locks = pre["locks"]
    if (len(locks) != 2 or [row[-1] for row in locks] != list(map(str, STOP_LOCKS))
            or any(len(row) != 5 or any(type(v) is not int or v <= 0 for v in row[:4]) for row in locks)
            or locks[0][0] != locks[1][0] or locks[0][1] == locks[1][1] or locks[0][2:4] == locks[1][2:4]):
        raise ValueError("旧现场双锁记录不完整")

    def observed(key, command):
        begin, end, args, code, data, err = originals[key]
        if (type(code) is not int or code or err != "" or args != command or not data.endswith("\n")
                or type(begin) is not int or type(end) is not int or not 0 < begin <= end <= pre["clock"]
                or end - begin >= 2 * SECOND):
            raise ValueError("旧现场原始观察不完整")
        return data

    endpoint = observed("context", ["context", "inspect", "desktop-linux", "--format", "{{.Endpoints.docker.Host}}"])
    inventory = observed("inventory", ["ps", "--all", "--no-trunc", "--filter", "label=onlyalpha.verify.batch",
                                       "--format", "{{.ID}} {{.State}}"])
    inspect = ["inspect", "--type", "container", "--format"]
    states = observed("states", [*inspect, "{{.Id}} {{.Name}} {{.State.Status}} {{.State.Pid}} {{.State.ExitCode}} "
                                 "{{.State.OOMKilled}} {{.RestartCount}} {{.State.StartedAt}} {{.State.FinishedAt}}", *prior])
    db = observed("databases", [*inspect, "{{.Name}} {{.Id}} {{.State.Status}} {{.State.Health.Status}} "
                                "{{.State.StartedAt}} {{.RestartCount}}", *DB_NAMES]).encode()
    database_rows(db)
    if (endpoint != f"unix://{Path.home()}/.docker/run/docker.sock\n"
            or sorted(inventory.splitlines()) != [f"{cid} exited" for cid in prior]
            or hashlib.sha256(db).hexdigest() != pre["dbsha"] or len(states.splitlines()) != len(prior)):
        raise ValueError("历史对象、端点或双库原件不一致")
    for cid, line in zip(prior, states.splitlines()):
        row = previous[cid]
        ids = row.get("ids", [])
        if (set(row) - {"name", "code", "started", "finished", "proof", "path", "ids"}
                or type(row["code"]) is not int or row["code"] not in (0, 125)
                or cid in TREE_PENDING and row["name"] != TREE_PENDING[cid]
                or cid not in TREE_PENDING and row["name"] in TREE_PENDING.values()
                or not re.fullmatch(r"/oa-[a-z-]+-[0-9a-f]{32}", row["name"])
                or not re.fullmatch("[a-f0-9]{64}", row["proof"]) or not Path(row["path"]).is_absolute()
                or any(type(pid) is not int or pid not in check["pids"] for pid in ids)
                or engine_time(row["started"]) > engine_time(row["finished"])
                or line != f"{cid} {row['name']} exited 0 {row['code']} false 0 {row['started']} {row['finished']}"):
            raise ValueError("历史对象未按原身份安全退出")


def tree_anchor(evidence, source, *, consumed=True):
    directories = [TREE_RUN_ROOT, TREE_ROOT, TREE_ROOT / "consumed", evidence]
    identities = [tree_directory(path) for path in directories]
    request = TREE_ROOT / "manual.request"
    if (set(TREE_ROOT.iterdir()) != {request, TREE_ROOT / "consumed"}
            or list((TREE_ROOT / "consumed").iterdir()) != [evidence]):
        raise ValueError("本批登记不独占")
    raw, manual = tree_original(request, 16384)
    record = readiness_request(raw, source, TREE)
    if evidence != TREE_ROOT / "consumed" / record["batch"]:
        raise ValueError("本批目录不匹配")
    signatures = [identities, manual]
    originals = {}
    for key in ("source", "context", "inventory", "states", "databases", "precheck", "registration"):
        data, fingerprint = tree_original(TREE_RUN_ROOT / (key + ".json"), 131072)
        obj = json.loads(data)
        if tree_json(obj) != data:
            raise ValueError("原件字段重复或编码不规范")
        originals[key] = obj
        signatures.append(fingerprint)
    reg = originals["registration"]
    expected = []
    for index, name in enumerate(TREE_CASES, 1):
        code = 0 if index == 1 else 125
        expected.append(dict(index=index, case=name, reason=name if code else "closed", watch_exit=code,
                             trees=int(name not in TREE_EMPTY), observer_exit=0, arbiter_exit=code))
    actual = dict(authorization=record["authorization"], owner=record["authorization_text"], session=TREE_SESSION,
                  batch=record["batch"], source=source, plan=TREE_PLAN, guard_source=originals["source"]["guard"],
                  clock=reg["clock"], directory=str(evidence), request_sha256=manual[-1], expected=expected,
                  precheck=hashlib.sha256(tree_json(originals["precheck"])).hexdigest(),
                  bootstrap_mib=640, tree_mib=640, pairs=18, final=125,
                  receivers=["tree_live", "tree_wait", "tree_stdout_eof", "tree_stderr_eof", "tree_identity", "complete"])
    if tree_json(reg) != tree_json(actual):
        raise ValueError("授权、请求、批次或安全核对与外层登记不符")
    tree_precheck(record, reg, originals)
    if consumed:
        copy, stamp = tree_original(evidence / "request", 16384)
        if copy != raw:
            raise ValueError("消费原件发生变化")
        signatures.append(stamp)
    if identities != [tree_directory(path) for path in directories]:
        raise ValueError("登记目录被替换")
    return record, hashlib.sha256(tree_json(signatures)).hexdigest()


def readiness_binding(source, purpose=READINESS):
    plan = ROOT / "docs/superpowers/plans/2026-12-12-backend-stage-3-3-worker.md"
    checks = plan.with_suffix(".checks.json")
    subject = dict(text=plan.read_text(), checks=json.loads(checks.read_bytes()))
    attachments = set()
    for line in subject["text"].splitlines():
        if line.startswith("[") and "SHA-256" in line and ".md" in line:
            name = line.split("](", 1)[1].split(")", 1)[0].split("#", 1)[0]
            if (not re.fullmatch(plan.stem + r"-[a-z-]+\.md", name)
                    or file_sha256(plan.parent / name) not in re.findall("[a-f0-9]{64}", line)):
                raise ValueError("就绪登记的计划附件不符")
            attachments.add(name)
    if len(attachments) != 7:
        raise ValueError("就绪登记的计划附件缺失")
    digest = hashlib.sha256(json.dumps(subject, sort_keys=True, ensure_ascii=False).encode()).hexdigest()
    if purpose == TREE:
        if digest != TREE_PLAN:
            raise ValueError("编译进程树计划未核准")
        return dict(purpose=TREE, argv=["python3", "scripts/issue_tests.py", *TREE_ARGS],
                    root=str(ROOT), source=source, plan=digest, checks=file_sha256(checks),
                    image=LINUX_IMAGE, toolchain=LINUX_TOOLCHAIN, scenarios=list(TREE_CASES),
                    command=TREE_COMMAND, tools=OfflineProbe.bootstrap_paths(file_sha256(ROOT / WATCH_SOURCE)),
                    compose=file_sha256(ROOT / "deploy/docker-compose.verify.yml"))
    if purpose != READINESS:
        raise ValueError("未登记的用途")
    return dict(purpose=READINESS, argv=["python3", "scripts/issue_tests.py", *READINESS_ARGS],
                root=str(ROOT), source=source, plan=digest, checks=file_sha256(checks),
                image=LINUX_IMAGE, toolchain=LINUX_TOOLCHAIN, watch=file_sha256(ROOT / WATCH_SOURCE),
                compose=file_sha256(ROOT / "deploy/docker-compose.verify.yml"))


def readiness_request(raw, source, purpose=READINESS):
    record = json.loads(raw)
    binding = readiness_binding(source, purpose)
    fields = {"authorization", "batch", "prior", "pids", "databases"}
    if purpose == TREE:
        fields.add("authorization_text")
        approval = record.get("authorization_text") if isinstance(record, dict) else None
        if (not isinstance(approval, str) or not approval.strip() or len(approval.encode()) > 2048
                or re.match(r"approve\s+plan\b", approval.strip(), re.I)
                or re.fullmatch(r"(?:批准|同意|确认)(?:该|此|上述|本)?(?:方案|计划)"
                                r"(?:\s*[a-f0-9]{64})?[。.!！]?", approval.strip(), re.I)
                or re.fullmatch(r"(?:批准|同意|确认)\s*(?:方案|计划)?\s*[a-f0-9]{64}", approval.strip(), re.I)
                or "\x00" in approval or not re.fullmatch("[a-f0-9]{64}", source)):
            raise ValueError("缺少本批单次实测授权原文")
    if (not isinstance(record, dict) or set(record) != binding.keys() | fields
            or any(record[key] != value for key, value in binding.items())
            or raw != (json.dumps(record, sort_keys=True, ensure_ascii=False) + "\n").encode()):
        raise ValueError("就绪登记的参数、用途或来源不符")
    auth, batch = record["authorization"], record["batch"]
    if (auth == batch or any(not isinstance(v, str) or UUID(v, version=4).hex != v for v in (auth, batch))
            or purpose == TREE and {auth, batch} & TREE_SPENT):
        raise ValueError("缺少独立授权或新批次")
    prior, pids = record["prior"], record["pids"]
    if (not isinstance(prior, list) or not isinstance(pids, list)
            or not prior or not pids or prior != sorted(set(prior)) or pids != sorted(set(pids))
            or any(type(p) is not int or p <= 1 for p in pids)
            or any(not re.fullmatch("[0-9a-f]{64}", v) for v in [*prior, record["databases"]])):
        raise ValueError("缺少原验证对象、宿主进程或双库绑定")
    return record


def consume_readiness_request(purpose=READINESS):
    root = TREE_ROOT if purpose == TREE else READINESS_ROOT
    info = root.lstat()
    if (root.resolve(strict=True) != root or info.st_uid != os.geteuid()
            or info.st_mode != stat.S_IFDIR | 0o700):
        raise ValueError("就绪登记目录不可信")
    consumed = root / "consumed"
    consumed.mkdir(mode=0o700)
    request = root / "manual.request"
    if set(root.iterdir()) != {request, consumed}:
        raise ValueError("就绪登记目录中缺少原件或存在额外输入")
    with os.fdopen(os.open(request, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        st = os.fstat(stream.fileno())
        if (st.st_mode != stat.S_IFREG | 0o600 or st.st_uid != os.geteuid()
                or st.st_nlink != 1 or not 0 < st.st_size <= 16384):
            raise ValueError("就绪登记原件权限或长度不符")
        raw = stream.read(16385)
    if len(raw) != st.st_size or Path.cwd() != ROOT or sys.argv[0] != "scripts/issue_tests.py":
        raise ValueError("就绪登记或入口不符")
    source = verification_source_sha256(ROOT)
    record = readiness_request(raw, source, purpose)
    evidence = consumed / record["batch"]
    evidence.mkdir(mode=0o700)
    if purpose == TREE:
        if tree_directory(root) != (info.st_dev, info.st_ino):
            raise ValueError("独占消费期间登记目录被替换")
        original, before = tree_anchor(evidence, source, consumed=False)
        if original != record or tree_original(request, 16384)[1][:5] != (
                st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns):
            raise ValueError("消费前原件被替换")
        with os.fdopen(os.open(evidence / "request", os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600),
                       "wb") as copy:
            copy.write(raw)
        _, anchor = tree_anchor(evidence, source)
        if tree_anchor(evidence, source, consumed=False)[1] != before:
            raise ValueError("消费期间登记被替换")
        return evidence, source, anchor
    (evidence / "request").write_bytes(raw)
    return evidence, source, hashlib.sha256(raw).hexdigest()


def check_previous_probes(record, prior):
    ids = sorted(row.split()[0].decode() for row in prior.splitlines())
    if ids != record["prior"]:
        raise ValueError("就绪检查的历史对象名单不符")
    rows = inspect_output(["/bin/ps", "-axo", "pid=,pgid="], timeout=2).splitlines()
    processes = [tuple(map(int, row.split())) for row in rows]
    if (not processes or any(len(row) != 2 for row in processes)
            or set(record["pids"]).intersection(pid for row in processes for pid in row)):
        raise ValueError("无法排除历史宿主进程或进程组仍在使用")


class OfflineProbe:
    """无凭据的固定用途，不接受任意命令。"""

    def __init__(self, evidence, digest, purpose, *, parent=None, scenario=None):
        self.evidence = evidence
        self.source = (parent or evidence) / "source"
        self.batch = evidence.name if purpose in (READINESS, TREE) and scenario is None else uuid4().hex
        self.purpose = purpose
        self.profile = "bootstrap" if purpose in (READINESS, TREE) and scenario is None else purpose
        self.scenario = scenario
        self.deadline = 2**63 - 1
        self.frame_end = None
        self.early_receiver = None
        self.reclaim = self.observer = None
        self.monitor = (DatabaseMonitor(readiness=purpose == READINESS, tree=purpose == TREE)
                        if self.profile == "bootstrap" else None)
        self.name = "oa-" + purpose + "-" + self.batch
        binding = None
        if purpose == "channel":
            binding = stop_binding(self.batch, digest, file_sha256(parent / "stop-watch"), scenario)
        if self.profile == TREE:
            if scenario not in TREE_CASES or evidence != parent / scenario:
                raise ValueError("未登记的编译进程树场景")
            identity = [TREE, parent.name, self.batch, digest, file_sha256(parent / "stop-watch"),
                        scenario, TREE_COMMAND, file_sha256(parent / "request")]
            binding = hashlib.sha256(json.dumps(identity).encode()).hexdigest()
        self.service = metadata_service(self.batch, self.source, digest, self.profile, binding=binding)
        self.limit = int(self.service["mem_limit"])
        offline_budget(purpose, scenario, self.service, self.limit)
        self.env = {"HOME": str(Path.home()), "PATH": "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"}
        self.index = 0
        self.index_lock = threading.Lock()
        self.docker = ["/usr/local/bin/docker", "--context", "desktop-linux"]
        self.cid = None

    def supervised_action(self, action, *args):
        # 主线程和异步屏障任一方失败，另一方只能完成原句柄的收尾。
        try:
            return action(*args)
        except BaseException as error:
            self.monitor.pressure.stop(f"监督动作中断 {type(error).__name__}")
            raise

    def check_dispatch(self, *, work=False):
        if self.monitor:
            if self.monitor.failed:
                self.monitor.pressure.stop("双库采样未完成或已失败")
            if getattr(self, "revoked", False):
                self.monitor.pressure.stop("已撤权，禁止新增操作")
            if monitor_ns() >= min(self.deadline, self.frame_end or self.deadline):
                self.monitor.pressure.stop("已超过原截止时间")
            self.monitor.pressure.check(work=work)
            if work and self.purpose == TREE:
                self.supervised_action(self.check_tree_anchor)
                if monitor_ns() >= min(self.deadline, self.frame_end or self.deadline):
                    self.monitor.pressure.stop("登记复核超过原截止时间")
                self.monitor.pressure.check(work=True)

    def check_tree_anchor(self):
        record, anchor = tree_anchor(self.source.parent, self.registration["source"])
        if anchor != self.tree_seal or record != self.registration:
            raise ValueError("编译树派发前登记原件变化")

    def control_step(self, action, deadline):
        work = action in (b"P", b"A", b"C")
        self.check_dispatch(work=work)
        self.supervised_action(self.control.ask, "dispatch" if action == b"P" else "beat", deadline)
        self.check_dispatch(work=work)

    def permit_frame(self, data):
        self.supervised_action(self.control.check)
        self.check_dispatch(work=data[5:6] in (b"P", b"A", b"C", b"D"))

    def check_command(self, args):
        if args[0] in ("create", "start", "exec", "inspect"):
            offline_budget(self.purpose, self.scenario, self.service, self.limit)
        if args[0] in ("create", "start", "exec") and self.monitor:
            work = args[0] != "exec" or args[2].endswith("/rustc")
            self.check_dispatch(work=work)
            if self.purpose == TREE and not work:
                self.supervised_action(self.check_tree_anchor)
            self.supervised_action(self.control.check)
            self.check_dispatch(work=work)

    def request(self, *args):
        self.check_command(args)
        with self.index_lock:
            self.index += 1
            base = self.evidence / f"{self.index:02}"
        command = [*self.docker, *args]
        base.with_suffix(".argv").write_text(json.dumps([monitor_ns(), command]) + "\n")
        return base, command

    def check_readiness(self, observer=None):
        self.monitor.pressure.check()
        time_left(self.deadline)
        if select.select([self.cases.parent], [], [], 0)[0]:
            raise ValueError("就绪检查的外层监督连接异常")
        if self.cases.port is not None:
            self.control.check()
            if self.monitor.failed and observer is None:
                observer = self.observer
                if observer is None or self.attached.poll() is not None:
                    raise ValueError("采样时原客户端或观察者失联")
        if observer is not None and (any(p.poll() is not None for p in (self.front, self.witness, observer))
                                     or select.select([self.observe], [], [], 0)[0]):
            raise ValueError("就绪检查前端、旁观者或独立观察失联")

    def verify_observation(self, rows):
        client, arbiter = self.attached.pid, self.cases.pid
        if (len(rows) != 9 or [row[1] for row in rows[:5]]
                != [os.getpid(), arbiter, client, self.front.pid, self.witness.pid]
                or rows[5] != [self.cid, self.service["labels"]["onlyalpha.verify.source"]]
                or sorted(row[1:] for row in rows[6:8]) != [["exit", pid] for pid in sorted((client, arbiter))]
                or rows[-1][1] != [*self.docker, "inspect", "--type", "container", "--format",
                                   "{{.Id}} {{.State.Status}} {{.State.Pid}} {{.State.ExitCode}} "
                                   "{{.State.OOMKilled}} {{.RestartCount}}", self.cid]
                or rows[-1][2:] != [0, f"{self.cid} exited 0 0 false 0\n", "", sorted((client, arbiter))]):
            raise ValueError("就绪检查的独立观察记录缺失或错绑")

    def run(self, *args, data=None, env=None):
        if self.purpose == TREE:
            if args[0] == "exec":
                self.check_dispatch()
                self.control.check()
                if self.attached.poll() is not None or self.observer.poll() is not None:
                    raise ValueError("编译树原客户端或观察者先退")
            if args[0] == "create":
                if getattr(self, "create_requested", False) or self.monitor.failed:
                    raise ValueError("重复创建或监控失效")
                self.create_requested = True
        if self.purpose == READINESS and not self.closing:
            self.check_readiness(self.observer if self.cases.port is not None else None)
            if args[0] == "create":
                if (self.cid is not None or self.monitor.objects or self.monitor.failed
                        or len(self.monitor.pairs) != 1 or self.create_requested):
                    raise ValueError("就绪对象未预检或已创建")
                self.create_requested = True
            if args[0] == "exec":
                if self.attached.poll() is not None or not self.reads or args != self.reads.popleft():
                    raise ValueError("就绪检查原客户端退出或只读操作错序")
        end = min(monitor_ns() + 12 * SECOND, self.frame_end or self.deadline, self.deadline)
        base, command = self.request(*args)
        with base.with_suffix(".stdout").open("xb") as out, base.with_suffix(".stderr").open("xb") as err:
            try:
                self.check_command(args)
                if self.purpose == TREE:
                    time_left(end)
                    if data is not None:
                        raise ValueError("编译进程树子命令禁止标准输入")
                    child = subprocess.Popen(command, cwd=self.evidence, env=env or self.env, stdin=subprocess.DEVNULL,
                                             stdout=out, stderr=err)
                    child.wait(timeout=time_left(end))
                    time_left(end)
                    result = subprocess.CompletedProcess(command, child.returncode)
                else:
                    result = subprocess.run(command, cwd=self.evidence, env=env or self.env, input=data or b"",
                                            stdout=out, stderr=err, timeout=time_left(end))
            except (OSError, subprocess.TimeoutExpired) as error:
                base.with_suffix(".exit").write_text(f"{monitor_ns()} UNKNOWN {type(error).__name__}\n")
                raise
        base.with_suffix(".exit").write_text(f"{monitor_ns()} {result.returncode}\n")
        if result.returncode:
            sys.stderr.buffer.write(base.with_suffix(".stderr").read_bytes())
            result.check_returncode()
        if self.purpose == TREE and base.with_suffix(".stderr").stat().st_size:
            raise ValueError("编译树子命令产生额外输出")
        if self.purpose == READINESS and args[0] == "exec":
            self.check_readiness(self.observer)
            if self.attached.poll() is not None or base.with_suffix(".stderr").stat().st_size:
                raise ValueError("就绪原客户端退出或读取产生额外输出")
        output = base.with_suffix(".stdout").read_bytes()
        time_left(end)
        return output

    def inspect(self, status):
        info, = json.loads(self.run("inspect", "--type", "container", self.cid))
        check_metadata_container(info, self.cid, self.name, self.service, status)
        if self.monitor and status == "exited" and info["State"]["Pid"] != 0:
            raise ValueError("原对象未确认退出")

    def prepare(self):
        offline_budget(self.purpose, self.scenario, self.service, self.limit)
        self.check_dispatch(work=True)
        check_verification_locks()
        endpoint = f"unix://{Path.home()}/.docker/run/docker.sock"
        if (self.run("context", "inspect", "desktop-linux", "--format", "{{.Endpoints.docker.Host}}").decode().strip() != endpoint
                or self.run("version", "--format", "{{.Client.Version}} {{.Server.Version}} {{.Server.Arch}}").strip()
                != b"29.8.0 29.8.0 arm64" or self.run("compose", "version", "--short").strip() != b"5.5.1"):
            raise ValueError("Docker 本地上下文或版本不符")
        image, = json.loads(self.run("image", "inspect", "--platform", "linux/arm64", LINUX_IMAGE))
        if (image["Id"] != LINUX_IMAGE.split("@")[1] or image["Os"] != "linux" or image["Architecture"] != "arm64"
                or image["RootFS"]["Layers"] != [
                    "sha256:3d971ddbca237031066ab6609a11ae2e9e5b109da24d5c5d94d2e584dd94bd54",
                    "sha256:f8fe7c9df9f4cefff6e5cd6402d0b304c5659011aacb68c8c703051dcd288a3e",
                    "sha256:a571809b21a6cbb4e0685d761f3a0c4098d955ea21b3b88001a26b8c887b3b55"]):
            raise ValueError("Linux 构建镜像与已核实内容不符")
        config = self.source / "deploy/docker-compose.verify.yml"
        if file_sha256(config) != "7ed2dadeb4a8702d0f9b8814ddf76621ca2d2628ca3fc67a90cba8130e36e9ff":
            raise ValueError("验证装配文件未经核实")
        env = dict(self.env, OA_BATCH_DIR=str(self.source.parent), OA_FROZEN_SOURCE=str(self.source), OA_BATCH=self.batch,
                   OA_SOURCE_SHA256=self.service["labels"]["onlyalpha.verify.source"])
        if self.purpose == "channel":
            env["OA_STOP_BINDING"] = self.service["environment"]["OA_STOP_BINDING"]
        if self.profile == TREE:
            env["OA_TREE_BINDING"] = self.service["environment"]["OA_TREE_BINDING"]
        project = json.loads(self.run("compose", "--project-directory", str(self.evidence),
                                      "--project-name", self.name, "--env-file", "/dev/null",
                                      "--file", str(config), "--profile", self.service["profiles"][0],
                                      "config", "--format", "json", env=env))
        if project != {"name": self.name, "services": {self.profile: self.service}}:
            raise ValueError("Compose 展开包含额外输入或权限")
        print("验证资源", self.purpose, self.scenario, "内存及含交换上限", self.limit,
              "只读挂载", [v["target"] for v in self.service["volumes"]], file=sys.stderr, flush=True)
        if self.monitor:
            self.monitor.sample(self, "prepare")
        else:
            usage = self.run("stats", "--no-stream", "--format", "{{.Name}} {{.MemUsage}}", *DB_NAMES)
            check_database_usage(usage, self.limit)
            print(usage.decode(), file=sys.stderr, flush=True)
        prior = self.run("ps", "--all", "--no-trunc", "--filter", "label=onlyalpha.verify.batch",
                         "--format", "{{.ID}} {{.State}}")
        if any(not re.fullmatch(rb"[0-9a-f]{64} exited", row) for row in prior.splitlines()):
            raise ValueError("原两库占用或上批容器状态未核实")
        if self.purpose in (READINESS, TREE):
            check_previous_probes(self.registration, prior)
        else:
            print("宿主空闲字节", shutil.disk_usage(self.evidence).free, file=sys.stderr, flush=True)

    def create(self):
        offline_budget(self.purpose, self.scenario, self.service, self.limit)
        self.check_dispatch(work=True)
        # 只提交核对过的字段。直接 create 返回完整 ID，不使用可能重建或启动其他对象的 up。
        if self.monitor:
            self.control.check()
        else:
            check_verification_locks()
        service = self.service
        options = [arg for key, val in service["environment"].items() for arg in ("--env", f"{key}={val}")]
        for key, val in service["labels"].items():
            options.extend(("--label", f"{key}={val}"))
        raw = self.run("create", "--pull", "never", "--name", self.name, "--platform", service["platform"],
                       "--init", "--interactive", "--network", "none", "--restart", "no", "--read-only",
                       "--user", service["user"], "--workdir", "/source", "--cap-drop", "ALL",
                       "--security-opt", service["security_opt"][0], "--pids-limit", "32",
                       "--memory", service["mem_limit"], "--memory-swap", service["memswap_limit"],
                       *(arg for mount in service["tmpfs"] for arg in ("--tmpfs", mount)),
                       *(arg for v in service["volumes"] for arg in
                         ("--mount", f"type=bind,src={v['source']},dst={v['target']},readonly")),
                       *options, "--entrypoint", service["entrypoint"][0], LINUX_IMAGE, *service["command"])
        if not re.fullmatch(rb"[a-f0-9]{64}\n", raw):
            raise ValueError("容器创建结果未知，禁止重复创建")
        self.cid = raw.strip().decode()
        if self.monitor:
            if self.cid in self.monitor.objects or self.purpose in (READINESS, TREE) and self.cid in self.registration["prior"]:
                raise ValueError("样本或引导对象重复")
            self.monitor.objects.add(self.cid)
        print("本批容器", self.purpose, self.cid, file=sys.stderr, flush=True)
        self.inspect("created")

    def memory_reads(self):
        return (("exec", self.cid, "/bin/cat", "/sys/fs/cgroup/memory.stat"),
                ("exec", self.cid, "/bin/cat", "/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory.current",
                 "/sys/fs/cgroup/memory.peak", "/sys/fs/cgroup/memory.events", "/proc/meminfo"))

    def memory(self, *, final=False):
        started = monitor_ns()
        stat_read, sample_read = self.memory_reads()
        if self.monitor and self.monitor.pressure.vm_total is None:
            raise ValueError("内核读数缺少同批 VM 身份")
        if self.purpose == READINESS and len(self.monitor.cgroup) >= 2:
            raise ValueError("就绪检查采样缺少 VM 容量或超次")
        if self.purpose in ("schedule", "bootstrap", "channel", READINESS, TREE):
            reclaim = log_schedule_memory(self.run(*stat_read))
            if self.monitor:
                if self.reclaim is not None and (self.reclaim.keys() != reclaim.keys()
                                                or any(reclaim[k] < v for k, v in self.reclaim.items())):
                    self.monitor.pressure.stop("可见回收计数缺失或回退")
                    self.monitor.pressure.check()
                self.reclaim = reclaim
        before = monitor_ns()
        sample = self.run(*sample_read)
        after = monitor_ns()
        if self.monitor:
            try:
                row = self.monitor.pressure.record(self.cid, self.limit, sample, interval=(before, after), final=final)
                row["reclaim"] = self.reclaim
            finally:
                ended = monitor_ns()
                self.monitor.cgroup.append((started, ended))
                if self.monitor.pressure.stopped:
                    print("Linux 内存采样中断", started, ended, self.cid, file=sys.stderr, flush=True)
            print("Linux 内存", started, ended, json.dumps(row), file=sys.stderr, flush=True)
        else:
            check_linux_memory(sample, self.limit)

    def verify_inputs(self, files):
        self.memory()
        base = "/usr/local/rustup/toolchains/" + LINUX_TOOLCHAIN + "/bin/"
        rustc = self.run("exec", self.cid, base + "rustc", "-vV")
        self.memory()
        cargo = self.run("exec", self.cid, base + "cargo", "--version")
        if (hashlib.sha256(rustc).hexdigest() != "400bbffa76b9d6319991c5e4b0732abe292a45eaea24b5b9dbb9476bb9c54595"
                or cargo != b"cargo 1.99.1 (5f94df478 2026-08-27)\n"):
            raise ValueError("当前工具版本原文不符")
        self.memory()
        tools = self.run("exec", self.cid, "/usr/bin/sha256sum", base + "cargo", base + "rustc")
        if tools.decode() != (
            f"5c5889213da0b609180454ac680cd9a48ce2c13b14717c1c023a4a1db0d84a95  {base}cargo\n"
            f"35a879b4fa3ec835098cb29c139528f88186a302ce1241e754121fb5c40e3a3b  {base}rustc\n"
        ):
            raise ValueError("固定镜像中 Cargo 或 rustc 的实物摘要不符")
        self.memory()
        paths = ["/tmp", "/source"]
        if self.purpose == "schedule":
            paths.append("/out")
        self.run("exec", self.cid, "/bin/df", "-Pk", *paths)
        self.memory()
        manifest = "".join(f"{value[4:]}  {path}\n" for path, value in sorted(files.items())).encode()
        checked = self.run("exec", "-i", self.cid, "/usr/bin/sha256sum", "-c", "-", data=manifest)
        if checked != "".join(f"{path}: OK\n" for path in sorted(files)).encode():
            raise ValueError("Linux 未完整核对源码文件")
        self.memory()
        check_verification_locks()
        return base

    def metadata(self, base):
        command = LINUX_CHECKS["metadata"]
        output = self.run("exec", self.cid, base + command[0], *command[1:])
        metadata = json.loads(output)
        workspace_libraries(metadata, self.source, linux=True)
        sys.stdout.buffer.write(output)
        sys.stdout.flush()
        self.memory()

    def database_identity(self):
        raw = self.run("inspect", "--type", "container", "--format",
                       "{{.Name}} {{.Id}} {{.State.Status}} {{.State.Health.Status}} "
                       "{{.State.StartedAt}} {{.RestartCount}}", *DB_NAMES)
        if self.purpose in (READINESS, TREE) and hashlib.sha256(raw).hexdigest() != self.registration["databases"]:
            raise ValueError("原两库身份或健康状态与登记不符")
        return database_rows(raw)

    def check_budget(self, original, phase="exit"):
        if original != self.monitor.original:
            raise ValueError("原数据库绑定已变化")
        self.monitor.sample(self, phase)

    @staticmethod
    def bootstrap_paths(source_hash):
        base = "/usr/local/rustup/toolchains/" + LINUX_TOOLCHAIN + "/bin/"
        paths = {"/source/stop_watch.rs": source_hash,
                 base + "rustc": "35a879b4fa3ec835098cb29c139528f88186a302ce1241e754121fb5c40e3a3b",
                 "/usr/bin/cc": "0e56242014fe7ce934e73b2495b801785fcf7d78ad7131e8ec086b1884ee1d07",
                 "/usr/bin/ld": "93e9000e8bc4afe78c7be2e6ee61249f9b2b08e4d0fc7956c1590d63dc350682"}
        return paths

    def bootstrap_inputs(self, source_hash):
        paths = self.bootstrap_paths(source_hash)
        original = self.run("exec", self.cid, "/usr/bin/sha256sum", *paths)
        if original != "".join(f"{digest}  {name}\n" for name, digest in paths.items()).encode():
            raise ValueError("看护源文件或原编译工具变更")
        self.memory()
        return "/usr/local/rustup/toolchains/" + LINUX_TOOLCHAIN + "/bin/rustc"

    def processes(self):
        # 在容器 PID 空间内以同一次 cat 的 /proc/self/stat 排除观察者本身。
        rows = self.run("exec", self.cid, "/bin/cat", "/sys/fs/cgroup/cgroup.procs",
                        "/proc/self/stat").splitlines()
        pids = [int(row) for row in rows[:-1]]
        pids.remove(int(rows[-1].split()[0]))
        if len(pids) != 3 or len(set(pids)) != 3 or min(pids) != 1:
            raise ValueError("引导任务存在额外进程或缺失原进程")
        rows = self.run("exec", self.cid, "/bin/cat", *(f"/proc/{p}/stat" for p in sorted(pids))).splitlines()
        identities = [(int(f[0]), f[1], int(f[3]), int(f[21])) for f in map(bytes.split, rows)
                      if len(f) > 21 and f[2] not in (b"Z", b"X")]
        if ([pid for pid, *_ in identities] != sorted(pids)
                or identities[0][1] != b"(docker-init)" or identities[0][2] != 0
                or {item[1] for item in identities[1:]} != {b"(head)", b"(timeout)"}
                or any(item[2] not in pids for item in identities[1:])):
            raise ValueError("引导容器未保留原 init、限时与保活进程")
        return identities

    def observe_compile(self, result, attached):
        while not result.done():
            self.memory()
            if attached.poll() is not None or self.observer.poll() is not None:
                raise ValueError("编译期间启动连接或观察者已退出")
            self.control.check()

    def bootstrap(self, files, attached, databases):
        source_hash = files[WATCH_SOURCE][4:]
        self.memory()
        compiler = self.bootstrap_inputs(source_hash)
        if hashlib.sha256(self.run("exec", self.cid, compiler, "-vV")).hexdigest() != (
                "400bbffa76b9d6319991c5e4b0732abe292a45eaea24b5b9dbb9476bb9c54595"):
            raise ValueError("看护工具版本不符")
        self.memory()
        space = self.run("exec", self.cid, "/bin/df", "-Pk", "/tmp", "/out")
        if [line.split()[1:] for line in space.splitlines()[1:]] != [
                [b"16384", b"0", b"16384", b"0%", path] for path in (b"/tmp", b"/out")]:
            raise ValueError("看护临时目录不是空的 16 MiB 文件系统")
        self.check_budget(databases, "compile")
        self.inspect("running")
        baseline = self.processes()
        self.control.check()
        target = "/out/stop-watch"
        with (self.evidence / "rustc.request").open("x") as log:
            log.write(f"{self.cid} {source_hash} {monitor_ns()}\n")
        # 在确认创建和实际进程身份后只发起一次。编译期间独立读 cgroup，不以退出码代替。
        self.memory()
        self.check_dispatch(work=True)
        self.control.ask("dispatch", self.deadline)
        self.check_dispatch(work=True)
        if attached.poll() is not None or self.observer.poll() is not None:
            raise ValueError("编译前启动连接已退出")
        with ThreadPoolExecutor(max_workers=1) as pool:
            result = pool.submit(self.supervised_action, self.run, "exec", self.cid, compiler,
                                 "--edition=2024", "--forbid", "unsafe_code", "/source/stop_watch.rs", "-o", target)
            self.supervised_action(self.observe_compile, result, attached)
            output = result.result()
        self.memory()
        if output:
            raise ValueError("看护编译返回额外输出")
        self.bootstrap_inputs(source_hash)
        self.inspect("running")
        # 实际进程表与输出目录同时核对。不能凭 docker exec 已退出认定没有写入者。
        if self.processes() != baseline:
            raise ValueError("无法证明看护编译已经收尾")
        raw, digest = self.read_artifact("stop-watch")
        self.memory()
        self.check_budget(databases, "artifact")
        self.memory(final=True)
        self.control.check()
        self.check_dispatch(work=True)
        if attached.poll() is not None or self.observer.poll() is not None:
            raise ValueError("输出核验结束前原容器或观察者已退出")
        artifact = self.evidence / "stop-watch"
        with artifact.open("xb") as stream:
            stream.write(raw)
        artifact.chmod(0o555)
        if raw != artifact.read_bytes():
            raise ValueError("看护输出读回不一致")
        return digest

    def read_artifact(self, name):
        started = monitor_ns()
        if name != ("tree-probe" if self.profile == TREE else "stop-watch"):
            raise ValueError("读取工件与验证用途不符")
        target = "/out/" + name
        if self.run("exec", self.cid, "/bin/ls", "-1A", "/out") != (name + "\n").encode():
            raise ValueError("看护引导包含额外工件")
        info = self.run("exec", self.cid, "/bin/stat", "-c", "%f %h %u %s", target).split()
        if (len(info) != 4 or not stat.S_ISREG(int(info[0], 16)) or not int(info[0], 16) & 0o111
                or info[1:3] != [b"1", b"65534"] or not 64 <= int(info[3]) <= 16 * MIB):
            raise ValueError("看护输出身份、类型或大小无效")
        before = self.run("exec", self.cid, "/usr/bin/sha256sum", target)
        raw = self.run("exec", self.cid, "/bin/cat", target)
        digest = watch_elf(raw)
        if (len(raw) != int(info[3]) or before != f"{digest}  {target}\n".encode()
                or self.run("exec", self.cid, "/usr/bin/sha256sum", target) != before):
            raise ValueError("看护取出时内容变化")
        print("只读工件区间 ns 与字节", name, started, monitor_ns(), len(raw), flush=True)
        return raw, digest

    def check_schedule(self, base):
        # 直接编译无第三方依赖的原调度模块，只验证这里列出的两个边界。
        # 不复用为 Cargo 的 storage 工件，也不给编译器任何配对或网络。
        target = "/out/claim_schedule"
        lib = base.removesuffix("bin/") + "lib/rustlib/"
        print(self.run("exec", self.cid, "/bin/ls", "-1", lib, "/usr/local/cargo/bin",
                       "/usr/local/bin").decode(), file=sys.stderr)
        self.memory()
        self.run("exec", self.cid, "/usr/bin/sha256sum", "/usr/bin/cc", "/usr/bin/ld", "/usr/bin/strip")
        self.memory()
        self.run("exec", self.cid, base + "rustc", "--edition=2024", "--forbid", "unsafe_code",
                 "--test", "test/storage/claim_schedule.rs", "-o", target)
        self.memory()

        def digest():
            result = self.run("exec", self.cid, "/usr/bin/sha256sum", target)
            if not re.fullmatch(rb"[a-f0-9]{64}  /out/claim_schedule\n", result):
                raise ValueError("调度测试程序摘要无效")
            return result

        original = digest()

        def invoke(*args):
            check_verification_locks()
            if digest() != original:
                raise ValueError("调度验证前工件变更")
            raw = self.run("exec", self.cid, target, *args)
            self.memory()
            if digest() != original:
                raise ValueError("调度验证后工件变更")
            return raw.decode("utf-8")

        listing = ("--list", "--format", "terse")
        found = checked_discovery(invoke(*listing), invoke(*listing, "--ignored"), CLAIM_SCHEDULE)
        if found != CLAIM_SCHEDULE:
            raise ValueError("首次认领调度专项发现额外用例")
        threads = libtest_threads(self.service["environment"])
        output = invoke("--format", "pretty", "--color", "never", *threads, "--exact", *sorted(found))
        if named_result(output, 0, CLAIM_SCHEDULE, found):
            raise ValueError("首次认领调度专项结果与选择不符")
        print(original.decode(), output, sep="", end="", flush=True)

    def channel_processes(self, session, expected):
        # 用只读固定观察动作核原父子，不以本机 Docker 客户端的 PID 代替。
        ids = [session.owner]
        if expected:
            ids.append(session.child)
        rows = self.run("exec", self.cid, "/bin/cat", *(f"/proc/{p}/stat" for p in ids)).splitlines()
        if len(rows) != len(ids):
            raise ValueError("未取得完整的进程表")
        seen = []
        for pid, parent, row in zip(ids, (1, session.owner), rows):
            parts = row.split()
            if (int(parts[0]) != pid or parts[1] != b"(stop-watch)" or int(parts[3]) != parent
                    or parts[2] in (b"X", b"Z") or pid == session.child and int(parts[4]) != pid):
                raise ValueError("看护不是 init 直接子进程或样本归属不符")
            seen.append((pid, int(parts[4]), int(parts[21])))
        identity = self.run("exec", self.cid, "/bin/cat", "/proc/1/stat",
                            *(f"/proc/{p}/status" for p in [1, *ids]))
        lines = identity.splitlines()
        init = lines[0].split()
        uids = [line.split()[1:] for line in lines if line.startswith(b"Uid:")]
        if (init[0] != b"1" or init[1] != b"(docker-init)" or init[2] in (b"X", b"Z") or init[3] != b"0"
                or uids != [[b"65534"] * 4] * (len(ids) + 1)):
            raise ValueError("看护、init 或样本进程身份错误")
        binding = (init[1], int(init[4]), int(init[21]))
        if self.owned and self.init != binding:
            raise ValueError("init 进程被替换")
        self.init = binding
        names = [f"/proc/{p}/exe" for p in ids]
        digests = self.run("exec", self.cid, "/usr/bin/sha256sum", *names)
        if digests != "".join(f"{self.image}  {name}\n" for name in names).encode():
            raise ValueError("实际看护或样本程序与引导产物不符")
        if self.owned and seen[:1] != self.owned[:1]:
            raise ValueError("看护原进程被替换")
        if expected and len(self.owned) > 1 and self.owned != seen:
            raise ValueError("原样本进程身份发生变化")
        if len(seen) > len(self.owned):
            self.owned = seen

    def exchange(self, task, scenario, observer, front, trace):
        session = StopSession(self.service["environment"]["OA_STOP_BINDING"], self.cid)
        self.owned = []
        self.trigger = None
        self.sample_seen = False

        def log(key, data):
            trace.write(f"{monitor_ns()} {key} {data.hex()}\n")

        def send(data):
            log("out", data)
            if self.revoked:
                raise ValueError("撤销后禁止继续转交")
            self.control.check()
            if observer.poll() is not None:
                raise ValueError("许可转交前观察者失联")
            if len(data) == STOP_FRAME.size:
                data = relay_frame(data, session.deadline, None, log, revoke)
            stop_io(task.stdin, session.deadline, data, permit=self.permit_frame)

        def revoke():
            session.stopped = True
            self.control.reject(scenario, self.deadline)
            self.revoked = True
            log("revoked", scenario.encode())

        def inject(reason):
            self.trigger = reason
            log("fault", reason.encode())

        self.frame_end = session.deadline = min(self.deadline, session.deadline)
        first = session.initial
        if scenario in ("wrong_batch", "wrong_digest", "wrong_case", "wrong_object", "no_hello"):
            inject(scenario)
            if scenario == "wrong_object":
                first = first[:42] + bytes([first[42] ^ 1]) + first[43:]
            elif scenario == "no_hello":
                first = first[:5] + b"P" + first[6:]
            else:
                args = [self.batch, self.service["labels"]["onlyalpha.verify.source"], self.image, scenario]
                position = {"wrong_batch": 0, "wrong_digest": 2, "wrong_case": 3}[scenario]
                args[position] = ("normal" if position == 3 else
                                  ("1" if args[position][0] == "0" else "0") + args[position][1:])
                first = first[:10] + bytes.fromhex(stop_binding(*args)) + first[42:]
            send(first)
            return
        send(first)
        beats = 0
        previous = None
        while not session.stopped:
            raw = stop_io(task.stdout, session.deadline)
            log("in", raw)
            if session.next == b"T" and scenario == "read_block":
                if raw[5:6] != b"T" or task.poll() is not None or observer.poll() is not None:
                    raise ValueError("首个心跳或原客户端缺失")
                inject(scenario)
                try:
                    relay_frame(raw, session.deadline, scenario, log, revoke)
                except RelayBlocked:
                    return
                raise ValueError("控制读未阻塞")
            raw = relay_frame(raw, session.deadline, None, log, revoke)
            action = session.accept(raw)
            if observer.poll() is not None or front.poll() is not None:
                raise ValueError("观察端或前端异常退出")
            if action == b"H":
                self.channel_processes(session, False)
            self.control_step(action, session.deadline)
            if action == b"B":
                self.channel_processes(session, True)
                self.sample_seen = True
                self.memory()
            if action == b"T":
                beats += 1
                if scenario not in ("output", "timeout"):
                    front.stdin.write(raw)
                    front.stdin.flush()
                    if (not select.select([front.stdout], [], [], time_left(session.deadline))[0]
                            or front.stdout.read(len(raw)) != raw):
                        raise ValueError("前端未提交已绑定的心跳请求")
            if action == b"R":
                self.channel_processes(session, False)
                self.memory()

            if action == b"H" and scenario in ("wrong_sequence", "duplicate", "oversized", "unsolicited"):
                inject(scenario)
                reply = session.reply(action)
                if scenario == "wrong_sequence":
                    send(reply[:6] + bytes(4) + reply[10:])
                elif scenario == "unsolicited":
                    send(reply[:5] + b"P" + reply[6:])
                else:
                    data = reply + (reply if scenario == "duplicate" else bytes(513))
                    log("out", data)
                    if os.write(task.stdin.fileno(), data) != len(data):
                        raise ValueError("故障注入未完整发送")
                return
            if action == b"P" and scenario == "replay":
                inject(scenario)
                send(previous)
                return
            if action == b"B" and scenario == "wrong_child":
                inject(scenario)
                send(session.reply(action)[:-4] + bytes(4))
                return
            if action == b"P" and scenario == "late":
                inject(scenario)
                # 保持连接，不回复。只能观察容器内原截止时间拒绝，不能重发许可。
                if not select.select([task.stdout], [], [], 3)[0] or os.read(task.stdout.fileno(), 1):
                    raise ValueError("未按时锁停迟到许可")
                return
            if action == {"permit": b"P", "queued": b"A", "creating": b"C", "created": b"B"}.get(scenario):
                inject(scenario)
                send(session.reply(b"X"))
                return
            if action == b"T" and scenario != "normal" and scenario not in RESULT_CASES:
                inject(scenario)
                if task.poll() is not None or self.witness.poll() is not None:
                    raise ValueError("故障前客户端或旁观者退出")
                if scenario == "frontend":
                    front.stdin.close()
                    if front.wait(timeout=min(1, time_left(session.deadline))) != 0 or task.poll() is not None:
                        raise ValueError("未确认前端先退")
                elif scenario == "timeout":
                    deadline = min(session.deadline, monitor_ns() + SECOND)
                    # 发送原请求的前半帧，确认前端已读到请求；保留余段直到原请求失效。
                    front.stdin.write(raw[:1])
                    front.stdin.flush()
                    if (not select.select([front.stdout], [], [], time_left(deadline))[0]
                            or front.stdout.read(1) != raw[:1]):
                        raise ValueError("原前端未接收本例请求")
                    if select.select([front.stdout], [], [], time_left(deadline))[0] or monitor_ns() < deadline:
                        raise ValueError("前端请求未按时限超时")
                    log("frontend_timeout", str(deadline).encode())
                elif scenario == "silence":
                    if not select.select([task.stdout], [], [], 3)[0] or os.read(task.stdout.fileno(), 1):
                        raise ValueError("看护未独立停派")
                    return
                elif scenario in ("half_close", "disconnected"):
                    task.stdin.close()
                    if scenario == "disconnected":
                        task.stdout.close()
                        if not task.stdin.closed or not task.stdout.closed:
                            raise ValueError("控制连接未双向关闭")
                    elif not select.select([task.stdout], [], [], 2)[0] or os.read(task.stdout.fileno(), 1):
                        raise ValueError("半关闭后无法核对读端 EOF")
                    return
                elif scenario == "output":
                    front.stdout.close()
                    # 原输出消费者退出；写回检测由实际消费者子进程完成。
                    front.stdin.write(raw)
                    front.stdin.flush()
                    if front.wait(timeout=min(1, time_left(session.deadline))) == 0:
                        raise ValueError("实际输出未触发写失败")
                    return
                elif scenario in ("sample_loss", "log_loss", "pressure", "supervisor_exit"):
                    self.control.reject(scenario, session.deadline, inject=True)
                    self.revoked = True
                    log("fault_revoke", scenario.encode())
                    return
                elif scenario == "still_live":
                    self.channel_processes(session, True)
                    diagnostic = self.diagnostic_path.read_bytes()
                    if (task.poll() is not None or diagnostic != (self.ready + "\nspawn " + str(session.child)
                                                                  + "\n").encode()):
                        raise ValueError("早报时原样本已经退出或 wait 状态未知")
                    challenge_early_recovery(self, session.child)
                elif scenario == "write_block":
                    try:
                        relay_frame(session.reply(action), session.deadline, scenario, log, revoke)
                    except RelayBlocked:
                        return
                    raise ValueError("控制写未阻塞")
                else:
                    raise ValueError("未登记的停验动作")
                if not self.revoked:
                    revoke()
                return
            reply = session.reply(b"F" if action == b"T" and beats == 2 else action)
            send(reply)
            session.delivered()
            self.frame_end = session.deadline = min(self.deadline, session.deadline)
            previous = reply
        if not session.recovered or beats != 2 or (scenario != "normal" and scenario not in RESULT_CASES):
            raise ValueError("看护未完成两次心跳及原样本回收")

    def run_channel(self, scenario, databases):
        self.cases.end = self.deadline
        self.prepare()
        if self.database_identity() != databases or file_sha256(self.source.parent / "stop-watch") != self.image:
            raise ValueError("看护或原两库变更")
        self.control = self.cases.begin()
        self.revoked = False
        self.create()
        expected = 0 if scenario == "normal" or scenario in RESULT_CASES else 125
        with stop_observer(self) as observer, (self.evidence / "frames").open("x", buffering=1) as trace:
            self.control.check()
            base, command = self.request("start", "--attach", "--interactive", self.cid)
            with base.with_suffix(".stderr").open("xb") as err:
                self.check_command(("start",))
                task = subprocess.Popen(command, cwd=self.evidence, env=self.env, stderr=err,
                                        stdout=subprocess.PIPE, stdin=subprocess.PIPE, bufsize=0)
                try:
                    self.confirm_start(task)
                    with base.with_suffix(".stderr").open("rb") as diagnostics, closing(select.kqueue()) as changes:
                        event = select.kevent(diagnostics.fileno(), filter=select.KQ_FILTER_VNODE,
                                              flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                              fflags=select.KQ_NOTE_WRITE)
                        changes.control([event], 0, 0)
                        ready = diagnostics.read(2049)
                        end = min(self.deadline, monitor_ns() + 2 * SECOND)
                        while b"\n" not in ready and len(ready) <= 2048:
                            if task.poll() is not None or not changes.control(None, 1, time_left(end)):
                                raise ValueError("未取得看护初始采样")
                            ready += diagnostics.read(2049 - len(ready))
                        if len(ready) > 2048:
                            raise ValueError("看护就绪记录超量")
                    if not ready.endswith(b"\n") or len(ready.splitlines()) != 1:
                        raise ValueError("原看护未提供就绪前采样")
                    self.diagnostic_path = base.with_suffix(".stderr")
                    self.ready = ready.decode().strip()
                    self.monitor.pressure.record(self.cid, self.limit, memory_record(self.ready, "ready"))
                    self.memory()
                    self.exchange(task, scenario, observer, self.front, trace)
                finally:
                    self.frame_end = None
                    if not task.stdin.closed:
                        task.stdin.close()
                    code = task.wait(timeout=min(8, time_left(self.deadline)))
                    rest = b"" if task.stdout.closed else task.stdout.read(4097)
                    task.stdout.close()
                    base.with_suffix(".stdout").write_bytes(rest)
                    base.with_suffix(".exit").write_text(f"{monitor_ns()} {task.pid} {code}\n")
            info, = json.loads(self.run("inspect", "--type", "container", self.cid))
            check_metadata_container(info, self.cid, self.name, self.service, "exited", exit_code=expected)
            if (code != expected or rest or self.trigger != (scenario if expected else None)
                    or (self.front.poll() is not None) != (scenario in ("frontend", "output"))):
                raise ValueError("看护或原客户端的退出或故障命中错误")
            watch_diagnostics(self, base.with_suffix(".stderr").read_bytes(), code, task.pid, info)
        check_verification_locks()
        self.check_budget(databases)
        if scenario != "supervisor_exit":
            if self.run("rm", self.cid).strip().decode() != self.cid:
                raise ValueError("本批原对象未确认释放")
        time_left(self.deadline)
        print("停验观察", scenario, code, self.sample_seen, flush=True)


    def run_channels(self, digest, image, databases):
        with (self.evidence / "cases").open("x") as out:
            out.write("".join(name + "\n" for name in STOP_CASES))
        for scenario in STOP_CASES:
            self.monitor.pressure.check(work=True)
            started = monitor_ns()
            case = self.evidence / scenario
            case.mkdir(mode=0o700)
            probe = OfflineProbe(case, digest, "channel", parent=self.evidence, scenario=scenario)
            probe.image, probe.cases, probe.monitor = image, self.cases, self.monitor
            probe.deadline = started + 60 * SECOND
            probe.run_channel(scenario, databases)
        self.deadline = probe.deadline
        if verification_source_sha256(self.source) != digest or verification_source_sha256(ROOT) != digest:
            raise ValueError("停验检查期间源码变更")

    def close_attached(self, attached, base, token, err):
        self.closing = True
        if self.purpose in (READINESS, TREE):
            self.frame_end = None
        try:
            try:
                ack, _ = attached.communicate(token, timeout=min(8, time_left(self.deadline)))
            except (OSError, subprocess.TimeoutExpired) as error:
                if not attached.stdin.closed:
                    attached.stdin.close()
                base.with_suffix(".stdout").write_bytes(getattr(error, "output", None) or b"")
                base.with_suffix(".exit").write_text(f"{monitor_ns()} UNKNOWN {type(error).__name__}\n")
                if self.purpose == READINESS and monitor_ns() < self.deadline:
                    self.inspect("exited")
                raise
            base.with_suffix(".stdout").write_bytes(ack)
            base.with_suffix(".exit").write_text(f"{monitor_ns()} {attached.returncode}\n")
            self.inspect("exited")
            if ack != (token or b"") or attached.returncode or err.tell() or monitor_ns() >= self.deadline:
                raise ValueError("引导未确认在规定时间内正常退出")
            if self.purpose == READINESS:
                if not attached.stdout.closed or not attached.stdin.closed:
                    raise ValueError("原客户端未确认管道关闭")
                self.exit_confirmed = True
        finally:
            self.closing = False

    @contextmanager
    def attached_bootstrap(self):
        if self.purpose == READINESS:
            self.check_readiness()
        self.control = self.cases.begin()
        self.create()
        with stop_observer(self) as observer:
            self.control.check()
            base, command = self.request("start", "--attach", "--interactive", self.cid)
            token = uuid4().hex.encode("ascii")
            with base.with_suffix(".stderr").open("xb") as err:
                if self.purpose == READINESS:
                    self.check_readiness(observer)
                self.observer = observer
                self.check_command(("start",))
                attached = subprocess.Popen(command, cwd=self.evidence, env=self.env, stderr=err,
                                            stdout=subprocess.PIPE, stdin=subprocess.PIPE)
                self.attached = attached
                try:
                    self.confirm_start(attached)
                    if observer.poll() is not None:
                        raise ValueError("引导观察者先退出")
                    yield attached
                    if self.purpose == READINESS:
                        self.check_readiness(observer)
                        if attached.poll() is not None:
                            raise ValueError("就绪客户端未等候原回显")
                except BaseException as cause:
                    try:
                        # 就绪路径已停派，只交付 EOF，不再写正常回显或补发 closed。
                        self.close_attached(attached, base, None if self.purpose == READINESS else token, err)
                    except Exception as cleanup:
                        print("原对象收尾未决", self.cid, type(cleanup).__name__, file=sys.stderr, flush=True)
                        raise cause from cleanup
                    raise
                self.close_attached(attached, base, token, err)

    def run_readiness(self, files):
        with self.attached_bootstrap():
            source_hash = files[WATCH_SOURCE][4:]
            checksum = ("exec", self.cid, "/usr/bin/sha256sum", *self.bootstrap_paths(source_hash))
            self.reads = deque((*self.memory_reads(), checksum, *self.memory_reads()))
            self.memory()
            self.bootstrap_inputs(source_hash)
            if self.reads or len(self.monitor.cgroup) != 2:
                raise ValueError("内核双读或中间散列未完整执行")
        check_verification_locks()
        self.check_budget(self.monitor.original)
        if (self.monitor.objects != {self.cid} or len(self.monitor.pairs) != 2 or self.monitor.failed
                or self.monitor.pressure.stopped or files != source_files(self.source) or files != source_files(ROOT)):
            raise ValueError("就绪检查对象、来源或双库证据不完整")
        self.check_readiness()
        first, last = self.monitor.cgroup
        print("就绪检查内核采样（纳秒）", first, last, "间隔", last[0] - first[1],
              "双库检查", self.monitor.pairs, flush=True)
        if self.monitor.pressure.low:
            raise ValueError("末次 VM 低余量告警，暂不就绪")
        self.monitor.report(self.evidence)
        time_left(self.deadline)

    def run_bootstrap(self, files, digest):
        databases = self.database_identity()
        if databases != self.monitor.original:
            raise ValueError("引导前两库发生变化")
        with self.attached_bootstrap() as attached:
            image = self.bootstrap(files, attached, databases)
        if (files != source_files(self.source) or files != source_files(ROOT)
                or file_sha256(self.evidence / "stop-watch") != image):
            raise ValueError("引导完成后输入或工件发生变化")
        check_verification_locks()
        self.check_budget(databases)
        if self.run("rm", self.cid).strip().decode() != self.cid:
            raise ValueError("未确认本次引导容器释放")
        time_left(self.deadline)
        print("看护编译与读回", image, flush=True)
        if self.purpose == TREE:
            return self.run_trees(files, digest, image, databases)
        self.run_channels(digest, image, databases)
        if len(self.monitor.pairs) != 80 or len(self.monitor.objects) != 39:
            raise ValueError("双库检查点缺失")
        self.monitor.report(self.evidence)
        time_left(self.deadline)
        raise SystemExit(125)

    def confirm_start(self, task):
        deadline = time.monotonic() + 5
        if self.monitor:
            self.frame_end = min(self.deadline, monitor_ns() + 5 * SECOND)
        while True:
            state = self.run("inspect", "--format", "{{.State.Status}}", self.cid).strip()
            if state != b"created":
                break
            if task.poll() is not None or time.monotonic() >= deadline:
                raise ValueError("首次启动未确认，禁止再次启动")
        self.inspect("running")
        if self.monitor:
            binding = self.service["environment"].get("OA_TREE_BINDING" if self.profile == TREE else "OA_STOP_BINDING", self.service["labels"]["onlyalpha.verify.source"])
            packet = json.dumps([task.pid, self.front.pid, self.witness.pid, binding]).encode() + b"\n"
            self.observe.settimeout(min(2, time_left(self.frame_end)))
            self.observe.sendall(packet)
            if self.observe.recv(5, socket.MSG_WAITALL) != b"bound":
                raise ValueError("未绑定原客户端及独立旁观进程")
            time_left(self.frame_end)
            self.frame_end = None

    def freeze_inputs(self):
        files = freeze_linux_source(self.source)
        size = sum((self.source / path).stat().st_size for path in files)
        print("冻结副本字节", self.purpose, size, "临时空间峰值与缓存冷热未知", file=sys.stderr, flush=True)
        if verification_source_sha256(self.source) != self.service["labels"]["onlyalpha.verify.source"]:
            raise ValueError("派发后源码变更")
        return files

    def execute(self, link=None, deadline=None, *, request_hash=None):
        if (self.profile == "bootstrap") != (link is not None):
            raise ValueError("引导必须由双锁监督者仲裁")
        if self.purpose == TREE:
            self.tree_started = monitor_ns()
            self.deadline = self.tree_started + 60 * SECOND
            self.cases = SupervisedCase(int(link), self.deadline)
            with self.cases.parent:
                digest = self.service["labels"]["onlyalpha.verify.source"]
                self.registration, self.tree_seal = tree_anchor(self.evidence, digest)
                if (self.scenario is not None or self.source != self.evidence / "source"
                        or self.tree_seal != request_hash):
                    raise ValueError("编译进程树登记与本批不符")
                files = self.freeze_inputs()
                self.prepare()
                return self.run_bootstrap(files, digest)
        if self.purpose == READINESS:
            self.deadline = int(deadline)
            self.closing = False
            self.exit_confirmed = self.create_requested = False
            self.cases = SupervisedCase(int(link), self.deadline)
            with self.cases.parent:
                self.check_readiness()
                raw = (self.evidence / "request").read_bytes()
                if (self.evidence.parent != READINESS_ROOT / "consumed" or self.scenario is not None
                        or self.source != self.evidence / "source" or hashlib.sha256(raw).hexdigest() != request_hash):
                    raise ValueError("就绪用途、登记或证据目录错绑")
                digest = self.service["labels"]["onlyalpha.verify.source"]
                self.registration = readiness_request(raw, digest)
                if self.registration["batch"] != self.batch:
                    raise ValueError("就绪批次与原登记不符")
                try:
                    files = self.freeze_inputs()
                    self.prepare()
                    return self.run_readiness(files)
                except BaseException as cause:
                    print("就绪检查未通过", monitor_ns(), type(cause).__name__, str(cause),
                          "内核采样次数", len(self.monitor.cgroup), "双库检查完成对数", len(self.monitor.pairs),
                          "原对象", self.cid, "已核对原退出" if self.exit_confirmed else
                          ("退出未证实" if self.create_requested else "未请求创建"),
                          "独立仲裁回执", (self.evidence / "supervisor.exit").exists(), file=sys.stderr, flush=True)
                    raise
        if self.purpose == "bootstrap":
            self.deadline = monitor_ns() + 60 * SECOND
        files = self.freeze_inputs()
        if self.purpose == "graph":
            registry = self.evidence / "registry"
            packages, hashes = stage_cargo_registry(self.source, registry)
            verify_registry(registry, hashes)
        if self.purpose == "bootstrap":
            self.cases = SupervisedCase(int(link), self.deadline)
            with self.cases.parent:
                self.prepare()
                return self.run_bootstrap(files, self.service["labels"]["onlyalpha.verify.source"])
        self.prepare()
        self.create()
        check_verification_locks()
        # 只保活本次无凭据短时检查。原连接结束时核对随机回显，不传业务心跳。
        base, command = self.request("start", "--attach", "--interactive", self.cid)
        token = uuid4().hex.encode("ascii")
        with base.with_suffix(".stderr").open("xb") as err:
            task = subprocess.Popen(command, cwd=self.evidence, env=self.env, stderr=err,
                                    stdout=subprocess.PIPE, stdin=subprocess.PIPE)
            try:
                self.confirm_start(task)
                base_dir = self.verify_inputs(files)
                if self.purpose == "metadata":
                    self.metadata(base_dir)
                elif self.purpose == "schedule":
                    self.check_schedule(base_dir)
                elif self.purpose == "graph":
                    graph = self.run("exec", self.cid, base_dir + "cargo", "tree", "--locked", "--offline",
                                     "--target", "aarch64-unknown-linux-musl", "-p", "onlyalpha-backtest-example",
                                     "--prefix", "none", "--format", "{p}")
                    self.memory()
                    verify_spot_graph(graph, packages)
                    sys.stdout.buffer.write(graph)
                else:
                    raise ValueError("未登记的离线用途")
            finally:
                ack, _ = task.communicate(token, timeout=8)
                base.with_suffix(".stdout").write_bytes(ack)
                base.with_suffix(".exit").write_text(f"{monitor_ns()} {task.returncode}\n")
                self.inspect("exited")
                if ack != token or task.returncode:
                    raise ValueError("一次性容器退出或回显不符")
        if self.purpose == "graph":
            verify_registry(registry, hashes)
        if files != source_files(self.source) or files != source_files(ROOT):
            raise ValueError("容器退出后来源复核不符")
        check_verification_locks()
        if self.run("rm", self.cid).strip().decode() != self.cid:
            raise ValueError("未确认原容器已释放")

    def run_trees(self, files, digest, image, databases):
        with (self.evidence / "cases").open("x") as out:
            out.writelines(name + "\n" for name in TREE_CASES)
        completed = []
        bootstrap_ns = monitor_ns() - self.tree_started
        time_left(self.deadline)
        print("引导总耗时 ns", bootstrap_ns, "缓存冷热未知，无外部缓存挂载", flush=True)
        try:
            for name in TREE_CASES:
                self.monitor.pressure.check(work=True)
                started = monitor_ns()
                case = self.evidence / name
                case.mkdir(mode=0o700)
                probe = CompileTreeProbe(case, digest, TREE, parent=self.evidence, scenario=name)
                probe.image, probe.cases, probe.monitor = image, self.cases, self.monitor
                probe.deadline = started + 60 * SECOND
                probe.cases.end = probe.deadline
                probe.registration, probe.tree_seal = self.registration, self.tree_seal
                probe.run_case(databases)
                time_left(probe.deadline)
                completed.append(name)
                print("短编译结案", name, monitor_ns() - started, flush=True)
            if (len(self.monitor.pairs) != 18 or len(self.monitor.objects) != 8
                    or files != source_files(self.source) or files != source_files(ROOT)
                    or file_sha256(self.evidence / "stop-watch") != image):
                raise ValueError("编译树批次不完整或工件发生变化")
            self.monitor.report(self.evidence)
            time_left(probe.deadline)
            print("短编译预登记结案，末例保留原退出 125", "批次总耗时 ns", monitor_ns() - self.tree_started,
                  "临时目录峰值未知", flush=True)
        finally:
            print("已结案", completed, "未结案", TREE_CASES[len(completed):], flush=True)
        raise SystemExit(125)


class CompileTreeProbe(OfflineProbe):
    """同一批冻结和双锁下的一棵树。故障后禁止新 exec。"""

    def cat(self, *paths):
        return self.run("exec", self.cid, "/bin/cat", *paths)

    def cross_check(self, link=None):
        actors, edges = tree_identity(self.observation, link)
        owner = actors[0][0]
        if owner != self.owner or link and actors[2][0] != self.session.child:
            raise ValueError("观察者与原看护或 B 句柄不符")
        ids = [actor[0] for actor in actors]
        programs = [self.image, self.image]
        if link:
            programs += [self.registration["tools"][self.compiler], self.registration["tools"]["/usr/bin/ld"]]
        for side in range(2):
            # 只排除本次 cat。两端逐个复核进程、管道及标记原件。
            data = self.cat("/sys/fs/cgroup/cgroup.procs", "/proc/self/stat",
                            *(f"/proc/{p}/stat" for p in [1, *ids]), *(f"/proc/{p}/status" for p in [1, *ids]))
            self.init = tree_proc(data, actors, self.init)
            descriptors = [(owner, self.mark, 0, None), *edges]
            facts = self.cat(*(f"/proc/{p}/fdinfo/{n}" for p, n, _, _ in descriptors))
            self.mark_inode = tree_fdinfo(facts, descriptors, self.mark_inode)
            if side:
                break
            paths = [f"/proc/{p}/exe" for p in ids]
            # 普通文件标记单独核对，绝不打开符号或输出管道。
            paths.append(f"/proc/{owner}/fd/{self.mark}")
            programs.append(self.registration["tools"]["/source/stop_watch.rs"])
            if self.run("exec", self.cid, "/usr/bin/sha256sum", *paths) != "".join(
                    f"{sha}  {path}\n" for sha, path in zip(programs, paths)).encode():
                raise ValueError("进程实物或源文件不符")
            if link:
                data = self.cat(*(f"/proc/{p}/cmdline" for p in ids[2:]))
                tree_commands(data, self.compiler, owner, link.split()[3])
            else:
                if self.cat(*(f"/proc/{p}/cmdline" for p in ids)) != b"/stop-watch\0tree\0/stop-watch\0observe-tree\0":
                    raise ValueError("观察或看护命令错误")
        self.ensure_active()

    def ensure_active(self):
        self.control.check()
        if (self.revoked or any(p.poll() is not None for p in
                                (self.attached, self.front, self.witness, self.observer, self.reader))
                or select.select([self.observe, self.cases.parent], [], [], 0)[0]):
            raise ValueError("原客户端、观察或监督端已退出")

    def start_observation(self):
        self.owner_line = tree_line(self.diag, 0, self.deadline)
        key, pid, mark = self.owner_line.split()
        self.owner, self.mark = int(pid), int(mark)
        if (key != "owner" or self.owner_line != f"owner {self.owner} {self.mark}"
                or not 1 < self.owner < 10_000_000 or not 2 < self.mark < 256):
            raise ValueError("看护或原始标记缺失")
        self.ready = tree_line(self.diag, 1, self.deadline)
        self.read_sample(self.ready, "ready")
        self.compiler = self.bootstrap_inputs(self.registration["tools"]["/source/stop_watch.rs"])
        space = self.run("exec", self.cid, "/bin/df", "-Pk", "/tmp", "/out")
        if [s.split()[1:] for s in space.splitlines()[1:]] != [
                [b"16384", b"0", b"16384", b"0%", path] for path in (b"/tmp", b"/out")]:
            raise ValueError("编译目录初态不符")
        self.read_started = monitor_ns()
        self.read_end = min(self.deadline, self.read_started + 12 * SECOND)
        self.frame_end = self.read_end
        self.read_base, command = self.request("exec", self.cid, "/stop-watch", "observe-tree")
        self.independent = self.read_base.with_suffix(".stdout")
        with self.independent.open("xb") as out, self.read_base.with_suffix(".stderr").open("xb") as err:
            self.check_command(("exec", self.cid, "/stop-watch"))
            self.reader = subprocess.Popen(command, env=self.env, cwd=self.evidence, stdin=subprocess.DEVNULL,
                                           stdout=out, stderr=err)
        self.observation = tree_line(self.independent, 0, self.read_end)
        handshake = monitor_ns()
        if self.observation.split()[-1] != mark:
            raise ValueError("观察者所见标记与看护不符")
        self.init = self.mark_inode = self.link = None
        self.cross_check()
        self.memory()
        print("观察握手与身份核对 ns", self.scenario, self.read_started, handshake, monitor_ns(), flush=True)

    def read_sample(self, line, stage):
        start = monitor_ns()
        raw = tree_memory(line, stage)
        row = self.monitor.pressure.record(self.cid, self.limit, raw, final=stage == "exit")
        self.monitor.cgroup.append((start, monitor_ns()))
        print("进程树采样", stage, row, flush=True)

    def reader_exit(self):
        # 异常收尾与异步读回可能同时到达。只认领一次，原句柄确认后才记完成。
        with self.index_lock:
            if getattr(self, "reader_claimed", False):
                return
            self.reader_claimed = True
        code = self.reader.wait(timeout=min(8, time_left(self.read_end)))
        with self.read_base.with_suffix(".exit").open("x") as output:
            print(monitor_ns(), self.reader.pid, code, file=output)
        self.reader_done = True
        print("独立观察区间 ns", self.scenario, self.read_started, monitor_ns(), flush=True)
        time_left(self.read_end)
        if code or self.read_base.with_suffix(".stderr").stat().st_size:
            raise ValueError("原独立观察者异常退出")

    def claim(self, live):
        actors, _ = tree_identity(self.observation, self.link)
        return dict(kind=TREE, case=self.scenario, observer=self.observation, link=self.link, cid=self.cid,
                    binding=self.service["environment"]["OA_TREE_BINDING"], live=live, reaped=not live,
                    rust=list(actors[2]) if self.link else None, ld=list(actors[3]) if self.link else None)

    def barrier(self):
        started = monitor_ns()
        self.link = tree_line(self.independent, 1, self.read_end)
        if tree_line(self.diag, 5, self.read_end) != self.link:
            raise ValueError("链接器独立在场证据不一致")
        self.mem_link = tree_line(self.diag, 6, self.read_end)
        self.read_sample(self.mem_link, "link")
        self.cross_check(self.link)
        if self.scenario == "tree_normal":
            claim = self.claim(True)
            self.early_receiver = check_recovery_receipt(self, "early", claim, dict(claim, reaped=True), "tree_live")
            self.cross_check(self.link)
        time_left(self.read_end)
        print("链接屏障区间 ns", self.scenario, started, monitor_ns(), flush=True)
        return monitor_ns()

    def read_target(self):
        self.reader_exit()
        tree_line(self.diag, 12, self.read_end)
        self.diagnostics(0, before_read=True)
        time_left(self.read_end)
        # 只余 init 与看护。此时编译已结束，保持心跳直到工件隔离封存。
        self.frame_end = self.deadline
        for step in range(2):
            snapshot = self.cat("/sys/fs/cgroup/cgroup.procs", "/proc/self/stat",
                                "/proc/1/stat", f"/proc/{self.owner}/stat", "/proc/1/status",
                                f"/proc/{self.owner}/status")
            tree_proc(snapshot, [tree_status(self.observation.split()[2])], self.init)
            if not step:
                raw, digest = self.read_artifact("tree-probe")
        self.control.check()
        self.check_dispatch(work=True)
        artifact = self.evidence / "tree-probe"
        with artifact.open("xb") as output:
            output.write(raw)
        artifact.chmod(0o400)
        if raw != artifact.read_bytes():
            raise ValueError("诊断产物隔离读回异常")
        print("隔离诊断产物", self.cid, digest, len(raw), flush=True)
        return digest

    def exchange_tree(self, trace, pool):
        session = self.session = StopSession(self.service["environment"]["OA_TREE_BINDING"], self.cid, tree=True)
        session.owner = self.owner
        task, front, scenario = self.attached, self.front, self.scenario
        end = self.read_end

        def record(kind, raw):
            print(monitor_ns(), kind, raw.hex(), file=trace, flush=True)

        def send(raw):
            if (session.stopped and raw[5:6] != b"X") or monitor_ns() >= session.deadline:
                raise TimeoutError("本地已锁停")
            self.control.check()
            if self.revoked or self.observer.poll() is not None or self.witness.poll() is not None:
                raise ValueError("监督端异常或已经撤权")
            stop_io(task.stdin, min(session.deadline, end), relay_frame(
                raw, min(session.deadline, end), None, record, self.control.check), permit=self.permit_frame)
            record("out", raw)

        def reject():
            session.stopped = True
            self.control.reject(scenario, end)
            self.revoked = True
            self.trigger = scenario
            record("reject", scenario.encode())

        send(session.initial)
        live = artifact = previous = None
        while not session.recovered:
            deadline = min(session.deadline, end)
            raw = stop_io(task.stdout, deadline)
            record("in", raw)
            action = session.accept(relay_frame(raw, deadline, None, record, self.control.check))
            if session.owner != self.owner or self.observer.poll() is not None or self.witness.poll() is not None:
                raise ValueError("控制帧与原看护不符或观察失联")
            if not session.released:
                self.ensure_active()
            elif front.poll() is not None or self.control.port.fileno() < 0:
                raise ValueError("收尾时原前端或监督端已失联")
            self.control_step(action, deadline)
            decision = action
            if action == b"A" and scenario == "tree_queued":
                send(session.reply(b"X"))
                session.delivered()
                reject()
                return
            if action == b"C" and scenario == "tree_late":
                candidate = session.reply(action)
                if tree_line(self.diag, 3, end) != "expired C" or monitor_ns() < deadline:
                    raise ValueError("原 C 请求未到期")
                session.stopped = True
                try:
                    send(candidate)
                except TimeoutError:
                    record("blocked", candidate)
                    reject()
                    return
                raise ValueError("迟到应答漏拦截")
            if action == b"C" and scenario == "tree_replay":
                if previous[5:6] != b"A":
                    raise ValueError("缺少原 A 应答")
                send(previous)
                reject()
                return
            if action == b"B":
                self.mem_bound = tree_line(self.diag, 4, deadline)
                self.read_sample(self.mem_bound, "bound")
                time_left(deadline)
            if action == b"T":
                if live is None:
                    live = self.barrier_job = pool.submit(self.background, "barrier", self.barrier)
                trigger = live.done() and not session.released
                if trigger:
                    self.barrier_at = live.result()
                    record("barrier", str(self.barrier_at).encode())
                    self.ensure_active()
                if trigger and scenario != "tree_normal":
                    if scenario == "tree_frontend":
                        front.stdin.close()
                        if front.wait(timeout=min(1, time_left(deadline))) or task.poll() is not None:
                            raise ValueError("前端未先退")
                        event = tree_line(self.evidence / "observer.log", 6, deadline)
                        if json.loads(event)[1:] != ["exit", front.pid]:
                            raise ValueError("前端独立退出通知不符")
                    elif scenario == "tree_timeout":
                        cutoff = monitor_ns() + SECOND
                        if cutoff >= deadline:
                            raise TimeoutError("前端剩余预算不足")
                        front.stdin.write(raw[:1])
                        front.stdin.flush()
                        if (not select.select([front.stdout], [], [], time_left(cutoff))[0]
                                or front.stdout.read(1) != raw[:1]
                                or select.select([front.stdout], [], [], time_left(cutoff))[0]
                                or monitor_ns() < cutoff or front.poll() is not None):
                            raise ValueError("未命中前端原请求超时")
                        self.front_cutoff = cutoff
                        record("timeout", str(cutoff).encode())
                    elif scenario != "tree_disconnect":
                        raise ValueError("错误的在途故障场景")
                    if task.poll() is not None or self.reader.poll() is not None:
                        raise ValueError("原在途连接已断")
                    if scenario == "tree_disconnect":
                        task.stdin.close()
                        task.stdout.close()
                    reject()
                    task.stdin.close()
                    time_left(deadline)
                    return
                front.stdin.write(raw)
                front.stdin.flush()
                if not select.select([front.stdout], [], [], time_left(deadline))[0] or front.stdout.read(len(raw)) != raw:
                    raise ValueError("未取得前端原始回显")
                if trigger:
                    decision = b"F"
                elif session.released and artifact is not None and artifact.done():
                    artifact.result()
                    decision = b"D"
            if action == b"R":
                self.memory()
            previous = session.reply(decision)
            send(previous)
            session.delivered()
            if decision == b"F":
                end = self.deadline
                artifact = self.artifact_job = pool.submit(self.background, "artifact", self.read_target)
        if scenario != "tree_normal" or artifact is None or not artifact.result():
            raise ValueError("提前闭合或缺少输出")

    def diagnostics(self, code, *, before_read=False):
        diagnostic, watch = tree_original(self.diag, 16384)
        independent, reader = tree_original(self.independent, 16384)
        raw = dict(diagnostic=diagnostic, independent=independent)
        clear, samples, times = tree_exit_records(self.scenario, self.observation, self.link, **raw,
                                                  before_read=before_read)
        if (code != (0 if self.scenario == "tree_normal" else 125)
                or raw["diagnostic"].split(b"\n", 1)[0].decode("ascii") != self.owner_line
                or samples["ready"] != self.ready or not self.reader_done or self.reader.returncode != 0):
            raise ValueError("看护、观察原句柄或退出阶段不符")
        if times is None:
            if self.session.child:
                raise ValueError("出现未登记子进程")
        elif (self.session.child != tree_status(self.link.split()[1])[0]
              or samples["bound"] != self.mem_bound or samples["link"] != self.mem_link):
            raise ValueError("原 B 句柄或编译采样不符")
        if before_read:
            verify_tree_samples(samples, normal=True)
            self.before_read = watch[:2], diagnostic, reader
            return clear
        if self.scenario == "tree_normal":
            prefix = diagnostic.rsplit(b"\n", 3)[0] + b"\n"
            if self.before_read != (watch[:2], prefix, reader):
                raise ValueError("工件读取前后的退出原文不同")
        if times:
            print("编译与收尾 ns", self.scenario, *times, flush=True)
        self.read_sample(samples["exit"], "exit")
        self.exit_stamps = dict(diagnostic=watch, independent=reader)
        return clear

    def verify_frames(self, frames, decisions):
        # 独立从留存字节按序重建单次许可。绝不向运行中的连接回放。
        rows = [line.split() for line in frames.decode("ascii").splitlines()]
        times = [int(t) for t, _, _ in rows]
        if not times or times[0] <= 0 or times != sorted(times) or times[-1] > monitor_ns():
            raise ValueError("帧时间回退或缺失")
        start = times[0]
        for (stamp, kind, value), at in zip(rows, times):
            if bytes.fromhex(value).hex() != value or str(at) != stamp:
                raise ValueError("原始帧编码不规范")
            if kind == "blocked":
                if self.scenario != "tree_late" or at - start < 2 * SECOND:
                    raise ValueError("晚到候选未等到原截止")
            elif kind not in ("reject", "timeout") and at - start >= 2 * SECOND:
                raise ValueError("原控制帧已超期")
            if kind == "out":
                start = at
        stream = deque((kind, bytes.fromhex(value)) for _, kind, value in rows)
        session = StopSession(self.service["environment"]["OA_TREE_BINDING"], self.cid, tree=True)
        session.session = self.session.session
        session.owner = self.owner
        if stream.popleft() != ("out", self.session.initial):
            raise ValueError("控制首帧错绑")
        beats, sent, previous = 0, [], None
        while stream:
            kind, raw = stream.popleft()
            if kind != "in":
                raise ValueError("未登记的控制转移")
            action = session.accept(raw)
            sent.append(action)
            choice = action
            if action == b"T":
                beats += 1
                if stream and stream[0][0] == "barrier":
                    if session.released or stream.popleft()[1] != str(self.barrier_at).encode():
                        raise ValueError("屏障触发重复或未证实")
                    if self.scenario == "tree_normal":
                        choice = b"F"
                    else:
                        if self.scenario == "tree_timeout":
                            if stream.popleft() != ("timeout", str(self.front_cutoff).encode()):
                                raise ValueError("前端超时未证实")
                        break
                elif session.released and stream and stream[0][1][5:6] == b"D":
                    choice = b"D"
            if action == b"A" and self.scenario == "tree_queued":
                choice = b"X"
            if action == b"C" and self.scenario in ("tree_late", "tree_replay"):
                expected = ("out", previous) if self.scenario == "tree_replay" else ("blocked", session.reply(action))
                if stream.popleft() != expected:
                    raise ValueError("重放或晚到候选不是原应答")
                break
            previous = session.reply(choice)
            if stream.popleft() != ("out", previous):
                raise ValueError("丢失原应答或应答被替换")
            session.delivered()
            if choice == b"X":
                break
        normal = self.scenario == "tree_normal"
        if (list(stream) != ([] if normal else [("reject", self.scenario.encode())])
                or session.recovered != normal or session.child != self.session.child
                or session.owner != self.owner or session.seen != self.session.seen
                or (beats == 0) != (self.scenario in TREE_EMPTY)):
            raise ValueError("故障位置、心跳、后继或原始身份不符")
        proof = StopAuthority()
        kinds = []
        for line in decisions.splitlines():
            record = tree_payload(line)
            proof.decide(record)
            if record[2] != self.cid:
                raise ValueError("仲裁错绑")
            kinds.append(record[0])
        if kinds != ["start", *("dispatch" if a == b"P" else "beat" for a in sent), *(["closed"] if normal else [])]:
            raise ValueError("仲裁与控制原文不符")

    def receive(self, clear, code, info):
        paths = dict(frames=self.evidence / "frames", diagnostic=self.diag, independent=self.independent,
                     authority=self.evidence / "supervisor.exit", host=self.evidence / "observer.log",
                     decisions=self.evidence / "decisions")

        def read():
            result = {k: tree_original(path, 131072 if k in ("frames", "decisions") else 16384)
                      for k, path in paths.items()}
            if any(not data.endswith(b"\n") for data, _ in result.values()):
                raise ValueError("编译树原件被截断")
            return result

        snapshot = read()
        if any(snapshot[k][1] != stamp for k, stamp in self.exit_stamps.items()):
            raise ValueError("收尾与接收之间原文变更")
        original = {k: data for k, (data, _) in snapshot.items()}
        pid, exit_code, _, reason, count = original["authority"].decode().split()
        host = original["host"]
        rows = [tree_payload(line) for line in host.splitlines()]
        binding = self.service["environment"]["OA_TREE_BINDING"]
        expected_exits = [self.attached.pid, self.cases.pid]
        if self.scenario == "tree_frontend":
            expected_exits.append(self.front.pid)
        if (int(pid) != self.cases.pid or int(exit_code) != code or reason != (self.scenario if code else "closed")
                or sorted(row[1:] for row in rows[6:-1]) != [["exit", p] for p in sorted(expected_exits)]
                or rows[-1][2:] != [0, f"{self.cid} exited 0 {code} false 0\n", "", sorted(expected_exits)]
                or int(count) != self.control.seq or rows[5] != [self.cid, binding]
                or [row[1] for row in rows[:5]] != [os.getpid(), self.cases.pid, self.attached.pid,
                                                   self.front.pid, self.witness.pid]
                or self.trigger != (self.scenario if code else None) or self.revoked != bool(code)
                or self.session.recovered != (not code) or not self.reader_done or self.observer.returncode):
            raise ValueError("原监督、客户端或按因退出未证明")

        def receipt(stage, actual, received, expected):
            if read() != snapshot:
                raise ValueError("接收前原件变更")
            try:
                check_recovery_receipt(self, stage, actual, received, expected)
            finally:
                if read() != snapshot:
                    raise ValueError("接收返回时原件变更")

        self.verify_frames(original["frames"], original["decisions"])
        empty = self.scenario in TREE_EMPTY
        actual = dict(self.claim(False), clear=clear, trigger=self.trigger, closed=True,
                      exits=[self.attached.returncode, info["State"]["ExitCode"], int(exit_code),
                             self.reader.returncode, self.observer.returncode],
                      wait=None if empty else [self.session.child, 0], stdout_eof=not empty, stderr_eof=not empty,
                      records={k: [len(data), stamp[-1]] for k, (data, stamp) in snapshot.items()},
                      originals={k: original[k].decode("ascii") for k in self.exit_stamps})
        if not code:
            early, reported = tree_payload(tree_original(self.evidence / "early", 32768)[0])
            early_exit = tree_payload(tree_original(self.evidence / "early.exit", 1024)[0])
            if (early != self.claim(True) or verify_recovery(early, reported) != "tree_live"
                    or early_exit != [self.early_receiver, 125, "tree_live\n", ""]):
                raise ValueError("在场早报与原进程树不一致")
            for key, reason in (("wait", "tree_wait"), ("stdout_eof", "tree_stdout_eof"),
                                ("stderr_eof", "tree_stderr_eof"), ("ld", "tree_identity")):
                changed = actual.copy()
                if key == "ld":
                    changed[key] = actual["rust"]
                else:
                    del changed[key]
                receipt(reason, actual, changed, reason)
        receipt("complete", actual, actual, "complete")

    def failure(self, stage, error):
        # 本地只记固定阶段、顺序和数值。先锁停，原句柄全部收尾后才打印。
        self.monitor.pressure.stop("编译树监督中断")
        reason = ("eof" if isinstance(error, EOFError) else
                  "timeout" if isinstance(error, (TimeoutError, subprocess.TimeoutExpired)) else
                  "io" if isinstance(error, OSError) else "invalid")
        self.failures.append((monitor_ns(), stage, reason, getattr(error, "errno", None) or 0))

    def background(self, stage, action):
        try:
            return action()
        except BaseException as error:
            self.failure(stage, error)
            raise

    def close_tree(self, base, task):
        # 某一条原管道关闭失败，也必须等待原客户端并核对另一路及观察者。
        errors = []

        def collect(stage, action):
            try:
                return action()
            except BaseException as error:
                self.failure(stage, error)
                errors.append(error)
                return None

        collect("stdin", task.stdin.close)
        code = collect("client", lambda: task.wait(timeout=min(8, time_left(self.deadline))))
        rest = None
        status = "UNKNOWN" if code is None else str(code)
        collect("client_log", lambda: base.with_suffix(".exit").write_text(f"{monitor_ns()} {task.pid} {status}\n"))
        if code is not None:
            rest = b"" if task.stdout.closed else collect("stdout", lambda: task.stdout.read(4097))
            if rest is not None:
                collect("stdout_log", lambda: base.with_suffix(".stdout").write_bytes(rest))
        collect("close", task.stdout.close)
        if self.reader is not None and not self.reader_done:
            collect("reader", self.reader_exit)
        if errors:
            raise errors[0]
        if code is None or rest is None:
            raise ValueError("缺少原客户端退出或输出记录")
        return code, rest

    def run_case(self, databases):
        self.failures = deque()
        self.barrier_job = self.artifact_job = None
        try:
            self.run_tree(databases)
        except BaseException as error:
            self.failure("case", error)
            # 线程池此时已退出。只取原任务及原文件，不发起任何后续动作。
            for name, job in (("barrier", self.barrier_job), ("artifact", self.artifact_job)):
                if job is not None:
                    print("原任务", name, "failed" if job.exception() else "done", file=sys.stderr)
            for name in ("attached", "reader", "observer"):
                child = getattr(self, name, None)
                if child is not None:
                    print("原句柄", name, child.pid, child.returncode, file=sys.stderr)
            for name, path in (("diagnostic", getattr(self, "diag", None)),
                               ("independent", getattr(self, "independent", None))):
                if path is None:
                    continue
                try:
                    data = tree_bytes(path)
                    # 只复述看护写出的固定来源、角色、阶段及数字，不转印任意日志内容。
                    for line in data.split(b"\n"):
                        match = re.fullmatch(rb"fault (watch|cleanup|finish|observer) "
                                             rb"(current|link_fd|stat|inventory|residual|fd|marker|deadline) "
                                             rb"(rustc|ld|init|observer|owner|-) ([0-9]{1,10}) [0-9]{1,3} "
                                             rb"([0-9]{1,10}):[0-9]{1,10}:[0-9]{1,10}:[0-9]{1,20}", line)
                        if match:
                            source, phase, role, errno, pid = match.groups()
                            print("原退出故障", name, source.decode(), phase.decode(), role.decode(), int(pid),
                                  int(errno), file=sys.stderr)
                    if name == "diagnostic":
                        tree_diagnostic(data, self.scenario in TREE_EMPTY)
                    elif any(s.startswith(b"fault ") for s in data.splitlines()):
                        raise ValueError("独立观察失败")
                except (OSError, ValueError) as fault:
                    self.failure(name, fault)
            for failure in sorted(self.failures, key=lambda item: item[0]):
                print("编译树未决", *failure, file=sys.stderr, flush=True)
            raise

    def run_tree(self, databases):
        self.revoked = self.reader_done = False
        self.trigger = self.reader = None
        self.prepare()
        if self.database_identity() != databases or file_sha256(self.source.parent / "stop-watch") != self.image:
            raise ValueError("编译树准备期间工件或原两库变更")
        self.control = self.cases.begin()
        self.create()
        expected = 0 if self.scenario == "tree_normal" else 125
        with stop_observer(self) as observer, (self.evidence / "frames").open("x") as trace:
            self.observer = observer
            base, command = self.request("start", "--attach", "--interactive", self.cid)
            self.diag = base.with_suffix(".stderr")
            with self.diag.open("xb") as err, ThreadPoolExecutor(max_workers=1) as pool:
                self.check_command(("start",))
                task = self.attached = subprocess.Popen(command, env=self.env, cwd=self.evidence, stderr=err,
                                                        stdout=subprocess.PIPE, stdin=subprocess.PIPE, bufsize=0)
                try:
                    self.confirm_start(task)
                    self.start_observation()
                    self.exchange_tree(trace, pool)
                except BaseException as error:
                    self.failure("control", error)
                    raise
                finally:
                    code, rest = self.close_tree(base, task)
            self.frame_end = None
            if code != expected or rest or (self.front.poll() is not None) != (self.scenario == "tree_frontend"):
                raise ValueError("原始退出、后继计数或前端状态异常")
            info, = json.loads(self.run("inspect", "--type", "container", self.cid))
            check_metadata_container(info, self.cid, self.name, self.service, "exited", exit_code=expected)
            if info["State"]["Pid"] != 0:
                raise ValueError("退出后存在原 PID")
            clear = self.diagnostics(code)
        check_verification_locks()
        self.check_budget(databases)
        self.receive(clear, code, info)
        if self.scenario != TREE_CASES[-1] and self.run("rm", self.cid).strip().decode() != self.cid:
            raise ValueError("本例原对象释放未确认")
        time_left(self.deadline)


# §24.4.9 仅复算给定观测，不创建许可、进程或文件。§24.4.10 各端按本地起点计算相对 ns。
CARGO_WINDOW = 3600 * SECOND
CARGO_REFERENCE = ("cargo", "build", "--locked", "-p", "onlyalpha-fee", "--example", "reference")
CARGO_GAPS = (
    "核准的 Python 3.11 以上工具及原件基线", "按目标核实的闭包、归档与展开清单",
    "同机实读和各用途独立内存限额", "PID、临时峰值和排空保留", "独占写区及文件硬限",
    "输出、发送及阶段时限依据", "原组中断无保证，单进程 pidfd 的引导、权限与回收待证", "独立无损观察与末点交接",
)


@dataclass(frozen=True)
class CargoTarget:
    path: str
    alias: str
    window: int


def cargo_target(argv):
    if argv == LINUX_CHECKS["build"]:
        return CargoTarget("debug/OnlyAlpha", "debug/deps/OnlyAlpha-[a-f0-9]+", CARGO_WINDOW)
    if argv == CARGO_REFERENCE:
        return CargoTarget("debug/examples/reference", "debug/examples/reference-[a-f0-9]+", 600 * SECOND)
    raise ValueError("未核准的 Cargo 用途")


def cargo_sum(*values):
    if any(type(v) is not int or v < 0 for v in values):
        raise ValueError("预算缺失或单位错误")
    total = sum(values)
    if total >= 1 << 63:
        raise ValueError("预算缺失、单位错误或溢出")
    return total


@dataclass(frozen=True)
class CargoBootstrap:
    source: str
    purpose: tuple
    backend: str
    features: tuple
    crates: tuple
    flags: tuple
    files: tuple

    def check(self, purpose):
        # 只接受这个离线候选。linux_raw 不启用可选 libc/errno，目标不选 windows-sys。
        if self.purpose != purpose:
            raise ValueError("引导用途、冻结源或工具身份不符")
        if self.backend != "linux_raw" or self.features != ("std", "process", "fs", "event"):
            raise ValueError("引导特性或后端漂移")
        if (tuple((k, v) for k, v, _ in self.crates) !=
                (("rustix", "1.1.5"), ("bitflags", "2.13.2"), ("linux-raw-sys", "0.12.1"))
                or any(not re.fullmatch("[a-f0-9]{64}", sha) for _, _, sha in self.crates)):
            raise ValueError("引导依赖与候选闭包不符")
        if self.flags != ("--edition=2024", "--forbid", "unsafe_code", "--extern", "rustix=deps/librustix.rlib",
                          "-L", "dependency=deps", "source/stop_watch.rs", "-o", "/out/stop-watch"):
            raise ValueError("引导参数不符")
        paths = {"rustc": "bin/rustc", "cc": "bin/cc", "ld": "bin/ld", "sysroot": "sysroot.manifest",
                 "watch": "source/stop_watch.rs", "build.rs": "rustix/build.rs", "build-output": "rustix/output",
                 "rustix": "deps/librustix.rlib", "bitflags": "deps/libbitflags.rlib",
                 "linux-raw-sys": "deps/liblinux_raw_sys.rlib"}
        objects = set()
        size = 0
        for role, name, identity, kind, links, length, digest in self.files:
            if role not in paths or paths.pop(role) != name:
                raise ValueError("引导闭包路径、角色或数量不符")
            if (len(identity) != 2 or identity in objects or identity[0] != "baseline" or not cargo_sum(identity[1])
                    or kind != "regular-ro" or cargo_sum(links) != 1 or not cargo_sum(length)
                    or not re.fullmatch("[a-f0-9]{64}", digest)
                    or any(digest == sha for _, _, sha in self.crates)):
                raise ValueError("引导对象、链接、只读性或摘要错误")
            objects.add(identity)
            size = cargo_sum(size, length)
        if paths:
            raise ValueError("引导闭包不全")
        return size


@dataclass(frozen=True)
class CargoInputs:
    batch: str
    source: str
    tools: str
    closure: str
    python: tuple  # 实际路径、版本三元组、摘要
    argv: tuple
    image: str
    toolchain: str
    target: str
    cache: str
    files: tuple  # 按目标闭包独立推导的 (用途、相对路径、字节、摘要、模式)
    bootstrap: CargoBootstrap | None
    case: int  # 预先指定，不从原退出或请求次数推导

    def conditions(self):
        return (self.argv, self.source, self.tools, self.closure, self.python,
                self.image, self.toolchain, self.target, self.cache, self.bootstrap, self.case)

    def binding(self):
        # 仅对照内存中的两端挑战，不能作为许可或持久身份。
        return hashlib.sha256(repr((self.batch, self.conditions(), self.files)).encode()).digest()


def check_cargo_case(argv, case):
    if type(case) is not int or case not in (1, 2, 3, 7) or case == 7 and argv != CARGO_REFERENCE:
        raise ValueError("未覆盖的例号或构建用途不符")


def check_cargo_inputs(expected, actual, *, consumed, readonly, empty, max_files, max_bytes):
    """对照独立清点的只读原件和展开清单。不能据此证明真实依赖闭包或消费权。"""
    from dataclasses import replace

    if not isinstance(expected, CargoInputs) or not isinstance(actual, CargoInputs):
        raise ValueError("构建清单缺失")
    check_cargo_case(expected.argv, expected.case)
    check_cargo_case(actual.argv, actual.case)
    trusted, received = expected.bootstrap, actual.bootstrap
    if not isinstance(trusted, CargoBootstrap) or trusted.source != "independent":
        raise ValueError("看护引导未独立核准")
    if not isinstance(received, CargoBootstrap) or received.source != "inventory":
        raise ValueError("实收引导不可读")
    purpose = (actual.argv, actual.source, actual.tools, actual.image, actual.toolchain)
    trusted.check(purpose)
    size = received.check(purpose)
    if replace(trusted, source="inventory") != received:
        raise ValueError("实收引导清单不符")
    if (replace(expected, bootstrap=received) != actual
            or not re.fullmatch("[a-f0-9]{32}", actual.batch) or actual.batch in consumed
            or actual.image != LINUX_IMAGE
            or actual.toolchain != LINUX_TOOLCHAIN or actual.target != "cold"
            or actual.cache not in ("cold", "warm") or readonly is not True or empty is not True):
        raise ValueError("构建批次、装配或只读输入不符")
    cargo_target(actual.argv)
    path, version, digest = actual.python
    if (not Path(path).is_absolute() or str(Path(path)) != path or ".." in Path(path).parts
            or len(version) != 3 or any(type(n) is not int or n < 0 for n in version)
            or version[:2] < (3, 11) or any(not re.fullmatch("[a-f0-9]{64}", item)
                                          for item in (digest, actual.source, actual.tools, actual.closure))):
        raise ValueError("解释器或原件摘要不符")
    count = len(received.files) + len(actual.files)
    if count > cargo_sum(max_files):
        raise ValueError("构建输入文件过多")
    roles, names, parents = set(), set(), set()
    local = []
    for role, name, length, sha, mode in actual.files:
        p = Path(name)
        size = cargo_sum(size, length)
        if (not p.parts or p.is_absolute() or ".." in p.parts or str(p) != name
                or not re.fullmatch(r"[a-zA-Z0-9_./+-]+", name)
                or role == "local" and p.parts[0] in (".cargo", ".git")
                or role == "index" and length > 16 * MIB
                or role in ("archive", "expanded") and length > 64 * MIB
                or p in names or p in parents or any(parent in names for parent in p.parents)
                or not re.fullmatch("[a-f0-9]{64}", sha) or type(mode) is not int
                or mode not in ((0o644, 0o755) if role == "expanded" else (0o644,))):
            raise ValueError("构建原件路径冲突、模式或摘要错误")
        if role == "local":
            local.append(length)
        names.add(p)
        parents.update(p.parents)
        roles.add(role)
    if len(local) > 10_000 or sum(local) > 100_000_000:
        raise ValueError("冻结源码超出原限")
    if roles != {"local", "index", "archive", "expanded"} or not 0 < size <= cargo_sum(max_bytes):
        raise ValueError("目标依赖或展开上界未核实")
    return size, count


def cargo_deadline(now, remaining, reserves, *, cutoff=CARGO_WINDOW, stopped=None, window=CARGO_WINDOW):
    """remaining 从当前动作起按序列出未完工作。撤销传递、末核、留证和返回另计。"""
    if len(reserves) != 4 or not all(reserves):
        raise ValueError("缺少退出保留")
    cargo_sum(*reserves)
    delivery, *tail = reserves
    end = cargo_sum(window) - cargo_sum(*tail)
    if stopped is not None:
        if remaining or cargo_sum(stopped) > cargo_sum(now):
            raise ValueError("停点后仍有派发或停点时钟错误")
        deadline = min(end, cargo_sum(stopped, 10 * SECOND), cargo_sum(cutoff))
        action = 0
    else:
        if not remaining or not all(remaining):
            raise ValueError("缺少动作上界")
        action, *later = remaining
        deadline = min(cargo_sum(cutoff), end - cargo_sum(delivery, 10 * SECOND, *later))
    if cargo_sum(now, action) >= deadline:
        raise ValueError("动作或收尾达到截止")
    return deadline


@dataclass(frozen=True)
class CargoPeak:
    """常规校准只接受另批完整原件。分项仅诊断，不能加到整容器峰值。"""
    batch: str
    conditions: tuple
    phases: tuple  # 阶段号、累计峰值、匿名、文件、共享、内核、回收
    limit: int
    events: int
    stopped: str | None
    missing: tuple
    terminal: tuple
    pids: tuple
    storage: tuple  # 各盘与两路输出的实际峰值和原硬限

    def read(self, conditions, batch):
        if (not re.fullmatch("[a-f0-9]{32}", self.batch) or self.batch == batch
                or self.conditions != conditions or not conditions or self.stopped is not None
                or self.missing != () or cargo_sum(self.events) or len(self.phases) != 9
                or not cargo_terminal(self.terminal)):
            raise ValueError("缺少同条件完整峰值")
        cargo_pids(self.pids)
        areas = set()
        for name, used, cap in self.storage:
            if not name or name in areas or cargo_sum(used) >= cargo_sum(cap):
                raise ValueError("测量盘或日志峰值缺失、重复或触限")
            areas.add(name)
        if not {"host", "vm", "tmp", "stdout", "stderr"} <= areas:
            raise ValueError("缺少测量盘或日志原记录")
        peak = 0
        for seq, (number, high, anon, file, shared, kernel, reclaimed) in enumerate(self.phases, 1):
            if (cargo_sum(number) != seq or not 0 < cargo_sum(high) < cargo_sum(self.limit)
                    or high < peak or any(cargo_sum(v) > high for v in (anon, file, shared, kernel))
                    or shared > file):
                raise ValueError("阶段峰值缺失、回退或触限")
            cargo_sum(reclaimed)
            peak = high
        return peak


def cargo_capacity(limit, swap, pids, *, sample, conditions, extra, drain, batch, estimate=None):
    """只比较可核证的峰值或独立估算，不从受限样本反推测量额度。"""
    if estimate is None:
        if not isinstance(sample, CargoPeak):
            raise ValueError("缺少同条件完整峰值")
        peak = sample.read(conditions, batch)
    else:
        if sample is not None:
            raise ValueError("首次测量不得混用常规峰值")
        peak = cargo_sum(*estimate)
        if len(estimate) != 2 or not all(estimate):
            raise ValueError("缺少输入规模或同类工具开销")
    if (not extra or not drain or cargo_sum(peak, extra, drain) >= cargo_sum(limit)
            or cargo_sum(swap) != limit):
        raise ValueError("构建容器内存或收尾余量不足")
    return limit - peak - extra - drain, cargo_pids(pids)


def cargo_ceiling(available, total, free, projection):
    """RM-A 原双判之外的整数上界。D 用原投影的十进制值，严格小于，不能四舍五入。"""
    if not 1 < cargo_sum(available) <= cargo_sum(total):
        raise ValueError("缺少同机有效余量")
    return min((available - 1) // 2, cargo_db_ceiling(total, free, projection))


def cargo_db_ceiling(total, free, projection):
    from fractions import Fraction

    def size(value):
        match = re.fullmatch(r"(\d+(?:\.\d+)?)(B|KiB|MiB|GiB)", value)
        if not match:
            raise ValueError("CLI 单位不符")
        return Fraction(match[1]) * {"B": 1, "KiB": 1024, "MiB": MIB, "GiB": 1024 * MIB}[match[2]]

    if not 0 < cargo_sum(free) < cargo_sum(total) or len(projection) != 2:
        raise ValueError("缺少同机有效余量")
    used = 0
    for name, line in zip(DB_NAMES, projection):
        db, amount, op, cap = line.split()
        if db != name or op != "/" or cap != cli_size(total) or not 0 < size(amount) < size(cap):
            raise ValueError("双库 CLI 投影错误")
        used += size(amount)
    remaining = size(cli_size(total)) - used
    maximum = min(free - 1, (remaining.numerator - 1) // remaining.denominator)
    if maximum <= 0:
        raise ValueError("无可用内存额度")
    return maximum


def cargo_space(devices, writes, *, layout, binding, protected):
    """按底层设备合计剩余写入。VM 后备与宿主可在同一设备，tmpfs 另计入整体峰值。"""
    free = {}
    for device, available, floor, keep, files, keep_files in devices:
        if not device or device in free:
            raise ValueError("设备缺失或重复")
        free[device] = [cargo_sum(available) - cargo_sum(floor, keep), cargo_sum(files) - cargo_sum(keep_files)]
    pending = {"source", "registry", "workspace", "target", "tmp", "logs", "readback", "backing"}
    if len(protected) < 2 or len(set(protected)) != len(protected) or not all(protected):
        raise ValueError("缺少数据库卷和旧写区原身份")
    roots = set(protected)
    allocation = {}
    for role, device, root, batch, mode, blocks, block_bytes, metadata, directories in layout:
        required = "readonly" if role in ("source", "registry") else "exclusive-empty"
        if (role not in pending or role in allocation or not root or root in roots
                or batch != binding or mode != required or not cargo_sum(blocks)
                or not cargo_sum(block_bytes) or not cargo_sum(directories) or not cargo_sum(metadata)):
            raise ValueError("隔离原件、独占目录或分配单位不符")
        roots.add(root)
        allocation[role] = device, cargo_sum(blocks * block_bytes, metadata), directories
    used = set()
    for role, device, size, files, hard, hard_files in writes:
        if (role not in pending or device not in free or not 0 < cargo_sum(size) <= cargo_sum(hard)
                or not 0 < cargo_sum(files) <= cargo_sum(hard_files) or role == "tmp" and hard != 16 * MIB):
            raise ValueError("写区归属、硬限或临时目录上限错误")
        if (role not in allocation or device != allocation[role][0]
                or size < allocation[role][1] or files <= allocation[role][2]):
            raise ValueError("未覆盖底层分配块、目录或元数据")
        pending.remove(role)
        used.add(device)
        free[device][0] -= size
        free[device][1] -= files
        if min(free[device]) <= 0:
            raise ValueError("同一设备可用字节或文件数不足")
    if pending or used != free.keys():
        raise ValueError("未核对全部写区及后备空间")
    return free


@dataclass(frozen=True)
class CargoPair:
    phase: str | int  # 边界名或周期到期时刻
    clock: CargoClock
    start: int
    end: int
    cutoff: int
    before: tuple  # 引擎身份投影、原两库 inspect
    statistics: tuple
    after: tuple
    seq: int


def cargo_pairs(pairs, *, clock, engine, original, limit, dispatch, exited, candidate, closed,
                window=CARGO_WINDOW):
    """输入严格串行的双库观察。周期从派发算起，与退出重合时先结算周期点。"""
    if not isinstance(clock, CargoClock):
        raise ValueError("缺少双库原时钟")
    clock.check("host")
    if (not 0 < cargo_sum(dispatch) < cargo_sum(exited) < cargo_sum(closed) < window
            or candidate is not None and not exited < cargo_sum(candidate) < closed or not cargo_sum(limit)):
        raise ValueError("构建和退出时序不符")
    if (len(engine) != 4 or not re.fullmatch("[a-zA-Z0-9:-]+", engine[0])
            or engine[1:3] != ("linux", "2") or not cargo_sum(engine[3])):
        raise ValueError("引擎身份投影错误")
    phases = ["prepare", "compile", "artifact", "exit", "prepare", "dispatch"]
    phases.extend(range(dispatch + 5 * SECOND, exited + 1, 5 * SECOND))
    if candidate is not None:
        phases.extend(("candidate", "exit"))
    previous = (None, None)
    last = cost = 0
    for i, pair in enumerate(pairs):
        if (cargo_sum(pair.seq) != i + 1 or pair.clock != clock or i >= len(phases)
                or type(pair.phase) is not type(phases[i]) or pair.phase != phases[i]):
            raise ValueError("双库检查点缺失、重排或重复")
        start, end = cargo_sum(pair.start), cargo_sum(pair.end)
        begin, until = 0, dispatch
        if pair.phase == "candidate":
            begin, until = exited, candidate
        elif candidate is not None and i == len(phases) - 1:
            begin, until = closed, window
        elif type(pair.phase) is int:
            begin, until = pair.phase, min(pair.phase + 2 * SECOND, closed if candidate is None else candidate)
        if not max(last, begin) <= start < end < min(until, cargo_sum(pair.cutoff), start + 2 * SECOND):
            raise ValueError("双库检查点超期或交叠")
        for identity, raw in (pair.before, pair.after):
            if identity != engine or database_rows(raw) != original:
                raise ValueError("双库或 VM 身份变更")
        if len(pair.statistics) != 2:
            raise ValueError("双库原件数量不符")
        rows = [engine_payload(raw) for raw in pair.statistics]
        budget = OFFLINE_BUDGETS["bootstrap"][0] if i < 4 else limit
        previous, free, projection = check_stats_pair(rows, original, previous, engine[3], budget)
        if budget > cargo_db_ceiling(engine[3], free, projection):
            raise ValueError("双库 CLI 或精确余量不足")
        cost += end - start
        last = end
    if len(pairs) != len(phases):
        raise ValueError("双库检查点未完成")
    return len(phases), cost


def cargo_overhead(*, per_pair, per_frame, other, argv=LINUX_CHECKS["build"]):
    """不保留 info 原文。封装、投影、采样和有界拒绝记录须另有上界。"""
    if not all((per_pair, per_frame, other)):
        raise ValueError("监控或封装上界缺失")
    seconds = cargo_target(argv).window // SECOND
    frames = 1 + 2 * (2 * seconds + 6)
    pairs = 8 + seconds // 5
    gets = pairs * 2
    requests = gets * (len(stats_request("0" * 64)) + len(INFO_REQUEST))
    responses = gets * (MIB + 65536)
    control = frames * STOP_FRAME.size
    total = cargo_sum(control, requests, responses, cargo_sum(per_pair) * pairs,
                      cargo_sum(per_frame) * frames, other)
    return control, requests, responses, total


@dataclass(frozen=True)
class CargoExchange:
    """同端请求起点、本地判断、写毕和本地交互终点。另一端另存原样本。"""
    sent: int
    decided: int
    written: int
    received: int
    request: bytes
    response: bytes
    clock: CargoClock


def cargo_frames(initial, exchanges, **params):
    previous, expected, _, _ = cargo_history(initial, exchanges, **params)
    if expected is not None:
        raise ValueError("长会话没有完成 E、R 收尾")
    return previous


def cargo_history(initial, exchanges, *, session, owner, child, start, ready, clock, stopped=None,
                  window=CARGO_WINDOW):
    """只对照已给出的双向字节，不签发应答。ready 是本端完成收尾的时刻。"""
    if not isinstance(clock, CargoClock) or clock.domain not in ("host", "vm"):
        raise ValueError("控制时基不符")
    clock.check(clock.domain)
    binding, cid, token = session
    if (not 1 < cargo_sum(owner) < 2**31 or child is not None and not 1 < cargo_sum(child) < 2**31
            or owner == child
            or any(type(v) is not bytes or len(v) != n or not any(v)
                   for v, n in zip(session, (32, 32, 16)))
            or len(initial) != STOP_FRAME.size or not cargo_sum(start)):
        raise ValueError("长会话身份不全")
    magic, direction, action, seq, *identity, seed, pid, cargo = STOP_FRAME.unpack(initial)
    if ((magic, direction, action, seq, pid, cargo) != (b"OA01", b"M", b"I", 0, 0, 0)
            or tuple(identity) != session or not any(seed)):
        raise ValueError("长会话初始帧不符")
    seen = {seed}
    previous, last_tick, bound = start, None, None
    expected = b"H"
    end = window if stopped is None else min(window, cargo_sum(stopped))
    ticks = window // (SECOND // 2)
    for index, row in enumerate(exchanges, 1):
        if (row.clock != clock or index > ticks + 6 or expected is None or len(row.request) != STOP_FRAME.size
                or not previous <= cargo_sum(row.sent) <= cargo_sum(row.decided)
                <= cargo_sum(row.written) <= cargo_sum(row.received) < min(end, previous + 2 * SECOND)
                or row.sent == row.received):
            raise ValueError("长会话断流、重入、超量、撤销或到期")
        magic, direction, action, seq, key, container, nonce, challenge, pid, cargo = STOP_FRAME.unpack(row.request)
        if ((magic, direction, action, seq) != (b"OA01", b"L", expected, index)
                or (key, container, nonce) != (binding, cid, token) or challenge in seen
                or not any(challenge) or pid != owner or cargo != (child if index >= 5 else 0)
                or row.response[:5] != b"OA01M" or row.response[6:] != row.request[6:]):
            raise ValueError("长会话错序、重放或身份漂移")
        seen.add(challenge)
        decision = row.response[5:6]
        if action == b"B":
            bound = row.received
        if action == b"T":
            if (last_tick is not None and row.sent - last_tick < SECOND // 2
                    or index > ticks + 5):
                raise ValueError("长会话心跳追发或超量")
            last_tick = row.sent
        if action == b"T" and decision == b"E":
            if not bound < cargo_sum(ready) <= row.decided:
                raise ValueError("尚未核实整树退出和产物")
            expected = b"R"
        elif decision == action:
            expected = {b"H": b"P", b"P": b"A", b"A": b"C", b"C": b"B",
                        b"B": b"T", b"T": b"T", b"R": None}[action]
        else:
            raise ValueError("长会话撤销或响应不符")
        previous = row.received
    return previous, expected, seen, last_tick


@dataclass(frozen=True)
class CargoProcess:
    pid: int
    parent: int
    group: int
    start: int
    uid: int
    image: str
    cgroup: str
    directory: tuple


def check_cargo_group(leader, members):
    """不凭 PID 集合认领后代。原组外的监督者不能成为可中断对象。"""
    by_pid = {p.pid: p for p in members}
    if (len(by_pid) != len(members) or len(members) > 32 or leader not in members
            or leader.image != "cargo" or leader.pid != leader.group or leader.parent in by_pid or leader.parent <= 1
            or len({p.directory for p in members}) != len(members)):
        raise ValueError("原构建组身份不符")
    for p in members:
        if (not 1 < cargo_sum(p.pid) < 2**31 or cargo_sum(p.uid) != 65534 or not p.image or not p.cgroup
                or not cargo_sum(p.parent) or not cargo_sum(p.group) or p != leader and p.image == "cargo"
                or p.cgroup != leader.cgroup or p.group != leader.group or not cargo_sum(p.start)
                or len(p.directory) != 2 or not all(cargo_sum(n) for n in p.directory)):
            raise ValueError("构建成员身份不符")
        seen = set()
        while p != leader:
            if p.pid in seen or p.parent not in by_pid or by_pid[p.parent].start > p.start:
                raise ValueError("后代脱组、孤儿或父子关系冲突")
            seen.add(p.pid)
            p = by_pid[p.parent]


@dataclass(frozen=True)
class CargoClock:
    domain: str
    boot: str
    unit: str

    def check(self, domain):
        if self.domain != domain or not isinstance(self.boot, str) or not self.boot or self.unit != "ns":
            raise ValueError("单调时钟、启动实例或时间单位不符")


@dataclass(frozen=True)
class CargoScope:
    session: tuple
    locks: tuple
    namespace: int
    holder: CargoProcess
    observer: CargoProcess
    endpoints: tuple  # 控制、独立观察、末点采样、stdout、stderr 和写区的原对象
    host: CargoClock
    vm: CargoClock
    argv: tuple
    case: int
    origin: tuple  # 创建前记录的全序基数和字节偏移
    partitions: tuple  # 预绑定的 (CPU, 原计数, 原字节偏移)

    @property
    def producers(self):
        return tuple(cpu for cpu, _, _ in self.partitions)

    def check(self, leader, members):
        cargo_target(self.argv)
        check_cargo_case(self.argv, self.case)
        self.host.check("host")
        self.vm.check("vm")
        watch, reader = self.holder, self.observer
        if (not cargo_sum(self.namespace) or len(self.session) != 3
                or any(type(v) is not bytes or len(v) != n or not any(v)
                       for v, n in zip(self.session, (32, 32, 16)))
                or len(set(self.locks)) != len(self.locks) or len(self.locks) != 2 or not all(self.locks)
                or len(set(self.endpoints)) != len(self.endpoints) or len(self.endpoints) != 6
                or not all(self.endpoints) or bool(members) != (leader is not None)
                or members and (watch.pid != leader.parent or max(watch.start, reader.start) > leader.start)
                or (watch.image, reader.image) != ("watch", "observer")
                or watch.pid == reader.pid or watch.directory == reader.directory):
            raise ValueError("原会话、监督者或通道身份不符")
        if members:
            check_cargo_group(leader, members)
        for supervisor in (watch, reader):
            if (not 1 < cargo_sum(supervisor.pid) < 2**31 or not cargo_sum(supervisor.start)
                    or supervisor.uid != 65534 or not supervisor.cgroup or supervisor.cgroup != watch.cgroup
                    or members and (supervisor.cgroup != leader.cgroup or supervisor.group == leader.group)
                    or not cargo_sum(supervisor.group)
                    or len(supervisor.directory) != 2 or not all(cargo_sum(v) for v in supervisor.directory)
                    or any(p.pid == supervisor.pid or p.directory == supervisor.directory for p in members)):
                raise ValueError("监督者与原构建组未隔离")


@dataclass(frozen=True)
class CargoEvent:
    seq: int
    at: int
    clock: CargoClock
    scope: CargoScope
    action: str
    value: object = None
    occurred: int | None = None  # 延迟送达的停因，限本端原时基
    arbitration: int | None = None  # 第七例的首次可读与本地锁停须属于同次仲裁


@dataclass(frozen=True)
class CargoHandle:
    scope: CargoScope
    holder: CargoProcess
    leader: CargoProcess
    serial: int  # 唯一创建返回的仲裁序号，不是可重开的数字 fd
    flags: tuple


@dataclass(frozen=True)
class CargoRequest:
    handle: CargoHandle
    signal: str
    flags: int
    locks: tuple
    observer: CargoProcess


@dataclass(frozen=True)
class CargoStop:
    reason: str
    state: str  # waited 仅代表本端原 wait，完整收尾须另判
    attempts: int | None
    code: int | None
    eligible: bool
    faults: tuple
    conflict: bool
    entered: int | None
    result: int | str | None
    reserved: int | None


def cargo_stop(events, leader, members, *, scope, cutoffs):
    """只核对原仲裁顺序。两轴分别收紧截止，记录边界丢失时不把尝试次数猜成零。"""
    scope.check(leader, members)
    limits = dict(zip((scope.host, scope.vm), cutoffs))
    if len(cutoffs) != 2 or any(not 0 < cargo_sum(n) <= cargo_target(scope.argv).window for n in cutoffs):
        raise ValueError("缺少两端独立截止")
    stages = ("H", "P", "A", "C", "creating", "created", "B", "compile", "link")
    index = 0
    first = origin = code = handle = created = None
    reserved = entered = result = returned = pending = issued = None
    skipped = empty = exited = ready = waiting = uncertain = terminal = conflict = False
    draining = frontend = notified = False
    ready_round = None
    revoked = set()
    decisions, last, faults = {}, {}, []

    def allowed():
        return (scope.case != 7 and index >= 7 and draining and scope.host in revoked and scope.vm in revoked
                and not (uncertain or exited or ready or waiting or terminal))

    for seq, row in enumerate(events, 1):
        action, value, clock, at = row.action, row.value, row.clock, cargo_sum(row.at)
        if (cargo_sum(row.seq) != seq or row.scope != scope or clock not in limits
                or not at or at < last.get(clock, 0)):
            raise ValueError("仲裁断序、时基、锁或持有者漂移")
        last[clock] = at
        start = at if row.occurred is None else cargo_sum(row.occurred)
        if not 0 < start <= at or row.occurred is not None and action not in ("stop", "exit"):
            raise ValueError("原时刻缺失或非法回填")
        if action == "stop":
            if not isinstance(value, str) or not value:
                raise ValueError("停派首因缺失")
            if decisions.get(clock, 0) >= start:
                raise ValueError("撤销与派发同时发生或更早")
            faults.append((seq, clock, start, at, value))
            if origin is None or origin[0] == clock and start < origin[1]:
                first, origin = value, (clock, start)
            elif origin[0] != clock and (start != at or faults[0][2] != faults[0][3]):
                conflict = True
            # 未知原因不推定还有权限。前端退出与持锁仲裁者丢失分开处理。
            lost = value not in ("frontend-exit", "cancelled", "pressure", "timeout", "control-lost", "backpressure")
            if value == "exit-before-wait":
                if ready and (not cargo_sum(ready_round) or cargo_sum(row.arbitration) != ready_round):
                    raise ValueError("首次可读与锁停缺少同次仲裁证据")
                lost = (scope.case != 7 or clock != scope.vm or index != len(stages) or not ready
                        or len(faults) != 1 or waiting or exited or reserved is not None or start != at)
            if value == "conflict" or lost and entered and (
                    clock == scope.vm and start <= entered or clock != scope.vm and start != at):
                conflict = True
            revoked.add(clock)
            limits[clock] = min(limits[clock], cargo_sum(start, 10 * SECOND))
            uncertain |= lost or conflict or at >= limits[clock]
            continue
        if at >= limits[clock]:
            if not first or action in ("reserve", "enter") or action in stages and action != "created":
                raise ValueError("派发或中断达到本端截止")
            uncertain = True
        if action == "issue":
            if (first or issued or clock != scope.host or index not in (1, 2, 3)
                    or value != stages[index] or exited or waiting):
                raise ValueError("仲裁许可重放或撤销后派发")
            if clock in decisions and at >= decisions[clock] + 2 * SECOND:
                raise ValueError("连续许可超过本端原截止")
            decisions[clock] = at
            issued = value
        elif action in stages:
            if (index >= len(stages) or action != stages[index] or terminal or exited or waiting or ready
                    or first and action != "created" or action == "created" and value != leader
                    or clock != scope.vm or action == "B" and handle is None):
                raise ValueError("撤销后派发、许可重放或创建错绑")
            if action in ("P", "A", "C"):
                if issued != action:
                    raise ValueError("缺少原许可或消费重放")
                issued = None
            if action == "created":
                created = seq
            if action in ("H", "P", "A", "C", "creating", "B"):
                if pending and at >= pending:
                    raise ValueError("消费迟于原许可截止")
                decisions[clock] = at
                pending = min(limits[clock], at + 2 * SECOND)
            index += 1
        elif action == "pidfd":
            flags = ("cloexec", "exclusive", "waitable")
            if (index != 6 or first or handle or clock != scope.vm or waiting or exited
                    or value != CargoHandle(scope, scope.holder, leader, created, flags)):
                raise ValueError("原句柄错绑、重开或无法独占回收")
            handle = value
        elif action == "drain":
            if not first or draining or clock != scope.vm or scope.vm not in revoked:
                raise ValueError("排空通知缺少撤销或重复")
            draining = True
        elif action == "notify":
            if (scope.case != 7 or clock != scope.vm or first != "exit-before-wait" or not draining
                    or notified or waiting or not ready):
                raise ValueError(f"退出通知切点错误，原首因 {first}")
            notified = True
        elif action == "frontend":
            if not draining or frontend or clock != scope.host or scope.host not in revoked:
                raise ValueError("未先撤销并通知排空")
            frontend = True
        elif action == "deadline":
            if not first or at < limits[clock]:
                raise ValueError("截止未到或未锁停")
            uncertain = True
        elif action == "lost":
            if not first:
                raise ValueError("失证未锁停")
            conflict |= clock == scope.vm and at == entered
            uncertain = True
        elif action in ("empty", "observed"):
            if (terminal or clock != scope.vm or value != scope.observer
                    or action == "empty" and (not first or index >= 5)
                    or action == "observed" and code is None):
                raise ValueError("独立终态或零创建证据不符")
            empty = action == "empty"
            terminal = True
        elif action in ("exit", "ready", "waiting", "wait"):
            if (clock != scope.vm or index < 6 or action == "exit" and exited
                    or action != "exit" and code is not None or action == "waiting" and waiting
                    or action == "ready" and (ready or handle is None)):
                raise ValueError("退出与原创建或 wait 冲突")
            if entered and start <= (returned or entered):
                conflict = uncertain = True
            if action == "wait":
                actor, code = value
                if actor != leader or type(code) is not int or not -64 <= code <= 255 or not waiting:
                    raise ValueError("原 wait 归属或状态不符")
            elif value != leader:
                raise ValueError("组长身份发生变化")
            waiting |= action == "waiting"
            exited |= action == "exit"
            ready |= action == "ready"
            if action == "ready":
                ready_round = row.arbitration
        elif action in ("reserve", "enter", "skip", "return"):
            if action == "return" and (type(value) is not tuple or len(value) != 2):
                raise ValueError("返回缺少原请求或原结果")
            req = value[0] if action == "return" else value
            if (not handle or clock != scope.vm or req != CargoRequest(handle, "SIGINT", 0, scope.locks, scope.observer)
                    or type(req.flags) is not int):
                raise ValueError("单进程请求身份不符")
            if action == "reserve":
                if reserved or not allowed():
                    raise ValueError("占用竞争或重复")
                reserved = at
            elif action == "return":
                if not entered or returned:
                    raise ValueError("返回缺少原调用或重复")
                result, returned = value[1], at
                if type(result) is not int or result != 0:
                    uncertain = True
                if exited or waiting or ready:
                    conflict = uncertain = True
            elif not reserved or entered or skipped:
                raise ValueError("缺少占用或重复请求")
            elif action == "skip":
                skipped = True
            elif not allowed():
                raise ValueError("定向中断竞争或失权")
            else:
                entered = at
        elif action == "atomic":
            raise ValueError("拒绝原组投递")
        else:
            raise ValueError("未识别的停派事件")
    if not first:
        raise ValueError("未记录停派")
    attempts = 1 if entered else None if reserved and not skipped else 0
    if (uncertain or attempts is None or entered and returned is None or terminal and not draining
            or (exited or waiting or ready or entered) and (code is None or not terminal)):
        state = "unresolved"
    elif empty:
        state = "empty"
    elif code is not None:
        state = "waited"
    else:
        state = "inflight" if index >= 2 or issued else "unresolved"
    return CargoStop(first, state, attempts, code, allowed() and not reserved, tuple(faults), conflict,
                     entered, result, reserved)


def cargo_streams(chunks, expected, limits, total):
    """超过任一额度后只排空，不缓存正文，不把截断的部分当作完整原件。"""
    streams = {"stdout", "stderr"}
    try:
        if (limits.keys() != streams or expected.keys() != streams or not cargo_sum(total)
                or not all(cargo_sum(limit) for limit in limits.values())):
            raise ValueError("输出上界或分路缺失")
    except ValueError:
        deque(chunks, maxlen=0)  # 原有输入仍需排空，不能采信截断件。
        raise
    digests = {key: hashlib.sha256() for key in streams}
    lengths = dict.fromkeys(streams, 0)
    closed = set()
    first = None
    for key, data in chunks:
        if key not in streams or key in closed:
            first = first or "输出错绑或 EOF 后仍有数据"
        elif data is None:
            closed.add(key)
        elif type(data) is not bytes or not data:
            first = first or "输出丢失"
        elif not first:
            lengths[key] += len(data)
            if lengths[key] > limits[key] or sum(lengths.values()) > total:
                first = "输出越界"
            else:
                digests[key].update(data)
    if first or closed != streams:
        raise ValueError(first or "输出缺少 EOF")
    if expected != {k: (lengths[k], digests[k].hexdigest()) for k in streams}:
        raise ValueError("输出原文长度或摘要不符")


@dataclass(frozen=True)
class CargoFile:
    binding: bytes
    path: str
    device: int
    inode: int
    uid: int
    mode: int
    nlink: int
    links: tuple
    length: int
    digest: str


def cargo_readback(binding, original, before, after, chunks, copy, limit, *, target):
    """对照本批目标与独立回读。只接受已逐个核实指向同一对象的链接。"""
    if (original != before or original != after or original.binding != binding
            or original.path != target.path or not stat.S_ISREG(original.mode)
            or original.uid != 65534 or not cargo_sum(original.inode) or not cargo_sum(original.device)
            or not 0 < cargo_sum(original.length) <= cargo_sum(limit)
            or original.links.count(original.path) != 1 or len(original.links) != cargo_sum(original.nlink)
            or len(set(original.links)) != len(original.links)
            or any(name != original.path and not re.fullmatch(target.alias, name)
                   for name in original.links)):
        raise ValueError("候选归属、路径、链接或长度不符")
    for stream in (chunks, copy):
        length, digest = 0, hashlib.sha256()
        for chunk in stream:
            if type(chunk) is not bytes or not chunk or length + len(chunk) > original.length:
                raise ValueError("候选读取越界")
            digest.update(chunk)
            length += len(chunk)
        if length != original.length or digest.hexdigest() != original.digest:
            raise ValueError("候选不完整或读回不符")


@dataclass(frozen=True)
class CargoWitness:
    scope: CargoScope
    reader: CargoProcess
    channel: str
    events: tuple  # 源序号、VM 刻度、动作、完整身份和原父或退出状态
    gone: dict
    inventory: tuple
    writers: tuple
    raw: tuple  # 独立读取的原字节记录，不从另一条路径取摘要
    span: tuple  # 本路读取的源端首字节和尾后偏移
    ranges: tuple  # 各分区起止序号、原始偏移和本路读到的逐条原件


@dataclass(frozen=True)
class CargoPartition:
    cpu: int
    clock: CargoClock
    baseline: int
    attempts: int
    succeeded: int
    lost: int
    final: int
    span: tuple
    records: tuple  # 分区序号、独立来源全序号及原始字节

    def checked_range(self, clock):
        begin, end = self.span
        if (self.clock != clock or cargo_sum(self.lost) or cargo_sum(self.succeeded) != len(self.records)
                or cargo_sum(self.baseline, self.succeeded) != cargo_sum(self.final)
                or cargo_sum(self.attempts) != self.final):
            raise ValueError("分区时基、计数、末条或丢失异常")
        offset, previous = cargo_sum(begin), 0
        for local, (number, seq, raw) in enumerate(self.records, self.baseline + 1):
            if (cargo_sum(number) != local or cargo_sum(seq) <= previous
                    or type(raw) is not bytes or not raw):
                raise ValueError("分区序号重置、重复或原文缺失")
            previous = seq
            offset = cargo_sum(offset, len(raw))
        if offset != cargo_sum(end):
            raise ValueError("分区字节范围不符")
        return self.cpu, self.baseline, self.final, self.span, self.records


@dataclass(frozen=True)
class CargoExitNotice:
    """独立读端所见的原会话、最后共同挑战、在途字节和两端原通知。仅用于第七例。"""
    scope: CargoScope
    handle: CargoHandle
    flags: int
    poll: tuple
    arbitration: int
    host: tuple
    vm: tuple
    pending: tuple
    in_flight: tuple  # 宿主收到的 T，若已应答还须带写毕与 VM 归档的两份原文
    order: tuple  # 同一 VM 原序中的退出、首次可读、锁停、排空、通知、等待、回收和观察
    received: int
    terminal: tuple


@dataclass(frozen=True)
class CargoJournal:
    """合成的受保护源范围。两路接收者无权提供源端的尝试数、丢失数和终止边界。"""
    scope: CargoScope
    channel: str
    access: tuple
    opened: int
    closed: int
    baseline: int
    attempts: int
    final: int
    lost: int
    events: tuple
    requests: tuple  # 原系统调用边界、对象、原返回
    inventory: tuple
    writers: tuple
    samples: tuple
    streams: tuple
    raw: tuple
    span: tuple  # 源端起始、结束字节偏移
    partitions: tuple[CargoPartition, ...]
    order: tuple  # 独立全序来源对每条记录给出的 (分区, 分区序号)，不按到达时间归并
    overlap: tuple = ()  # 独立记录的退出交接及交接两侧原采样
    eof: tuple = ()  # VM 轴上的两路 EOF，分别与原进程树终态核对
    receipt: tuple | CargoExitNotice = ()

    def check(self, scope, first, last):
        rights = ((scope.holder, scope.endpoints[0], ("request-original", "wait-original")),
                  (scope.observer, scope.endpoints[1], ("observe-only",)),
                  ("independent", scope.endpoints[2], ("record-only",)))
        if (self.scope != scope or self.channel != scope.endpoints[2] or self.access != rights
                or self.inventory != () or self.writers != ()):
            raise ValueError("源端范围、权限或残留异常")
        if (not 0 < cargo_sum(self.opened) < first <= last < cargo_sum(self.closed)
                or cargo_sum(self.lost) or cargo_sum(self.final) != cargo_sum(self.baseline, len(self.events))
                or self.final != cargo_sum(self.attempts)):
            raise ValueError("源端计数、末条或原事件范围不完整")
        begin, end = self.span
        if (len(self.raw) != len(self.events) or any(type(row) is not bytes or not row for row in self.raw)
                or cargo_sum(begin, sum(map(len, self.raw))) != cargo_sum(end)):
            raise ValueError("源端原字节范围不完整")
        if (len(scope.origin) != 2 or any(type(v) is not int for v in scope.origin)
                or (self.baseline, begin) != scope.origin):
            raise ValueError("源端字节范围偏离预绑定起点")
        if (not scope.producers or len(set(scope.producers)) != len(scope.producers)
                or any(type(v) is not int or v < 0 for row in scope.partitions for v in row)
                or any(not isinstance(p, CargoPartition) or type(p.cpu) is not int for p in self.partitions)
                or tuple(p.cpu for p in self.partitions) != scope.producers):
            raise ValueError("未覆盖预绑定分区")
        ranges = tuple(p.checked_range(scope.vm) for p in self.partitions)
        if tuple((p.cpu, p.baseline, p.span[0]) for p in self.partitions) != scope.partitions:
            raise ValueError("分区范围偏离预绑定起点")
        by_key = {(p.cpu, local): (seq, raw) for p in self.partitions for local, seq, raw in p.records}
        if (len(by_key) != len(self.raw) or len(self.order) != len(self.raw)
                or any(type(cpu) is not int or type(local) is not int or
                       by_key.pop((cpu, local), None) != (seq, raw)
                       for seq, ((cpu, local), raw) in enumerate(zip(self.order, self.raw), self.baseline + 1))):
            raise ValueError("缺独立因果或分区与全序原件冲突")
        return ranges


class CargoIsolation(ValueError):
    """只记录接收方的隔离决定。首错不可撤销，后续原件只能补充可证明的去向。"""

    def __init__(self, reason, seq, *, remaining=(), followup=()):
        super().__init__(reason)
        self.seq = seq
        self.remaining = remaining
        self.followup = followup
        self.state = "unresolved"
        self.requests = self.successors = self.accepted = 0
        self.outer = "failure"
        self.stop_batch = True


def cargo_orphan_tail(scope, rows, root, live, zombies, writers):
    """首错之后独立比对仍在场的原对象。没有确切记录就不推定收养、写入或回收。"""
    init = (scope.namespace, 1)
    active = set(live.values()) - {root}
    exited = zombies | {root}
    opened = writers.copy()
    adopted = set()
    for _, _, kind, p, detail in rows:
        if kind == "write" and p in active and p in opened and detail == scope.endpoints[5]:
            continue
        if kind == "writer-close" and p in active and p in opened and detail == scope.endpoints[5]:
            opened.remove(p)
        elif (kind == "adopt" and p in active and p.parent == root.pid and p not in adopted
              and detail == init):
            adopted.add(p)
        elif (kind == "exit" and p in active and type(detail) is int and -64 <= detail <= 255
              and p not in opened and not any(q.parent == p.pid for q in active | exited)):
            active.remove(p)
            exited.add(p)
        elif kind == "reap" and p in exited:
            if p == root:
                parent = scope.holder
            elif p in adopted:
                parent = init
            else:
                parent = next((q for q in active if q.pid == p.parent), None)
            if parent is None or detail != parent:
                return None
            exited.remove(p)
        else:
            return None
    # 原父退出时已失去的回收关系不可补正。未知去向保留在 exited 中。
    if active or opened or root in exited or adopted & exited:
        return None
    return rows


def cargo_tree_exit(scope, actors, waits, owner, observer, *, first, last, journal, expected=0):
    """退出和原父回收分开归账。任何缺失、重复、孤儿或待收僵尸都不算收尾。"""
    if not isinstance(journal, CargoJournal):
        raise ValueError("缺少原事件范围")
    ranges = journal.check(scope, first, last)
    scope.check(actors[0] if actors else None, actors)
    if actors:
        leader = actors[0]
        if (waits != ((leader, expected),) or type(waits[0][1]) is not int
                or type(expected) is not int or not -64 <= expected <= 255):
            raise ValueError("缺少唯一原 Cargo wait")
    elif waits != () or journal.events != () or journal.requests != () or expected is not None:
        raise ValueError("零创建与原件冲突")
    previous = first
    for seq, (number, at, kind, actor, detail) in enumerate(journal.events, journal.baseline + 1):
        if cargo_sum(number) != seq or not previous <= cargo_sum(at) <= last:
            raise ValueError("进程事件断序或超出观察期")
        # 无持久格式。合成源的每一条都保留完整字节，用于识别截断、拼接和事件替换。
        if journal.raw[seq - journal.baseline - 1] != repr((number, at, kind, actor, detail)).encode():
            raise ValueError("事件解释与源端原字节不符")
        previous = at
    for proof, reader, channel in ((owner, scope.holder, scope.endpoints[0]),
                                   (observer, scope.observer, scope.endpoints[1])):
        if not isinstance(proof, CargoWitness):
            raise ValueError("缺少独立见证")
        if proof.events != journal.events or proof.raw != journal.raw:
            size = min(len(proof.events), len(journal.events), len(proof.raw))
            at = next((i for i in range(size) if proof.events[i] != journal.events[i]
                       or proof.raw[i] != journal.raw[i]), size)
            raise CargoIsolation("进程事件与源端原件冲突", journal.baseline + 1 + at)
        if proof.span != journal.span or any(type(offset) is not int for offset in proof.span):
            raise ValueError("两路原字节范围与源端不符")
        if proof.ranges != ranges:
            raise ValueError("分区范围或逐条读取与源端冲突")
        if (proof.scope != scope or proof.reader != reader or proof.channel != channel
                or proof.inventory != () or proof.writers != () or proof.gone.keys() != set(actors)):
            raise ValueError("身份、全量清点、原目录或写端不符")
        for actor, (directory, error, path) in proof.gone.items():
            if (directory != actor.directory or type(error) is not int or error not in (2, 3)
                    or path != "absent"):
                raise ValueError("原目录 stat 与当前路径不符")
    live, zombies, threads = {}, set(), {}
    writers = set()
    # 当前源不区分同号线程的两次创建。缺少唯一身份时不能推断为同一条线程。
    used_ids = {p.pid for p in (*actors, scope.holder, scope.observer)}
    births = iter(actors)
    for seq, at, kind, actor, detail in journal.events:
        if kind == "born" and actor == next(births, None) and actor.pid not in threads:
            parent = scope.holder if actor == actors[0] else live.get(actor.parent)
            if parent is None or detail != parent:
                raise ValueError("父进程不在场或创建者错绑")
            live[actor.pid] = actor
        elif kind == "thread" and live.get(actor.pid) == actor:
            if not 1 < cargo_sum(detail) < 2**31 or detail in used_ids:
                raise ValueError("线程身份重叠或复用")
            used_ids.add(detail)
            threads[detail] = actor
        elif kind == "thread-exit" and threads.pop(cargo_sum(detail), None) == actor:
            continue
        elif kind in ("writer-open", "writer-close") and live.get(actor.pid) == actor:
            if (scope.case != 7 or detail != scope.endpoints[5] or (actor in writers) != (kind == "writer-close")):
                raise ValueError("写端身份或持有区间错误")
            if kind == "writer-open":
                writers.add(actor)
            else:
                writers.remove(actor)
        elif kind == "exit" and live.get(actor.pid) == actor:
            if (type(detail) is not int or not -64 <= detail <= 255
                    or actor == actors[0] and detail != expected):
                raise ValueError("源端退出与 wait 不符")
            if actor in writers:
                raise ValueError("退出时写端仍在场")
            direct = tuple(p for p in actors if p.parent == actor.pid)
            active = tuple(p for p in direct if p.pid in live)
            waiting = tuple(p for p in direct if p in zombies)
            if active or waiting:
                remaining = active, waiting, tuple(p for p in actors if p in writers)
                tail = journal.events[seq - journal.baseline:]
                followup = cargo_orphan_tail(scope, tail, actor, live, zombies, writers)
                reason = "父先退仍有活子进程" if active else "父先退仍有待收子进程"
                raise CargoIsolation(reason, seq, remaining=remaining, followup=followup)
            if actor in threads.values():
                raise ValueError("进程退出时仍有线程")
            del live[actor.pid]
            zombies.add(actor)
        elif kind == "reap" and actor in zombies:
            parent = scope.holder if actor == actors[0] else live.get(actor.parent)
            if parent is None or detail != parent:
                raise ValueError("原父回收身份不符")
            zombies.remove(actor)
        else:
            raise ValueError("映像变更、脱组、重复回收或身份复用")
        if len(live) + len(threads) + len(zombies) + 2 > 32:
            raise ValueError("树内 PID 越界")
    if live or threads or zombies or next(births, None) is not None:
        raise ValueError("原树尚未退出或回收")


def cargo_handoff(scope, peer, journal, streams):
    tail, departed, final_seq, terminal_at = peer.handoff
    if (not peer.samples or peer.samples[0].end > peer.opened or tail != scope.endpoints[2]
            or not peer.exited < cargo_sum(departed) <= peer.ready < peer.last
            or cargo_sum(final_seq) != len(peer.samples) or cargo_sum(terminal_at) != peer.last):
        raise ValueError("独立末点通道未在开工前就绪")
    if (journal.opened > peer.samples[0].start or journal.closed != peer.last
            or journal.samples != peer.samples or peer.samples[-1].end != terminal_at
            or not any(s.phase == "exit" and s.end == peer.exited for s in journal.samples)
            or journal.streams != (() if streams is None else
                                   tuple(zip(scope.endpoints[3:5], (streams[k] for k in ("stdout", "stderr")))))):
        raise ValueError("源端与交接采样或输出范围冲突")
    # 观察者只证明退出前的共同区间。预绑定的末段读端另证跨过退出和所有写者关闭的终点。
    before = next((r for r in reversed(peer.samples) if r.end <= departed), None)
    after = next((r for r in peer.samples if r.end > departed), None)
    if (before is None or after is None or not before.end <= departed < after.start
            or journal.overlap != (scope.vm, tail, peer.opened, before, departed, after, terminal_at)
            or before.seq + 1 != after.seq):
        raise ValueError("独立交接区间或观察者退出与原件冲突")
    if streams is None:
        if journal.eof != ():
            raise ValueError("零创建混入输出")
    elif len(journal.eof) != 2 or not all(
            journal.events[0][1] <= cargo_sum(at) <= peer.exited for at in journal.eof):
        raise ValueError("两路 EOF 时刻缺失或超出观察范围")
    return departed


@dataclass(frozen=True)
class CargoSample:
    seq: int
    clock: CargoClock
    phase: str
    start: int
    end: int
    value: object
    channel: str
    pids: tuple = ()  # VM 原 max、当前、峰值、事件及收尾保留


def cargo_pids(pids):
    maximum, current, high, events, reserve = pids
    if (cargo_sum(maximum) != 32 or cargo_sum(high, reserve) > maximum
            or not 0 < cargo_sum(current) <= high or not reserve or cargo_sum(events)):
        raise ValueError("PID 预算或限额事件异常")
    return maximum - high - reserve


def cargo_monitor(samples, *, clock, channel, boundaries, window, pairs=(), vm=None, fault=False):
    """每次只复算一个时钟域。VM 只使用原样本，不能拿宿主收到应答的时间充数。"""
    clock.check("host" if vm is None else "vm")
    names = ("dispatch", "bound", "exit", "accept")
    if fault:
        names = ("dispatch", "stop", "exit", "closed") if len(boundaries) == 4 else (
            "dispatch", "bound", "stop", "exit", "closed")
    if not channel or len(boundaries) != len(names) or any(a >= b for a, b in zip(boundaries, boundaries[1:])):
        raise ValueError("缺少补样边界或原通道")
    pending = deque(zip(names, boundaries))
    intervals = [(p.start, p.end) for p in pairs]
    if vm is None:
        host = MemoryWindow()
    else:
        cid, total, limit, grants, pids = vm
        if (pairs or len(grants) not in ((0, 3) if fault else (4,))
                or any(a >= b for a, b in zip(grants, grants[1:]))):
            raise ValueError("跨轴成本或许可时序错误")
        releases = deque(grants)
        pressure = LinuxPressure()
        pressure.vm_total = total
    tick = last = high = 0
    for seq, row in enumerate(samples, 1):
        start, at, phase = cargo_sum(row.start), cargo_sum(row.end), row.phase
        if (row.clock != clock or cargo_sum(row.seq) != seq or row.channel != channel
                or not last <= start < at < window or not pending or not start
                or last and at - last > 2 * SECOND):
            raise ValueError("采样区间、时基、序号或通道异常")
        periodic = phase == "tick"
        if periodic:
            if not tick <= start < at < tick + SECOND or at >= pending[0][1]:
                raise ValueError("定时采样缺失或错序")
            tick += SECOND
        elif (phase, at) != pending.popleft() or tick <= at:
            raise ValueError("边界补样或定时点不全")
        if vm is None:
            if not isinstance(row.value, MemorySample) or row.value.ns != at or row.pids:
                raise ValueError("宿主读数与采样轴不符")
            host.record(row.value, periodic=periodic)
            if phase == "dispatch":
                host.jobs("build")
        else:
            while releases and releases[0] < at:
                if not last or releases[0] > start:
                    raise ValueError("派发时 Linux 读数不确定")
                pressure.check(work=True)
                releases.popleft()
            cargo_pids(row.pids)
            if not high <= row.pids[2] <= pids[2] or row.pids[-1] != pids[-1]:
                raise ValueError("PID 峰值越界、回退或保留变更")
            high = row.pids[2]
            # 纯内存核算复用相同判定，避免真实停派日志和本机时钟混入合成轨迹。
            pressure._decide(cid, limit, *pressure.parse(row.value, host=True),
                             interval=(start, at), final=phase in ("accept", "closed"))
            pressure.check(work=phase in ("dispatch", "accept") or bool(releases and releases[0] == at))
        intervals.append((start, at))
        last = at
    if pending or vm is not None and releases:
        raise ValueError("末次补样缺失")
    union = end = 0
    for a, b in sorted(intervals):
        union += max(0, b - max(end, a))
        end = max(end, b)
    return union


@dataclass(frozen=True)
class CargoPeer:
    scope: CargoScope
    initial: bytes
    exchanges: tuple
    samples: tuple
    watch: CargoWitness
    observation: CargoWitness
    opened: int
    hello: int
    exited: int
    ready: int
    last: int
    stopped: int | None
    handoff: tuple  # 开工前绑定的原通道、观察退出、末帧序号与容器退出
    archive: tuple = ()  # VM 已撤销，保留未消费应答的送达时刻和原字节


@dataclass(frozen=True)
class CargoClosure:
    prechecked: int
    frozen: int
    hello: int
    waits: tuple
    observed: int  # 宿主收到两路完整树退出、wait、EOF 和清点原文
    observer: tuple  # 原观察客户端句柄、退出时刻、原码
    exited: int
    candidate: int | None
    ready: int
    closed: int
    accepted: int | None
    terminal: tuple
    stopped: int | None
    journal: CargoJournal
    outstanding: tuple = ()  # 最多一条在途 T 的宿主收件和写毕原文


@dataclass(frozen=True)
class CargoBudget:
    reference: CargoInputs
    inventory: dict
    devices: tuple
    writes: tuple
    memory: dict
    stages: tuple
    reserves: tuple
    overhead: dict
    work: tuple  # 各阶段除同步阻塞外的必要工作时间
    layout: tuple  # 原只读挂载、独占写区及底层分配
    protected: tuple  # 两库卷与所有原写区，按挂载对象身份排除
    measurement: tuple | None = None  # 独立清单，不能转成常规样本

    def measurement_items(self, limit, streams, artifact):
        """每一项均由独立原件核准，按批次和用途核对，单位不能换算或默认补零。"""
        amounts = (limit, self.memory["swap"], self.memory["extra"], self.memory["drain"], *self.memory["estimate"])
        for name, value in zip(("limit", "swap", "extra", "drain", "input", "tools"), amounts):
            yield name, "bytes", value
        for device, available, floor, keep, files, keep_files in self.devices:
            for name, n in (("available", available), ("floor", floor), ("keep", keep)):
                yield f"{device}.{name}", "bytes", n
            yield f"{device}.files", "entries", files
            yield f"{device}.keep_files", "entries", keep_files
        for role, device, root, _, _, blocks, block_bytes, metadata, dirs in self.layout:
            for key, n, unit in (("blocks", blocks, "blocks"), ("block_size", block_bytes, "bytes"),
                                 ("metadata", metadata, "bytes"), ("dirs", dirs, "entries")):
                yield f"{device}.{role}.{root}.{key}", unit, n
        for name, n in zip(("max", "current", "high", "events", "reserve"), self.memory["pids"]):
            yield "pid." + name, "tasks" if name != "events" else "events", n
        for i, values in enumerate((self.stages, self.reserves, self.work)):
            for j, n in enumerate(values):
                yield f"time.{i}.{j}", "ns", n
        for role, device, size, files, hard, hard_files in self.writes:
            for name, n, unit in (("needed", size, "bytes"), ("entries", files, "entries"),
                                  ("hard", hard, "bytes"), ("inodes", hard_files, "entries")):
                yield f"{device}.{role}.{name}", unit, n
        for key, n in (*self.overhead.items(), *streams[2].items(), ("output", streams[3]),
                       ("candidate", artifact[-1]), ("input_files", self.inventory["max_files"]),
                       ("input_bytes", self.inventory["max_bytes"])):
            yield key, "files" if key == "input_files" else "bytes", n

    def check(self, actual, limit, streams, artifact):
        check_cargo_inputs(self.reference, actual, **self.inventory)
        target = cargo_target(actual.argv)
        if (set(streams[2]) != {"stdout", "stderr"} or not all(cargo_sum(n) for n in streams[2].values())
                or not cargo_sum(streams[3]) or not cargo_sum(artifact[-1])):
            raise ValueError("输出和产物上限缺失")
        cargo_sum(*self.stages, *self.work)
        if (len(self.stages) != 9 or len(self.work) != 9 or self.stages[2] > 60 * SECOND
                or self.stages[5] > 12 * SECOND or self.stages[7] > 8 * SECOND
                or self.work[0] < 5 * SECOND or any(not 0 < w < b for w, b in zip(self.work, self.stages))):
            raise ValueError("阶段上界未覆盖全部动作")
        cargo_deadline(0, self.stages, self.reserves, window=target.window)
        if any(v < n * SECOND for v, n in zip(self.reserves, (2, 4, 8, 3))):
            raise ValueError("未覆盖撤销、末核、留证和返回保留")
        binding = actual.binding()
        fields = {"swap", "pids", "sample", "extra", "drain"}
        if (set(self.memory) not in (fields, fields | {"estimate"})
                or set(self.overhead) != {"per_pair", "per_frame", "other"}):
            raise ValueError("构建资源上界字段或用途错误")
        if "estimate" in self.memory:
            if (not self.measurement or self.memory["sample"] is not None
                    or not isinstance(self.memory["estimate"], tuple) or len(self.memory["estimate"]) != 2):
                raise ValueError("首测缺少独立清单或混用样本")
            required = {}
            for k, unit, n in self.measurement_items(limit, streams, artifact):
                if k in required:
                    raise ValueError("首测上界身份冲突")
                required[k] = (unit, cargo_sum(n))
            for key, unit, value, identity, source in self.measurement:
                if (binding != identity or not re.fullmatch("[a-f0-9]{64}", source)
                        or required.pop(key, None) != (unit, cargo_sum(value))):
                    raise ValueError("首测来源、用途、单位或上限不符")
            if required:
                raise ValueError("首测上界有缺项")
        elif self.measurement is not None:
            raise ValueError("常规预算不得混入首测")
        cargo_capacity(limit, batch=actual.batch, conditions=actual.conditions(), **self.memory)
        cargo_space(self.devices, self.writes, layout=self.layout, binding=binding, protected=self.protected)
        _, _, _, retained = cargo_overhead(argv=actual.argv, **self.overhead)
        areas = {role: (needed, files) for role, _, needed, files, _, _ in self.writes}
        identities = {"baseline", *(row[2] for row in actual.bootstrap.files)}
        if identities.intersection(self.protected) or any(row[2] in identities for row in self.layout):
            raise ValueError("引导根与原件或写区重叠")
        for role in ("source", "registry"):
            sizes = [n for kind, _, n, _, _ in actual.files if (kind == "local") == (role == "source")]
            if role == "registry":
                sizes.extend(row[5] for row in actual.bootstrap.files)
            dirs = next(row[-1] for row in self.layout if row[0] == role)
            if sum(sizes) > areas[role][0] or len(sizes) + dirs > areas[role][1]:
                raise ValueError("原件或展开内容超过所在写区预算")
        if (areas["logs"][0] < cargo_sum(retained, streams[-1])
                or min(areas["target"][0], areas["readback"][0]) < cargo_sum(artifact[-1])):
            raise ValueError("输入、输出或留证超过写区预算")
        return target

    def timeline(self, ends, pairs, window):
        start = 0
        costs = []
        for i, end in enumerate(ends):
            deadline = cargo_deadline(start, self.stages[i:], self.reserves, window=window)
            cost = sum(max(0, min(p.end, end) - max(p.start, start)) for p in pairs)
            if (not start < cargo_sum(end) < min(deadline, start + self.stages[i])
                    or cargo_sum(cost, self.work[i]) > end - start):
                raise ValueError(f"第 {i + 1} 阶段同步阻塞超预算或时间倒退")
            costs.append(cost)
            start = end
        return tuple(costs)


def cargo_terminal(terminal):
    return (terminal == (("watch", 0), ("client", 0), ("container", 0), ("restart", 0), ("oom", 0))
            and all(type(code) is int for _, code in terminal))


def verify_cargo_trace(inputs, *, budget, session, initial, exchanges, actors, closure, streams, artifact,
                       pairs, engine, original, limit, samples, scope, peer):
    """只核对内存原件。先把两路输出排空，撤销和任一证据缺口均阻断接纳。"""
    cargo_streams(*streams)
    target = budget.check(inputs, limit, streams, artifact)
    window = target.window
    binding, cid, _ = session
    c = closure
    output_root = next(root for role, _, root, *_ in budget.layout if role == "target")
    if (not actors or inputs.binding() != binding or scope.session != session or peer.scope != scope
            or scope.argv != inputs.argv or scope.endpoints[5:] != (output_root,)
            or not 7 <= len(exchanges) <= window // (SECOND // 2) + 6
            or not 8 <= len(pairs) <= 8 + window // (5 * SECOND)
            or len(exchanges) != len(peer.exchanges) or peer.initial != initial):
        raise ValueError("构建用途或观察范围错误")
    if c.stopped is not None or peer.stopped is not None:
        raise ValueError("已撤销，不得接纳")
    if scope.case != 1 or inputs.case != 1:
        raise ValueError("非正常例号不得接纳")
    if c.outstanding != () or peer.archive != ():
        raise ValueError("正常收尾混入在途记录")
    leader = actors[0]
    # 只按唯一挑战关联两端。各端的四个时刻均是本端原记录，不由对方时间平移得出。
    for host, remote in zip(exchanges, peer.exchanges):
        if (host.request, host.response) != (remote.request, remote.response):
            raise ValueError("两端原挑战或应答不一致")
    args = dict(session=session, owner=leader.parent, child=leader.pid, window=window)
    sealed = cargo_frames(initial, exchanges, start=c.hello, ready=c.ready, clock=scope.host, **args)
    remote_seal = cargo_frames(peer.initial, peer.exchanges, start=peer.hello, ready=peer.ready,
                               clock=scope.vm, **args)
    dispatch, bound = exchanges[1].written, exchanges[4].received
    channel, observed_exit, status = c.observer
    if (cargo_sum(c.prechecked) < 5 * SECOND
            or not bound < cargo_sum(c.exited) <= cargo_sum(c.observed) <= pairs[-2].start
            or not pairs[-2].end < cargo_sum(c.candidate) < cargo_sum(c.ready)
            or c.frozen > pairs[0].start or not pairs[4].end <= c.hello <= exchanges[0].sent
            or pairs[5].end > exchanges[1].decided or channel != scope.endpoints[1]
            or not c.observed < cargo_sum(observed_exit) <= c.ready or cargo_sum(status)):
        raise ValueError("原观察者身份、退出或收尾时序不符")
    vm = peer.exchanges
    if (not 0 < cargo_sum(peer.opened) < peer.hello or not vm[4].received < cargo_sum(peer.exited)
            < cargo_sum(peer.ready) <= vm[-2].sent or not remote_seal < cargo_sum(peer.last) < window):
        raise ValueError("VM 观察交接、退出或收尾时序不符")
    cargo_tree_exit(scope, actors, c.waits, peer.watch, peer.observation,
                    first=vm[3].received, last=peer.exited, journal=c.journal)
    if (c.journal.requests != () or c.journal.receipt != () or peer.watch.events[0][1] > vm[4].sent
            or peer.watch.events[-2][1] <= vm[4].received):
        raise ValueError("正常原组长不在场或存在中断请求")
    cargo_readback(binding, *artifact, target=target)
    if (not sealed < c.closed < cargo_sum(c.accepted) < window
            or c.accepted >= window - cargo_sum(*budget.reserves[1:]) or not cargo_terminal(c.terminal)):
        raise ValueError("原退出、重启、OOM 或外层截止不符")
    count, cost = cargo_pairs(pairs, clock=scope.host, engine=engine, original=original, limit=limit,
                              dispatch=dispatch, exited=c.exited, candidate=c.candidate, closed=c.closed,
                              window=window)
    if pairs[-1].end >= c.accepted:
        raise ValueError("退出检查晚于接纳")
    costs = budget.timeline((c.prechecked, c.frozen, pairs[3].end, dispatch, c.exited, c.candidate,
                             c.ready, sealed, c.accepted), pairs, window)
    if sum(costs) != cost:
        raise ValueError("阶段同步阻塞缺项")
    host_union = cargo_monitor(samples, clock=scope.host, channel=scope.endpoints[0], window=window,
                               boundaries=(dispatch, bound, c.exited, c.accepted), pairs=pairs)
    grants = tuple(r.received for r in vm[1:4]) + (vm[-2].received,)
    departed = cargo_handoff(scope, peer, c.journal, streams[1])
    # 只借用已经逐字节核对过的 T。VM 本地事件必须先于请求，宿主在收到同一挑战后
    # 才能确认该事件。两端都在相邻心跳之间时，不能靠数值相近猜测先后。
    for remote_at, host_at in ((peer.exited, c.exited), (departed, observed_exit)):
        if not any(remote_at < remote.sent and host.received < host_at
                   for remote, host in zip(vm[5:-1], exchanges[5:-1])):
            raise ValueError("缺少证明退出先后的原挑战")
    vm_union = cargo_monitor(peer.samples, clock=scope.vm, channel=scope.endpoints[2], window=window,
                             boundaries=(vm[1].received, vm[4].received, peer.exited, peer.last),
                             vm=(cid.hex(), engine[3], limit, grants, budget.memory["pids"]))
    return dict(pairs=count, stats=count * 2, info=count * 2, synchronous_pair_ns=cost, stage_ns=costs,
                host_wall_ns=c.accepted, host_union_ns=host_union, vm_union_ns=vm_union)


def cargo_interrupted_prefix(scope, leader, initial, local, peer, closure, pending):
    """核实实际完成的前缀。只有预绑定的第七例允许没有未答 T。"""
    remote = peer.exchanges
    empty = leader is None
    if (peer.initial != initial or empty and (len(local), len(remote)) != (2, 1)
            or not empty and (len(local) != len(remote) or not 5 <= len(remote)
                              < cargo_target(scope.argv).window // (SECOND // 2) + 5)
            or any((a.request, a.response) != (b.request, b.response) for a, b in zip(local, remote))):
        raise ValueError("故障前缀身份或完整应答不符")
    args = dict(session=scope.session, owner=scope.holder.pid, child=None if empty else leader.pid,
                window=cargo_target(scope.argv).window, ready=None)
    cargo_history(initial, local, clock=scope.host, start=closure.hello, stopped=closure.stopped, **args)
    previous, action, seen, tick = cargo_history(peer.initial, remote, clock=scope.vm, start=peer.hello,
                                               stopped=peer.stopped, **args)
    if scope.case == 7:
        if (action != b"T" or not previous < peer.stopped < previous + 2 * SECOND
                or not local[-1].received < closure.stopped < local[-1].received + 2 * SECOND):
            raise ValueError("最后共同挑战与原停点不符")
        if pending == ():
            return None
    if type(pending) is not tuple or len(pending) != 3:
        raise ValueError("缺失或多个未答请求")
    sent, raw, fragment = pending
    if (type(raw) is not bytes or type(fragment) is not bytes or fragment or len(raw) != STOP_FRAME.size
            or action != (b"P" if empty else b"T")):
        raise ValueError("未答请求或残帧不符")
    magic, side, key, seq, *session, nonce, owner, pid = STOP_FRAME.unpack(raw)
    if ((magic, side, key, seq) != (b"OA01", b"L", action, len(remote) + 1)
            or tuple(session) != scope.session or not any(nonce) or nonce in seen
            or owner != scope.holder.pid or pid != (0 if empty else leader.pid)
            or empty and raw != local[-1].request or tick is not None and sent - tick < SECOND // 2
            or not previous <= cargo_sum(sent) < peer.stopped < previous + 2 * SECOND
            or not local[-1].received < closure.stopped < local[-1].received + 2 * SECOND):
        raise ValueError("唯一未答请求错绑、追发或超时")
    return raw


def cargo_exit_notice(scope, events, peer, closure, local, pending, departed, finished):
    """只核原进程退出后、唯一 wait 之前的本地撤销。两轴之间用原挑战和独立通知关联。"""
    journal, vm = closure.journal, peer.exchanges
    notice = journal.receipt
    # 宿主收件可与 VM 回收交错，VM 不得等宿主。其余顺序由同轴的原仲裁确定。
    trail = [r for r in events if r.clock == scope.vm]
    if ([r.action for r in trail] != [
            "H", "P", "A", "C", "creating", "created", "pidfd", "B", "compile", "link", "ready",
            "stop", "drain", "notify", "waiting", "wait", "observed"]
            or [r.action for r in events if r.clock == scope.host] != ["issue", "issue", "issue", "stop"]
            or any(r.value is not None for r in trail
                   if r.action in ("creating", "compile", "link", "drain", "notify"))):
        raise ValueError("第七例撤销切点或仲裁顺序不符")
    steps = {r.action: r for r in trail}
    handle = steps["pidfd"].value
    stopped = peer.stopped
    # 第七例还要从原件定位 7B 的目标父子与可核实的写区持有区间。
    compilers = [p for _, at, action, p, parent in journal.events if action == "born" and p.image == "rustc"
                 and at == steps["compile"].at and parent == handle.leader]
    linkers = [p for _, at, action, p, parent in journal.events if action == "born" and p.image == "ld"
               and at == steps["link"].at and parent in compilers]
    if (len(compilers) != 1 or len(linkers) != 1
            or not any(kind == "writer-open" and p == linkers[0] for _, _, kind, p, _ in journal.events)):
        raise ValueError("第七例原父子或链接器写端区间缺失")
    exit_row, wait_row = journal.events[-2:]
    if (journal.requests != () or closure.waits != ((handle.leader, 0),)
            or exit_row[2:] != ("exit", handle.leader, 0) or wait_row[2:] != ("reap", handle.leader, scope.holder)
            or not vm[3].received < steps["creating"].at <= journal.events[0][1] <= steps["created"].at
            <= steps["pidfd"].at <= vm[4].sent
            or not vm[4].received < steps["compile"].at <= steps["link"].at <= exit_row[1] <= steps["ready"].at
            or vm[-1].received >= steps["ready"].at or pending and pending[0] >= steps["ready"].at
            or steps["wait"].at != wait_row[1]
            or steps["notify"].seq >= next(r.seq for r in events if r.clock == scope.host and r.action == "stop")):
        raise ValueError("第七例后代、原退出、零请求或唯一回收不符")
    order = (exit_row[1], *(r.at for r in trail[-7:]))
    terminal = (peer.exited, departed, peer.last, closure.exited, closure.observed, closure.observer[1],
                closure.closed, finished)
    if (type(closure.outstanding) is not tuple or type(peer.archive) is not tuple
            or not isinstance(notice, CargoExitNotice) or notice.scope != scope or notice.handle != handle
            or cargo_sum(notice.flags) or notice.poll != ("POLLIN",) or notice.order != order
            or cargo_sum(notice.arbitration) != steps["ready"].arbitration
            or notice.received != closure.stopped or notice.terminal != terminal
            or notice.host != local or notice.vm != vm or notice.pending != pending
            or notice.in_flight != closure.outstanding + peer.archive):
        raise ValueError("第七例原通知、首次可读或原挑战漂移")
    # 在途 T 与最后共同应答分开计。宿主只收未答，或已答但 VM 在撤销后只作归档。
    sent, archive = closure.outstanding, peer.archive
    if not pending:
        if sent or archive:
            raise ValueError("未发请求混入在途字节")
        return
    if (len(sent) not in (2, 4) or type(sent[1]) is not bytes or sent[1] != pending[1]
            or not local[-1].received <= cargo_sum(sent[0]) < closure.stopped):
        raise ValueError("在途 T 送达或身份不符")
    if len(sent) == 2 and not archive:
        return
    if (len(sent) != 4 or len(archive) != 2 or type(sent[3]) is not bytes
            or not sent[0] <= cargo_sum(sent[2]) < closure.stopped or sent[3] != b"OA01M" + pending[1][5:]
            or type(archive[1]) is not bytes or archive[1] != sent[3]
            or not stopped < cargo_sum(archive[0]) <= peer.exited):
        raise ValueError("在途应答越过撤销或归档不全")


def verify_cargo_fault(inputs, *, budget, session, initial, exchanges, actors, closure, streams, artifact,
                       pairs, engine, original, limit, samples, scope, peer, events, pending, finished):
    """故障只能证明预期命中与收尾。缺证直接拒绝，不能走候选读取和正常接纳。"""
    c, vm = closure, peer.exchanges
    if inputs.case != 7 and (c.outstanding != () or peer.archive != ()):
        raise ValueError("故障例号混入第七例在途字节")
    empty, seventh = inputs.case == 2, inputs.case == 7
    if inputs.case not in (2, 3, 7) or inputs.case != scope.case or empty == bool(actors):
        raise ValueError("故障例号与预绑定范围或原创建不符")
    leader = None if empty else actors[0]
    if empty:
        if streams[:2] != (None, None):
            raise ValueError("零创建不应出现输出")
    else:
        cargo_streams(*streams)
    window = budget.check(inputs, limit, streams, artifact).window
    if (session != scope.session or inputs.binding() != session[0] or inputs.argv != scope.argv
            or peer.scope != scope or not isinstance(c.journal, CargoJournal)
            or scope.endpoints[5] != next(row[2] for row in budget.layout if row[0] == "target")
            or len(artifact) != 1 or c.candidate is not None or c.accepted is not None
            or c.stopped is None or peer.stopped is None):
        raise ValueError("故障收尾错批、缺撤销或混入成功候选")
    raw = cargo_interrupted_prefix(scope, leader, initial, exchanges, peer, c, pending)
    dispatch = exchanges[1].written
    cutoffs = (min(dispatch + budget.stages[4], window - sum(budget.reserves[1:])),
               min(vm[0].received + budget.stages[4], window - sum(budget.reserves[1:])))
    # 第七例宿主从已被 VM 消费的最后共同应答写毕起算，不等退出通知到达再给十秒。
    host_start = exchanges[-1].written if seventh else c.stopped
    decision = cargo_stop(events, leader, actors, scope=scope, cutoffs=cutoffs)
    for end, stop, cutoff in zip((finished, peer.last), (host_start, peer.stopped), cutoffs):
        try:
            cargo_deadline(end, (), budget.reserves, cutoff=cutoff, stopped=stop, window=window)
        except ValueError as error:
            raise ValueError(f"{error}，原首因 {decision.reason}") from error
    if (decision.state != ("empty" if empty else "waited") or decision.conflict or decision.eligible
            or decision.attempts != (0 if empty or seventh else 1)
            or seventh and (decision.reserved is not None or decision.code != 0 or decision.result is not None)
            or not (empty or seventh) and decision.result != 0):
        raise ValueError("未决、失权或未获唯一原请求")
    controls = [(scope.vm, vm[0].received, "H", None), (scope.host, dispatch, "issue", "P")]
    if not empty:
        controls.append((scope.vm, vm[1].received, "P", None))
        for i, grant in ((2, "A"), (3, "C")):
            controls.extend(((scope.host, exchanges[i].written, "issue", grant),
                             (scope.vm, vm[i].received, grant, None)))
        controls.append((scope.vm, vm[4].received, "B", None))
    if seventh:
        stops = [(scope.vm, peer.stopped, peer.stopped, "exit-before-wait"),
                 (scope.host, c.stopped, c.stopped, "cancelled")]
    else:
        stops = [(scope.host, c.stopped, c.stopped, "cancelled" if empty else "frontend-exit"),
                 (scope.vm, peer.stopped, peer.stopped, "cancelled")]
    if ([(r.clock, r.at, r.action, r.value) for r in events if r.action in ("H", "issue", "P", "A", "C", "B")]
            != controls or len(decision.faults) != 2
            or [(clock, start, at, cause) for _, clock, start, at, cause in decision.faults] != stops
            or any(r.at > (peer.exited if r.clock == scope.vm else c.exited) for r in events)):
        raise ValueError("控制前缀与撤销或原仲裁不一致")
    channel, observer_exit, status = c.observer
    if (c.terminal != (("watch", 125), ("client", 125), ("container", 125), ("restart", 0), ("oom", 0))
            or any(type(code) is not int for _, code in c.terminal) or channel != scope.endpoints[1]
            or cargo_sum(status) or len(pairs) < 6 or not 5 * SECOND <= c.prechecked < c.frozen <= pairs[0].start
            or not pairs[4].end <= c.hello or not pairs[5].end <= exchanges[1].decided
            or not c.stopped < c.exited <= c.observed < observer_exit <= c.ready < c.closed < finished
            or not 0 < peer.opened < peer.hello < peer.stopped < peer.exited):
        raise ValueError("故障外层原退出、观察或时序不符")
    journal = c.journal
    cargo_tree_exit(scope, actors, c.waits, peer.watch, peer.observation, first=vm[-1 if empty else 3].received,
                    last=peer.exited, journal=journal, expected=decision.code)
    departed = cargo_handoff(scope, peer, journal, streams[1])
    actions = {r.action: r for r in events}
    if seventh:
        cargo_exit_notice(scope, events, peer, c, exchanges, pending, departed, finished)
    else:
        if "frontend" not in actions or not actions["drain"].seq < actions["frontend"].seq:
            raise ValueError("排空和原前端通知缺失")
        # 只在各自原时基内比对通知。跨端关联依赖预绑定通道上的同一请求与原仲裁。
        if journal.receipt != (session, scope.endpoints[2], raw, pending[0], c.stopped, peer.stopped,
                               actions["drain"].at, actions["frontend"].at, peer.exited, c.exited, c.observed,
                               departed, observer_exit, peer.last, c.closed, decision.reason, scope.locks,
                               () if empty else ("frontend", 0, scope.holder, scope.observer, "client-live")):
            raise ValueError("独立退出通知与原挑战因果缺失")
        if not empty:
            entered, returned = actions["enter"], actions["return"]
            if (journal.requests != ((entered.value, entered.at, returned.at, decision.result),)
                    or not actions["frontend"].seq < actions["reserve"].seq
                    or not peer.stopped < decision.reserved <= entered.at <= returned.at < journal.events[-2][1]
                    or not vm[3].received < actions["creating"].at <= journal.events[0][1] <= actions["created"].at
                    <= actions["pidfd"].at <= vm[4].sent or actions["wait"].at != journal.events[-1][1]
                    or "ready" not in actions or not journal.events[-2][1] <= actions["ready"].at <= actions["wait"].at):
                raise ValueError("原进程请求、绑定或回收与独立源不符")
    cargo_pairs(pairs, clock=scope.host, engine=engine, original=original, limit=limit, dispatch=dispatch,
                exited=c.stopped, candidate=None, closed=c.closed, window=window)
    budget.timeline((c.prechecked, c.frozen, pairs[3].end, dispatch), pairs, window)
    # P 未消费时没有 B。已绑定后即使撤销，两端仍须各有该次绑定的补样。
    host_prefix = (dispatch,) if empty else (dispatch, exchanges[4].received)
    vm_prefix = (pending[0],) if empty else (vm[1].received, vm[4].received)
    cargo_monitor(samples, clock=scope.host, channel=scope.endpoints[0], window=window, pairs=pairs, fault=True,
                  boundaries=(*host_prefix, c.stopped, c.exited, finished))
    releases = () if empty else tuple(r.received for r in vm[1:4])
    cargo_monitor(peer.samples, clock=scope.vm, channel=scope.endpoints[2], window=window, fault=True,
                  boundaries=(*vm_prefix, peer.stopped, peer.exited, peer.last),
                  vm=(session[1].hex(), engine[3], limit, releases, budget.memory["pids"]))
    if seventh:
        hit = decision.reason == "exit-before-wait"
    elif empty:
        hit = decision.reason == "cancelled"
    else:
        # 原编译器在首停时已经在场，且保持到请求返回。其他退出只记收尾。
        active = {p for _, at, kind, p, _ in journal.events if kind == "born" and at < peer.stopped}
        active.difference_update(p for _, at, kind, p, _ in journal.events if kind == "exit" and at <= returned.at)
        hit = (decision.reason == "frontend-exit" and decision.code == -2 and "frontend" in actions
               and "compile" in actions and any(p.image == "rustc" for p in active))
    return decision.reason, "empty" if empty else "reaped", decision.attempts, decision.code, hit


def check_development_handoff():
    """仅使用临时目录及合成交接，不读取登录，不调用 Docker 或签发程序。"""
    from unittest.mock import patch

    def refused(fn, *args):
        try:
            fn(*args)
        except (OSError, ValueError):
            return
        raise ValueError("本机交接反例意外放行")

    with tempfile.TemporaryDirectory() as directory, patch.object(Path, "home", return_value=Path(directory).resolve()):
        root = Path.home() / ".config/onlyalpha/dev-33/current/storage"
        root.parent.mkdir(mode=0o700, parents=True)
        root.mkdir(mode=0o700)
        lane = root / "diagnostics"
        lane.mkdir(mode=0o700)
        batch = lane / "local"
        batch.mkdir(mode=0o700)
        artifacts = Path.home() / "artifacts"
        artifacts.mkdir(mode=0o700)
        records = {name: name.encode() for name in HANDOFF_FILES}
        for name, raw in records.items():
            (artifacts / name).write_bytes(raw)
            (artifacts / name).chmod(0o400)

        def write(purpose="admission", originals=records):
            write_development_handoff("diagnostics", "local", purpose, artifacts, originals)

        for purpose in ("admission", "queue", "process"):
            (batch / purpose).mkdir(mode=0o700)
        (batch / "spot").symlink_to(batch / "queue", target_is_directory=True)
        refused(write, "spot")
        refused(write, "../local/queue")
        refused(preparation_directory, "diagnostics", "../local", "queue")
        refused(preparation_directory, "formal", "local", "process")
        refused(write, "queue", {})
        refused(write, "queue", {**records, "extra": b"x"})
        refused(write, "queue", {**records, HANDOFF_FILES[0]: b"changed"})
        if (batch / "queue/approved").exists():
            raise ValueError("未通过原件核查却创建了交接目录")

        # 在第二件持久化时中断。保留原目录，下一次不得自动补齐。
        with patch.object(os, "fsync", side_effect=[None, OSError("interrupted")]):
            refused(write, "queue")
        partial = batch / "queue/approved"
        refused(write, "queue")
        if {p.name for p in partial.iterdir()} != set(HANDOFF_FILES[:2]) or (lane / "allocation").exists():
            raise ValueError("未决交接被覆盖、补写或启用")

        barrier = threading.Barrier(2, timeout=5)

        def compete():
            barrier.wait()
            try:
                write()
            except FileExistsError:
                return False
            return True

        with ThreadPoolExecutor(max_workers=2) as workers:
            futures = [workers.submit(compete) for _ in range(2)]
            if sum(task.result() for task in futures) != 1:
                raise ValueError("同一配对应当只有一个交接写入者")
        approved = batch / "admission/approved"
        check_handoff(approved, artifacts, records)
        refused(write)
        refused(check_handoff, artifacts, artifacts)
        (approved / "extra").touch()
        refused(check_handoff, approved, artifacts)
        (approved / "extra").unlink()
        name = HANDOFF_FILES[0]
        (approved / name).unlink()
        refused(check_handoff, approved, artifacts)
        (approved / name).hardlink_to(artifacts / name)
        refused(check_handoff, approved, artifacts)
        (approved / name).unlink()
        (approved / name).symlink_to(artifacts / name)
        refused(check_handoff, approved, artifacts)
        (approved / name).unlink()
        (approved / name).write_bytes(b"wrong")
        (approved / name).chmod(0o400)
        refused(check_handoff, approved, artifacts)
        (lane / "allocation").write_bytes(b"local\n")
        (lane / "allocation").chmod(0o400)
        refused(write, "process")
        extra = batch / ".completion.preparing"
        extra.mkdir(mode=0o700)
        write("completion")
        check_handoff(extra / "approved", artifacts, records)
        if (batch / "completion").exists():
            raise ValueError("自动交接不能直接公布新增用途")


def check_cargo_examples():
    """合成边界回归。无登记、引擎、构建、系统信号或可消费的控制会话。"""
    from dataclasses import replace
    from types import SimpleNamespace
    from unittest.mock import patch

    check_development_handoff()

    def reject(reason, fn, *args, **kw):
        try:
            fn(*args, **kw)
        except ValueError as error:
            if reason in str(error):
                return
            raise
        raise ValueError(f"离线反例意外放行 {reason}")

    # 交接前只收紧本轮创建且摘要相符的私有文件。交接后拒绝再放宽。
    with tempfile.TemporaryDirectory() as root, patch.object(sys, "platform", "darwin"):
        context = PreparationContext(SimpleNamespace(path=Path(root).resolve() / "progress.jsonl"))
        data = b'{"sample":1}'
        digest = hashlib.sha256(data).hexdigest()
        name = context.directory.name
        context.environment(PREPARATION, {})
        path = context.directory / f"{digest}.json"
        path.write_bytes(b"wrong")
        path.chmod(0o600)
        created = Case("linux", "admission", PREPARATION)
        facts = [f"preparation created {name} {digest}"]
        reject("摘要", context.confirm, created, facts)
        if stat.S_IMODE(path.stat().st_mode) != 0o600:
            raise ValueError("错误摘要不得触发封存")
        path.write_bytes(data)
        path.chmod(0o640)
        reject("权限", context.confirm, created, facts)
        path.chmod(0o600)
        context.confirm(created, facts)
        if role_record(path) != data:
            raise ValueError("交接封存改变了原文")
        path.chmod(0o600)
        reject("权限", context.environment, RECHECK, {})
        path.chmod(0o400)
        path.unlink()
        path.symlink_to(context.directory.parent / "other")
        reject("类型", context.read, seal=True)

    # 普通用途与编译器故障注入分开。八项专项缺口不因普通构建审批而消失。
    if len(set(CARGO_GAPS)) != 8 or any(not item for item in CARGO_GAPS):
        raise ValueError("编译器故障专项的八项缺口清单不完整")
    reject("例号", check_cargo_case, LINUX_CHECKS["build"], 7)
    check_cargo_case(CARGO_REFERENCE, 7)
    # 纯选择对照不调用 Cargo 或 Docker。普通构建只按实际目标和输入检查。
    if linux_build_request("build") != LINUX_CHECKS["build"]:
        raise ValueError("普通构建命令不符")
    reject("用途", linux_build_request, "unknown")
    reject("输入", linux_worker_inputs, {"unknown"})
    for platform, owner, private, expected in (
        ("linux", 1, True, True), ("linux", 315, False, True), ("mac", 315, False, True),
        ("linux", 315, True, False), ("linux", 1, False, False), ("mac", 1, True, False),
        ("linux", True, True, False), ("linux", 0, False, False), ("other", 315, False, False),
    ):
        if probe_owner(platform, owner, private) != expected:
            raise ValueError("测试进程 PID 与实际运行方式错绑")
    reject("重复", parse_pair_fields, "ONLYALPHA_X=1\nONLYALPHA_X=2\n")
    reject("重复", parse_pair_fields, "PATH=/tmp\n")
    reject("越权", preflight_payload, {"ONLYALPHA_DEPLOYMENT_ISSUER_FILE": "wrong"})
    reject("用途", require_isolated_role, "unknown")
    desktop = {"HostNetworkingEnabled": True, "SettingsVersion": 45}
    verify_desktop_loopback("4.91.0", desktop)
    for invalid in ({}, {"EnableHostNetworking": True}, dict(desktop, HostNetworkingEnabled=1),
                    dict(desktop, HostNetworkingEnabled=False), dict(desktop, EnhancedContainerIsolation=True),
                    dict(desktop, EnableHostNetworking=False)):
        reject("本机网络", verify_desktop_loopback, "4.91.0", invalid)
    reject("本机网络", verify_desktop_loopback, "4.33.9", desktop)
    for bad in (set(), {"old"}, {"old", "x", "y"}, {"new"}):
        reject("服务端", new_connection, {"old"}, bad)
    if new_connection({"old"}, {"old", "new"}) != "new":
        raise ValueError("未能定位本批服务端连接")
    shared, local = {}, set()
    for kind in ("PostgreSQL", "ClickHouse", "PostgreSQL 登录", "ClickHouse 登录", "语义库"):
        reserve_pair_identity(shared, local, "diagnostics/a/admission", kind, "original")
        reserve_pair_identity(shared, set(), "diagnostics/a/admission", kind, "original")
        reject("重复", reserve_pair_identity, shared, local, "diagnostics/a/admission", kind, "original")
        for other in ("diagnostics/a/process", "formal/b/admission"):
            reject("重复", reserve_pair_identity, shared, set(), other, kind, "original")
    fields = dict(repository="OnlyAlpha", source_revision="a" * 40, source_snapshot="b" * 64,
                  cargo_lock="c" * 64, toolchain="rustc-1.99.1-58cf8f9c3-musl")
    for purpose in (None, "launch", "completion"):
        bindings = fields
        prefix = "release"
        if purpose:
            scope = json.dumps({"purpose": purpose})
            bindings = dict(fields, diagnostic_scope=scope)
            prefix = f"diag-{purpose}-v1-{hashlib.sha256(scope.encode()).hexdigest()}"
        a, first = native_build_inputs(bindings, "A")
        b, second = native_build_inputs(bindings, "B")
        if (a == b or a.replace(b"post_link=none\n", b"post_link=strip--strip-all\n") != b
                or first["ONLYALPHA_NATIVE_BUILD_PROFILE"] != prefix + "-strip-none"
                or second["ONLYALPHA_NATIVE_BUILD_PROFILE"] != prefix + "-strip-symbols"
                or first["ONLYALPHA_NATIVE_BUILD_CLOSURE_SHA256"] != hashlib.sha256(a).hexdigest()
                or second["ONLYALPHA_NATIVE_BUILD_CLOSURE_SHA256"] != hashlib.sha256(b).hexdigest()):
            raise ValueError("两个槽位必须分别绑定自身后处理、配置及闭包")
    reject("拒绝诊断", prepare_native_candidates, ROOT, scope="unexpected")
    reject("配对身份", prepare_native_candidates, ROOT, purpose="launch")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        source = root / "batch/source"
        source.mkdir(parents=True)
        output = root / "out"
        output.mkdir()

        def freeze_example(stamp, body):
            for name, content in (("lib.rs", body), ("other.rs", b"unchanged")):
                path = source / name
                path.write_bytes(content)
                os.utime(path, (stamp, stamp))
            manifest = source_files(source)
            reuse_cargo_source_times(source, manifest, output)
            if source_files(source) != manifest:
                raise ValueError("复用编译输入时间改变了冻结内容")
            return tuple((source / name).stat().st_mtime for name in ("lib.rs", "other.rs"))

        if (freeze_example(100, b"a") != (100, 100) or freeze_example(200, b"a") != (100, 100)
                or freeze_example(300, b"b") != (300, 100) or freeze_example(400, b"a") != (400, 100)):
            raise ValueError("Cargo 未隔离未变、改动与回改的源码")
        lock = source / "Cargo.lock"
        registry = root / "registry"
        member = registry / "src/dependency/build.rs"
        member.parent.mkdir(parents=True)
        for stamp, content, expected in ((500, b"a", 500), (600, b"a", 500), (700, b"b", 700), (800, b"a", 800)):
            lock.write_bytes(content)
            os.utime(lock, (stamp, stamp))
            reuse_cargo_source_times(source, source_files(source), output)
            member.write_bytes(b"unchanged")
            preserve_registry_times(source, registry)
            if (member.stat().st_mtime != expected or member.parent.stat().st_mtime != expected
                    or member.read_bytes() != b"unchanged"):
                raise ValueError("依赖展开副本未跟随已核对的锁文件身份")
        view = root / "deployment"
        view.mkdir(mode=0o700)
        issuer = root / "issuer.json"
        fixture_record(issuer, {"offline": True})
        mounts = deployment_mounts(view, issuer)
        if ((view / "issuer.json").read_bytes() or mounts != [
                "--mount", f"type=bind,src={view},dst={DEPLOYMENT_VIEW},readonly",
                "--mount", f"type=bind,src={issuer},dst={DEPLOYMENT_VIEW}/issuer.json,readonly"]):
            raise ValueError("签发登录必须单独只读投递，挂载点不得含有登录内容")
        reject("组合", runtime_mounts, root, "C")
        reject("缺失", runtime_mounts, root, "A")
        fixture_record(root / f"{SPOT_HISTORY_SHA256}.wasm", {"wrong": True})
        reject("认证的内容", market_rule_inputs, root)
        (root / "spot-probe.wasm").write_bytes(b"unapproved")
        for slots in (("A",), ("B",), ("A", "B")):
            reject("摘要", runtime_mounts, root, *slots)
        canonical = b'{"schema_version":2}\n'
        if native_handoff(canonical) != {"schema_version": 2}:
            raise ValueError("规范交接无法读回")
        for malformed in (canonical[:-1], canonical + b"\n", b'{"schema_version":1,"schema_version":2}\n'):
            reject("规范", native_handoff, malformed)
        # 只替代离线子进程，真实文件的替换和跨配对隔离由当前入口判定。
        for slot in "AB":
            (root / f"OnlyAlpha-{slot}").write_bytes(slot.encode())
        build = SimpleNamespace(container=True)
        descriptions = {}
        with patch.object(sys.modules[__name__], "describe_native", side_effect=["a", "b", "other"]) as probe:
            for slot, expected in (("A", "a"), ("B", "b"), ("A", "a"), ("B", "b")):
                if paired_description(build, root, slot, descriptions, "default") != expected:
                    raise ValueError("离线探针在两个槽位之间串用")
            if paired_description(build, root, "A", {}, "default") != "other" or probe.call_count != 3:
                raise ValueError("离线描述必须按配对和映像各执行一次")
            reject("构建绑定", paired_description, build, root, "A", descriptions, "launch")
            (root / "new").write_bytes(b"A")
            (root / "new").replace(root / "OnlyAlpha-A")
            reject("映像", paired_description, build, root, "A", descriptions, "default")
            (root / "spot-probe.wasm").write_bytes(b"changed")
            reject("探针", paired_description, build, root, "B", descriptions, "default")

        def replace_during_probe(*_):
            (root / "new").write_bytes(b"A")
            (root / "new").replace(root / "OnlyAlpha-A")
            return "stale"

        descriptions = {}
        with patch.object(sys.modules[__name__], "describe_native", side_effect=replace_during_probe):
            reject("读取运行描述期间", paired_description, build, root, "A", descriptions, "default")
        with patch.object(sys.modules[__name__], "describe_native", side_effect=ValueError("探针失败")):
            reject("探针失败", paired_description, build, root, "A", descriptions, "default")
        if descriptions:
            raise ValueError("换件或失败的探针不能留作后续复用")
    reject("19 项", run_preflight, [], LOCAL_PREFLIGHT_CASES, {}, None)
    reject("越权", run_preflight, [], REQUIRED_PREFLIGHT_CASES, {"ONLYALPHA_POSTGRES_DSN": "extra"}, None)
    config = {name: name for name in STORAGE_FIELDS}
    reject("独立签发", case_fields, config, RECHECK)
    observed = case_fields(config, OBSERVER)
    observation_fields = DATABASE_FIELDS | {"LINUX_RESEARCH_BIN_A", "STORAGE_TEST_RUNTIME_GENERATION"}
    if observed != {PREFIX + key: PREFIX + key for key in observation_fields}:
        raise ValueError("队列观察必须满足只读预检，禁止摄取、签发和可写文件根")
    actor = "onlyalpha-storage-operator"
    peer = "onlyalpha-storage-observer-" + str(uuid4())
    grant = ["grant-backtest-source", str(uuid4()), actor, str(uuid4()), "a" * 64,
             "binance.spot.market_data.live", "GLOBAL", "BTCUSDT.BINANCE"]
    local = [str(uuid4()), "b" * 64, "onlyalpha.local", "FROZEN", "BTCUSDT.BINANCE"]
    context = {"peer_subject": peer, "local": dict(zip(
        ("integration_id", "integration_revision_fingerprint", "source_id", "environment", "instrument_id"), local))}
    release = ["issue-backtest-release", "c" * 64]
    for args in (grant, ["revoke-backtest-source", grant[1], peer, *local], release):
        source_arguments(context, release[1], "issuer", args)
    for index, value in enumerate(("psql", "not-a-command", "admin", "../", "z" * 64, "other", "SPOT", "*")):
        altered = list(grant)
        altered[index] = value
        reject("签发", source_arguments, context, release[1], "issuer", altered)
    reject("签发", source_arguments, context, release[1], "issuer", grant + ["other"])
    reject("签发", source_arguments, context, "d" * 64, "issuer", release)
    reject("签发", source_arguments, context, release[1], "withhold", grant)
    for invalid in (False, 0, -1, "1", 2147483648, "1; SELECT 1"):
        reject("会话", fixture_integer, invalid)
    template = json.dumps({"artifact_sha256": "a", "configuration": {"captured_at_ns": 100},
                           "execution_market": {"artifact_sha256": "b", "budget": {"max_tables": 1}},
                           "simulation": {"fee_rate": "0.001"}})
    decisions = {json.dumps(deployment_choice(template, "unique", variant), sort_keys=True)
                 for variant in ("issuer", *INVALID_INSTALLATIONS)}
    if len(decisions) != 9:
        raise ValueError("签发反例重复或变异未生效")
    reject("未登记", deployment_choice, template, "unique", "other")
    for name in OBSERVATION_DENIALS | {MIGRATION}:
        values = case_fields(config, name)
        expected = DATABASE_FIELDS | MANUAL_FIXTURES if name == MIGRATION else {
            "POSTGRES_DSN", "POSTGRES_READER_DSN", "POSTGRES_BUILDER_DSN",
            "POSTGRES_TEST_DATABASE", "POSTGRES_SEMANTIC_STORE_ID",
        }
        if values != {PREFIX + key: PREFIX + key for key in expected} or case_inputs(None, config, values, name, ()):
            raise ValueError("受理观察或迁移用例收到了其他用途的输入")

    for group, expected in ((None, WORKER_SCHEDULE_CASES), ("control", CONTROL_CASES),
                            ("series", {SERIES}), ("probe", {PROBE}),
                            ("lifecycle", PROCESS_PROBES.keys()), ("terminal", TERMINAL_OBSERVATIONS.keys()),
                            ("claim-schedule", CLAIM_SCHEDULE)):
        selected = LOCAL_GROUPS[group] if group else None
        target, names = worker_selection(selected, linux=True)
        if set(names) != expected or len(names) != len(expected):
            raise ValueError("Worker 业务选择缺少或重复用例")
        if group == "claim-schedule":
            if target != "claim_schedule":
                raise ValueError("首次认领混入 storage")
            continue
        if target != "storage":
            raise ValueError("Worker 业务目标错绑")
        expected_inputs = {None: {SERIES, PROBE}, "series": {SERIES}, "probe": {PROBE},
                           "terminal": {PROBE}}.get(group, set())
        if linux_worker_inputs(names) != expected_inputs:
            raise ValueError("Worker 按用途选择的输入不符")
    for selected in (None, CLAIM_SCHEDULE, {SERIES}, set()):
        reject("不支持", worker_selection, selected, linux=False)
    reject("混选", worker_selection, PRIVATE_PROBES, linux=True)
    reject("不支持", worker_selection, CLAIM_SCHEDULE | CONTROL_CASES, linux=True)

    root, out = Path("/source"), Path("/out")
    test = dict(reason="compiler-artifact", manifest_path="/source/Cargo.toml", package_id="onlyalpha",
                target=dict(kind=["test"], name="storage", src_path="/source/test/storage/main.rs"),
                profile=dict(test=True), fresh=False, executable="/out/debug/deps/storage-abcd")
    binary = dict(test, target=dict(kind=["bin"], name="OnlyAlpha", src_path="/source/src/main.rs"),
                  profile=dict(test=False), executable="/out/debug/OnlyAlpha")
    stream = "".join(json.dumps(r) + "\n" for r in (test, binary, dict(reason="build-finished", success=True)))
    if backend_artifacts(cargo_executables(stream), "storage", root, out) != (
            Path(test["executable"]), False, Path(binary["executable"])):
        raise ValueError("同次测试工件选择错误")
    for records in ([binary], [test, test, binary], [test, dict(test, executable="/out/storage"), binary]):
        reject("不唯一", backend_artifacts, records, "storage", root, out)
    reject("目标不符", backend_artifacts, [dict(test, executable="/out/storage"), binary], "storage", root, out)
    for records in ([test], [test, binary, binary], [test, dict(binary, package_id="other")],
                    [test, dict(binary, executable="/other/debug/OnlyAlpha")]):
        reject("实际 Backend", backend_artifacts, records, "storage", root, out)
    listing = "".join(name + ": test\n" for name in sorted(WORKER_STORAGE_CASES))
    first, _, rest = listing.partition("\n")
    reject("缺少", checked_discovery, rest, "", WORKER_STORAGE_CASES)
    reject("重名", checked_discovery, listing + listing, "", WORKER_STORAGE_CASES)
    reject("忽略", checked_discovery, listing, first + "\n", WORKER_STORAGE_CASES)
    if (named_result("", 101, CONTROL_CASES, WORKER_STORAGE_CASES) != 101
            or not named_result("", 0, CONTROL_CASES, WORKER_STORAGE_CASES)):
        raise ValueError("丢失原失败码或接受了零执行")

    # 组件必须绑定已登记的包、路径和目标。同一目标一旦有原生测试就逐项检查。
    component = "onlyalpha-broker-binance-component"
    directory = root / "plugs/onlyalpha-broker-binance/component"
    target = dict(kind=["cdylib", "rlib"], crate_types=["cdylib", "rlib"], test=True,
                  src_path=str(directory / "src/lib.rs"), name=component.replace("-", "_"))
    package = dict(name=component, targets=[target], manifest_path=str(directory / "Cargo.toml"))
    empty = set()
    sample = {"native::test"}
    runtime = "onlyalpha-runtime"
    quick = trading_cases("runtime")[runtime]
    long = trading_cases("runtime-long")[runtime]
    expected_long = {
        "trading::finite_owner::tests::finite_cash_cycles::callback_keeps_500_then_513_closed_cycles_in_one_session",
        "trading::finite_owner::tests::finite_cash_cycles::finite_cash_kernel_measures_1000_2000_4000_trades_in_one_session",
    }
    if (long != expected_long or quick & long or quick | long != trading_cases("all")[runtime]):
        raise ValueError("长期交易用例与日常选择重叠或缺失")
    roots = {runtime, "onlyalpha-wasm-host"}
    if (set(trading_cases("runtime")) != roots or library_batches(roots) != (roots,)
            or library_batches(roots | {"onlyalpha-order"}) != ({"onlyalpha-order"}, roots)
            or library_batches({runtime}) != ({runtime},)):
        raise ValueError("Runtime 快组和全库的构建根包不一致或单包选择扩大")
    reject("未知", selected_cases, "storage-takeover", "attempt::spot_resource_limit_is_final", None)
    if selected_cases("storage-takeover", None, "spot-faults") != {PREVIOUS_ATTEMPT, INCONSISTENT, DETERMINISTIC}:
        raise ValueError("现货故障组与预期不符")
    kernel = {name: root / "crates" / name.removeprefix("onlyalpha-") for name in trading_cases("all")}
    required = library_requirements(kernel, root, empty, full=False)
    reject("缺少登记", library_requirements, kernel, root, required.keys() | (WASM_ENTRIES.keys() - {component}),
           full=True)
    if (len(WASM_ENTRIES) != 14
            or library_selection(package, root, empty, empty, required, full=True) is not BUILD_ONLY
            or library_selection(package, root, sample, empty, required, full=True) != sample):
        raise ValueError("原生测试与组件构建分类错误")
    reject("必需集合为空", library_selection, package, root, empty, empty, required, full=False)
    reject("必需集合为空", library_selection, dict(package, name="unregistered-component"),
           root, empty, empty, required, full=True)
    reject("缺少必需", library_selection, package, root, empty, empty, {component: sample}, full=True)
    reject("被忽略", library_selection, package, root, sample, sample, required, full=True)
    reject("登记不符", library_selection, dict(package, manifest_path="/other/Cargo.toml"), root,
           empty, empty, required, full=True)
    for change in (dict(name="unknown"), dict(kind=["lib"]), dict(crate_types=["lib"]),
                   dict(src_path="/other/src/lib.rs")):
        reject("登记不符", library_selection, dict(package, targets=[dict(target, **change)]),
               root, empty, empty, required, full=True)
    zero = ("\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; "
            "0 filtered out; finished in 0.00s\n\n")
    if (library_result(zero, 0, BUILD_ONLY, empty) or library_result(zero, 101, BUILD_ONLY, empty) != 101
            or not library_result(zero, 0, empty, empty)):
        raise ValueError("零用例汇总错误或丢失原失败码")
    for altered in ("", zero * 2, zero.rstrip(), zero.replace("0 passed", "1 passed"),
                    zero.replace("0 filtered", "1 filtered"), zero.replace("0 tests", "1 test")):
        reject("零用例汇总", library_result, altered, 0, BUILD_ONLY, empty)
    reject("零用例汇总", library_result, zero, 0, BUILD_ONLY, sample)

    limits = (SECOND,) * 4
    # IO-5 逐一使首停、动作和总时窗成为最早的截止，等于截止也必须拒绝。
    for cutoff, window, earliest in ((30, 60, 11), (8, 60, 8), (30, 10, 7)):
        timing = dict(stopped=SECOND, cutoff=cutoff * SECOND, window=window * SECOND)
        edge = earliest * SECOND
        if cargo_deadline(edge - 1, (), limits, **timing) != edge:
            raise ValueError("首停或更早的截止被重算")
        for at in (edge, edge + 1):
            reject("达到截止", cargo_deadline, at, (), limits, **timing)
    if (cargo_deadline(0, (SECOND,), limits) != 3586 * SECOND
            or cargo_overhead(per_pair=100, per_frame=100, other=10)
            != (1643082, 413504, 1622147072, 1625717768)):
        raise ValueError("长编译时间或传输预算不符")
    reject("达到截止", cargo_deadline, 3585 * SECOND, (SECOND,), limits)
    reject("达到截止", cargo_deadline, 11 * SECOND, (), limits, stopped=SECOND)
    original = CargoProcess(11, 9, 11, 10, 65534, "cargo", "test", (1, 11))
    child = CargoProcess(12, 11, 11, 12, 65534, "rustc", "test", (1, 12))
    group = original, child
    host = CargoClock("host", "mac-1", "ns")
    vm = CargoClock("vm", "linux-1", "ns")
    watch = CargoProcess(9, 1, 9, 2, 65534, "watch", "test", (1, 9))
    reader = replace(watch, pid=8, image="observer", directory=(1, 8))
    scope = CargoScope((b"b" * 32, b"c" * 32, b"n" * 16), ("check", "lifecycle"), 7,
                       watch, reader, ("control", "observe", "tail", "out", "err", "write"), host, vm,
                       LINUX_CHECKS["build"], 1, (0, 41), ((0, 10, 17),))

    # PI-2 至 PI-4 先区分未调用、调用边界缺失和确已进入。返回状态不得代替原 wait。
    def stop_cases(scope):
        handle = CargoHandle(scope, watch, original, 9, ("cloexec", "exclusive", "waitable"))
        request = CargoRequest(handle, "SIGINT", 0, scope.locks, reader)
        before = [("H", None), ("issue", "P"), ("P", None), ("issue", "A"), ("A", None),
                  ("issue", "C"), ("C", None), ("creating", None), ("created", original),
                  ("pidfd", handle), ("B", None), ("compile", None)]
        stop = [("stop", "frontend-exit"), ("stop", "cancelled"), ("drain", None), ("frontend", None)]
        events = before + stop
        reserve = ("reserve", request)
        enter = ("enter", request)
        response = ("return", (request, 0))
        wait = [("ready", original), ("waiting", original), ("wait", (original, -2)), ("observed", reader)]

        def cancel(actions, *, occurrence=None, cutoff=SECOND, at=None):
            rows = []
            for seq, (action, value) in enumerate(actions, 1):
                local = action in ("issue", "frontend") or action == "stop" and value == "frontend-exit"
                instant = at if at is not None and action == "enter" else seq
                rows.append(CargoEvent(seq, instant, host if local else vm, scope, action, value,
                                       occurrence if action == "exit" else None))
            return cargo_stop(rows, original, group, scope=scope, cutoffs=(SECOND, cutoff))

        sent = [*events, reserve, enter, response]
        result = cancel([*sent, *wait])
        if (result.reason, result.state, result.attempts, result.code, result.result, result.eligible) != (
                "frontend-exit", "waited", 1, -2, 0, False):
            raise ValueError("未保留原进程请求、首因或退出")
        for n in (2, 8, 9, 10):
            state = cancel(before[:n] + stop)
            if state.state != "inflight" or state.attempts != 0 or state.eligible:
                raise ValueError("创建前或绑定前不能发信或凭空结案")
        if cancel(before[:2] + stop + [("empty", reader)]).state != "empty":
            raise ValueError("已撤销且无创建")
        reject("零创建", cancel, before[:8] + stop + [("empty", reader)])
        reject("撤销后派发", cancel, before[:2] + stop + before[2:3])
        reject("消费重放", cancel, [before[0], before[2], *stop])
        reject("原组", cancel, [*events, ("atomic", group)])
        reject("原组", cancel, [*events, ("atomic", (original,))])
        reject("重复", cancel, [*sent, reserve])
        reject("重复", cancel, [*sent, enter])
        reject("重复", cancel, [*sent, response])
        reject("wait 冲突", cancel, [*sent, *wait, wait[2]])
        reject("原句柄", cancel, [*before[:10], before[9], *stop])
        for change in (replace(handle, leader=child), replace(handle, leader=replace(original, start=99)),
                       replace(handle, leader=replace(original, image="other")), replace(handle, holder=reader),
                       replace(handle, flags=("shared",)), replace(handle, scope=replace(scope, namespace=12))):
            reject("原句柄", cancel, [*before[:9], ("pidfd", change), *before[10:], *stop])
        for bad in (replace(request, handle=replace(handle, serial=11)), replace(request, signal="SIGKILL"),
                    replace(request, flags=1), replace(request, locks=()), replace(request, observer=watch)):
            reject("请求身份", cancel, [*events, ("reserve", bad)])
        if not cancel(events).eligible:
            raise ValueError("完整条件未生效")
        if cancel([*events, ("deadline", None)], cutoff=len(events) + 1).state != "unresolved":
            raise ValueError("过期在途仍可派发")
        for n in (2, 8, 9):
            reject("请求身份", cancel, [*before[:n], *stop, reserve])
        if cancel([*before[:8], *stop, ("created", original), *wait[1:]]).state != "waited":
            raise ValueError("原创建返回后不能核对原 wait")
        for event in (("stop", "watch-lost"), ("stop", "conflict"), ("stop", "other")):
            r = cancel([*sent, event, *wait])
            if r.attempts != 1 or r.state != "unresolved" or r.eligible:
                raise ValueError("失权后覆盖了原尝试")
        reject("返回缺少", cancel, [*events, reserve, ("return", ())])
        for veto in (("exit", original), ("waiting", original), ("ready", original), ("lost", None),
                     ("stop", "observer-lost"), ("stop", "authority-lost"), ("stop", "lock-lost")):
            if cancel([*events, veto]).eligible:
                raise ValueError("撤权、退出或回收未封闭发送")
            reject("竞争", cancel, [*events, reserve, veto, enter])
        for tail, count in (([reserve], None), ([reserve, ("skip", request)], 0),
                            ([reserve, enter], 1), ([reserve, ("stop", "lock-lost"), ("skip", request)], 0)):
            r = cancel([*events, *tail])
            if r.attempts != count or r.eligible or r.result is not None:
                raise ValueError("占用后丢失调用或撤权仍可重发")
        for err in ("ESRCH", "EPERM", "EBADF", "EINTR", "EIO", None):
            tail = [] if err is None else [("return", (request, err))]
            r = cancel([*events, reserve, enter, *tail, *wait])
            if (r.state, r.attempts, r.result, r.code) != ("unresolved", 1, err, -2):
                raise ValueError("请求错误或返回缺失未隔离")
        for when in (16, 18, 19):
            r = cancel([*sent, ("exit", original), *wait], occurrence=when)
            if (r.state, r.attempts, r.code, r.conflict, r.eligible) != ("unresolved", 1, -2, True, False):
                raise ValueError("同刻或迟报退出抹去尝试")
        for stop_at in (20, 14 + 10 * SECOND):
            for delta in (-1, 0, 1):
                kw = dict(at=stop_at + delta, cutoff=20 if stop_at == 20 else 12 * SECOND)
                if delta < 0:
                    if cancel(sent[:-1], **kw).attempts != 1:
                        raise ValueError("提前到期")
                else:
                    reject("达到本端截止", cancel, sent[:-1], **kw)
    for command in (CARGO_REFERENCE, LINUX_CHECKS["build"]):
        stop_cases(replace(scope, argv=command))
    reject("原构建组", check_cargo_group, replace(original, image="other"), (replace(original, image="other"),))
    # PI-5、PI-6 完整证据包含原父回收，最后一条不能从两路接收数量倒推。
    births = ((1, 11, "born", original, watch), (2, 12, "born", child, original),
              (3, 13, "exit", child, 0), (4, 14, "reap", child, original),
              (5, 15, "exit", original, 0), (6, 16, "reap", original, watch))
    gone = {p: (p.directory, 3, "absent") for p in group}

    def synthetic_bytes(rows, cpus=(0,)):
        raw = tuple(repr(row).encode() for row in rows)
        parts, order = [], [None] * len(rows)
        for i, cpu in enumerate(cpus):
            records = []
            for pos in range(i, len(rows), len(cpus)):
                local = 11 + len(records)
                records.append((local, pos + 1, raw[pos]))
                order[pos] = (cpu, local)
            n = len(records)
            span = (17, 17 + sum(len(row[-1]) for row in records))
            parts.append(CargoPartition(cpu, vm, 10, 10 + n, n, 0, 10 + n, span, tuple(records)))
        return dict(raw=raw, span=(41, 41 + sum(map(len, raw))), partitions=tuple(parts), order=tuple(order))

    def witness(proof, rows, **fields):
        raw = tuple(str(row).encode() for row in rows)
        cpus = fields.get("scope", proof.scope).producers
        ranges = []
        for i, cpu in enumerate(cpus):
            records = tuple((local, pos, value) for local, (pos, value) in
                            enumerate(list(enumerate(raw, 1))[i::len(cpus)], 11))
            ranges.append((cpu, 10, 10 + len(records), (17, 17 + sum(map(len, raw[i::len(cpus)]))), records))
        return replace(proof, events=rows, raw=raw, span=(41, 41 + sum(map(len, raw))),
                       ranges=tuple(ranges), **fields)

    owner = witness(CargoWitness(scope, watch, "control", (), gone, (), (), (), (), ()), births)
    other = witness(CargoWitness(scope, reader, "observe", (), dict(gone), (), (), (), (), ()), births)
    rights = ((watch, "control", ("request-original", "wait-original")),
              (reader, "observe", ("observe-only",)), ("independent", "tail", ("record-only",)))
    tree = (scope, group, ((original, 0),), owner)
    source = CargoJournal(scope, "tail", rights, 1, 20, 0, 6, 6, 0, births, (), (), (), (), (),
                          **synthetic_bytes(births))
    coverage = dict(first=10, last=17, journal=source)
    cargo_tree_exit(*tree, other, **coverage)
    reject("独立见证", cargo_tree_exit, *tree, None, **coverage)
    reject("原事件范围", cargo_tree_exit, *tree, other, first=10, last=17, journal=None)
    # 三路共同平移也不能改写开工前的独立起点。
    shifted = tuple(n + 1 for n in source.span)
    reject("预绑定起点", cargo_tree_exit, *tree[:3], replace(owner, span=shifted), replace(other, span=shifted),
           first=10, last=17, journal=replace(source, span=shifted))
    # 独立全序缺失时，分区内相邻的记录不能靠时刻排序拼成一条完整轨迹。
    split = replace(scope, partitions=((2, 10, 17), (5, 10, 17)))
    split_source = replace(source, scope=split, **synthetic_bytes(births, split.producers))
    split_tree = (split, group, tree[2], witness(owner, births, scope=split), witness(other, births, scope=split))
    cargo_tree_exit(*split_tree, first=10, last=17, journal=split_source)
    a, b = split_source.partitions
    for why, changed in (
            ("预绑定分区", dict(partitions=(a,))),
            ("分区时基", dict(partitions=(a, replace(b, clock=host)))),
            ("丢失", dict(partitions=(replace(a, lost=1), b))),
            ("计数", dict(partitions=(a, replace(b, attempts=b.attempts + 1)))),
            ("分区序号", dict(partitions=(a, replace(b, records=(*b.records[:2], (1, *b.records[2][1:])))))),
            ("独立因果", dict(order=())),
            ("全序原件", dict(order=split_source.order[::-1])),
            ("分区范围", dict(partitions=(a, replace(b, span=tuple(v + 1 for v in b.span)))))):
        reject(why, cargo_tree_exit, *split_tree, first=10, last=17, journal=replace(split_source, **changed))
    drift = replace(a, span=tuple(v + 1 for v in a.span))
    skewed = tuple(replace(proof, ranges=((*proof.ranges[0][:3], drift.span, proof.ranges[0][4]),
                                          proof.ranges[1])) for proof in split_tree[3:])
    reject("分区范围", cargo_tree_exit, *split_tree[:3], *skewed, first=10, last=17,
           journal=replace(split_source, partitions=(drift, b)))
    threaded = (*births[:2], (3, 12, "thread", child, 13), (4, 13, "thread-exit", child, 13),
                *((seq + 2, *row) for seq, *row in births[2:]))
    threaded_source = replace(source, events=threaded, attempts=8, final=8, **synthetic_bytes(threaded))
    cargo_tree_exit(*tree[:3], witness(owner, threaded), witness(other, threaded),
                    **{**coverage, "journal": threaded_source})
    only_thread = threaded[:4]
    reject("原树", cargo_tree_exit, *tree[:3], witness(owner, only_thread), witness(other, only_thread),
           first=10, last=17, journal=replace(threaded_source, events=only_thread, attempts=4, final=4,
                                            **synthetic_bytes(only_thread)))
    live_thread = (*threaded[:3], (4, 13, "exit", child, 0), *threaded[4:])
    reject("仍有线程", cargo_tree_exit, *tree[:3], witness(owner, live_thread),
           witness(other, live_thread), first=10, last=17,
           journal=replace(threaded_source, events=live_thread, **synthetic_bytes(live_thread)))
    reject("进程事件", cargo_tree_exit, *tree, replace(other, events=births[::2]), **coverage)
    # 同一 TID 的第二次出现没有独立的创建身份，不能把上一次退出拿来证明它已退净。
    recycled = (*threaded[:4], (5, 13, "thread", child, 13), (6, 13, "thread-exit", child, 13),
                *((seq + 2, *row) for seq, *row in threaded[4:]))
    reject("线程身份", cargo_tree_exit, *tree[:3], witness(owner, recycled), witness(other, recycled),
           first=10, last=17, journal=replace(source, events=recycled, attempts=10, final=10,
                                            **synthetic_bytes(recycled)))
    reject("当前路径", cargo_tree_exit, *tree, replace(other, gone={
        **gone, child: (child.directory, 3, "present")}), **coverage)
    for why, changed in (
            ("父先退", (*births[:2], (3, 13, "exit", original, 0), *births[3:])),
            ("原父", (*births[:3], (4, 14, "reap", child, watch), *births[4:])),
            ("断序", (*births[:2], (1, *births[2][1:]), *births[3:])),
            ("原树", births[:-1]), ("映像", (*births[:2], (3, 13, "exec", child, "other"), *births[3:]))):
        altered = replace(source, events=changed, attempts=len(changed), final=len(changed),
                          **synthetic_bytes(changed))
        reject(why, cargo_tree_exit, *tree[:3], witness(owner, changed), witness(other, changed),
               **{**coverage, "journal": altered})
    for missed in (births[:-1], (births[0], (2, *births[-2][1:]), (3, *births[-1][1:]))):
        reject("进程事件", cargo_tree_exit, *tree[:3], replace(owner, events=missed),
               replace(other, events=missed), **coverage)
    reject("原构建组", check_cargo_group, original, (original, replace(child, directory=original.directory)))
    reject("后代", check_cargo_group, original, (original, replace(child, parent=99)))
    reject("构建成员", check_cargo_group, original, (original, replace(child, group=8)))
    projection = [name + " 1GiB / 4GiB" for name in DB_NAMES]
    if (cargo_ceiling(3073 * MIB, 4096 * MIB, 2048 * MIB, projection) < 1536 * MIB
            or cargo_ceiling(3072 * MIB, 4096 * MIB, 2048 * MIB, projection) >= 1536 * MIB
            or cargo_pids((32, 2, 29, 0, 3))):
        raise ValueError("内存或任务预算错误")
    reject("PID", cargo_pids, (32, 2, 30, 0, 3))
    for argv, stages, spare, raw, kept in (
            (CARGO_REFERENCE, (15, 25, 60, 60, 300, 12, 30, 8, 12), 51, 285560458, 761660682),
            (LINUX_CHECKS["build"], (20, 40, 60, 300, 2800, 12, 90, 8, 12), 231, 1624203658, 4185884682)):
        window = cargo_target(argv).window
        costs = cargo_overhead(argv=argv, per_pair=3 * MIB, per_frame=128,
                               other=65536 * (window // SECOND + 4) + 32 * MIB)
        deadline = cargo_deadline(0, [n * SECOND for n in stages], [n * SECOND for n in (2, 4, 8, 3)],
                                  window=window)
        if (deadline != (spare + stages[0]) * SECOND or sum(costs[:3]) != raw or costs[3] != kept):
            raise ValueError("用途时窗或留存上界不符")

    reject("混用", cargo_capacity, 1536 * MIB, 1536 * MIB, (32, 2, 29, 0, 3),
           sample=("complete",), batch="a" * 32, conditions=(), extra=MIB, drain=MIB, estimate=(MIB, MIB))
    for delta in (-1, 0, 1):
        at = 11 * SECOND + delta
        if delta < 0:
            cargo_deadline(at, (), limits, stopped=SECOND)
        else:
            reject("达到截止", cargo_deadline, at, (), limits, stopped=SECOND)
    payload = b"z" * MIB
    routes = ("stdout", "stderr")
    output = [(key, payload) for key in routes] + [(key, None) for key in routes]
    expected = dict.fromkeys(routes, (MIB, hashlib.sha256(payload).hexdigest()))
    stream_args = expected, dict.fromkeys(routes, MIB), 2 * MIB
    cargo_streams(output, *stream_args)
    for key in routes:
        chunks = iter([(key, b"!"), *output])
        reject("越界", cargo_streams, chunks, *stream_args)
        if next(chunks, None) is not None:
            raise ValueError("输出超限未排空")

    # 用独立的固定偏移组成帧。只用于核对内存里的原字节，不调用 StopSession。
    identity = b"b" * 32 + b"c" * 32 + b"n" * 16
    initial = b"OA01MI" + bytes(4) + identity + b"i" * 16 + bytes(8)
    args = dict(session=scope.session, clock=host, owner=9, child=11, start=1, ready=800)

    def records(count=7200, axis=host, offset=0):
        for seq, action in enumerate(b"HPACB" + b"T" * count + b"R", 1):
            at = seq * 100 if seq <= 5 else 1000 + (min(seq, count + 5) - 6) * 500_000_000
            at += offset + (100 if seq == count + 6 else 0)
            tail = (seq.to_bytes(4, "big") + identity + seq.to_bytes(16, "big")
                    + (9).to_bytes(4, "big") + (11 if seq >= 5 else 0).to_bytes(4, "big"))
            request = b"OA01L" + bytes([action]) + tail
            reply = b"OA01M" + (b"E" if seq == count + 5 else bytes([action])) + tail
            yield CargoExchange(at, at + 10, at + 20, at + 30, request, reply, axis)

    if cargo_frames(initial, records(), **args) != 3_599_500_001_130:
        raise ValueError("长会话收尾时序不符")
    remote = list(records(1200, vm))
    short = dict(args, clock=vm, window=600 * SECOND)
    if cargo_frames(initial, remote, **short) != 599_500_001_130:
        raise ValueError("小目标原时窗错误")
    reject("断流", cargo_frames, initial, [*remote[:4], replace(remote[4], clock=host)], **short)
    reject("超量", cargo_frames, initial, records(1201, vm), **short)
    prefix = []
    for row in records():
        prefix.append(row)
        if len(prefix) == 6:
            break
    last = prefix.pop()
    for code in (b"F", b"D", b"X"):
        bad = replace(last, response=last.response[:5] + code + last.response[6:])
        reject("响应", cargo_frames, initial, [*prefix, bad], **args)
    reject("撤销", cargo_frames, initial, [*prefix, last], stopped=last.written, **args)
    reject("没有完成", cargo_frames, initial, [*prefix, last], **args)

    # 两个独立起点。同一批只用挑战和观察原件关联，不对两个起点做减法。
    def http(**data):
        body = json.dumps(data, separators=(",", ":")).encode()
        return (b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                + str(len(body)).encode() + b"\r\n\r\n" + body)

    total, limit = 4096 * MIB, 1536 * MIB
    engine = ("synthetic", "linux", "2", total)
    db = "".join(f"/{name} {i:064x} running healthy 2026-12-18T00:00:00Z 0\n"
                 for i, name in enumerate(DB_NAMES, 1)).encode()
    db_ids = database_rows(db)
    raw = (f"{limit}\n1024\n2048\nlow 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0\n"
           f"MemTotal: {total // 1024} kB\nMemAvailable: {3073 * 1024} kB\n").encode()
    pids = (32, 8, 29, 0, 3)

    def readings(clock, channel, times, *, fault=False):
        marks = [(i * SECOND + 21, "tick") for i in range(1 + times[-1] // SECOND)]
        if fault:
            phases = ("dispatch", "stop", "exit", "closed") if len(times) == 4 else (
                "dispatch", "bound", "stop", "exit", "closed")
        else:
            phases = ("dispatch", "bound", "exit", "accept")
        marks.extend(zip(times, phases))
        rows = []
        for seq, (end, phase) in enumerate(sorted(marks), 1):
            local = clock == host
            value = MemorySample(end, 1, 0, 4096, 0, 0) if local else raw
            rows.append(CargoSample(seq, clock, phase, end - 20, end, value, channel, () if local else pids))
        return tuple(rows)

    files = tuple((k, "f/" + k, 10, "a" * 64, 0o644) for k in ("local", "index", "archive", "expanded"))
    base_inputs = CargoInputs("a" * 32, "b" * 64, "c" * 64, "d" * 64, ("/example", (3, 11, 0), "e" * 64),
                              CARGO_REFERENCE, LINUX_IMAGE, LINUX_TOOLCHAIN, "cold", "warm", files, None, 1)
    # PI-1 两份独立声明只描述合成输入。原件摘要、库摘要和归档校验和分开。
    import tomllib
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    versions = {"rustix": "1.1.5", "bitflags": "2.13.2", "linux-raw-sys": "0.12.1"}
    packages = {p["name"]: p for p in lock["package"] if versions.get(p["name"]) == p["version"]}
    if (packages.keys() != versions.keys() or sorted(packages["rustix"]["dependencies"]) !=
            ["bitflags 2.13.2", "errno", "libc", "linux-raw-sys", "windows-sys 0.61.2"]
            or any(packages[name].get("dependencies") for name in ("bitflags", "linux-raw-sys"))):
        raise ValueError("看护候选与目标锁文件不符")
    locked = tuple((name, v, packages[name]["checksum"]) for name, v in versions.items())
    declared = ("rustc", "cc", "ld", "sysroot", "watch", "build.rs", "build-output",
                "rustix", "bitflags", "linux-raw-sys")
    paths = ("bin/rustc", "bin/cc", "bin/ld", "sysroot.manifest", "source/stop_watch.rs",
             "rustix/build.rs", "rustix/output", "deps/librustix.rlib", "deps/libbitflags.rlib",
             "deps/liblinux_raw_sys.rlib")
    approved = tuple((role, path, ("baseline", i), "regular-ro", 1, 100, f"{i:064x}")
                     for i, (role, path) in enumerate(zip(declared, paths), 1))
    measured = (
        ("rustc", "bin/rustc", ("baseline", 1)), ("cc", "bin/cc", ("baseline", 2)),
        ("ld", "bin/ld", ("baseline", 3)), ("sysroot", "sysroot.manifest", ("baseline", 4)),
        ("watch", "source/stop_watch.rs", ("baseline", 5)), ("build.rs", "rustix/build.rs", ("baseline", 6)),
        ("build-output", "rustix/output", ("baseline", 7)), ("rustix", "deps/librustix.rlib", ("baseline", 8)),
        ("bitflags", "deps/libbitflags.rlib", ("baseline", 9)),
        ("linux-raw-sys", "deps/liblinux_raw_sys.rlib", ("baseline", 10)))
    scanned = tuple((*item, "regular-ro", 1, 100, hex(i)[2:].zfill(64)) for i, item in enumerate(measured, 1))
    flags = ("--edition=2024", "--forbid", "unsafe_code", "--extern", "rustix=deps/librustix.rlib",
             "-L", "dependency=deps", "source/stop_watch.rs", "-o", "/out/stop-watch")
    config = ("std", "process", "fs", "event")
    options = dict(consumed=(), readonly=True, empty=True, max_files=14, max_bytes=1040)
    scenarios = [(command, case) for command in (LINUX_CHECKS["build"], CARGO_REFERENCE) for case in (1, 2, 3)]
    for command, case in (*scenarios, (CARGO_REFERENCE, 7)):
        purpose = (command, "b" * 64, "c" * 64, LINUX_IMAGE, LINUX_TOOLCHAIN)
        approval = CargoBootstrap("independent", purpose, "linux_raw", config, locked, flags, approved)
        received = CargoBootstrap("inventory", (command, "b" * 64, "c" * 64, LINUX_IMAGE, LINUX_TOOLCHAIN),
                                  "linux_raw", ("std", "process", "fs", "event"), locked, flags, scanned)
        small = command == CARGO_REFERENCE
        batch = ("a" if small else "1") * 30 + f"{case:02d}"
        reference = replace(base_inputs, batch=batch, argv=command, bootstrap=approval, case=case)
        actual = replace(base_inputs, batch=batch, argv=command, bootstrap=received, case=case)
        if case == 1 and not small:
            reject("例号", check_cargo_inputs, replace(reference, case=7), replace(actual, case=7), **options)
        if case == 1:
            reject("构建批次", check_cargo_inputs, reference, replace(actual, batch="2" * 32), **options)
            reject("构建批次", check_cargo_inputs, reference, actual, **{**options, "consumed": (batch,)})
            if check_cargo_inputs(reference, actual, **options) != (1040, 14):
                raise ValueError("引导清单未计入上界")
            for why, change in (
                    ("未独立核准", None), ("未独立核准", received),
                    ("引导闭包", replace(approval, files=approved[:-1]))):
                reject(why, check_cargo_inputs, replace(reference, bootstrap=change), actual, **options)
            for why, change in (
                    ("不可读", None), ("闭包", replace(received, files=scanned[:-1])),
                    ("闭包", replace(received, files=scanned + scanned[-1:])),
                    ("引导用途", replace(received, purpose=(*purpose[:-1], "1.99.0"))),
                    ("引导特性", replace(received, features=config[:-1])),
                    ("引导依赖", replace(received, crates=locked[:2])),
                    ("引导参数", replace(received, flags=flags + ("-L", "/host"))),
                    ("引导对象", replace(received, files=((*scanned[0][:2], ("target", 1), *scanned[0][3:]), *scanned[1:]))),
                    ("引导对象", replace(received, files=((*scanned[0][:3], "symlink", *scanned[0][4:]), *scanned[1:]))),
                    ("引导清单不符", replace(received, files=((*scanned[0][:-1], "a" * 64), *scanned[1:])))):
                reject(why, check_cargo_inputs, reference, replace(actual, bootstrap=change), **options)
            reject("文件过多", check_cargo_inputs, reference, actual, **{**options, "max_files": 13})
        inputs = actual
        key = inputs.binding()
        session = key, b"C" * 32, b"N" * 16
        identity = b"".join(session)
        initial = b"OA01MI" + bytes(4) + identity + b"i" * 16 + bytes(8)
        group_scope = replace(scope, session=session, argv=command, case=case,
                              endpoints=(*scope.endpoints[:5], "target"))
        local = tuple(records(6, host, 6 * SECOND))
        remote = tuple(records(6, vm, SECOND))
        dispatch, bound = local[1].written, local[4].received
        exited = dispatch + SECOND
        closed = local[-1].received + 200
        accepted = closed + 300
        host_rows = readings(host, "control", (dispatch, bound, exited, accepted))
        remote_exit, end = remote[7 if case == 7 else 6].sent - 5000, remote[-1].received + 200

        def overlap(rows, observed_exit=remote_exit):
            departure = observed_exit + 100
            index = next(i for i, row in enumerate(rows) if row.end > departure)
            return vm, "tail", 100, rows[index - 1], departure, rows[index], end

        vm_rows = readings(vm, "tail", (remote[1].received, remote[4].received, remote_exit, end))
        journal = tuple((i, (remote[3].received if k == "born" else remote[4].received) + t, k, p, detail)
                        for i, t, k, p, detail in births)
        retained = replace(source, scope=group_scope, events=journal, closed=end, samples=vm_rows,
                           **synthetic_bytes(journal), overlap=overlap(vm_rows),
                           eof=(remote_exit - 2, remote_exit - 1),
                           streams=(("out", expected["stdout"]), ("err", expected["stderr"])))
        watch_proof = witness(owner, journal, scope=group_scope)
        independent = witness(other, journal, scope=group_scope)
        peer = CargoPeer(group_scope, initial, remote, vm_rows, watch_proof, independent, 100, SECOND,
                         remote_exit, remote_exit + 200, end, None, ("tail", remote_exit + 100, len(vm_rows), end))
        terminal = (("watch", 0), ("client", 0), ("container", 0), ("restart", 0), ("oom", 0))
        closure = CargoClosure(5 * SECOND + 40, 5 * SECOND + 90, 6 * SECOND, ((original, 0),), exited + 20,
                               ("observe", exited + 200, 0), exited, exited + 150, exited + 300, closed, accepted,
                               terminal, None, retained)
        phases = ("prepare", "compile", "artifact", "exit", "prepare", "dispatch", "candidate", "exit")
        times = [5 * SECOND + 100 * i for i in range(1, 7)] + [exited + 60, closed + 60]
        pairs = []
        for i, (phase, at) in enumerate(zip(phases, times), 1):
            stats = tuple(http(id=cid, name="/" + name, os_type="linux", read=f"2026-12-18T00:00:01.{i}Z",
                               memory_stats=dict(usage=1024 * MIB, limit=total, stats=dict(inactive_file=0)))
                          for (cid, _, _), name in zip(db_ids, DB_NAMES))
            pairs.append(CargoPair(phase, host, at, at + 50, cargo_target(command).window,
                                   (engine, db), stats, (engine, db), i))
        path = "debug/examples/reference" if small else "debug/OnlyAlpha"
        item = CargoFile(key, path, 1, 2, 65534, stat.S_IFREG | 0o755, 1, (path,), 1, hashlib.sha256(b"x").hexdigest())
        artifact = (item, item, item, [b"x"], [b"x"], 1)
        streams = (output, *stream_args)
        devices = tuple((name, free, 0, 1, 500, 1) for name, free in
                        (("host", (4096 if small else 8192) * MIB), ("vm", 2048 * MIB), ("tmpfs", 16 * MIB)))
        writes = tuple((name, disk, n * MIB, entries, (16 if name == "tmp" else n) * MIB, entries)
                       for name, disk, n in (("source", "host", 1), ("registry", "vm", 1), ("workspace", "vm", 1),
                                             ("target", "vm", 1), ("tmp", "tmpfs", 1),
                                             ("logs", "host", 800 if small else 4100),
                                             ("readback", "host", 1), ("backing", "host", 1024))
                       for entries in (16 if name == "registry" else 10,))
        layout = tuple((name, disk, name, key, "readonly" if name in ("source", "registry") else "exclusive-empty",
                        1, 4096, 4096, 1) for name, disk, *_ in writes)
        first = CargoBudget(reference, options,
                            devices, writes, dict(swap=limit, pids=pids, sample=None, estimate=(MIB, 500 * MIB),
                                                  extra=20 * MIB, drain=20 * MIB),
                            tuple(n * SECOND for n in ((15, 25, 60, 60, 300, 12, 30, 8, 12) if small else
                                                       (20, 40, 60, 300, 2800, 12, 90, 8, 12))),
                            (2 * SECOND, 4 * SECOND, 8 * SECOND, 3 * SECOND),
                            dict(per_pair=3 * MIB, per_frame=128, other=65536 * (604 if small else 3604) + 32 * MIB),
                            (5 * SECOND,) + (10,) * 8, layout, ("postgres-volume", "clickhouse-volume"))
        reject("首测缺少", first.check, inputs, limit, streams, artifact)
        proof = tuple((k, u, n, key, hashlib.sha256(k.encode()).hexdigest())
                      for k, u, n in first.measurement_items(limit, streams, artifact))
        budget = replace(first, measurement=proof)
        args = dict(inputs=inputs, budget=budget, session=session, initial=initial, exchanges=local, actors=group,
                    closure=closure, streams=streams, artifact=artifact, pairs=pairs, engine=engine, original=db_ids,
                    limit=limit, samples=host_rows, scope=group_scope, peer=peer)
        if case == 1:
            result = verify_cargo_trace(**args)
            if (result["pairs"], result["synchronous_pair_ns"], result["vm_union_ns"]) != (8, 400, 20 * len(vm_rows)):
                raise ValueError("独立观察或同步开销不符")
            reject("交接", verify_cargo_trace, **{**args, "peer": replace(
                peer, handoff=("tail", remote_exit + 101, len(vm_rows), end))})
            # 两端分别完整，但 VM 在宿主已确认退出后收到的应答之后才观察到退出。
            late = remote[7].received + 100
            late_rows = readings(vm, "tail", (remote[1].received, remote[4].received, late, end))
            late_peer = replace(peer, samples=late_rows, exited=late, ready=late + 200,
                                handoff=("tail", late + 100, len(late_rows), end))
            for reason, changes in (
                    ("在途", dict(peer=replace(peer, archive=(1, b"T")))),
                    ("在途", dict(closure=replace(closure, outstanding=(1, b"T")))),
                    ("退出先后", dict(peer=late_peer, closure=replace(closure, journal=replace(
                        retained, samples=late_rows, overlap=overlap(late_rows, late))))),
                    ("首测上界", dict(budget=replace(budget, measurement=proof[1:]))),
                    ("交接采样", dict(peer=replace(peer, samples=(replace(vm_rows[0], clock=host), *vm_rows[1:])))),
                    ("末点", dict(peer=replace(peer, samples=vm_rows[:-1]))),
                    ("原事件范围", dict(closure=replace(closure, journal=()))),
                    ("撤销", dict(closure=replace(closure, stopped=accepted))),
                    ("原退出", dict(closure=replace(closure, terminal=terminal[:-1])))):
                reject(reason, verify_cargo_trace, **{**args, **changes})
            # PI-6 两路共漏、末条丢失、跨域换钟和交接空洞均独立拒绝。
            for why, evidence in (
                    ("权限", replace(retained, access=(*rights, ("uid:65534", "tail", ("write",))))),
                    ("权限", replace(retained, access=(rights[0], (reader, "observe", ("signal",)), rights[2]))),
                    ("计数", replace(retained, attempts=7)), ("计数", replace(retained, lost=1)),
                    ("原字节", replace(retained, raw=retained.raw[:-1])),
                    ("原字节", replace(retained, span=(41, retained.span[1] - 1))),
                    ("字节范围", replace(retained, span=tuple(n + 1 for n in retained.span))),
                    ("计数", replace(retained, baseline=6)), ("计数", replace(retained, final=7)),
                    ("交接", replace(retained, opened=peer.opened + 1)),
                    ("交接", replace(retained, samples=vm_rows[:-1])),
                    ("交接", replace(retained, streams=())),
                    ("正常原组", replace(retained, requests=(("enter", original),)))):
                reject(why, verify_cargo_trace, **{**args, "closure": replace(closure, journal=evidence)})
            for kept_events in (journal[:-1], (journal[0], (2, *journal[-2][1:]), (3, *journal[-1][1:]))):
                missing = replace(peer, watch=replace(watch_proof, events=kept_events),
                                  observation=replace(independent, events=kept_events))
                reject("进程事件", verify_cargo_trace, **{**args, "peer": missing})
            reject("读回", verify_cargo_trace, **{**args, "artifact": (*artifact[:4], [b"y"], 1)})
            reject("正常原组", verify_cargo_trace, **{**args, "closure": replace(
                closure, journal=replace(retained, requests=None))})
            # 保持首测原件和额度一致，单独证明 10 个名额无法容纳新清单。
            tight = replace(budget, writes=tuple((*row[:3], 10, *row[4:]) if row[0] == "registry" else row
                                                 for row in writes),
                            measurement=tuple((k, u, 10 if k == "vm.registry.entries" else n, batch, src)
                                              for k, u, n, batch, src in proof))
            reject("原件或展开", verify_cargo_trace, **{**args, "budget": tight})
            reject("引导根", verify_cargo_trace, **{**args, "budget": replace(
                budget, protected=(*budget.protected, scanned[0][2]))})
            reject("EOF", verify_cargo_trace, **{**args, "streams": (output[:-1], *stream_args)})
            reject("原 Cargo wait", verify_cargo_trace, **{**args, "closure": replace(closure, waits=())})
            writing = replace(peer, watch=replace(watch_proof, writers=(child,)))
            reject("写端", verify_cargo_trace, **{**args, "peer": writing})
            reduced = replace(budget, inventory={**options, "max_bytes": 1039})
            reject("上界", verify_cargo_trace, **{**args, "budget": reduced})
            reject("撤销", verify_cargo_trace, **{**args, "peer": replace(peer, stopped=end - 1)})
            for why, sample in (("末点告警", raw.replace(b"3146752", b"3145728")),
                                ("停验线", raw.replace(b"3146752", b"1572864"))):
                changed = (*vm_rows[:-1], replace(vm_rows[-1], value=sample))
                reject(why, verify_cargo_trace, **{**args, "peer": replace(peer, samples=changed),
                                                  "closure": replace(closure, journal=replace(retained, samples=changed))})
            gap = tuple(s for s in vm_rows if not (s.phase == "tick" and s.end == SECOND + 21))
            gap = tuple(replace(s, seq=i) for i, s in enumerate(gap, 1))
            reject("定时点不全", verify_cargo_trace, **{**args, "peer": replace(peer, samples=gap,
                   handoff=("tail", remote_exit + 100, len(gap), end)),
                   "closure": replace(closure, journal=replace(retained, samples=gap, overlap=overlap(gap)))})
            continue

        handle = CargoHandle(group_scope, watch, original, 9, ("cloexec", "exclusive", "waitable"))

        def opening(right, compile_at):
            events = [(vm, right[0].received, "H", None), (host, dispatch, "issue", "P")]
            if len(right) > 1:
                for i, letter in enumerate(("P", "A", "C"), 1):
                    if i > 1:
                        events.append((host, local[i].written, "issue", letter))
                    events.append((vm, right[i].received, letter, None))
                events.extend(((vm, right[3].received + 1, "creating", None),
                               (vm, journal[0][1], "created", original),
                               (vm, right[4].sent - 1, "pidfd", handle), (vm, right[4].received, "B", None),
                               (vm, compile_at, "compile", None)))
            return events

        # IO-3 原 pidfd 首次可读在前，原 wait 在后。通知宿主不等待确认。
        if case == 7:
            reject("例号", verify_cargo_trace, **args)
            linker = CargoProcess(13, 12, 11, 13, 65534, "ld", "test", (1, 13))
            actors = (*group, linker)
            absent = {**gone, linker: ((1, 13), 3, "absent")}
            hs, vs = local[6].received + 200, remote[6].received + 200
            compile_at, link_at = remote[4].received + 20, remote[4].received + 30
            # 原始创建、写区和收尾按独立源序列核算，不由 observed 或进程表倒推。
            start_rows = ((journal[0][1], "born", original, watch), (compile_at, "born", child, original),
                          (link_at, "born", linker, child), (link_at + 1, "writer-open", linker, "target"))
            link_end = ((vs - 8, "writer-close", linker, "target"),
                        (vs - 7, "exit", linker, 0), (vs - 6, "reap", linker, child))
            compile_end = ((vs - 5, "exit", child, 0), (vs - 4, "reap", child, original))
            root_exit, root_wait = (vs - 2, "exit", original, 0), (vs + 5, "reap", original, watch)

            def numbered(rows):
                return tuple((i, *row) for i, row in enumerate(rows, 1))

            facts = numbered((*start_rows, *link_end, *compile_end, root_exit, root_wait))
            events = opening(remote, compile_at)
            events.extend(((vm, link_at, "link", None), (vm, vs, "ready", original),
                           (vm, vs, "stop", "exit-before-wait"), (vm, vs + 1, "drain", None),
                           (vm, vs + 2, "notify", None), (vm, vs + 3, "waiting", original),
                           (vm, vs + 5, "wait", (original, 0)), (vm, vs + 6, "observed", reader),
                           (host, hs, "stop", "cancelled")))
            history = tuple(CargoEvent(seq, at, axis, group_scope, kind, value,
                                       arbitration=42 if axis == vm and kind in ("ready", "stop") else None)
                            for seq, (axis, at, kind, value) in enumerate(events, 1))
            local_samples = readings(host, "control", (dispatch, bound, hs, exited, accepted), fault=True)
            remote_samples = readings(vm, "tail", (remote[1].received, remote[4].received, vs, remote_exit, end),
                                      fault=True)
            pending_t = (remote[5].sent, remote[5].request, b"")
            host_t = (local[5].sent, local[5].request)
            archive = (*host_t, local[5].written, local[5].response, vs + 7, remote[5].response)
            for completed, pending, in_flight in (
                    (5, (), ()), (5, pending_t, host_t), (5, pending_t, archive),
                    (6, (remote[6].sent, remote[6].request, b""), (local[6].sent, local[6].request)),
                    (7, (), ()), (6, (), ())):
                left, right = local[:completed], remote[:completed]
                notice = CargoExitNotice(group_scope, handle, 0, ("POLLIN",), 42, left, right, pending, in_flight,
                                         (vs - 2, vs, vs, vs + 1, vs + 2, vs + 3, vs + 5, vs + 6), hs,
                                         (remote_exit, remote_exit + 100, end, exited, exited + 20, exited + 200,
                                          closed, accepted))
                evidence = replace(retained, events=facts, attempts=len(facts), final=len(facts),
                                   **synthetic_bytes(facts), samples=remote_samples, overlap=overlap(remote_samples),
                                   eof=(vs + 4, vs + 6), receipt=notice)
                interrupted = replace(peer, exchanges=right, stopped=vs, samples=remote_samples,
                                      archive=in_flight[4:],
                                      handoff=("tail", remote_exit + 100, len(remote_samples), end),
                                      watch=witness(watch_proof, facts, gone=absent),
                                      observation=witness(independent, facts, gone=absent))
                failure = replace(closure, candidate=None, accepted=None, stopped=hs, journal=evidence,
                                  outstanding=in_flight[:4],
                                  terminal=(("watch", 125), ("client", 125), ("container", 125), *terminal[3:]))
                fault = dict(args, events=history, exchanges=left, peer=interrupted, closure=failure,
                             actors=actors, pairs=pairs[:6], samples=local_samples, pending=pending,
                             finished=accepted, artifact=(1,))
                if verify_cargo_fault(**fault) != ("exit-before-wait", "reaped", 0, 0, True):
                    raise ValueError("第七例原 wait 或零请求收尾不符")
                if completed == 5 and not pending:
                    # 同步改原通知，确保拒绝来自未发 T 却有送达或归档记录。
                    for delivered, archived in ((host_t, ()), ((), archive[4:])):
                        altered = replace(evidence, receipt=replace(notice, in_flight=delivered + archived))
                        reject("未发请求混入在途字节", verify_cargo_fault, **dict(
                            fault, peer=replace(interrupted, archive=archived),
                            closure=replace(failure, journal=altered, outstanding=delivered)))
                if pending == pending_t and in_flight == host_t:
                    sent, request, _ = pending_t
                    for why, wrong in (
                            ("唯一未答请求", (sent, request[:5] + b"X" + request[6:], b"")),
                            ("残帧", (sent, request, remote[5].response[:1]))):
                        altered = replace(evidence, receipt=replace(notice, pending=wrong))
                        reject(why, verify_cargo_fault, **dict(
                            fault, pending=wrong, closure=replace(failure, journal=altered)))
                    wrong_delivery = (host_t[0], local[6].request)
                    altered = replace(evidence, receipt=replace(notice, in_flight=wrong_delivery))
                    reject("在途 T 送达或身份不符", verify_cargo_fault, **dict(
                        fault, closure=replace(failure, journal=altered, outstanding=wrong_delivery)))
                if in_flight == archive:
                    for wrong in ((*host_t, hs, *archive[3:]), (*archive[:4], vs, archive[5]),
                                  (*archive[:5], b""), (*host_t, *archive[2:4])):
                        altered = replace(evidence, receipt=replace(notice, in_flight=wrong))
                        reject("在途应答", verify_cargo_fault, **dict(
                            fault, peer=replace(interrupted, archive=wrong[4:]),
                            closure=replace(failure, journal=altered, outstanding=wrong[:4])))
            # 同一个 B + T 的完整对照，每次只改变一项。原通知的两端顺序也须独立匹配。
            for bad in (replace(notice, flags=1), replace(notice, poll=("POLLIN", "POLLHUP")),
                        replace(notice, arbitration=43),
                        replace(notice, poll=("POLLERR",)), replace(notice, received=hs + 1),
                        replace(notice, handle=replace(handle, serial=8)),
                        replace(notice, order=notice.order[:-1]), replace(notice, vm=right[:-1]),
                        replace(notice, host=left[:-1]), replace(notice, pending=pending_t), ()):
                reject("原通知", verify_cargo_fault, **dict(
                    fault, closure=replace(failure, journal=replace(evidence, receipt=bad))))
            # 同轮也可以跨刻度。独立端记录同一原序，两个时刻必须分别吻合。
            earlier = tuple(replace(r, at=vs - 1) if r.action == "ready" else r for r in history)
            times = (vs - 2, vs - 1, *notice.order[2:])
            seen = replace(evidence, receipt=replace(notice, order=times))
            if verify_cargo_fault(**dict(fault, closure=replace(failure, journal=seen), events=earlier)) != (
                    "exit-before-wait", "reaped", 0, 0, True):
                raise ValueError("同轮仲裁被误判为同时刻")
            altered = tuple(replace(r, value="pressure") if r.action == "stop" and r.clock == vm else r
                            for r in history)
            early_wait = tuple(replace(r, action="waiting") if r.action == "ready" else
                               replace(r, action="ready") if r.action == "waiting" else r for r in history)
            # 模拟先消费了退出状态，再收到就绪。仲裁行号和本端时钟仍连续。
            first_wait = tuple(replace(r, seq=i, at=vs if r.action in ("waiting", "wait") else r.at)
                               for i, r in enumerate((*history[:13], *history[17:19], *history[13:17],
                                                      *history[19:]), 1))
            for why, changed in (
                    ("同次仲裁", dict(events=tuple(replace(r, arbitration=43) if r.action == "ready" else r
                                                for r in history))),
                    ("原首因 pressure", dict(events=altered)), ("退出通知切点", dict(events=early_wait)),
                    ("wait 冲突", dict(events=first_wait)),
                    ("故障例号", dict(inputs=replace(inputs, case=4))),
                    ("前缀", dict(exchanges=left[:4], peer=replace(interrupted, exchanges=right[:4]))),
                    ("多个未答", dict(pending=(pending_t, pending_t))),
                    ("追发", dict(pending=(vs - 1, right[-1].request, b""))),
                    ("撤销", dict(exchanges=(*left[:-1], replace(left[-1], written=hs, received=hs)))),
                    ("原通知", dict(exchanges=left[:-1], peer=replace(interrupted, exchanges=right[:-1]))),
                    ("故障例号", dict(scope=replace(group_scope, case=3))),
                    ("故障例号", dict(inputs=replace(inputs, case=9))),
                    ("唯一原 Cargo", dict(closure=replace(failure, waits=failure.waits * 2))),
                    ("零请求", dict(closure=replace(failure, journal=replace(evidence, requests=((child,),))))),
                    ("外层", dict(closure=replace(failure, terminal=terminal))),
                    ("收尾", dict(closure=replace(failure, candidate=hs))), ("收尾", dict(artifact=artifact)),
                    ("达到截止，原首因 exit-before-wait", dict(finished=left[-1].written + 10 * SECOND))):
                reject(why, verify_cargo_fault, **dict(fault, **changed))

            # IO-4 共用同一份未改的 7A。只移动或替换后代收尾，重算每份副本的序号和字节范围。
            late_exit = (vs + 3, "exit", child, 0)
            later_write = (vs - 1, "write", linker, "target")
            adoption = (vs - 1, "adopt", child, (group_scope.namespace, 1))
            init_wait = (vs + 4, "reap", child, (group_scope.namespace, 1))
            variants = (
                (*link_end, root_exit, late_exit),
                (root_exit, later_write, (vs, "writer-close", linker, "target"),
                 (vs + 1, "exit", linker, 0), (vs + 2, "reap", linker, child), late_exit),
                (*link_end, compile_end[0], root_exit),
                (*link_end, root_exit, adoption, late_exit, init_wait),
            )

            def copy_tree(middle, *, prefix=start_rows):
                rows = numbered((*prefix, *middle, root_wait))
                changed = replace(evidence, events=rows, attempts=len(rows), final=len(rows), **synthetic_bytes(rows))
                readers = replace(interrupted, watch=witness(interrupted.watch, rows),
                                  observation=witness(interrupted.observation, rows))
                return dict(fault, closure=replace(failure, journal=changed), peer=readers)

            # 进程和终态全部吻合也必须有能构造持续写入反例的原链接器写端区间。
            reject("链接器写端", verify_cargo_fault, **copy_tree(
                (*link_end[1:], *compile_end, root_exit), prefix=start_rows[:3]))

            def check_isolation(record, expected_reason, position, remaining=(), tail=()):
                try:
                    verify_cargo_fault(**record)
                except CargoIsolation as error:
                    if (str(error) != expected_reason or error.seq != position or error.remaining != remaining
                            or error.followup != tail or error.state != "unresolved" or not error.stop_batch
                            or error.requests or error.successors or error.accepted or error.outer != "failure"):
                        raise ValueError("首错、续证或未决隔离处置不符") from error
                else:
                    raise ValueError("后到零退出或事后空表不能补证")

            def check_seventh(control, copies):
                if not control or len(copies) != 4:
                    raise ValueError("第七例缺少对照或反例")
                if verify_cargo_fault(**control) != ("exit-before-wait", "reaped", 0, 0, True):
                    raise ValueError("第七例未核实原件")
                # 根据原件位置独立指定首错、活子、未回收和仍持有的写端，不能从判定结果反推。
                cuts = ((8, (child,), (), ()), (5, (child,), (), (linker,)),
                        (9, (), (child,), ()), (8, (child,), (), ()))
                for record, variant, (seq, live, zombies, writers) in zip(copies, variants, cuts):
                    # 撤销、请求、交接、清点及控制字节必须原封不动。仅还原事件和由事件计算的字段。
                    altered = record["closure"].journal
                    rows = altered.events
                    base = control["closure"].journal
                    restored = replace(altered, events=base.events, raw=base.raw, span=base.span, order=base.order,
                                       partitions=base.partitions, attempts=base.attempts, final=base.final)
                    original_peer = control["peer"]
                    restored_peer = replace(record["peer"], watch=witness(record["peer"].watch, facts),
                                            observation=witness(record["peer"].observation, facts))
                    unchanged = dict(record, closure=replace(record["closure"], journal=restored), peer=restored_peer)
                    if (unchanged != control or rows != numbered((*start_rows, *variant, root_wait))
                            or rows[:seq - 1] != facts[:seq - 1] or rows[seq - 1] == facts[seq - 1]
                            or rows[seq - 1][1:] != root_exit or rows[-1][1:] != root_wait):
                        raise ValueError("副本修改超出原退出区间")
                    reason = "父先退仍有活子进程" if live else "父先退仍有待收子进程"
                    check_isolation(record, reason, seq, (live, zombies, writers), rows[seq:])
                    # 分别只替换看护或观察者一方，另一方及独立源仍保留完整的 7A。
                    for side in ("watch", "observation"):
                        skew = replace(original_peer, **{side: getattr(record["peer"], side)})
                        check_isolation(dict(control, peer=skew), "进程事件与源端原件冲突", seq)
                if (control["closure"].journal.events != facts or control["peer"].watch.events != facts
                        or control["peer"].observation.events != facts):
                    raise ValueError("未保留第七例原件")

            copies = tuple(map(copy_tree, variants))
            check_seventh(fault, copies)
            reject("缺少对照", check_seventh, None, copies)
            for i in range(4):
                reject("缺少对照", check_seventh, fault, copies[:i] + copies[i + 1:])
            reject("父先退仍有活子进程", check_seventh, copies[0], copies)
            reject("副本修改", check_seventh, fault, (*copies[:3], copies[0]))
            for changed_field in (dict(receipt=()), dict(requests=(("reserve", child),))):
                mixed = replace(copies[0]["closure"].journal, **changed_field)
                changed = dict(copies[0], closure=replace(copies[0]["closure"], journal=mixed))
                reject("副本修改", check_seventh, fault, (changed, *copies[1:]))
            # 后半段要有独立的原写端或收养关系。前半段虽能锁停，错误的后半段不计覆盖。
            for index, bad in ((1, (vs - 1, "write", child, "target")),
                               (3, (vs - 1, "adopt", child, (group_scope.namespace + 1, 1)))):
                variant = variants[index]
                changed = tuple(bad if row[1] in ("write", "adopt") else row for row in variant)
                extra = (linker,) if index == 1 else ()
                check_isolation(copy_tree(changed), "父先退仍有活子进程", 5 if index == 1 else 8,
                                ((child,), (), extra), None)
            continue

        # PI-3、PI-8 不给故障轨迹填候选、E、R 或接纳。分别模拟原父回收、零退出及 P 未消费。
        for empty, status in (((True, None),) if case == 2 else ((False, -2), (False, 0))):
            n = 1 if empty else 5
            left, right = local[:2 if empty else n], remote[:n]
            hs, vs = local[n].sent + 100, remote[n].sent + 100
            challenge = remote[n].request
            events = opening(right, remote[4].received + 1)
            req = CargoRequest(handle, "SIGINT", 0, group_scope.locks, reader)
            reason = "cancelled" if empty else "frontend-exit"
            events.extend(((host, hs, "stop", reason), (vm, vs, "stop", "cancelled"),
                           (vm, vs + 1, "drain", None), (host, hs + 10, "frontend", None)))
            if empty:
                events.append((vm, vs + 10, "empty", reader))
                facts, calls, absent = (), (), {}
            else:
                events.extend(((vm, vs + 2, "reserve", req), (vm, vs + 3, "enter", req),
                               (vm, vs + 4, "return", (req, 0)), (vm, vs + 8, "ready", original),
                               (vm, vs + 9, "waiting", original), (vm, vs + 10, "wait", (original, status)),
                               (vm, vs + 11, "observed", reader)))
                calls = ((req, vs + 3, vs + 4, 0),)
                facts = (*journal[:2], (3, vs + 5, "exit", child, 0), (4, vs + 6, "reap", child, original),
                         (5, vs + 7, "exit", original, status), (6, vs + 10, "reap", original, watch))
                absent = gone
            history = tuple(CargoEvent(seq, at, axis, group_scope, kind, value)
                            for seq, (axis, at, kind, value) in enumerate(events, 1))
            host_prefix = (dispatch,) if empty else (dispatch, bound)
            vm_prefix = (remote[1].sent,) if empty else (remote[1].received, remote[4].received)
            local_samples = readings(host, "control", (*host_prefix, hs, exited, accepted), fault=True)
            remote_samples = readings(vm, "tail", (*vm_prefix, vs, remote_exit, end), fault=True)
            # 交接凭据先绑定原挑战，再由独立通道记录两端的原通知及末点。
            receipt = (session, "tail", challenge, remote[n].sent, hs, vs, vs + 1, hs + 10, remote_exit,
                       exited, exited + 20, remote_exit + 100, exited + 200, end, closed, reason, ("check", "lifecycle"),
                       () if empty else ("frontend", 0, watch, reader, "client-live"))
            evidence = replace(retained, events=facts, attempts=len(facts), final=len(facts), requests=calls,
                               **synthetic_bytes(facts), overlap=overlap(remote_samples),
                               samples=remote_samples, streams=() if empty else retained.streams,
                               eof=() if empty else (vs + 9, vs + 10), receipt=receipt)
            interrupted = replace(peer, exchanges=right, stopped=vs, samples=remote_samples,
                                  handoff=("tail", remote_exit + 100, len(remote_samples), end),
                                  watch=witness(watch_proof, facts, gone=absent),
                                  observation=witness(independent, facts, gone=absent))
            failure = replace(closure, candidate=None, accepted=None, stopped=hs, journal=evidence,
                              waits=() if empty else ((original, status),),
                              terminal=(("watch", 125), ("client", 125), ("container", 125), *terminal[3:]))
            fault = dict(args, events=history, exchanges=left, peer=interrupted, closure=failure,
                         actors=() if empty else group, pairs=pairs[:6], samples=local_samples,
                         pending=(remote[n].sent, challenge, b""), finished=accepted,
                         artifact=(1,), streams=(None, None, *stream_args[1:]) if empty else streams)
            decision = verify_cargo_fault(**fault)
            if decision != (reason, "empty" if empty else "reaped", 0 if empty else 1, status, status != 0):
                raise ValueError("未核实故障命中、原退出或封闭的失败结论")
            # 观察者收到的第二停因不能改写成另一个故障，撤销与回收应由同一份原件交叉证明。
            altered_stop = tuple(replace(r, value="timeout") if r.action == "stop" and r.clock == vm else r
                                 for r in history)
            reject("原仲裁", verify_cargo_fault, **{**fault, "events": altered_stop})
            for action in ("drain", "frontend"):
                shifted = tuple(replace(r, at=r.at + 1) if r.action == action else r for r in history)
                reject("因果", verify_cargo_fault, **{**fault, "events": shifted})
            for why, changed in (
                    ("外层", dict(closure=replace(failure, terminal=terminal))),
                    ("因果", dict(closure=replace(failure, journal=replace(evidence, receipt=())))),
                    ("未答请求", dict(pending=())),
                    ("残帧", dict(pending=(remote[n].sent, challenge, b"x"))),
                    ("前缀", dict(exchanges=local)), ("收尾", dict(closure=replace(failure, accepted=accepted))),
                    ("达到截止", dict(finished=hs + 10 * SECOND))):
                reject(why, verify_cargo_fault, **{**fault, **changed})
            if not empty:
                missing_bound = readings(host, "control", (dispatch, hs, exited, accepted), fault=True)
                reject("边界补样", verify_cargo_fault, **{**fault, "samples": missing_bound})
                vm_missing = readings(vm, "tail", (remote[1].received, vs, remote_exit, end), fault=True)
                reject("边界补样", verify_cargo_fault, **{**fault, "peer": replace(
                    interrupted, samples=vm_missing, handoff=("tail", remote_exit + 100, len(vm_missing), end)),
                    "closure": replace(failure, journal=replace(
                        evidence, samples=vm_missing, overlap=overlap(vm_missing)))})
                # EOF 可先于或晚于 wait。两端必须各有原 EOF，pidfd 就绪本身不算回收。
                for ends in ((vs + 6, vs + 7), (vs + 11, vs + 9), (vs + 11, vs + 12)):
                    observation = replace(evidence, eof=ends)
                    if verify_cargo_fault(**{**fault, "closure": replace(failure, journal=observation)}) != decision:
                        raise ValueError("EOF 到达顺序影响回收")
                reject("EOF 时刻", verify_cargo_fault, **{**fault,
                       "closure": replace(failure, journal=replace(evidence, eof=(vs + 8,)))})
                reject("因果", verify_cargo_fault, **{**fault,
                       "closure": replace(failure, journal=replace(evidence, receipt=receipt[:-1]))})
                reject("原仲裁", verify_cargo_fault, **{**fault, "events": tuple(
                    replace(r, value="cancelled") if r.action == "stop" and r.clock == host else r for r in history)})
                for why, changed in (
                        ("写端", dict(peer=replace(interrupted, observation=replace(interrupted.observation,
                                                                                  writers=(child,))))),
                        ("原 Cargo wait", dict(closure=replace(failure, waits=()))),
                        ("请求", dict(closure=replace(failure, journal=replace(evidence, requests=())))),
                        ("EOF", dict(streams=(output[:-1], *stream_args)))):
                    reject(why, verify_cargo_fault, **{**fault, **changed})
                reject("撤销", verify_cargo_trace, **{**args, "closure": failure})


def linux_probe(purpose, locks=None, *, registration=None):
    readiness = purpose == READINESS
    registered = purpose in (READINESS, TREE)
    if (purpose not in ("metadata", "schedule", "graph", "bootstrap", READINESS, TREE)
            or registered != (registration is not None) or registered and not locks):
        raise ValueError("未登记的离线用途")
    check_verification_locks()
    if registered:
        evidence, digest, request_hash = registration
        if purpose == TREE and tree_anchor(evidence, digest)[1] != request_hash:
            raise ValueError("双锁交接期间编译树登记被替换")
    else:
        evidence = Path(tempfile.mkdtemp(prefix=f"oa33-{purpose}.", dir="/private/tmp"))
        digest = verification_source_sha256(ROOT)
    print("离线证据", purpose, evidence, digest, file=sys.stderr, flush=True)
    entry = ("from pathlib import Path; import sys; sys.path.insert(0, 'scripts'); "
             "from _backend_checks import OfflineProbe; "
             "OfflineProbe(Path(sys.argv[1]), sys.argv[2], sys.argv[3]).execute("
             "*sys.argv[5:], request_hash=sys.argv[4] or None)")
    try:
        command = [sys.executable, "-I", "-B", "-c", entry, str(evidence), digest, purpose,
                   request_hash if registered else ""]
        wall_start = monitor_ns()
        result = supervised_local(command, category="functional", evidence=evidence / "host",
                                  env=clean_environment(), source=digest, controlled=locks, readiness=readiness, tree=purpose == TREE)
        if locks:
            wall_end = monitor_ns()
            DatabaseMonitor.finish_cost(evidence, purpose, digest)
            print("宿主监督整批墙钟 ns", purpose, wall_end - wall_start, flush=True)
        if readiness and result == 0:
            print("本次 Linux 引导前内存余量就绪，仅对本次观测有效", flush=True)
        return result
    finally:
        for key, stream in (("stdout", sys.stdout), ("stderr", sys.stderr)):
            log = evidence / "host" / key
            if log.is_file():
                with log.open("rb") as output:
                    shutil.copyfileobj(output, stream.buffer)


def linux_mount(path, target, *, writable=False):
    if path.resolve(strict=True) != path or any(c in str(path) for c in ',\n"'):
        raise ValueError("Linux 输入路径不规范")
    return ["--mount", f"type=bind,src={path},dst={target}" + ("" if writable else ",readonly")]


def linux_container(*, isolated_pid=False, loopback=False):
    # 只由 Mac 外层调用。无凭据目标不发布端口，也不挂宿主的 HOME 或 Docker 接口。
    return ["docker", "run", "--rm", "--pull=never", "--platform", "linux/arm64", "--network",
            "host" if loopback else "none",
            "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
            "--user", f"{os.getuid()}:{os.getgid()}", "--tmpfs", "/tmp:rw,nosuid,nodev,mode=1777",
            "--init=false" if isolated_pid else "--init"]


class LinuxBuild:
    """只将构建命令和文件路径投影到目标平台。运行阶段不调用 Cargo。"""

    def __init__(self, batch, output):
        self.container = sys.platform == "darwin"
        if (not self.container and sys.platform != "linux") or os.uname().machine not in ("aarch64", "arm64"):
            raise ValueError("需要 Linux ARM64 目标或本机 ARM64 开发环境")
        self.output = output
        self.source = batch / "source"
        self.manifest = freeze_linux_source(self.source)
        if self.container:
            # 仅容器内使用固定 /source 路径。原生 Linux 每批独立路径。
            reuse_cargo_source_times(self.source, self.manifest, output)
        self.root = Path("/source") if self.container else self.source
        self.target = Path("/out") if self.container else output
        self.env = clean_environment()
        self.prefix = []
        settings = dict(CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(self.target),
                        CARGO_TERM_COLOR="never", RUSTUP_TOOLCHAIN=LINUX_TOOLCHAIN)
        if self.container:
            settings.update(HOME="/tmp", CARGO_HOME="/tmp/cargo")
            if "CARGO_BUILD_JOBS" in self.env:
                settings["CARGO_BUILD_JOBS"] = self.env["CARGO_BUILD_JOBS"]
            self.prefix = [*linux_container(), "--workdir", str(self.root),
                           "--tmpfs", "/tmp/cargo:rw,nosuid,nodev,mode=1777",
                           *linux_mount(self.source, self.root), *linux_mount(output, self.target, writable=True),
                           *(arg for key, value in settings.items() for arg in ("-e", f"{key}={value}"))]
        else:
            settings.update(HOME=str(batch), CARGO_HOME=str(batch / "cargo"))
            self.env.update(settings)
        self.batch = batch

    def prepare(self, dependencies):
        if dependencies:
            registry = self.batch / "registry" if self.container else self.batch / "cargo/registry"
            registry.parent.mkdir(exist_ok=True)
            stage_cargo_registry(self.source, registry)
            if self.container:
                preserve_registry_times(self.source, registry)
                self.prefix += linux_mount(registry, "/tmp/cargo/registry")
        if self.container:
            self.prefix.append(LINUX_IMAGE)
        compiler = self.capture(["rustc", "-vV"])
        if (hashlib.sha256(compiler).hexdigest() != "400bbffa76b9d6319991c5e4b0732abe292a45eaea24b5b9dbb9476bb9c54595"
                or self.capture(["cargo", "--version"]) != b"cargo 1.99.1 (5f94df478 2026-08-27)\n"):
            raise ValueError("Linux 构建工具与已核实目标不符")

    def capture(self, argv):
        # 仅 Cargo 测试目标。每次启动均需读取真实映像并编译 WASM。
        # 保持本工程的调试断言、溢出检查、独立复演和超时，剔除调试段并优化第三方依赖。
        if argv[:2] == ["cargo", "test"]:
            argv = [*argv, "--config", "profile.test.debug=0", "--config", 'profile.test.package."*".opt-level=1']
        return subprocess.check_output([*self.prefix, *argv], cwd=self.source, env=self.env)

    def storage_fixtures(self, program):
        """在交付登录之前生成辅助程序。只使用同次构建的 storage。"""
        program.verify()
        fault = self.target / "fail-sync"
        second = self.target / "storage-second"
        self.capture(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "-static",
                      "test/storage/backtest_preparation/fail_sync.c", "-o", str(fault)])
        self.capture(["strip", "--strip-all", "-o", str(second), str(program.executable)])
        program.verify()
        if target_digest(self.artifact(second)) == program.identities[program.executable][-1]:
            raise ValueError("第二份因子构建测试程序未改变")
        return LinuxProgram(self, fault), LinuxProgram(self, second)

    def preflight_launcher(self):
        path = self.target / "preflight-input"
        self.capture(["rustc", "--edition=2024", "test/preflight/launch.rs", "-o", str(path)])
        return LinuxProgram(self, path)

    def verify(self):
        if source_files(self.source) != self.manifest or source_files(ROOT) != self.manifest:
            raise ValueError("Linux 构建或验证期间源码发生变化")

    def libraries(self):
        metadata = json.loads(self.capture(linux_build_request("metadata")))
        return workspace_libraries(metadata, self.source, linux=self.container, linux_target=str(self.target))

    def artifact(self, path):
        relative = path.relative_to(self.target)
        actual = self.output / relative
        if (".." in relative.parts or actual.resolve(strict=True) != actual
                or not actual.is_file() or not os.access(actual, os.X_OK)):
            raise ValueError("Linux 可执行文件缺失或不属于本次构建")
        with actual.open("rb") as stream:
            header = stream.read(20)
        if header[:7] != b"\x7fELF\x02\x01\x01" or header[18:20] != b"\xb7\x00":
            raise ValueError("测试工件不是 Linux ARM64 ELF")
        return actual

    def backend(self, name):
        start = time.monotonic()
        if name == "claim_schedule":
            path = self.target / name
            self.capture(["rustc", "--edition=2024", "--forbid", "unsafe_code", "--test",
                          "test/storage/claim_schedule.rs", "-o", str(path)])
            binary = None
            cached = False
        else:
            command, _ = build_settings(name)
            records = cargo_executables(self.capture(command).decode())
            path, cached, binary = backend_artifacts(records, name, self.root, self.target)
        print(f"Linux {name} 构建 {time.monotonic()-start:.3f}s，缓存 {cached}", flush=True)
        self.verify()
        return LinuxProgram(self, path, binary)

    def units(self, selected, *, runtime_input=False, timing=None):
        timing = timing if timing is not None else UnitTimings()
        timing.enter("元数据")
        workspace, kernel, available = self.libraries()
        timing.enter("准备")
        if runtime_input:
            if kernel.get("onlyalpha-runtime") != self.source / "crates/runtime":
                raise ValueError("缺少登记的 Runtime 单测库")
            required = selected = {"onlyalpha-runtime": BACKTEST_RUNTIME_CASES}
        else:
            required = library_requirements(kernel, self.source, available, full=selected is None)
        packages = available if selected is None else set(selected)
        if not packages <= available:
            raise ValueError("单测选择超出可测库")
        targets = library_targets(workspace, packages, lambda command: self.capture(command).decode(),
                                  linux_target=self.target, timing=timing)
        self.verify()
        for name, (executable, cached) in sorted(targets.items()):
            print(f"Linux 库 {name}，缓存 {cached}", flush=True)
            timing.enter("工件摘要")
            program = LinuxProgram(self, executable)
            timing.enter("发现")
            found, ignored = libtest_inventory(program.command(), (), env=clean_environment(),
                                                verify_target=program.verify)
            timing.enter("准备")
            expected = library_selection(workspace[name], self.root, found, ignored, required,
                                         full=selected is None, selected=None if selected is None else selected[name])
            cwd = Path(workspace[name]["manifest_path"]).parent
            inputs = ()
            if name == "onlyalpha-wasm-host":
                inputs = ((self.source / "contracts/wasm", self.root / "contracts/wasm"),)
            timing.enter("工件摘要")
            if expected is BUILD_ONLY:
                result = program.run_target((), inputs=inputs, cwd=cwd, timing=timing)
                status = library_result(result.stdout, result.returncode, expected, found)
                if not status:
                    print(f"{name} 仅构建，原生用例 0", flush=True)
            else:
                status = program.execute(found, expected, inputs=inputs, cwd=cwd, timing=timing)
            timing.enter("收尾")
            if status:
                return status
        return 0

    def binance_input(self, root):
        name = "backtest-input-evidence"
        package = "onlyalpha-data-source-binance"
        messages = self.capture(["cargo", "test", "--locked", "-p", package, "--test", name,
                                 "--no-run", "--message-format=json-render-diagnostics"]).decode()
        records = cargo_executables(messages)
        if len(records) != 1:
            raise ValueError("Binance 输入测试目标不唯一")
        record = records[0]
        path = Path(record["executable"])
        source = self.root / "plugs" / package
        if (record["target"]["kind"] != ["test"] or record["target"]["name"] != name
                or record["target"]["src_path"] != str(source / "tests/backtest_input_evidence.rs")
                or record["manifest_path"] != str(source / "Cargo.toml")
                or record["profile"].get("test") is not True or path.parent != self.target / "debug/deps"
                or not re.fullmatch("backtest_input_evidence-[0-9a-f]+", path.name)):
            raise ValueError("Binance 输入测试目标身份不符")
        program = LinuxProgram(self, path)
        found = program.discover(REQUIRED_BINANCE_CASES)
        if found != REQUIRED_BINANCE_CASES:
            raise ValueError("Binance 测试清单与实际目标不符")
        day = Path("/inputs/day") if self.container else root
        files = day_originals(root)
        inputs = tuple((root / name, day / name) for name in files)
        status = program.execute(found, found, inputs=inputs, day=day)
        if day_originals(root) != files:
            raise ValueError("Binance 归档原件在验证期间发生变化")
        return status


class LinuxProgram:
    """执行已核实的二进制。测试工件与被测程序在运行时只读。"""

    def __init__(self, build, executable, binary=None):
        self.build = build
        self.executable = executable
        self.files = {name: build.artifact(name) for name in (executable, binary) if name}
        self.identities = self.snapshot()
        print(f"Linux {executable} SHA-256 {self.identities[executable][-1]}", flush=True)

    def snapshot(self):
        identities = {}
        for name, path in self.files.items():
            # Cargo 可能把 deps 中的成品硬链接到 debug/OnlyAlpha。
            before = tool_identity(path.lstat())
            digest = target_digest(path)
            if before != tool_identity(path.lstat()) or not os.access(path, os.X_OK):
                raise ValueError("Linux 可执行文件在核验时已改变")
            identities[name] = (before, digest)
        return identities

    def verify(self):
        if self.snapshot() != self.identities:
            raise ValueError("Linux 测试或 Backend 工件已更换")

    def command(self, *, private=False, inputs=(), cwd=None, day=None):
        if not self.build.container:
            if any(str(path) != str(target) for path, target in inputs):
                raise ValueError("原生 Linux 需要在约定路径提供用例输入")
            return [str(self.executable)]
        args = linux_container(isolated_pid=private)
        # 静态成品独立运行，测试进程看不到构建镜像里的 Cargo、Rust 和 C 工具。
        args += ["--tmpfs", "/usr/local:ro,noexec,nosuid,nodev", "--tmpfs", "/usr/bin:ro,noexec,nosuid,nodev"]
        for target, path in self.files.items():
            args += linux_mount(path, target)
        for path, target in inputs:
            args += linux_mount(path, target)
        if day is not None:
            args += ["-e", f"ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR={day}"]
        if cwd:
            args += ["--workdir", str(cwd)]
        return [*args, "--entrypoint", str(self.executable), LINUX_IMAGE]

    def discover(self, required):
        start = time.monotonic()
        found = discover_named_tests(self.command(), required, (), env=clean_environment(), verify_target=self.verify)
        print(f"Linux 发现 {len(found)} 项，用时 {time.monotonic()-start:.3f}s", flush=True)
        return found

    def run(self, required):
        found = self.discover(required)
        if found != required:
            raise ValueError("目标包含未登记的用例")
        return self.execute(found, required)

    def execute(self, found, expected, *, inputs=(), cwd=None, day=None, timing=None):
        if not expected or not expected <= found:
            raise ValueError("实际目标未发现指定用例")
        filters = () if expected == found else ("--exact", *sorted(expected))
        result = self.run_target(filters, inputs=inputs, cwd=cwd, day=day, timing=timing)
        return named_result(result.stdout, result.returncode, expected, found)

    def run_target(self, filters, *, inputs=(), cwd=None, day=None, timing=None):
        env = clean_environment()
        if day is not None and not self.build.container:
            env["ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"] = str(day)
        command = self.command(inputs=inputs, cwd=cwd, day=day)
        self.verify()
        if timing is not None:
            timing.enter("执行")
        result = run_libtest(command, filters, ROOT if self.build.container else cwd or ROOT, env, default_threads=1)
        if timing is not None:
            timing.enter("核对")
        print(result.stdout, end="", flush=True)
        self.verify()
        return result


@contextmanager
def linux_build(*, dependencies=True):
    base = ROOT / "target/phase33-linux"
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    if base.resolve(strict=True) != base or base.stat().st_uid != os.getuid() or base.stat().st_mode & 0o077:
        raise ValueError("Linux 构建输出需要当前用户独占的规范目录")
    output = base / "out"
    if output.is_symlink():
        raise ValueError("Linux 构建输出不得为符号链接")
    with backend_output(output), tempfile.TemporaryDirectory(dir=base) as work:
        build = LinuxBuild(Path(work), output)
        build.prepare(dependencies)
        yield build
        build.verify()


def linux_worker(selected):
    name, ordered = worker_selection(selected, linux=True)
    needed = linux_worker_inputs(ordered)
    inputs = {}
    for key in needed:
        path = Path(LINUX_INPUTS[key])
        if sys.platform == "darwin":
            path = Path.home() / ".config/onlyalpha/dev-33" / path.relative_to("/")
        target_digest(path, LINUX_INPUT_DIGESTS[key])
        inputs[key] = (path, LINUX_INPUTS[key])
    progress = Progress("worker-local")
    passed = 0
    status = 1
    try:
        with linux_build(dependencies=name != "claim_schedule") as build:
            program = build.backend(name)
            discovered = program.discover(CLAIM_SCHEDULE if name == "claim_schedule" else WORKER_STORAGE_CASES)
            for test in ordered:
                item = Case("linux", "local", test)
                private = test in PRIVATE_PROBES
                mounts = [inputs[key] for key in linux_worker_inputs([test])]
                program.verify()
                facts = exact(program.command(private=private, inputs=mounts), clean_environment(),
                              discovered, item, progress, private_init=private and build.container)
                program.verify()
                if facts:
                    raise ValueError("无库用例出现业务记录")
                progress.write("result", item, status="PASS")
                progress.require()
                passed += 1
        status = 0
    except subprocess.CalledProcessError as error:
        status = error.returncode
    finally:
        progress.finish(status, passed, len(ordered))
    return status or int(progress.failed)


def linux_test(area, selected=None, *, extend=False, timing=None):
    """仅投影已登记的目标和用例。角色缺失必须先于任何准备动作失败。"""
    if area == "worker-local" and selected == TREE_CASE:
        if extend or sys.argv[1:] != TREE_ARGS:
            raise ValueError("编译进程树仅支持独立入口")
        registration = consume_readiness_request(TREE)
        check_local_inputs(strict=True)
        with hold_stop_locks(STOP_LOCKS) as locks:
            return linux_probe(TREE, locks, registration=registration)
    if area == "worker-local" and selected == READINESS_CASE:
        if extend or sys.argv[1:] != READINESS_ARGS:
            raise ValueError("内存就绪检查仅支持独立入口")
        registration = consume_readiness_request()
        check_local_inputs(strict=True)
        with hold_stop_locks(STOP_LOCKS) as locks:
            return linux_probe(READINESS, locks, registration=registration)
    if area == "preflight":
        return linux_preflight()
    if area.startswith("storage-"):
        require_isolated_role("storage")
        if area in ("storage-admission", "storage-admission-upgrade", "storage-installation", "storage-takeover"):
            return run_storage(area, selected, extend)
        raise ValueError("未知的存储验证用途")
    check_local_inputs({"ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"} if area in ("backtest-input", "runtime-input") else (),
                       linux=True)
    if area == "unit" and selected is not None:
        if not any(selected == trading_cases(group) for group in (*TRADING_GOLDEN, "all")):
            raise ValueError("交易黄金组超出登记范围")
    if area == "runtime-input" and selected != BACKTEST_RUNTIME_CASES:
        raise ValueError("回测输入的 Runtime 具名集合不符")
    if area in ("unit", "runtime-input", "backtest-input"):
        if area == "backtest-input":
            root = Path(os.environ.get("ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR", ""))
            day_originals(root)
        with linux_build() as build:
            status = build.units(selected, runtime_input=area != "unit", timing=timing)
            if status or area != "backtest-input":
                return status
            return build.binance_input(root)
    if area == "spot-dependencies":
        return linux_probe("graph")
    if area in LINUX_CHECKS:
        with linux_build(dependencies=area != "metadata") as build:
            if area == "metadata":
                workspace, _, packages = build.libraries()
                print(f"Linux workspace {len(workspace)} 个包，可测库 {len(packages)} 个")
            else:
                output = build.capture(linux_build_request(area))
                sys.stdout.buffer.write(output)
                if area == "build":
                    print("OnlyAlpha SHA-256", target_digest(build.artifact(build.target / "debug/OnlyAlpha")))
        return 0
    if area == "cli":
        with linux_build() as build:
            return build.backend("cli").run(LINUX_CLI_CASES)
    if area == "worker-local":
        if selected == STOP_CHANNEL:
            check_fault_scenarios()
            check_local_inputs(strict=True)
            with hold_stop_locks(STOP_LOCKS) as locks:
                return linux_probe("bootstrap", locks)
        return linux_worker(selected)
    raise ValueError(f"尚未接入的 Linux 验证用途 {area}")
