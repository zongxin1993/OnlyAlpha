# 组合构建

## 目的与职责

给定候选标的、评分或风险输入及组合约束，计算单币种、无杠杆多头组合的目标权重和现金权重。选取支持全选、Top-K、Top-K Dropout 和 Rank Buffer。分配支持等权、分数比例、线性名次、逆波动率、等预算风险平价、自定义风险预算和分层风险平价。等权、分数比例和线性名次可以显式启用封顶后再分配。

在给定投资比例和单标的上限内，可求解最小方差、均值—方差、最大夏普比率、最大分散化、Black-Litterman、最小 CVaR 和稳健最大收益目标。

最小 CVaR 和稳健最大收益还支持以当前持仓估值为基准的双边金额换手上限、交易成本预算和双向流动性限制。
这两个目标也可独立或联立限制行业分组权重和逐标的相对基准权重偏离。
持仓约束入口还支持最小正目标权重及最少、最多持仓数量。
最小方差可独立或联立限制事前跟踪误差与组合波动率。

## 边界与依赖

唯一直接依赖是 `onlyalpha-domain`，用于标的身份及精确十进制运算。调用方提供同一决策时点的候选、已确认正仓位的标的 ID 和预算。资金、估值、仓位、在途订单、准入及成交由原模块负责。返回值表示计划分配。

## 公开接口

调用 [`construct`](src/lib.rs)，传入 `Candidate` 列表、`Selection`、`Weighting` 和 `Constraints`，得到 `Allocation` 或 `PortfolioError`。按排名选取时，分数降序，同分按规范标的 ID 升序。

- `Selection::TopKDropout` 先保留现有持仓并按排名补足 `k` 个名额，再以分数严格更高的候补替换得分最低的原持仓，最多替换 `max_replacements` 只。同分保留原持仓。首次建仓和补位不占主动替换名额。继续持有的标的仍可因目标权重变化产生交易。
- `Selection::RankBuffer` 优先保留仍处在退出线以内（含 `exit_rank`）的原持仓，再按排名补足 `k` 个名额。要求 `exit_rank >= k > 0`。退出线与 `k` 相同且输入有效时，入选名单与 Top-K 一致。
- 两种持仓感知规则都要求候选覆盖全部已确认持仓且每只持仓均有有效分数。当前持仓数不能超过 `k`，ID 不可重复。成功时须有恰好 `k` 个正目标权重。当前候选缺席可能由退域或资格缺证引起，组合库对此返回同一持仓覆盖错误。
- `Weighting::Score` 按分数比例分配，拒绝入选负分或总分为零。`Weighting::Rank` 对入选标的重新排名，第 1 至第 n 名的基数依次为 n 至 1，允许负分。两种模式均排除缺分的非持仓。

调用 [`construct_capped`](src/lib.rs) 时，超出 `max_weight` 的份额按其余正基数的比例重新分配，直至满足每只标的上限。正基数标的的总容量须覆盖固定投资额，零分不吸收剩余仓位。原 `construct` 遇到理想权重超限仍报错。

调用 [`construct_risk_weighted`](src/lib.rs) 时，由调用方提供同一收益口径、频率和窗口下的风险输入，并负责风险值的估计、冻结和可见性。`All` 无需分数，按排名选取时仍使用候选分数。波动率和协方差输入可包含榜外标的。风险轴重复或缺少任一入选标的时返回 `InvalidInput`。入选权重量化为零时返回 `Infeasible`。

- `RiskWeighting::InverseVolatility` 接收按标的键控的正标准差。入选资产按标准差的倒数分配。入选波动率小于等于零时返回 `InvalidInput`。
- `RiskWeighting::RiskParity` 接收对称方阵，行和列都按同一标的轴排列，轴最多包含 128 个标的。入选子矩阵必须正定，且按规范标的 ID 顺序求得的归一化剩余对角枢轴须大于 `1e-12`。组合方差为正时，每个资产的归一化贡献目标为 `1/n`。最多迭代 1,000 轮。量化前、后的最大贡献偏差分别须不超过 `1e-12` 和 `1e-8`。求解或贡献复核失败时返回 `Numeric`。
- `RiskWeighting::CustomRiskBudget` 使用相同协方差及求解条件，按标的 ID 提供风险贡献预算。预算键与入选名单一一对应，每项严格为正且所有预算精确合计为 1。求解器按给定预算复核量化前后的风险贡献，超出单标的权重上限时拒绝该目标。
- `RiskWeighting::HierarchicalRiskParity` 从相关距离矩阵的列距离做单链接聚类。已证实的同距按规范 ID 裁决，无法核实最近簇时返回 `Numeric`。对准对角叶序递归对分，以逆方差估计两侧组合方差，再按方差反比分配。支持 `All` 和 `TopK`，协方差沿用正定门槛。理论或发布权重超出单标的上限，或者某个入选目标量化为零时，返回 `Infeasible`。

