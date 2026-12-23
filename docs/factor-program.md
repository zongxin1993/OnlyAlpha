# 一次构建的因子程序

## 当前 Backend

[`FactorBuildService`](../src/factor_build.rs) 接收从正式发布入口取得的不可变因子版本和明确的参数覆盖。Builder 从 PostgreSQL 读取原版本，用 Calculation 实际编译声明式 `FactorAsset`，按声明绑定参数。当前认证用例覆盖收盘价、2 至 4 周期收盘价均值，以及 3 周期收盘价均值减当前收盘价。用例包含独立预期数值、向量／事件逐点比较、前缀、空值、预热、检查点恢复和独立实例。缺少对应数值用例时拒绝签发认证。

构建与 READY 查询都会按原发布命令复核原确认、提案、回执和不可变版本源码。程序、参数证书、构建证明和 READY 更新由独立 Builder 在同一 PostgreSQL 事务内提交。READY reader 使用独立的只读会话，按原版本、原请求、有效参数、工件和认证关系核对全部记录。原 `DEFAULT` 请求保留首个构建环境的终态，工件变更后的默认参数请求按新环境精确定位。Linux 取运行中进程的可执行文件字节，Mac 绑定检查期间稳定的本地可执行文件字节及其观察方式。运行环境的装配与 Generation 证明见 [ADR 0117](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md)。
