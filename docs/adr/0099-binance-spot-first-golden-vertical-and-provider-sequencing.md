# ADR 0099 — Binance Spot First Golden Vertical and Provider Sequencing

- Status: **ACCEPTED**
- Date: 2026-08-28
- 适用范围为首个生产实盘闭环。研究与回测的建设顺序见 [ADR 0106](0106-universal-spot-futures-research-backtest-sequencing.md)。

## 决策

### 1. 首个生产闭环

首个生产实盘目标是 Binance 现货。以 BTCUSDT 和 ETHUSDT 为参考标的，首先在 Spot Testnet 对照执行与恢复。测试环境证据不能授予主网交易权限。实盘启用、策略变更和重大风险授权由人明确操作。

### 2. 研究与回测范围

按 [Backend 一期](0157-rust-backend-root-layout.md)，同一完整 UTC 日的 BTCUSDT 现货与 USD-M 线性永续分开冻结、提交和核对。这项工作不要求先完成现货实盘，也不扩大实盘授权。

### 3. 生产持久化

按 [ADR 0151](0151-postgresql-business-publication-and-memory-work.md) 分配持久化职责。ClickHouse 保存 K 线实体，PostgreSQL 保存精确引用、控制事实、正式结果与必要证据。研究和回测必须消费冻结的输入及相应来源证明，禁止以可变查询结果替代。

### 4. Database maintenance is implementation scope, not post-project operations work

生产交付须核对以下能力。

- schema migration/version discipline;
- idempotent ingestion;
- append-only correction/backfill semantics;
- coverage verification;
- revision and seal semantics;
- WAL recovery;
- ClickHouse HOT/COLD lifecycle;
- PostgreSQL backup and restore;
- critical ClickHouse/manifest backup policy;
- integrity checks and operational metrics;
- restart/recovery behaviour.

Historical market facts MUST NOT be silently repaired by destructive overwrite merely for convenience. Corrections/backfills produce new evidence/revisions while preserving prior evidence.

### 5. One Strategy Revision crosses Backtest, SIM and LIVE

The first Golden Vertical MUST prove that one immutable Strategy Revision fingerprint crosses the runtime boundary unchanged.

A deliberately simple reference strategy SHOULD be used, for example:

```text
BTCUSDT
1m closed bars
EMA20 / EMA60
cross-up → ENTRY
cross-down → EXIT
```

The goal is semantic continuity and recovery correctness, not alpha quality.

Runtime-specific capital, fee, portfolio, execution and broker profiles may differ and MUST be fingerprinted separately. They MUST NOT alter Strategy Revision identity.

### 6. LIVE completion is stronger than “one order succeeded”

Spot LIVE is not complete until the runtime proves at least:

- exact Strategy Revision loading;
- verified market reference binding;
- market-data continuity/warmup;
- broker connection/authentication;
- reconciliation before execution readiness;
- observation-only mode;
- explicit execution-permission transition;
- deterministic client-order identity/idempotency;
- `UNKNOWN` submit-result handling without blind resubmission;
- user-stream loss degradation;
- fail-closed new-risk behaviour;
- crash/restart recovery;
- order/fill/balance convergence;
- durable certification evidence.

### 7. 其他接入

后续行情与券商接入按[路线图](../roadmap.md)独立核验来源、市场规则、经济语义、外部协议、恢复和权限。通用能力或已有市场的通过均不能证明另一个场所已具备实盘资格。
