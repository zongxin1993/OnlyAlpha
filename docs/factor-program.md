# 一次构建的因子程序

## 当前 Backend

通过[构建申请与状态查询](cli.md#申请构建与查回证书)使用专用的构建申请凭据。服务重开本人原发布，复用下述构建器和独立的 READY 复核。发布、参数预检和状态查询均不触发构建。

## 收盘信号

以下示例均使用单标的收盘价，研究与分钟组合回测共用同一份冻结定义。表中 `n` 为绑定的整数参数 `period`，首个有效值从第 1 根开始计数，假设输入连续、没有缺值。

| 因子 | 含义 | 首个有效值 |
| --- | --- | --- |
| [EMA](../examples/tb-lib/indicator/ema.json) | 前 n 根取均值，随后按 2/(n+1) 递推，跨页延续原始状态 | 第 n 根 |
| [ROC](../examples/tb-lib/indicator/roc.json) | 相对 n 根前收盘价的百分比变化，分母为零时按声明返回 0 | 第 n+1 根 |
| [动量 MOM](../examples/tb-lib/indicator/mom.json) | 当前收盘价减 n 根前的收盘价 | 第 n+1 根 |
| [收盘价偏离](../examples/factor/onlyalpha/price/close_deviation.json) | 当前收盘价减含当期的 n 期简单均线，n 至少为 2 | 第 n 根 |

[唐奇安通道组](../examples/tb-lib/indicator/donchian.group.json)分别发布上轨 `donchian_upper`、中轨 `donchian_middle`、下轨 `donchian_lower`。窗口包含当前柱，默认 20 根。上轨取最高价的最大值，下轨取最低价的最小值，中轨为两者均值。研究面板保留收盘价计算标签。按[通道突破示例](manual-backtest-strategy-validation.md#条件策略)引用前一根的通道，避免把当前高低价计入突破基准。

[布林带组](../examples/tb-lib/indicator/bbands.group.json)按原件分别发布 `bbands_upper`、`bbands_middle`、`bbands_lower`。Backend 当前支持 `ma_type=0` 的简单均线，周期 `period` 默认 20。上下轨分别加减同一窗口总体标准差乘以对应的 `upper_multiplier`、`lower_multiplier`，默认均为 2。三轨从第一个完整窗口起有效，倍率和周期均随发布参数与图复核。

[MACD 组](../examples/tb-lib/indicator/macd.group.json)每次选一个原成员文件作为发布源码。主线、信号线和柱值分别使用 [DIF](../examples/tb-lib/indicator/macd_dif.json)、[DEA](../examples/tb-lib/indicator/macd_dea.json)、[BAR](../examples/tb-lib/indicator/macd_bar.json)，交叉使用[金叉](../examples/tb-lib/indicator/macd_gold_cross.json)或[死叉](../examples/tb-lib/indicator/macd_dead_cross.json)。参数为 `fast_period`、`slow_period` 和 `signal_period`。组绑定沿用组清单的周期归一化和共享定义，每个成员单独出具证书。默认前 33 根预热，交叉多预热一根。

## 多列信号

研究与现货、永续的分钟阈值、独立开平、条件策略和权重策略可绑定下列指标。所有价格均来自同一标的的已闭合成交柱。研究收益标签继续使用收盘价。

| 因子 | 计算和预热 |
| --- | --- |
| [BOP](../examples/tb-lib/indicator/bop.json) | 收盘价减开盘价，再除以高低价差。高低价相同时取零。首根有效 |
| [TRANGE](../examples/tb-lib/indicator/trange.json) | 高低价差、最高价与前收盘价的绝对差、最低价与前收盘价的绝对差取最大值。第二根有效 |
| [MIDPRICE](../examples/tb-lib/indicator/midprice.json) | 最近 `period` 根的最高价与最低价取平均，默认 14，至少 2。第 `period` 根有效 |
| [原始成交量](../examples/factor/onlyalpha/price/volume.json) | 当前成交柱基础资产成交量，零值有效，首根有效 |
| [ATR](../examples/tb-lib/indicator/atr.json) | 从发行资产导入 [TRANGE](../examples/tb-lib/indicator/trange.json)，周期默认 14，先取完整均值再做 Wilder 平滑，首个值在第 `period + 1` 根 |
| [OBV](../examples/tb-lib/indicator/obv.json) | 以连续段首根成交量初始化，按收盘涨跌增减，平价时保持 |
| [AD](../examples/tb-lib/indicator/ad.json) | 按收盘在高低价区间的位置加权成交量再累加，平价柱贡献为零。缺值当根无输出，保留累计值 |

多列信号的预检与构建核对完整公式、输入字段和算子指令，要求与示例使用相同的 `q28` 中间精度。即使规范表达式相同，使用普通精度的公式也不能复用这些用例。独立数值用例覆盖平价、双向跳空、极值移出窗口和缺失值。回测按各列实际需要保留跨页历史，首个完整信号由预热最久的成员决定。 研究面板按图补充成交量列，收益标签仍取收盘价。ATR、OBV、AD 和 EMA 使用连续向量页复核，保留上页的递推状态及计算精度。

## 参数与认证

先用[只读参数预检](cli.md#预检因子参数)按本人已发布的精确版本核对参数类型、默认值、范围和预热需求。预检与构建共用声明绑定和图身份。变更公式或声明须按[因子发布流程](private-factor-authoring.md)显式指定父修订，既有作业和历史程序继续引用原版本。同一版本使用不同参数时，分别核对有效参数指纹及其 READY 证书。

`POST /v1/factors/inspect` 与 MCP `inspect_factor` 返回 `certification_supported`，表示当前构建器是否有覆盖该版本和有效参数的独立数值用例。预检只做[用例选择](../src/factor_build/certification.rs)，不展开测试序列、不运行认证，也不读取或写入 READY。以 SMA 为例，`period=1` 符合参数声明，但缺少认证用例，返回 `false`。`period=5` 返回 `true`，仍须单独核对 READY 证书。超出声明范围的参数按原规则报错。

[`FactorBuildService`](../src/factor_build.rs) 接收从正式发布入口取得的不可变因子版本和明确的参数覆盖。Builder 从 PostgreSQL 读取原版本，用 Calculation 实际编译声明式 `FactorAsset`，按声明绑定参数。除上述信号外，认证用例还覆盖收盘价、至少 2 周期的单列收盘均线，以及 3 周期收盘价均值减当前收盘价。均线周期受资产声明和算子资源预算约束。[SMA 示例](../examples/tb-lib/indicator/sma.json)可以按同一发布版本分别绑定 `period=5` 和 `period=20`，每份有效参数分别取得认证。2 至 4 周期保留原黄金序列。更长周期使用两条独立的阶跃序列，首项高出基线一个窗口长度，首个完整均值高出基线 1，次值回到基线。缺口使包含它的窗口全部缺值。用例包含独立预期数值、向量／事件逐点比较、前缀、空值、预热、检查点恢复和独立实例。缺少对应数值用例时拒绝签发认证。

研究和两市场分钟双均线都按原声明、资产名称和请求参数重建参数化因子。[研究执行](../src/admission/research/execution.rs)从已核验的发布修订和原请求交付这些材料。[计算和独立复核](../src/worker/research.rs)分别核对原文摘要、有效参数、规范表达式和冻结图指纹。普通公式仍按原文编译。参数化资产不能由展开后的公式替代。

两市场分钟双均线的执行和冷读还要核对策略中的绑定摘要。策略作者可以通过 [NamedFactorExpr::from_bound_asset_as](../crates/runtime/src/trading.rs) 绑定 `fast` 和 `slow`，用 [FrozenFactor::expression_sha256](../crates/runtime/src/trading/callback.rs) 取得每个输入的摘要。

构建与 READY 查询都会按原发布命令复核原确认、提案、回执和不可变版本源码。程序、参数证书、构建证明和 READY 更新由独立 Builder 在同一 PostgreSQL 事务内提交。READY reader 使用独立的只读会话，按原版本、原请求、有效参数、工件和认证关系核对全部记录。原 `DEFAULT` 请求保留首个构建环境的终态，工件变更后的默认参数请求按新环境精确定位。Linux 取运行中进程的可执行文件字节，Mac 绑定检查期间稳定的本地可执行文件字节及其观察方式。运行环境的装配与 Generation 证明见 [ADR 0117](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md)。
