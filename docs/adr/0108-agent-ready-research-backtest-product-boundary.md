# ADR 0108: Agent-Ready Research to Backtest Product Boundary

- Status: Accepted
- Date: 2026-09-02
- Decision maker: repository owner through the A0 implementation authorization
- Related: ADR 0072, 0089–0091, 0097–0098, 0101, 0103–0104, 0106–0107

## 从研究进入回测

Web 和 Agent 只通过获准的正式接口表达意图。后台按[产品传输契约](../architecture/product-transport-contracts.md)核对原主体、权限、命令类型、命令身份与意图。研究与实验回测不授予实盘权限。

- 研究晋级须精确绑定相应的研究证据、候选、冻结的策略修订和晋级决定。不能由客户端生成正式冻结结果或自行赋予资格。
- [手工策略回测](0148-manual-strategy-admission-for-experimental-backtest.md)按独立的验证、冻结、资格和准备流程进行，不要求虚构上游研究。
- 回测定义绑定确切策略、行情和经济输入、市场规则、初始资金、币种、组合与风险策略和确定性运行选项。涉及标记价格、资金费或结算时必须有适用证据。路径、工作进程和请求连接不构成交易语义。
- Run 代表持久受理的作业，Attempt 代表一次有租约和执行权的尝试。接管重新核对原始输入和工件，不新建 Run。执行由后端装配统一 Runtime，不在 HTTP 请求处理器内运行交易主循环。
- 受理与发布分别取证。正式结果、必要成员、发布和终态按 [ADR 0151](0151-postgresql-business-publication-and-memory-work.md) 同事务提交。

## Failure and retry semantics

- The same Product Command ID and canonical intent converges to the same authoritative resource.
- The same Product Command ID with another kind or intent fails closed.
- A dangling, malformed or mismatched receipt/admission is corruption; it is never replaced silently.
- Database failure before durable admission returns failure, never a provisional success.
- A stale/fenced Attempt cannot finalize a Run or publish its Evidence reference.
- COMMIT 结果未知时，按原命令、Run 和发布身份只读核查。未决状态不能改写成失败，也不能自动重新提交。
