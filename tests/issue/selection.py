from __future__ import annotations

from support._backend_checks import (
    ADMISSION_GROUPS, CLAIM_SCHEDULE, CONFIGURED_PREFLIGHT, CONTROL_CASES, CURRENT_ADMISSION, FAULT_GROUPS, LINUX_INPUTS,
    LINUX_INPUT_DIGESTS, TARGET_WORKER_CASES, LOCAL_GROUPS, PRIVATE_PROBES, PROBE, READINESS,
    READINESS_CASE, SOURCE_EXECUTION, STOP_CHANNEL, TAKEOVER_ISSUE_CASES, TAKEOVER_GROUPS, TREE, TREE_CASE,
    PUBLICATION_OBSERVATION, WORKER_SCHEDULE_CASES, WORKER_STORAGE_CASES, check_fault_scenarios, diagnostic_scope,
)

MEMORY_STOP = "control::memory_stop_prevents_restart"
MEMORY_STOP_GROUP = "memory-stop"

# 链接仅供追溯。按组、Cargo 包、目标（空串表示 --lib）、用例全名登记来源和实际证明范围。
CUMULATIVE_FILL_ISSUE = ("https://github.com/nautechsystems/nautilus_trader/issues/5874",)
CACHE_CASES = (
    (
        "execution", "onlyalpha-order", "lifecycle",
        "unsupported_trailing_orders_leave_no_recoverable_state",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5695",),
        "上游恢复时丢失移动止损激活状态。当前只验证不支持的请求被拒绝且不污染已有订单和冷恢复。",
    ),
    (
        "execution", "onlyalpha-runtime", "",
        "session::spot_cumulative_tests::cumulative_ten_waits_for_the_original_seven_and_its_application",
        CUMULATIVE_FILL_ISSUE,
        "已入账 3 后收到累计 10，恢复后仍须取得并应用剩余 7 的原始成交。未模拟清退订单。",
    ),
    (
        "execution", "onlyalpha-runtime", "",
        "session::spot_cumulative_tests::repeated_cumulative_reports_and_trade_aliases_leave_receipts_and_fees_unchanged",
        CUMULATIVE_FILL_ISSUE,
        "恢复后重放累计回报和同一成交的不同报文，原回执、成交笔数和费用保持不变。",
    ),
    (
        "execution", "onlyalpha-order", "",
        "late_fill_tests::late_fill_across_segments_preserves_all_three_receipt_keys_after_restore",
        CUMULATIVE_FILL_ISSUE,
        "仅验证 Order 跨段恢复后按逐笔成交回执去重。",
    ),
    (
        "execution", "onlyalpha-account", "performance",
        "semantic_duplicate_receipt_keeps_one_economic_point_and_binds_complete_history",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5736",),
        "同一经济事实换命令重投只保留一个权益点，恢复后仍保留投递历史。未验证 Redis 列表清理。",
    ),
    (
        "execution", "onlyalpha-position", "",
        "finite_cash_tests::reopening_after_restore_preserves_each_closed_cycle_and_its_pnl",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5989",
         "https://github.com/nautechsystems/nautilus_trader/issues/5990"),
        "从检查点恢复后再开仓，账户和策略簇保留前两轮平仓记录、已实现盈亏与费用。未验证实库重启。",
    ),
    (
        "execution", "onlyalpha-runtime", "",
        "trading::backtest::trading_modes::sim_applies_market_generated_reports_before_strategy_and_preserves_task_isolation",
        ("https://github.com/barter-rs/barter-rs/issues/215",),
        "受控 SIM 中先应用回报，策略再读取可用资金并派单。未复现并发写入竞争。",
    ),
    (
        "market", "onlyalpha-market-data-construction", "time_bar",
        "restored_warmup_contributes_only_to_its_own_window",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5909",),
        "恢复预热窗口后，缺口按规则拒绝或跳过，旧窗口的开盘价和成交量不能带入新窗口。",
    ),
    (
        "market", "onlyalpha-market-data", "pipeline",
        "preflight_refusal_is_atomic_and_does_not_poison",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5568",),
        "上游重放时增量早于快照。当前验证时序回退和重复事件被拒绝，原状态仍可继续。未验证订单簿重同步。",
    ),
    (
        "market", "onlyalpha-market-data", "delivery_planning",
        "partial_unsubscribe_preserves_the_survivor_and_resets_only_the_rejoined_cursor",
        ("https://github.com/QuantConnect/Lean/issues/10007",
         "https://github.com/QuantConnect/Lean/issues/10102"),
        "部分退订保留其他订阅的游标，重新订阅后仅重置该路游标并恢复交付。未验证外部聚合器。",
    ),
    (
        "market", "onlyalpha-domain", "",
        "market_source::tests::funding_observations_never_carry_an_old_rate_into_a_later_slot",
        ("https://github.com/QuantConnect/Lean/issues/9801",),
        "缺失观测或规则暂停时，后续结算时点不沿用旧资金费率。仅核对来源观测。",
    ),
    (
        "market", "onlyalpha-domain", "instrument_domain",
        "historical_perpetual_resolves_only_within_its_effective_interval",
        ("https://github.com/QuantConnect/Lean/issues/9795",),
        "仅在历史有效期内解析永续合约，同名现货不能代替已失效的合约。使用受控目录。",
    ),
    (
        "market", "onlyalpha-market-data", "delivery_planning",
        "stale_secondary_rejects_without_consuming_latest_closed_plan",
        ("https://github.com/freqtrade/freqtrade/issues/13839",),
        "辅助行情过期时拒绝交付并保留原游标。未验证下载期间缓存到期引起的标的误删。",
    ),
    (
        "market", "onlyalpha-market-data", "state_snapshots",
        "same_instrument_frequencies_keep_independent_history_and_freshness",
        ("https://github.com/microsoft/qlib/issues/2012",),
        "同一标的不同周期分别维护历史、更新状态和版本。未验证外部表达式缓存的目录选择。",
    ),
    (
        "research", "onlyalpha-runtime", "",
        "research::tests::successive_runs_bind_same_named_series_to_each_frozen_input",
        ("https://github.com/freqtrade/freqtrade/issues/13508",
         "https://github.com/vnpy/vnpy/issues/2801",
         "https://github.com/ricequant/rqalpha/issues/232"),
        "上游修改依赖或目标后复用旧结果，连续运行也有内存增长报告。换定义、标签、统计计划或行情后按新输入计算，切回原计划结果一致。未验证外部模块、寻优或常驻内存。",
    ),
    (
        "research", "onlyalpha-calculation", "factor_expr_dag",
        "checkpoint_restore_and_json_roundtrip_preserve_every_suffix_and_reject_tampering",
        ("https://github.com/polakowo/vectorbt/issues/170",),
        "上游整批模拟耗尽内存。滚动公式在各切点恢复后逐点对齐整段计算。未测分块调度或内存峰值。",
    ),
    (
        "resources", "onlyalpha-market-data", "state_snapshots",
        "evicted_bar_is_released_only_after_the_last_snapshot_drops",
        ("https://github.com/nautechsystems/nautilus_trader/issues/4442",
         "https://github.com/nautechsystems/nautilus_trader/issues/5588"),
        "用弱引用验证移出窗口的 Bar 在最后一份快照释放后回收。未验证模拟交易所清退过期标的。",
    ),
    (
        "resources", "onlyalpha-position", "",
        "recovery::checkpoint_cache_tests::clone_shares_only_immutable_representation_and_mutation_invalidates_its_own_cache",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5413",),
        "仓位副本共享不可变检查点，修改仅使本分支缓存失效。未验证清退期间的历史复制开销。",
    ),
    (
        "resources", "onlyalpha-position", "",
        "manager::current_exposure_tests::current_exposure_avoids_complete_state_construction_as_retained_command_history_grows",
        ("https://github.com/nautechsystems/nautilus_trader/issues/5251",),
        "保留的命令历史增长后，反复查询当前敞口和预留余量均不构造完整仓位状态。",
    ),
    (
        "resources", "onlyalpha-runtime", "",
        "research::tests::input_budget_counts_every_field_before_digesting_any_cell",
        ("https://github.com/microsoft/qlib/issues/2097",),
        "研究面板在计算摘要前按全部字段检查单元格预算。未实测全市场数据的内存峰值。",
    ),
    (
        "resources", "onlyalpha-runtime", "",
        "research::tests::cumulative_dag_budget_counts_both_factor_and_target_work",
        ("https://github.com/microsoft/qlib/issues/2097",),
        "因子与标签单独计算均可放行，合计窗口工作量超限时拒绝。仅验证计算预算。",
    ),
    (
        "resources", "onlyalpha-runtime", "",
        "research::tests::runtime_checks_slice_summary_budget_before_evaluating_missing_fields",
        ("https://github.com/polakowo/vectorbt/issues/704",),
        "统计切片汇总超预算时在求值前拒绝。未验证统计完成后的进程内存归还。",
    ),
    (
        "resources", "onlyalpha-position", "",
        "finite_cash_tests::incremental_checkpoint_matches_every_version_and_isolates_forks",
        ("https://github.com/barter-rs/barter-rs/issues/82",),
        "每一版增量检查点摘要与完整编码一致，分支独立演进。未验证通用增量审计流。",
    ),
    (
        "resources", "onlyalpha-order", "lifecycle",
        "saturated_history_keeps_existing_order_observation_and_fills_recoverable",
        ("https://github.com/hummingbot/hummingbot/issues/8266",),
        "单笔订单累计 4098 笔成交后仍可完整恢复。未测长期实盘下单频率与内存增长的关系。",
    ),
    (
        "resources", "onlyalpha-observability", "output",
        "full_queue_is_lossy_and_shutdown_returns_before_blocked_io_is_released",
        ("https://github.com/hummingbot/hummingbot/issues/4683",),
        "上游长时间运行时进程内存持续增长。仅验证慢消费者使诊断队列满时丢弃事件且关闭可返回。未确认上游根因。",
    ),
    (
        "resources", "onlyalpha", "",
        "memory::tests::concurrent_reservations_respect_limit_and_last_owner_releases_once",
        ("https://github.com/nautechsystems/nautilus_trader/issues/4442",),
        "并发申请不超总量，最后一个共享持有者释放后归还额度。仅验证逻辑计数。",
    ),
    (
        "resources", "onlyalpha", "",
        "worker::job_memory::tests::pending_input_holds_capacity_and_pressure_releases_without_a_claim",
        ("https://github.com/microsoft/qlib/issues/2097",),
        "大批量输入可能耗尽内存。排队期间不提前释放，额度不足时拒绝再次准备，释放后可重新申请。未连接数据库。",
    ),
    (
        "resources", "onlyalpha", "",
        "worker::pipe::tests::streamed_completion_matches_the_original_protocol_across_chunk_boundaries",
        ("https://github.com/polakowo/vectorbt/issues/170",),
        "独立报文验证头部和块前缀，临界长度与跨块时核对传输字节、父端分块和实际预留量。",
    ),
    (
        "resources", "onlyalpha", "",
        "worker::pipe::tests::parent_reserves_each_block_before_extending_the_candidate",
        ("https://github.com/polakowo/vectorbt/issues/170",),
        "上游报告整批模拟耗尽内存。这里只验证父端跨块时先申请额度，申请失败后已写前缀和长度一致。",
    ),
    (
        "resources", "onlyalpha", "",
        "worker::job_memory::tests::candidate_and_supervision_hold_one_charge_until_both_release",
        ("https://github.com/ricequant/rqalpha/issues/232",),
        "模拟候选和监督者共享预留，超额不增加计数，最后一份引用释放后额度可复用。未测真实进程回收和常驻内存。",
    ),
)
CACHE_GAPS = (
    ("https://github.com/nautechsystems/nautilus_trader/issues/5695", "尚未接入移动止损激活状态的恢复。"),
)


