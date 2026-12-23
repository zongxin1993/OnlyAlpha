# 事件记录与投递参考数据

[事件记录](records-v2.jsonl)给出版本 2 的完整预期，含负纳秒、超过 64 位的序列号、因果标识、标量载荷、嵌套映射及 Bar。Bar 引用 [Domain 事实向量](../domain/fact-records-v1.jsonl)的独立预期。身份、因果与作用域字段必须原样保留，JSON 对象成员顺序不参与身份。

[投递向量](delivery-v1.jsonl)显式给出容量、策略、订阅 UUID 和有序操作。事件 UUID 由给定序号补零构成，事件与初始化时刻均为 Unix 零纳秒，Engine 和 Runtime 作用域显式指定。[投递用例](../../crates/event/tests/conformance.rs)按以下格式核对结果。

- 观察结果为 `event_uuid|subscription_uuid|handler_name|OK-or-ERR`。
- 错误为 `zero_based_action_index:category`。
- 替换关系为 `displaced_event_uuid|accepted_event_uuid`。

发布结果的计数守恒只验证端口返回值，不能证明路由或持久化投递已经完成。
