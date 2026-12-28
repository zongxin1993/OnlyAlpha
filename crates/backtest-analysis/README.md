# 回测分析接入

## 目的与职责

从已完成并经 Runtime 验证的 Callback Backtest 读取精确双收盘切点，装配期初实持、两端权益、逐笔费用和冻结外部证据，调用 Analytics 计算资产、行业、策略和因子收益归因。结果保留绝对和基准口径、算法版本、来源绑定及缺证原因。

读取经同一 Callback 回放复核的逐笔成交、分配仓位和收盘，按开仓至归零组装仓位周期，调用 Analytics 计算交易统计、持有时长和收盘点 MAE、MFE。

## 边界与依赖

本库消费 Runtime 提供的 `VerifiedBacktestAttribution` 和 `VerifiedBacktestPositionCycles`。Runtime 核验此次回放、收盘相位和事件顺序，Execution 绑定所属前缀和已应用费用，Position 拥有实持和估值，Account 拥有权益、现金及账户流水，Strategy Ledger 拥有簇权益和资本流。行业、基准、策略身份、模型及行情经济口径等外部事实由各自发布方拥有，受信任的装配方注入读取器。直接依赖 Runtime、Execution、Analytics、Domain 和 Market Data Construction。快照摘要复用 Execution 的 SHA-256 函数，类型化内容用 `serde_json` 编码，采样网格复用 Market Data Construction 的有界收盘时间枚举。本库无事实发布、账本写入或交易权限。

## 公开接口

[`SourceFacts`](src/sources.rs) 的 `CashReturn`、`Benchmark` 和 `FactorModel` 变体用 `Box::new` 传入完整事实。[`PositionCyclePriceEvidenceIssue::UnprovedCoverage`](src/position_cycles.rs) 用 `Box` 保留已验证原件的回执。装箱不影响证据内容、归属与身份计算。

- [`analyze_backtest_attribution`](src/assembly.rs) 接收已验证的运行窗口、冻结取证请求和来源读取器，返回拥有型归因报告。当前窗口为单标的、单簇、单币种现金现货。缺基准时保留绝对结果，缺因子收益时保留已证暴露。正式策略对账要求端点具有原对账证据，报告按实际覆盖披露结果。
- [`AttributionSourceReader`、`SourcePin` 和 `SourceSnapshot`](src/sources.rs) 定义按来源、修订、快照、摘要和统一报告截止的只读查询。读取器负责核验所属方原始内容及同刻相位证明，本库复核关联和实际内容摘要。请求中的引用是查询条件，事实凭证由所属读取器返回。模型暴露和实现收益使用同一模型生产方、模型和版本。标的收益为同币种简单总收益，现金收益由相应来源单独取证。
- 装配方可用 [`SourceCutoff::validate_for`](src/sources.rs) 检查报告截止及独立核验过的同刻相位见证与所选区间的关联。
- [`compare_published_index`](src/published_index.rs) 接收已验证的运行窗口、双市场共同日终窗口证明、报告截止及授权装配方选定的官方税前分派再投资系列。分别注入独立回执读取器和留存原件读取器，核对两个点位的系列、修订、币种、日终关联、原件和取得证据。输出同窗 `(期末点位 − 期初点位) / 期初点位`、计算版本及可重读的 `PublishedIndexPin`。失败保留窗口、交付或具体端点的缺证和错配原因。发布方代码和原件格式由装配方处理。官方点位回报独立于 `BacktestAttributionReport` 的静态期初篮子收益。
- [`FactorArchiveReader`](src/factor_archive.rs) 以已验证运行、双市场共同日终和报告截止装配模型定义、期初证券暴露和同期实现因子收益。授权装配方经 `FactorArchiveReceiptReader` 确认发布方、交付覆盖、原件和类型化内容，经 `FactorArchiveOriginalReader` 重读原件及类型化提取。对三类 `FactorArchiveSelection` 分别调用 `pin`，把得到的 `SourcePin` 和读取器交给 `analyze_backtest_attribution`。初次取证区分缺回执、原件不可读、原始期间缺相位和错配。模型市场映射到共同日终窗口的两个规范交易所，顺序与冻结日历一致。实际版本绑定正式定义摘要、交易所、币种、行业体系、估计域及收益方法。收益以十进制简单收益消费，百分点和基点按确证的原单位精确换算。
- [`BacktestAttributionReport` 和 `AttributionView`](src/lib.rs) 暴露两端检查点、逐笔费项和各源状态。共同运行、账户、币种或切点错配拒绝请求。其余外部来源的问题记录在相应来源或视图中。资产、行业和因子单项指标超出 Analytics 发布范围时，以 `AttributionOutputOutOfRange` 明示，独立已证指标仍可取得。报告中分类、因子暴露和实现因子收益的可知事件取已核验的实际取得时点，原发布时间由冻结来源保留。
- [`analyze_backtest_position_cycles` 和 `BacktestPositionCycleReport`](src/position_cycles.rs) 消费单标的、单策略簇、单币种、单位乘数的只做多现金现货回放。按末笔平仓的实际成交时间选取 `[start_ns, end_ns)` 内的闭合周期，统计整个周期的精确毛盈亏和逐笔已应用收费与回扣。保留运行结束时的未闭合周期及已闭合周期的实际成交持有时长。
- [`PositionCyclePricePin`、`PositionCyclePriceEvidenceReader` 和 `PositionCyclePriceEvidence`](src/position_cycles.rs) 供受信任装配方选择和重读独立留存原件。读取结果用 `Verified` 表示原件证明开仓至平仓全程的 RAW 行情与 Position 成本采用同一经济口径。原件已核验但覆盖未证时返回 `UnprovedCoverage`，报告保留回执。本库对两种回执均复核运行、输入、冻结日历、标的、币种、行情来源与版本、区间、来源、修订和原件摘要。未选择、原件缺失、无法读取或覆盖未证时，MAE、MFE 返回 `MissingExcursionPath`，交易统计和持有时长照常。确定错配拒绝请求。