调用 [`optimize`](src/lib.rs) 时提供同口径、同周期的冻结模型输入和投资约束。接受 `All` 和 `TopK`，目标表允许省略最优解中的零权重。使用协方差的目标沿用风险平价的轴、精度及正定校验。需要预期收益的目标按 ID 与入选资产一一对应。总容量不足时返回 `Infeasible`，无法证明求解或量化精度时返回 `Numeric`。投资额恰为一个最小单位时，直接比较可行的单资产配置。

- `OptimizationObjective::MinimumVariance` 在约束内最小化组合方差。
- `OptimizationObjective::MeanVariance` 最小化半方差减去 `return_preference` 倍的预期组合收益。`return_preference` 必须非负，设为 0 时与 Minimum Variance 一致。预期收益允许正、负和零。
- 最小方差、均值—方差和 Black-Litterman 的连续候选须满足相对于已证明目标下界的 `1e-14` 误差，量化发布须满足 `1e-8` 误差。带收益项的二次目标以平移后的目标下界计算相对误差，平移量为可行域内最大的加权组合收益。
- `OptimizationObjective::MaximumSharpe` 使用 `risk_free_rate` 计算同周期超额收益，剩余现金按同一利率计算。若组合在给定约束下无法获得正超额收益，则返回 `Infeasible`。量化后用可证明的全局上界检查夏普比率最优差值，允许的绝对差值为 `1e-8`。
- `OptimizationObjective::MaximumDiversification` 从同一协方差计算标的波动率和组合波动率，最大化标的波动率加权和与组合波动率之比，余下现金视为无波动。发布权重的真实分散化比率须经证书验证，距全局最优值不超过 `1e-8`；证书同时计入平方根近似误差。投资额恰为一个最小权重单位时，所有可行单资产配置的比率均为 1，选择规范 ID 最小的标的。
- `OptimizationObjective::BlackLitterman` 接收按入选标的 ID 提供的 `prior_returns`、先验收益协方差 `Σ`、严格正的先验不确定性倍率 `tau`、最多 32 条观点和非负的 `return_preference`。每条 [`BlackLittermanView`](src/lib.rs) 提供非零有符号暴露、目标收益和严格正的误差方差。各观点的误差须相互独立。暴露可以线性相关，观点目标可以有分歧。先验收益和观点目标须同口径、同频率，方差采用该周期的收益平方单位。分别用 `A` 的系数 `1` 或 `A` 的 `1` 与 `B` 的 `-1` 表示绝对或相对观点。观点只可引用入选标的。重复 ID、空暴露和规范化后完全相同的观点均返回 `InvalidInput`。
- Black-Litterman 用后验预期收益和含均值估计不确定性的预测协方差求解。空观点时沿用先验收益，预测协方差为 `(1 + tau) × Σ`。`return_preference` 为 0 时仍使用预测协方差做最小方差分配。模型采用精确十进制共同分母求解。超出数值资源上限或无法验证精确方程、可行性和量化结果时返回 `Numeric`。
- `OptimizationObjective::MinimumCvar` 接收最多 64 个标的的列轴、1 至 256 个等概率损失场景及显式置信度 `0.5 < confidence < 1`。损失为正，收益为负，现金损失为 0。按权益权重计算每个场景的组合损失，再对最坏 `1 − confidence` 的概率质量取平均。重复场景各自计入，分位点的场景按所需部分质量计入。Top-K 只投影所选列，所有场景和整张输入矩阵的精度校验均保留。
- 最小 CVaR 用有界的精确线性规划求解，并用原模型的对偶证书复核全局最优值。发布权重按原始场景重新计算 CVaR，允许的最优差值为 `1e-8` 乘以投资比例及所选标的的最大场景内损失跨度。投资额为一个最小权重单位时精确比较可行的单资产配置，同值取规范 ID 较小者。达到求解资源上限或无法复核结果时返回 `Numeric`。
- `OptimizationObjective::RobustMaximumReturn` 接收与入选标的按 ID 一一对应的 [`RobustReturnEstimate`](src/lib.rs)，最多 64 项。每项提供同周期的有符号名义预期收益和非负最大下行偏差。无量纲不确定性预算 `uncertainty_budget` 可含小数，范围为 `[0, 入选标的数]`。预算限制各标的可同时发生的下调比例之和，每项下调比例最多为 1。现金收益为 0。
- 稳健最大收益以最坏预期收益为目标。下行偏差贡献按 `权重 × 最大下行偏差` 从高到低扣减，末项可按剩余预算部分扣减。预算为 0 时优化名义收益，预算等于入选标的数时优化全额下调后的收益。精确线性规划提供全局上界，并按发布权重复算最坏预期收益。允许的差值为 `1e-8` 乘以投资比例，再乘以 `名义收益最大差值 + min(uncertainty_budget, 1) × 最大下行偏差`。一个最小投资单位直接比较单资产配置，同值取规范 ID 较小者。无法复核或达到求解资源上限时返回 `Numeric`。

