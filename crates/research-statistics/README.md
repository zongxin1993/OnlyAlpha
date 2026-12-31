# onlyalpha-research-statistics

## 目的与职责

本库在冻结面板上计算因子与标签的逐期相关性、分层与加权收益、成员换手、持有期衰减和样本外诊断。批量研究可以预声明检验族，对逐期 IC 或组合收益做显著性检验，再校正家族内的边际 p 值。程序可直接读取 `FactorReport`，也可分段读取同一报告的 JSON 视图。基础统计口径见 [ADR 0082](../../docs/adr/0082-research-target-statistics-evaluation-authority.md) 和 [ADR 0119](../../docs/adr/0119-rich-research-statistics-authority-and-factor-quality-evidence-contract.md)。

## 边界与依赖

[Runtime](../runtime/README.md) 负责装配冻结面板、证券池和表达式。本库借用求值后的矩阵，显式收益标签由 Calculation 的同一向量入口求值并绑定结果列。快照授权由行情读取方核对，试验登记和保护样本的访问证据由上游提供。正式结果及证据关联归 Research Result，因子准入判断归 Qualification。统计报告绑定输入、计划和方法，因子选择和调参由外层研究流程负责。

直接使用 `onlyalpha-domain` 的标的身份和时间、`onlyalpha-operators` 的 Decimal 和输入预算、`onlyalpha-execution` 的错误类型及 `onlyalpha-calculation` 的目标表达式。`bigdecimal` 提供十进制运算，`libm` 提供正态尾概率计算所用的互补误差函数，`sha2` 用于内容摘要和 Bootstrap 的固定随机流，`serde_json` 构造机器视图。[依赖清单](Cargo.toml)

## 公开接口

- [单点加权](src/time_series/descriptive.rs)的 `Descriptive::weighted_signal(&[("3", "0.6"), ("4", "-0.4")])` 返回规范十进制字符串 `"0.2"`。每项按信号、权重传入，调用方先核对同一时刻各成员均有效。它与分段组合共用权重校验及完整求和后一次半偶舍入至 18 位小数的算法。权重或信号格式越界时拒绝。

