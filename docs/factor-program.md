# 一次构建的因子程序

## 当前 Backend

[`FactorBuildService`](../src/factor_build.rs) 接收从正式发布入口取得的不可变因子版本和明确的参数覆盖。Builder 从 PostgreSQL 读取原版本，用 Calculation 实际编译声明式 `FactorAsset`，按声明绑定参数。当前认证用例覆盖收盘价、至少 2 周期的单列收盘均线，以及 3 周期收盘价均值减当前收盘价。均线周期受资产声明和算子资源预算约束。[SMA 示例](../examples/tb-lib/indicator/sma.json)可以按同一发布版本分别绑定 `period=5` 和 `period=20`，每份有效参数分别取得认证。2 至 4 周期保留原黄金序列。更长周期使用两条独立的阶跃序列，首项高出基线一个窗口长度，首个完整均值高出基线 1，次值回到基线。缺口使包含它的窗口全部缺值。用例包含独立预期数值、向量／事件逐点比较、前缀、空值、预热、检查点恢复和独立实例。缺少对应数值用例时拒绝签发认证。

现货分钟双均线把参数化声明的原文、名称和各自请求参数随已核验的因子修订冻结。执行和冷读从这些材料重建绑定，核对规范表达式及策略中的绑定摘要。规范表达式不能替代原声明。策略作者可以通过 [NamedFactorExpr::from_bound_asset_as](../crates/runtime/src/trading.rs) 绑定 `fast` 和 `slow`，用 [FrozenFactor::expression_sha256](../crates/runtime/src/trading/callback.rs) 取得每个输入的摘要。

构建与 READY 查询都会按原发布命令复核原确认、提案、回执和不可变版本源码。程序、参数证书、构建证明和 READY 更新由独立 Builder 在同一 PostgreSQL 事务内提交。READY reader 使用独立的只读会话，按原版本、原请求、有效参数、工件和认证关系核对全部记录。原 `DEFAULT` 请求保留首个构建环境的终态，工件变更后的默认参数请求按新环境精确定位。Linux 取运行中进程的可执行文件字节，Mac 绑定检查期间稳定的本地可执行文件字节及其观察方式。运行环境的装配与 Generation 证明见 [ADR 0117](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md)。
