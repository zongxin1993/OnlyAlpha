# 因子定义与运行边界

一个因子在每个标的、每个时点只输出一个标量。信号的量纲、方向和取值范围由公式与输入决定，不统一压缩为分数。指标按[同一声明式因子契约](adr/0154-declarative-indicator-factors.md)表达。

## 作者输入

- 单因子文件使用 `<因子名>.json`，其中 `expression` 是一条标量公式。计算定义恰有一个输出端口。多路信号各自定义，使用 `<组名>.group.json` 引用至少两个不同成员。参见 [MACD 组](../examples/tb-lib/indicator/macd.group.json)及[其他因子集](../examples/factor/)。
- [Calculation](../crates/calculation/README.md) 校验资产、参数、成员关系和表达式，将公式编译为由[认证算子](../crates/operators/README.md)组成的类型化依赖图。`FactorExpr` 拒绝前视偏移和账户、持仓、资金、成交等输入。`TargetExpr` 只用于研究评估标签。
- 冻结时核对确切修订、规范化表达式、算子注册表、精确参数、接口版本和对应构建证据。草稿修改不改变已受理任务。构建状态与作业准入分别核对，见[因子程序](factor-program.md)。

## 消费方

[研究](research.md)对固定输入执行向量计算与统计。[策略](strategy.md)在交易时读取已绑定、当时可见的因子值和只读上下文。相同冻结定义和有序输入下，向量与事件路径逐点一致。因子不下单，不修改持仓、账本、账户或风控状态。计算顺序和缺失值处理见[因子执行](factor_pipeline.md)。