- [单标的时序描述统计](src/time_series/descriptive.rs)由 `time_series::Descriptive::new([(开发计划, 观测), (样本外计划, 观测)])` 构造。传入已去预热的两个连续样本，两段除区间外须使用同一份规范计划。时间轴、数值格式、预算或计划绑定不符即拒绝。`distribution()` 输出分档收益和相邻柱稳定性，`correlations(&other)` 比较两份研究中相同样本角色的信号。返回 JSON 视图中的时间、数量和数值均为十进制字符串，缺值保留 null。调用方负责核对来源、权限、原始窗口和标的。 `mean_returns()` 按完整配对返回两段远期收益均值，无样本时为空。跨周期用 `same_signals()` 核对两段时间、信号及缺值。比较版本时用 `same_return_sample()` 核对各段实际入样时刻及标签，不用配对总数代替。
- [固定权重组合](src/time_series/descriptive.rs)通过 `Descriptive::validate_weights(&["0.6", "-0.4"])` 检查 2 至 8 个非零十进制权重。每项最多 18 位小数，不能使用前导加号、多余的零或指数，绝对值之和必须严格等于 1。`Descriptive::blend(&[(&a, "0.6"), (&b, "-0.4")])` 返回组合 `combination` 与输入顺序的成员 `components`。每条序列各自列出开发段分档边界和两段分布、稳定性、完整配对数、远期收益均值及 Pearson、Spearman 点估计。权重、时间网格或预测跨度不符、同角色区间无交集、段内原始收益冲突时拒绝。
- [单标的时序关联](src/time_series.rs)按 [ADR 0147 的独立统计契约](../../docs/research-time-series-statistics.md)计算。每个样本段调用一次 `time_series::evaluate(&Plan, &[Observation])`，返回一份含 Pearson 和 Spearman 的 `Report`。观测已排除预热行，时间戳严格递增且落在本段的 UTC 纳秒网格上。因子和标签可以缺失。十进制字符串最多 20 位整数和 18 位小数，`calculation_value` 将已求值的 Decimal 无损转为此格式，超精度拒绝。结果引用和授权由 Research 核对，统计库只验证指纹格式和本次实际输入。
- `time_series::Plan` 需要明确指定区间、预测跨度、预期块长、重复次数、置信水平、32 字节种子和比较族。`validate()` 检查这些参数与输入引用。比较族必须含本段两项指标，按区间、跨度和指标排序后参与 `digest()` 和 `to_record()`。每个区间的网格最多 16,384 个观测（`time_series::MAX_ROWS`），当前段网格行数乘重复次数最多 8,388,608（`time_series::MAX_WORK`），比较族最多 32 项。绑定、网格、数值格式或计划无效时返回错误。用同一已核验来源重算后，`Report::verify_record` 对照 `to_record()` 核对完整记录，包括计划和全部规范化观测的摘要。
- 独立读回时，`Plan::verify_segment` 接收原段观测和统计记录，核对计划、比较族、输入摘要和诊断，重算点估计及抽样资格。该方法不重复抽样，对已抽样区间只检查状态、退化计数、端点顺序、值域和 Q12 规范格式。校验失败返回错误，成功不签发完成证明。
- `EvaluationAxis` 指定快照、冻结面板内容摘要、标的顺序、完整时间轴和预热行数。每个 `SeriesRef` 借用一份 `[标的][时间]` 矩阵，并携带该轴、名称及表达式指纹。通过 `FactorSeriesRef`、`TargetSeriesRef` 指明序列的角色。直接传入的值矩阵只绑定表达式指纹，无法据此推导标签前视步数。`column_digest` 对列内的缺值及规范化 Decimal 编码计算 SHA-256。[输入绑定](src/input.rs)
- `StatisticsPlan::new(slices, pairs)` 接收升序且互不重叠的 `TimeSlice` 半开区间及指定因子名称对。分期允许使用 `i64::MAX + 1` 作为排他右界。`with_research(ResearchOptions)` 声明扩展诊断，`digest()` 标识规范化计划。无标签的计划可请求因子对、单因子排名和换手或冗余聚类，分期仍要求标签。Runtime 与统计库在计算前校验维度和工作量。[统计计划](src/plan.rs) · [扩展选项](src/research.rs)
- `evaluate(input, plan)` 接收 `EvaluationInput` 与统计计划，最小配对数至少为 2。它核对序列的来源、轴、形状、名称、指纹及数值，返回 `Result<FactorReport, Error>`。不同来源或形状、非法分期、无效因子对、超预算分别返回对应错误；样本不足与零方差则体现在报告的统计状态中。[计算入口与结果类型](src/lib.rs)
- `evaluate_selected(input, plan, selection)` 由调用方提供按时间、标的排列的同轴样本选择。未选标的不计入统计和缺测，形状不符返回 `RESEARCH_STATISTICS_SELECTION_AXIS`。报告通过 `observation_selection_digest()` 标识本次消费的样本选择。[样本选择入口](src/lib.rs)
- `FactorReport::comparisons()` 按因子和标签的声明顺序返回 `ResearchComparison`，包含逐时点 Pearson IC 和平均秩 Spearman RankIC、样本摘要、观测覆盖及可选的分期结果。`pairs()` 返回 `FactorPairComparison`，其索引指向实际因子，顺序由表达式指纹确定。`factors()`、`targets()` 提供名称、表达式指纹和实际值摘要。[报告访问器](src/lib.rs)
- `evaluate_with_evidence` 接收与现有入口相同的矩阵和样本选择，以及 `ResearchEvaluationEvidence`。`ForwardReturnPanel::new` 根据实际矩阵重算原有面板摘要，并核对时间、标的和预热轴。该面板可复用给多个 `ForwardReturnDefinition`，以规范 OHLC 价格字段生成实际收益矩阵和证据。单个收益标签可直接使用 `ForwardReturnDefinition::evaluate`。`TargetDependencyEvidence::new` 把编译目标的前视界限绑定到当前矩阵。结果列、指纹、样本或折错绑时返回错误。`ExpectedGrid` 接收冻结日历或采样计划的预期时点、来源和面板身份。[面板摘要](src/panel_binding.rs) · [收益证明](src/forward_return.rs) · [时间网格](src/grid.rs)
- `FactorReport::research()` 返回分层收益、顶层减底层的同一期价差、因子加权收益、单调性、排名自相关、分层和 Top-K 换手。字段包括实际成员数、配对数、收益覆盖、缺失敞口及可用状态。另可读取按明确持有期分组的 IC Decay、样本外折与配对增量，以及根据因子对秩相关计算的完全链接聚类。[扩展报告](src/research.rs) · [收益与换手](src/diagnostics.rs) · [时间折](src/folds.rs)
- `TestFamilyPlan::new` 冻结整组假设、主检验配置、`alpha`、依赖假设、主校正及可选的敏感性方法。假设绑定实际因子、标签和基线列摘要，样本范围可用 `FactorReport::hypothesis_sample_window` 核对。以家族摘要调用统计入口，再用 `FactorReport::infer` 逐条生成绑定证据。将全部证据交给 `TestFamilyPlan::evaluate` 得到 Bonferroni、Holm、BH 或 BY 报告。检验族最多容纳 100,000 条假设，可汇集多个已冻结面板的结果。家族和成员均附带输入摘要，同一科学假设的重复条目、缺项或错绑返回错误。探索性报告与事先登记的家族保留各自的覆盖声明。[检验族](src/family.rs) · [边际检验入口](src/report_inference.rs)
- `deflated_sharpe_ratio` 对提供的非重叠超额收益与同口径 Sharpe 试验记录计算 DSR。输出包含试次、样本矩、预期最大 Sharpe 和 DSR 概率。试验来源、试次依赖假设和非重叠采样由调用方提供，证据不齐时标记原因。[时序推断和 DSR](src/inference.rs)
- `summary_view()` 导出全局摘要，`comparison_view(ComparisonRef)` 独立导出一组比较，`slice_view(comparison_index, slice_index)` 取一组因子与标签在某段的结果，`detail_view(reference, start_ns, end_ns)` 按半开区间读取行。视图保留状态、指标标识和规范 Decimal 字符串，纳秒时间使用十进制字符串。一次读取超限可按比较、分期或时间区间分别读取；未知比较和分期返回错误。[机器读取视图](src/view.rs)
- `research_summary_view()` 返回扩展研究的计划、网格和计数。各详情视图按因子、收益标签、分层、Top-K、期限、时间折或聚类定位指标并分页。`TestFamilyReport::member_view(offset, limit)` 读取检验成员和实际输入。报告在生成 JSON 前检查字段量，较大的报告可分段读取。[扩展读取视图](src/research_view.rs)