def cache_targets(case, group):
    """同一目标只发现一次。跨目标重名时不能按全名选出唯一用例。"""
    targets = {}
    for category, package, target, name, _, _ in CACHE_CASES:
        if (case is not None and case != name) or (group is not None and group != category):
            continue
        names = targets.setdefault((package, target), set())
        if name in names:
            raise ValueError(f"缓存回归重复登记 {package} {target} {name}")
        names.add(name)
    if not targets:
        raise ValueError("缓存回归用例或组为空或未知")
    if case is not None and len(targets) != 1:
        raise ValueError(f"缓存回归用例跨目标重名 {case}")
    return targets


def selected_cases(area, case, group):
    if case is not None and group is not None:
        raise ValueError("只能选择一个用例或组")
    if area == "cache":
        return cache_targets(case, group)
    if case is None and group is None:
        return None
    if area == "worker-local" and case == MEMORY_STOP:
        raise ValueError("必须通过独立停验监督组执行，禁止作为普通 Worker 用例执行")
    if area == "worker-local" and group == MEMORY_STOP_GROUP:
        return {MEMORY_STOP}
    selectors = {
        "preflight": ({}, {CONFIGURED_PREFLIGHT}),
        "storage-publication": ({}, {PUBLICATION_OBSERVATION}),
        "worker-local": (LOCAL_GROUPS, TARGET_WORKER_CASES
                         | (CLAIM_SCHEDULE if group == "claim-schedule" else set())
                         | (STOP_CHANNEL if group == "stop-channel" else set())
                         | (READINESS_CASE if group == READINESS else TREE_CASE if group == TREE else set())),
        "storage-admission": (ADMISSION_GROUPS, CURRENT_ADMISSION | {SOURCE_EXECUTION}),
        "storage-takeover": (TAKEOVER_GROUPS, TAKEOVER_ISSUE_CASES),
    }
    if area not in selectors:
        raise ValueError("该区域不支持定向验证")
    groups, baseline = selectors[area]
    selected = {case} if case is not None else groups.get(group)
    if not selected or not selected <= baseline:
        raise ValueError("用例或组为空、未知或不属于指定区域")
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
    allowed = TARGET_WORKER_CASES if linux else CONTROL_CASES | PRIVATE_PROBES | {PROBE}
    if not selected or not selected <= allowed:
        raise ValueError("当前入口不支持该 Worker 业务选择")
    if len(selected) > 1 and selected not in (CONTROL_CASES, LOCAL_GROUPS["lifecycle"], LOCAL_GROUPS["terminal"]):
        raise ValueError("Worker 业务组不得混选")
    if selected & PRIVATE_PROBES:
        return "storage", tuple(name for name in FAULT_GROUPS["process-faults"] if name in selected)
    return "storage", tuple(sorted(selected))
