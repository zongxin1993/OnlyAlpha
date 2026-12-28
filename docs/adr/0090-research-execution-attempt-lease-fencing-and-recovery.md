# ADR 0090: Research Execution Attempt, Lease, Fencing and Recovery Constitution

Date: 2026-08-18

Status: Accepted

运行与恢复分工见 [ADR 0151](0151-postgresql-business-publication-and-memory-work.md) 和 [ADR 0158](0158-worker-heartbeat-and-control-session.md)。

## Decision: Run and Attempt identities

Attempt 与 Worker 实例分别使用应用生成的规范 UUIDv4。每次尝试独立于 Run 身份，进程重启后使用新的 Worker 身份。主机名、进程号和地址只用于诊断。

Attempt numbers are positive and monotonically allocated per Run while holding the Run row lock. PostgreSQL enforces
`UNIQUE(run_id, attempt_number)`. Attempt states mean:

- `ACTIVE` 表示本次尝试仍登记为活动状态。续租和持权操作还须核实原工作绑定、执行权和有效租期。
- `SUCCEEDED`: this Attempt completed the execution and finalization protocol;
- `FAILED`: this Attempt ended with an explicit execution failure;
- `EXPIRED`: its lease crossed the fencing boundary and cannot be revived;
- `CANCELLED`: cooperative cancellation ended this Attempt before semantic completion.

Terminal Attempt facts are immutable. PostgreSQL additionally enforces one `ACTIVE` Attempt per Run with a partial unique index. Attempt
failure describes one try; Run failure describes why the overall intent finally terminated. Retry never changes a terminal Run back to
RUNNING. A retryable failed/expired Attempt leaves the Run RUNNING with no ACTIVE Attempt until a new claim.

## Decision: transactional deterministic claim

[候选扫描](../../src/storage/postgres/attempt/queue.rs)按本批固定上界和 `(queued_at, kind, run_id)` 顺序前进。同一入队时刻，回测在研究之前。扫描只用于调度，不能证明租约已到期或执行权已转移。

[认领](../../src/storage/postgres/attempt.rs)在 PostgreSQL 短事务中对指定候选执行 `FOR UPDATE OF r SKIP LOCKED`，锁后复核原工作绑定、代际、当前状态、历次尝试和剩余预算。被锁住的作业跳过，不能改领另一作业。首次认领在同一事务完成 `QUEUED → RUNNING`、分配尝试号和创建 `ACTIVE` 记录。提交确认后再开始计算，计算期间不持有认领事务。

## Decision: lease clock, heartbeat and fencing

研究和现货回测按 [ADR 0158](0158-worker-heartbeat-and-control-session.md) 使用 120 秒租期、30 秒心跳和最多三次尝试。心跳独立调度，通过唯一控制会话运行短事务。锁住原 Run 和 Attempt 后核对 Run 修订、代际、原 Worker、Attempt 身份及状态、尝试号和适用的 fencing token。租约判定以锁后 PostgreSQL 的 `clock_timestamp()` 为准。

- [续租](../../src/storage/postgres/attempt/renewal.rs)和[持权收尾](../../src/storage/postgres/attempt/lease.rs)要求原尝试处于 `ACTIVE`，上次心跳时间不晚于判定时刻，且截止时间严格晚于判定时刻。条件不满足时禁止按原执行权继续提交。
- [标记过期](../../src/storage/postgres/attempt.rs)要求原尝试仍为 `ACTIVE` 且截止时间小于或等于判定时刻。过期检查更新零行不代表已失权，也不能作为已过期的证据。已过期的尝试不能续租或转交其他 Worker。
- 数据库不可用时执行权未确认，禁止提交结果。原 Worker 即使继续计算，也不能凭计算结果恢复执行权。

用户侧操作仅记录排队取消或运行中取消请求。尝试认领与执行终态由带执行权校验的事务处理。

## Decision: retry, cancellation and recovery

Retry classification is policy, not immutable Failure data. It uses stable failure code, current attempt number and `max_attempts` to
produce `RETRY` or `FINAL_FAIL`. Semantic drift, corrupt verified authority and deterministic contract failures fail finally; explicitly
temporary operational failures may retry. Lease expiry remains retryable while budget remains. Exhaustion records
`ATTEMPT_LIMIT_EXHAUSTED` and transitions the Run to FAILED.

排队中的作业可直接取消，已认领的作业先记录取消意图，并在安全边界处理。关闭时停止新认领并按授权排空。进程失联只触发核查。锁后确认租约到期，才能按到期规则认定原尝试失权。失联或到期均不能证明作业已经取消、发布或失败。

## 恢复和原子发布

- 先沿原 Run、Attempt、受理输入和发布身份核对。数据库不可用时保留不确定结果，禁止以重跑或写失败来探测结果。
- 原工作尚未发布、旧尝试已失权且满足重试条件时，新尝试须持有有效执行权并核对原冻结输入、工件和代际。有限作业从头重算，不依赖逐节点或逐 Bar 持久化进度。
- 取消、失败和发布按当前状态及执行权裁定。取消不发布部分结果，已正式完成的结果不因迟到取消撤销。正式结果、完整成员、唯一发布记录和终态按[发布契约](../postgresql-job-publication.md)同一事务提交。
- COMMIT 未确认时撤销原控制会话。恢复方重获单写锁后只观察原身份，缺证、冲突、不可读与已确认发布分别处理。