调用 [`optimize_with_turnover`](src/lib.rs) 时提供 `TurnoverConstraint` 和同样的投资约束。支持 `All`、`TopK`，目标限 `MinimumCvar` 和 `RobustMaximumReturn`。调用方提供同一决策截止点、同币种、同一交易前权益口径的冻结估值权重。最多提供 256 个严格为正的当前资产权重，且与当前现金精确合计为 1。所有换手输入最多 12 位小数。双边金额换手按目标与当前持仓之差的绝对值求和，落选标的按目标权重为零计入，现金差额不重复计入。`max_gross_turnover` 的范围是 `[0, 2]`。全现金建仓的换手等于目标投资比例。

换手率是硬约束，按实际发布的 12 位权重计量。求解后把保留的旧仓和新增量分组量化，以保持总投资额和换手上限，并复核对应目标的最优差值。上限低于可达到的最小换手时返回 `Infeasible`，无法证明目标差值或发布结果时返回 `Numeric`。投资额为一个最小权重单位时，在满足换手的单资产配置中直接比较目标。换手结果对应目标所需的名义交易金额，实际下单和成交仍由原执行边界负责。

调用 [`optimize_with_trade_constraints`](src/lib.rs) 时，用 `TradeConstraints` 提供同口径的当前持仓与现金。入口支持相同的选取方式和目标。至少启用交易成本预算或流动性中的一项，也可同时设置 `max_gross_turnover`。已启用的逐标的输入必须恰好覆盖入选标的与全部当前正仓，缺失、额外或重复的 ID 返回 `InvalidInput`，零费率或零交易容量需显式提供。

- `TransactionCostConstraint` 用 `TradeCostRate` 按标的提供非负买卖费率。每笔预计费用为该方向的名义交易额乘以费率。全部预计费用占交易前权益的比例不得超过 `max_cost`。费率和预算沿用 28 位精度、最多 24 位小数的规范十进制口径。本轮费用预算独立于目标现金和收益。
- `TradeLiquidityLimit` 的买入、卖出限额分别为同一冻结调仓窗口内可成交名义金额占交易前权益的比例，范围为 `[0, 1]`，最多 12 位小数。调用方负责价格、币种、单位与参与率换算，并提供保守的容量及费用界。落选旧仓的全部清仓金额及预计费用一并计入。
- 优化在满足已启用的全部硬约束后求解原目标。量化后的目标按原标的重新核对预算、成交限额、换手和目标差值。可证明约束联立不可行时返回 `Infeasible`，无法求解或复核时返回 `Numeric`。返回的权重使用交易前权益口径，费用记账、可下单数量和实际成交由各自模块负责。

