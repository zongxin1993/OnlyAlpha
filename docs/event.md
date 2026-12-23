# 事件事实与有界交付

[事件库](../crates/event/README.md)负责不可变事件、同步观察和有界排队。订单、成交、仓位与风控事实由各自的所属模块提交，事件只传播已发生的事实。券商输入须先按身份、作用域、顺序和内容验证。重复观察、冲突和未决事实由执行链处理。

## 业务顺序

按 [ADR 0009](adr/0009-event-and-primary-bar-delivery.md)，[行情流水线](market_data_pipeline.md)通过明确调用完成构造、状态更新和准备。不能依赖处理器注册顺序或事件优先级来推进交易。持久化提交、投影、恢复和对外发布见[执行契约](execution.md)。

## 恢复期间的事件发布

[发布端口](../crates/event/src/ports.rs)区分直接事件、持久事件和生命周期事件。恢复期间禁止补发临时事件或已被抑制的直接事件。持久事件须等对应投影就绪、发布通道开放后交付。只有 `Published` 可确认已发布，暂存、抑制和拒绝都不能记为成功。每次尝试的各类结果数之和须等于尝试数。事件库定义接口和计数约束，实际路由及持久确认由宿主与 Runtime 负责。

## Rust 事件库与观察边界

The Rust `onlyalpha-event` library lives in `crates/event/` and depends on Domain and the shared JSON library. It owns
immutable envelopes/records and synchronous bounded observation, not Runtime Router/Gate/Outbox, transaction identity creation,
Broker inbound processing or business state transitions. Current execution belongs to the [Rust Runtime](../crates/runtime/README.md).

Rust IDs, nanosecond times, event sequence and handler names are explicit inputs. Event facts own recursively detached payload
records; immutable accessors cannot expose writable aliases. The current schema-2 reader validates exact field/type/scope/time
relations and rejects unknown schemas.

Rust EventBus has one non-cloneable single-thread owner. Callback contexts and subscription views cannot dispatch, replace or
close the owner; callbacks may enqueue, change subsequent subscriptions and request close. A dispatch finishes its captured
observer list before the next event. Close rejects new work and drains already accepted events before reporting Closed; dropping
an owner with unfinished work reports failure/abandonment. Callback and captured-resource cleanup runs outside state borrows.
Unwind panics in callbacks, panic-payload disposal and the final current-observer capture release are recorded without retrying
that observer or skipping later observers. As with any synchronous callback, user code/destructors must eventually return;
process aborts and nonterminating user code cannot be recovered by an unwind boundary. `OnlyKnownEventType` retains the nine
stable fact names without adding a handler registry or pipeline authority.

REJECT/FAIL_RUNTIME preserve a full queue. DROP_LOW_PRIORITY replaces only the earliest of the lowest strictly lower priorities,
returning the exact displaced/accepted facts. Sequential batches expose their accepted prefix on error; atomic batches reject
without mutation and remain unavailable for replacement policy. Event priority does not reorder FIFO facts or trading work.

Complete dispatch/replacement outcomes return to the caller. Retained diagnostic samples are separately bounded (default 1024
per stream), with exact totals/evictions and abandoned-pending counts; they are not durable Evidence, subscriber ACKs or a second
fact store. Publication ports only declare the owning Router interface and validate exact count conservation.