## 状态与生命周期

组合使用已发布的原信号，按开发段和样本外段分别取时间交集。不同预热可以缩短交集。任一成员缺行或缺信号时，全部序列在该时点共同缺失，保持权重不变。每项信号和权重按 Q18 整数相乘，用任意精度整数求和后一次半偶舍入至 Q18。组合与成员共享可用信号时点和收益配对，按各自的信号值分档。收益标签必须全部存在、数值相同且终点早于交集右界。缺失标签不影响分档和稳定性。结果仅作描述性对照，不生成正式研究发布、区间估计或交易资格。

单标的描述统计只读取已核验的观测。开发段的全部有效信号从小到大排序，取从 1 起算的第 `ceil(n × i / 5)` 项作为第 i 个含右边界的分档阈值（i 为 1 至 4），样本外沿用这些阈值。同值进入首个满足上界的档，重复阈值保留空档。各档仅对标签不跨段且两列都有效的行计算等权平均远期收益。高低档之差按未舍入均值计算，结果统一半偶舍入至 Q12。缺少一端或无开发信号时收益差为空。没有开发阈值时两段均保留五个空档，跨档比例为空。

每段在原网格上比较相邻两根柱的非空信号，报告 Pearson 自相关、跨档次数和跨档比例，不跨缺行、缺值或样本段。缺失信号数包括缺行。因子间 Pearson 和 Spearman 只使用同一角色、相同时间的成对有效信号，保留共同观测行数和有效配对数。区间无交集时起止时间为空。相关性与稳定性均不按标签是否可用筛选，不能据此推断显著性或改变原报告中的推断族。[公开接口用例](tests/time_series_descriptive.rs)

单标的时序计算在每段末端排除标签终点触及或越过右界的观测。诊断中的轴缺口覆盖整段，缺因子和缺标签分别统计未跨界的观测，两值均缺时各计一次。点估计使用全部有效配对，通过整数矩和平方比较一次舍入到 Q12，`EstimateQ12` 和区间端点的整数单位均为 10⁻¹²。缺少两对观测或零方差时返回相应原因。区间只使用配对平稳自助法，逐次重算并列平均秩。内部缺测、样本或区块不足、尾部精度不足、重抽样退化均有独立状态。区间只按预登记比较族校正，不能推断跨研究试验已校正。本库不签发研究许可，也不持久化结果。