调用 [`optimize_with_exposure_constraints`](src/lib.rs) 时，用 `ExposureConstraints` 提供分组权重、主动权重或两者。支持 `All` 和 `TopK`，目标为最小 CVaR 或稳健最大收益。与换手、交易成本和流动性的联立另有求解与发布验收范围。

- `GroupWeightConstraint` 接收当期入选资产的单层互斥归组。每个入选 ID 恰好出现一次，组键精确匹配声明的 `GroupWeightLimit`。同一分类体系与截止时点由调用方保证。组上下界是目标资产权重之和的闭区间，现金单独处理。最多声明 256 组。空组的权重为零，正下限会使问题不可行。
- `ActiveWeightConstraint` 接收入选资产与基准正成分并集上的 `ActiveWeightLimit`，并显式提供现金行。基准权重与现金须精确合计为 1，最多支持 256 个基准正成分。入选但不属于基准的标的给出基准权重 0，基准独有标的按目标权重 0 核对。目标权重减去基准权重须在 `[-max_underweight, max_overweight]` 内，现金按固定目标 `1 − invested_weight` 核对。以上权重和限额均在 `[0, 1]`，最多 12 位小数。风险模型输入继续采用其各自的精度。
- 求解前先校验已启用约束、入选集合和模型输入。约束缺失、重复、精度不合或非法范围返回 `InvalidInput`，可证明联立不可行时返回 `Infeasible`。发布时先分配组总量，再在组内补齐原资产尾差，并用实际权重复核所有约束与原目标证书。算术、资源、目标差值或结果复核失败返回 `Numeric`。

调用 [`optimize_with_holding_constraints`](src/lib.rs) 时传入 `HoldingConstraints`，至少指定 `min_position_weight`、`min_holdings`、`max_holdings` 中的一项。支持 `All` 和 `TopK`，目标为最小 CVaR 或稳健最大收益。

- `HoldingMode::Fixed` 要求全部入选标的持有正目标权重。`HoldingMode::Optimize` 由目标函数在入选池内确定最终持仓。持仓数量按发布结果中的正权重计数，现金单列。统一最小持仓权重适用于正仓，明确提供时须处于 `(0, 1]` 且最多 12 位小数。省略时，每个正持仓仍至少占一个发布单位 `1e-12`。
- 优化名单模式完整枚举最多 256 个可行持仓集合。各子问题沿用原目标、完整入选资产轴和精确线性规划，共享 16,000,000 个确定性矩阵工作单位。实际发布权重须满足资产上限、持仓下限、数量及投资现金约束，目标差值与全部集合的精确连续界比较。
- 不合法输入返回 `InvalidInput`，没有可行持仓数量或数学上无解时返回 `Infeasible`。超过枚举或求解预算、缺少任一所需证书、发布差值无法达标时返回 `Numeric`。

调用 [`optimize_minimum_variance_with_risk_limits`](src/lib.rs) 时，传入 `RiskCovariance` 和至少启用一项的 `RiskLimits`。支持 `All` 和 `TopK`。协方差和每个 `RiskCap` 的收益周期标识必须按文本精确匹配，区分大小写。空标识、首尾空白、控制字符或周期不匹配均返回 `InvalidInput`。调用方负责冻结同口径、同币种的收益协方差。

- 协方差轴恰好覆盖入选资产和基准正权重资产的并集，最多 128 个标的。单独启用波动率时只提供入选轴。在按规范标的 ID 排序的完整轴上检查精度、对称与正定性，矩阵不符合输入要求时返回 `InvalidInput`，正定但归一化枢轴小于或等于 `1e-12` 时返回 `Numeric`。跟踪误差另外提供完整的基准正权重资产和现金，权重与现金精确合计为 1。基准独有资产目标为零，目标及基准现金的协方差视为零。
- 目标为最小方差。按组合二次型与差权重二次型分别计算组合方差及跟踪误差平方，与同周期非负标准差上限的精确平方比较。风险上限及协方差使用 28 位精度、最多 24 位小数。基准权重使用最多 12 位小数。
- 用精确二次子问题证明全局方差下界，从已验证的量化目标中取方差最小者。发布权重必须满足所有启用的风险硬上限，方差相对全局下界偏差不得超过 `1e-8`。一个最小投资单位直接比较合规单资产配置。可证明无解时返回 `Infeasible`，资源或证书不足、没有经验证的安全发布值时返回 `Numeric`。

