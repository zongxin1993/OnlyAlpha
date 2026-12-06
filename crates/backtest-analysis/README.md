# 回测收益归因接入

## 目的与职责

从已完成并经 Runtime 验证的 Callback Backtest 读取精确双收盘切点，装配期初实持、两端权益、逐笔费用和冻结外部证据，调用 Analytics 计算资产、行业、策略和因子收益归因。结果保留绝对和基准口径、算法版本、来源绑定及缺证原因。

## 边界与依赖

本库只消费 `VerifiedBacktestAttribution`。Runtime 核验此次回放、收盘相位和事件顺序，Execution 绑定所属前缀，Position 拥有实持和估值，Account 拥有权益、现金及账户流水，Strategy Ledger 拥有簇权益和资本流。行业、基准、策略身份和模型等外部事实由各自发布方拥有，受信任的装配方注入读取器。直接依赖 Runtime、Execution、Analytics 和 Domain。快照摘要复用 Execution 的 SHA-256 函数，类型化内容用 `serde_json` 编码。本库无事实发布、账本写入或交易权限。

## 公开接口

- [`analyze_backtest_attribution`](src/assembly.rs) 接收已验证的运行窗口、冻结取证请求和来源读取器，返回拥有型归因报告。当前窗口为单标的、单簇、单币种现金现货。缺基准时保留绝对结果，缺因子收益时保留已证暴露。正式策略对账要求端点具有原对账证据，报告按实际覆盖披露结果。
- [`AttributionSourceReader`、`SourcePin` 和 `SourceSnapshot`](src/sources.rs) 定义按来源、修订、快照、摘要和统一报告截止的只读查询。读取器负责核验所属方原始内容及同刻相位证明，本库复核关联和实际内容摘要。请求中的引用是查询条件，事实凭证由所属读取器返回。模型暴露和实现收益使用同一模型生产方、模型和版本。标的收益为同币种简单总收益，现金收益由相应来源单独取证。
- 装配方可用 [`SourceCutoff::validate_for`](src/sources.rs) 检查报告截止及独立核验过的同刻相位见证与所选区间的关联。
- [`BacktestAttributionReport` 和 `AttributionView`](src/lib.rs) 暴露两端检查点、逐笔费项和各源状态。共同运行、账户、币种或切点错配拒绝请求。其余外部来源的问题记录在相应来源或视图中。资产、行业和因子单项指标超出 Analytics 发布范围时，以 `AttributionOutputOutOfRange` 明示，独立已证指标仍可取得。报告中分类、因子暴露和实现因子收益的可知事件取已核验的实际取得时点，原发布时间由冻结来源保留。

## 状态与生命周期

仅从 Runtime 已完成的内存结果取数，无需重跑策略、券商或交易主循环。本库无持久化状态。报告记录原窗口和取证截止，外部数据仅按请求的冻结修订重读。行业、基准构成和因子暴露在期初须已经生效、发布并取得，期间收益的取得时间不得晚于报告截止。同纳秒的不同切点需要可核验的相位关系。已核验快照中未采用的行以 `Omitted` 或 `ConsumedWithOmissions` 记录原因，空行列表表示快照中没有适用行。基准现金收益或行业参考收益缺证时，独立核验通过的成分权重仍可用于归因。内核完成结果的产品发布状态由产品边界管理。

## 使用与验证

通过 Runtime 的 [`BacktestAttributionSelection`](../runtime/src/trading/backtest/attribution.rs) 选择两个样本内收盘，完成原回测后将验证窗口提交给本库。通过已有入口 `python3 scripts/unit_tests.py` 验证手算金样、来源切点、错配及缺证。受控读取器用于验证装配行为，真实供应商、产品冷读和发布需要各自的正式入口及证据。
