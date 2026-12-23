# ADR 0056: A-Share Pre-Trade Rule Decision Authority

- Status: Accepted
- Date: 2026-08-05
- Modules: reference, market, risk, order, checkpoint, result, artifact

## Decision

[市场插件](../../plugs/onlyalpha-market-cn-ashare/README.md)负责校验标的事实并编译有效政策。申报是否符合市场制度由统一的 Market Decision 按编译政策判定。编译成功不能代替申报判定。Risk 消费判定结果，处理账户和策略风险及预留，不重算市场制度。

Reference Authority 只拥有按 Instrument + Trading Day 解析的证券事实；Profile Registry 只拥有左闭右开的制度版本。
`CN_A_SHARE_CASH@2025.1` 在 2026-07-06 截止，`2026.07` 自该日生效。Compiler 将有效版本与 Reference 的 board、
ST、RAW previous close、tick 和 lot 一次解析为最终 Session、Price Band 与 Quantity Policy。evaluate 阶段不重新读取原始
制度输入；compiled fingerprint 覆盖最终 Policy。

Decision 使用固定的评估顺序，以首个失败项为主错误，绑定交易日、阶段、申报价格和数量、价格带、数量政策、相关指纹及动态价格笼子状态。恢复时须核对原始标的事实、规则版本和编译政策。

集合竞价阶段须单独识别。契约要求不支持的撮合阶段返回 `TRADING_PHASE_NOT_SUPPORTED`。动态价格笼子需要正式实时行情或订单簿证据，不能使用 Bar 或前收盘价替代，缺证时明确标记 `NOT_EVALUATED`。

## Consequences

A 股的 T+1 可卖量、费用闭环、持久执行、虚拟券商流动性和撮合能力须分别验证。