每次计算只读取输入，报告持有来源、两条轴、计划分期、序列绑定与统计结果。统计从 `timestamps[warmup]` 开始，对每个时点仅使用两侧都有有效值的标的。同一时点的 Pearson 和 Spearman 共享这一批标的，缺值保留在原位置。行记录实际配对数及有效、样本不足或哪一侧零方差等状态。有效相关系数为零时仍进入统计。

无标签时因子×标签结果为空。对因子与标签的比较，逐行 `sample_count` 与 `missing_counts` 的 `missing_factor_only`、`missing_target_only`、`missing_both` 四项互斥，合计为该时点选中的标的数。全样本及分期以“标的×时点”为单位累计，包括统计退化的行，完整配对总数见 `coverage.pair_count_total`。

机器视图中的 `conditions.slice_policy` 指明按观测时间归入左闭右开区间，标签取自分期之前的完整面板。`FactorReport` 的四种视图对 `comparison_ref.target.max_lookahead_steps` 均输出 `null`。Runtime 的 `ResearchReport` 可从匹配指纹的已编译标签中取得步数，在同名视图中输出该值。期末观测可以使用下一期的标签输入；样本外评估需要另行指定跨界排除规则。

分层与权重只使用信号时点的有效因子和证券池资格。同值按平均秩入同层。分层收益对层内有标签的成员等权，时间汇总按期等权。加权收益按去均值因子归一到总敞口 1，非零敞口的标签缺失时该期收益不可用。单调性使用各层均有效的共同日期。换手用新增成员数除以当期组规模。排名自相关先计算两期的全截面秩，再对共同成员做相关。缺预期网格时，收益和 IC Decay 保留冻结面板的行偏移口径，报告标识所用坐标。按期滞后的换手和排名自相关及时序推断需要网格证据。

样本外计划的开发和评估区间均左闭右开。标签终点达到排他右界时剔除，冻结时点、许可开发区间、首次访问和本次使用由上游上传。缺证、提前访问和样本重用分别体现在确认性状态中。确认性状态反映库对已提供证据的核对。增量贡献逐期比较同标的同标签下基线与增强预测的 IC 和 RankIC 差。聚类按 `1−|平均秩相关|` 算距离，任何必要因子对覆盖不足时列出缺证对。

Newey–West 和移动区块 Bootstrap 使用预期交易期坐标，内部缺期标记为不可用。显式收益标签从已核对的持有期确定重叠约束，通用标签可预声明重叠跨度并记录推断假设，缺少声明时标记重叠性未知。正态近似用于推断，描述统计按 Decimal 计算。移动区块法报告 Monte Carlo 分辨率，并在家族报告中标记其是否足以触及主方法的首个阈值。不可检验成员保留在家族大小中，内部使用 p=1 占位，报告保持不可检验状态。BH 的主方法要求声明独立或正回归依赖，BY 可用于一般依赖，实际控制仍要求边际 p 值校准。DSR 单独记录搜索选择和非正态性的诊断结果。

均值、正负零比例、样本标准差和非年化 IR 使用有效的 Q12 行值。标准差分母为 `n−1`，IR 使用尚未量化为 Q12 的标准差。统计采用 38 位十进制上下文，最终数值以 half-even 舍入至 Q12。观测覆盖包含全部样本时点及其配对数；分期保留空区间，跨期摘要只汇总具有有效均值的分期。历史成分股资格需要由数据源另行提供。[数值实现](src/math.rs) · [覆盖与分期](src/summary.rs)

## 使用与验证

通过 `OnlyAlphaRuntime::run_research` 调用时，`ResearchReport::factor_report()` 可取回统计报告。可以先读比较摘要，再以同一 `ComparisonRef` 读取日期明细，核对某个时点的零值或缺测原因。若已有依照相同约定冻结、求值的矩阵，也可直接构造 `EvaluationInput` 调用 `evaluate`。[Runtime 调用示例](../runtime/README.md#公开接口)

在仓库根目录分别运行本库和 Runtime 门面的单测。完整回归另按[测试规范](../../docs/testing.md#库测试)运行全库单元测试和功能测试。

```bash
python3 scripts/unit_tests.py --package onlyalpha-research-statistics
python3 scripts/unit_tests.py --package onlyalpha-runtime
```
