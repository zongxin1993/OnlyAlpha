# 时钟与定时器参考数据

[定时器向量](timers-v1.tsv)记录输入时刻、注册项和预期触发顺序。注册项格式为 `id,ONCE|RATE,first_deadline,interval|-`，事件格式为 `id,deadline,registration_sequence,fire_count`。整数使用精确十进制文本。

[生命周期向量](lifecycle-v1.tsv)从零时刻开始。`first` 表示首次到期时刻或间隔，`second` 表示第二次到期时刻或恢复前目标，`-` 表示无事件。[时钟用例](../../crates/clock/tests/conformance.rs)核对事件、失败次数和活动状态。

| 场景 | 操作 |
| --- | --- |
| `cancel` | 推进前取消第二个定时器。 |
| `register` | 首次回调中取消第二个定时器，并以本次截止时刻注册 `child`。 |
| `failure` | 首个周期回调失败，第二个单次回调仍执行。 |
| `close` | 推进前关闭时钟。 |
| `restore` | 推进到 `second`，在新实例绑定回调并恢复快照，再推进到 `target`。 |
