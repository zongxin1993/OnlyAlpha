# Clock 与 Timer 模型

## 1. 职责与边界

Clock 回答一个 Runtime 认为的当前 UTC 时间，并负责 Timer 注册、取消、确定顺序、关闭和虚拟时间推进。
Clock 不判断交易日、Session、午休、夜盘或 DST，也不依赖 Engine、Runtime、Cluster、Gateway 或 EventBus。
市场本地含义统一由 `OnlyTradingCalendar` 解释。

## 计时与调度

[时钟库](../crates/clock/README.md)按 [ADR 0008](adr/0008-clock-and-timer-model.md) 区分业务时间与等待时间。绝对时间使用 UTC 和整数 Unix 纳秒。单调时钟只用于等待和测量间隔，禁止作为业务时间保存。交易时段和交易日取自[交易日历](../crates/domain/src/calendar.rs)。

定时器身份在所属时钟生命周期内唯一。到期事件按业务截止时间和注册序列排序。固定频率任务按上一次计划时刻加间隔推进。回调耗时不能改变回放顺序。取消回调后仍保留已使用的身份。

虚拟时钟由调用方显式推进。恢复时核对快照、定时器身份和回调绑定。原生时钟使用单调时间判断是否到期。请求关闭后，必须等待实际调度线程退出才能报告关闭完成。

## 10. Rust module and capability boundary

Rust Clock is an independent `crates/clock/` library (package `onlyalpha-clock`) and depends locally on Domain. Domain retains immutable time/interval semantics. The [unit](../scripts/unit_tests.py) and [functional](../scripts/func_tests.py) test runners check declared workspace dependencies.

The Rust scheduler and virtual driver receive explicit exact integer instants and controls; only `native.rs` reads OS time,
waits or creates a scheduler worker. Virtual callbacks receive `VirtualClockContext`, whose private owner reference cannot be
extracted, replaced or advanced; nested callbacks have the same capability restriction. Query, register, cancel and request-close
remain supported. Read-only views and Timer handles expose only their defined capabilities. Runtime controls advance/restore.

A dispatch/completion token is local bookkeeping, owner-bound and single-use. Rejected/stale/foreign completion leaves state
unchanged. Callback errors and unwind panics are structured failures, stop failed recurrence, and do not turn other Timers off.
Callbacks and captured-resource destruction run outside scheduler locks. Cancellation releases callback resources without
releasing lifetime-ID reservations. Virtual close during dispatch cancels remaining work and reports the last observed time;
it does not report an unvisited advance target as reached.

The native driver determines eligibility from exact monotonic anchors and then orders the eligible set by business deadline and
registration sequence. A wall jump must not let an ineligible heap head block eligible work. Native wait chunks are capped at
one day only as a representable OS transport wait; the original deadline/anchor remains exact and is re-evaluated after waking.
Native close requests keep `Closing` visible; only actual worker join permits the owner to report `Closed`. A blocked callback
remains unfinished; no detach or forced success is allowed. Callback-safe control requests close without self-join.

Rust snapshots are typed module state, not a newly admitted persistent Runtime wire protocol. The full Clock validation boundary
covers pure scheduling, virtual advancement, restore, capabilities, native samples/driver and lifecycle under debug/release and
isolated builds. Clock tests do not grant Runtime activation.
