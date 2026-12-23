# 行情状态参考数据

[状态操作](operations-v1.jsonl)记录操作、保留的结束分钟和预期计数器。时间偏移基于 `2026-01-05T01:30:00Z`。类型按 `[instrument, window]` 表示，更新按 `[instrument, window, end minute]` 表示。Bar 采用 UTC 对齐、RAW 和 CONTINUOUS。开高低收为 10.00、10.10、9.90、10.05，成交量为整数 100，成交笔数为 1。

`restore` 通过检查点恢复状态，`seed_version` 指定受控的初始计数器。[版本 2 记录](records-v2.jsonl)保留纳秒级逻辑初始化时刻和可见但尚未物化的次序列。[状态用例](../../crates/market-data/tests/state_conformance.rs)核对读写结果和独立预期。