## 状态与生命周期

仅从 Runtime 已完成的内存结果取数，无需重跑策略、券商或交易主循环。本库无持久化状态。报告记录原窗口和取证截止，外部数据仅按请求的冻结修订重读。行业、基准构成和因子暴露在期初须已经生效、发布并取得，期间收益的取得时间不得晚于报告截止。同纳秒的不同切点需要可核验的相位关系。已核验快照中未采用的行以 `Omitted` 或 `ConsumedWithOmissions` 记录原因，空行列表表示快照中没有适用行。基准现金收益或行业参考收益缺证时，独立核验通过的成分权重仍可用于归因。内核完成结果的产品发布状态由产品边界管理。

官方点位对照从独立保存的发布与取得回执重新验证两个原件及其类型化点位。冻结 `PublishedIndexPin` 后，改变回执、任一市场日历、日终关联、报告截止或修订都会改变对照身份。旧对照只按原修订重读。确认已留存的原件无法读取时报告 `Unreadable`，另一端的确定错配仍会报告。两端各自可在对应日终后发布和取得，收齐须在所选报告截止前完成。

因子归因在期初分别验证模型定义和证券暴露的生效区间、发布与取得。实现因子收益先核对原始两端和相位，再按对应日终与报告截止判定可用性。暴露和收益的交付批次各自保留模型身份，即使没有数据行也要校验模型关联。模型身份已证但期初不可用时，身份仍用于核对暴露和收益归属，因子计算保持不可用。模型定义欠证时，报告保留从交付本身可证的冲突或晚到。缺实现收益时保留已证暴露。报告的三类输入各绑定所选修订，各自按同一截止和运行重读。

仓位周期用 Runtime 事件顺序关联成交和收盘。MAE、MFE 采用会话起点对齐的固定步长 RAW Bar 收盘点，并纳入开仓零值及归零毛盈亏两个锚点。同纳秒的前一收盘先于下一根开盘成交，因此开仓同刻的前一收盘在周期外，平仓同刻的前一收盘应计入覆盖。午休、周末和节假日按冻结日历划分，盘中或交易日应有的收盘缺失时保留已证的交易统计和持有时长。

## 使用与验证

通过 Runtime 的 [`BacktestAttributionSelection`](../runtime/src/trading/backtest/attribution.rs) 选择两个样本内收盘，完成原回测后将验证窗口提交给本库。运行 `python3 scripts/unit_tests.py --package onlyalpha-backtest-analysis` 验证手算金样、来源切点、错配及缺证。受控读取器用于验证装配行为，真实供应商、产品冷读和发布需要各自的正式入口及证据。

F2 官方点位单测使用合成原件和独立模拟回执。真实来源验收需要获授权留存的正式发布文件、覆盖两端的原回执、精确日终与日历关联及完整取得凭证。

F3 单测用合成模型、暴露、实现收益和独立模拟回执，通过共同日终 Callback 回放和公开归因入口核对手算、缺证、错配与旧修订重放。真实来源验收需获授权留存的同源三件套，覆盖定义版本、期初证券暴露、实现收益两端及独立发布和取得凭证。公开学术资料仅用于核对可见字段和收益口径。

D 批单测通过受控 T+0 现金现货的原生 Callback 回放、合成行情和独立模拟回执，验证周期、费用、收盘网格和缺证处理。真实市场验收需要获授权的行情和公司事项归档，以及绑定原回放所用版本与完整周期的独立凭证。