`invested_weight` 是固定投资比例，`max_weight` 是每标的上限，`min_cash_weight` 是现金下限。约束不可行时返回错误。权重使用 12 位小数的分配单位，按精确余数及规范标的 ID 补齐尾差。结果仅包含正权重，按规范标的 ID 排序。

`invested_weight` 和 `max_weight` 的范围是 `(0, 1]`，`min_cash_weight` 的范围是 `[0, 1]`。约束规范化后最多保留 12 位小数。参与排名或分配的分数也按规范十进制校验，最多 28 位精度、12 位小数。科学计数法展开后的整数位全部计入精度，`1e27` 可以使用，`1e28` 超出范围。

风险值使用相同的 28 位精度口径，小数最多 24 位。`1e-24` 可以使用，`1e-25` 超出范围。逆波动率同时校验理想权重和 12 位目标权重的上限。风险平价对 12 位目标严格校验上限。现金等于 `1 − invested_weight`。

[`PortfolioError`](src/lib.rs) 区分五类失败。`InvalidInput` 表示重复标的、非法参数、精度超限或指定输入无法用于分配。`InsufficientCandidates` 提供所需与实际的有效候选数量。`MissingHoldingCoverage` 表示在持仓感知选取下，有原持仓缺席当期候选或缺少有效评分。`Infeasible` 表示给定分配违反权重、正目标数量或现金约束。`Numeric` 表示十进制运算或结果复核失败。

## 状态与生命周期

每次调用独立计算，并在成功时返回完整目标。相同候选、已确认持仓、风险输入、规则和约束产生相同结果。组合触发和结果的交易解释由调用方管理。

## 使用与验证

以组合总权益的比例传入约束。例如设定投资比例 `0.9`、单标的上限 `0.4`、现金下限 `0.1`，调用 `construct_capped` 按分数 `8:1:1` 配权，得到 `0.4 / 0.25 / 0.25` 的权重和 `0.1` 现金。使用仓库根目录的 `python3 scripts/unit_tests.py --package onlyalpha-portfolio` 验证本库行为。

最小方差示例使用两个协方差为零的标的，单标的方差分别为 1 和 4。投资比例为 100%，上限为 70%，得到 70% 和 30% 的目标权重。

```rust
use onlyalpha_portfolio::{Candidate, Constraints, OptimizationObjective, Selection, optimize};

let instruments = ["A.X".parse().unwrap(), "B.X".parse().unwrap()];
let candidates = instruments.each_ref().map(|instrument| Candidate {
    instrument: instrument.clone(),
    score: None,
});
let covariance = [
    vec!["1".parse().unwrap(), "0".parse().unwrap()],
    vec!["0".parse().unwrap(), "4".parse().unwrap()],
];
let allocation = optimize(
    &candidates,
    Selection::All,
    OptimizationObjective::MinimumVariance {
        instruments: &instruments,
        covariance: &covariance,
    },
    &Constraints {
        invested_weight: "1".parse().unwrap(),
        max_weight: "0.7".parse().unwrap(),
        min_cash_weight: "0".parse().unwrap(),
    },
).unwrap();
assert_eq!(allocation.weights[0].1, "0.7".parse().unwrap());
assert_eq!(allocation.weights[1].1, "0.3".parse().unwrap());
```

最大分散化可复用上例的候选和协方差。设置投资比例为 90%、单标的上限为 55%，得到 55% 和 35% 的目标权重，现金为 10%。

```rust
let allocation = optimize(
    &candidates,
    Selection::All,
    OptimizationObjective::MaximumDiversification {
        instruments: &instruments,
        covariance: &covariance,
    },
    &Constraints {
        invested_weight: "0.9".parse().unwrap(),
        max_weight: "0.55".parse().unwrap(),
        min_cash_weight: "0.1".parse().unwrap(),
    },
).unwrap();
assert_eq!(allocation.weights[0].1, "0.55".parse().unwrap());
assert_eq!(allocation.weights[1].1, "0.35".parse().unwrap());
assert_eq!(allocation.cash_weight, "0.1".parse().unwrap());
```
