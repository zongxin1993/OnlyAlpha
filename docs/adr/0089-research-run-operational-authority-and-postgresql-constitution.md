# ADR 0089: Research Run Operational Authority and PostgreSQL Constitution

- Status: Accepted
- Date: 2026-08-17
- Related: ADR 0072–0075, 0083–0088

## Decision: Research Run authority

研究作业使用应用生成的规范 UUIDv4，身份独立于规格、计算、统计、结果和工件。不同创建命令可提交相同规格，`specification_fingerprint` 不唯一。同一命令重试按 [ADR 0104](0104-product-command-idempotency-and-kernel-recovery-closure.md) 核对请求和原回执，禁止重复创建作业。

The first durable state is `QUEUED`; `SUBMITTED` is not persisted because no durable submission exists before transaction commit and a
committed submission is already eligible for future scheduling. The V1 state machine is:

```text
QUEUED → RUNNING → COMPLETED | FAILED | CANCEL_REQUESTED
QUEUED → CANCELLED
CANCEL_REQUESTED → CANCELLED | COMPLETED | FAILED
```

`COMPLETED`, `FAILED` and `CANCELLED` are immutable terminal states. Cancellation is an intent to stop at a future safe boundary, never a
rollback of immutable semantic facts. A cancel race may therefore complete or fail. Every transition is produced by the unique Domain
transition authority and increments `revision` exactly once. Persistence commits it with `run_id + expected revision + expected state`
CAS; a zero-row update is an explicit concurrency conflict.

作业生命周期中的业务时间与数据库租约时钟分开。失败保留阶段、稳定错误码和必要详情。重试资格由明确的恢复规则判定。

The durable request evidence is exact canonical Specification JSON, schema version and fingerprint. Every load strictly parses the
document, reproduces canonical JSON and recomputes its fingerprint. Admission strictly resolves the Specification, verified-loads the
exact Dataset Snapshot, derives one canonical `admission_resolution_fingerprint`, then commits `QUEUED`. Evidence covers exact candidate
Graph/Calculation/node identities, Statistics identities and Research Result Plan identity. It is operational drift evidence, not a new
semantic identity or reuse key. The Worker must reload the exact Dataset, resolve the specification again and verify the original evidence.

任务状态读取、入队及状态转换必须通过持久化所有者核对。受理提交后方可确认。认领和恢复见 [ADR 0090](0090-research-execution-attempt-lease-fencing-and-recovery.md)。

## Decision: PostgreSQL constitution

按 [ADR 0151](0151-postgresql-business-publication-and-memory-work.md)，PostgreSQL 保存任务、受理、执行权、控制事实、正式结果和必要证据。K 线实体保存在 ClickHouse，PostgreSQL 保留精确绑定与摘要。

The database constitution is:

1. Domain first, application contract second, persistence port third, schema last.
2. Ordered repository migration history is the only schema authority.
3. Published migration bytes and their SHA-256 ledger entries are immutable.
4. Production evolution is forward-only; no down migration, rollback repair or arbitrary SQL entry exists.
5. Application startup performs compatibility checking only and never migrates or repairs.
6. Missing, behind, ahead, unknown or checksum-mismatched history fails closed with stable operator diagnostics.
7. Migration uses one PostgreSQL advisory lock and transactional schema-plus-ledger commit.
8. Manual production DDL is forbidden; every schema change requires a new durable domain fact and migration.
9. Backup is not trusted until restored into an isolated, empty, explicitly guarded test database and verified through schema and Domain
   load.
10. Database change is an architecture event and requires real pinned-PostgreSQL evidence.

迁移、预检、备份和恢复要求见[部署说明](../deployment.md)。版本基线按 [ADR 0102](0102-postgresql-18-production-baseline-and-upgrade-policy.md) 核对，凭据按用途隔离，不得出现在日志或客户端参数中。
