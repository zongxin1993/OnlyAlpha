# ADR 0101: Stateful Kernel and Protocol Boundary

- Status: Accepted
- Date: 2026-08-25
- Planning baseline: `0e6d3f0b3408f7125d8ce68460c9a7df62f86708`

## 决策

### 1. 产品控制与内核职责

Rust Backend 负责控制接口、鉴权、命令、查询和持久化装配。交易语义和事件循环归 [OnlyAlphaRuntime](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)。进程退出、客户端重连与部署变化不能重置已受理的业务事实。

### 2. 有状态的交易内核

The target product identity is a modular, long-running Stateful Quant Kernel that owns:

```text
identity authority
state-transition authority
lifecycle authority
execution orchestration authority
recovery authority
persistence coordination authority
```

A Kernel may be composed from multiple explicit domain/application authorities. `OnlyAlphaKernel`/Kernel Host, if introduced, is composition/lifecycle infrastructure and MUST NOT become a god object containing all business rules.

### 3. External actors submit intent; Kernel produces facts

产品客户端和 Agent 经正式接口提交获准的意图。实盘关键授权由人显式操作。

They may submit Commands/Queries and exact references. They MUST NOT author authoritative facts such as:

```text
Research terminal state
Strategy Revision content
implementation provenance
admission verdict
Promotion fact
Runtime internal state
Broker execution fact
```

The Kernel/Application authority resolves, validates, transitions and persists those facts.

### 4. There is one Product Control Plane contract

The architectural product boundary is a versioned OpenAPI contract over HTTPS/JSON.

HTTP 接入按 [ADR 0157](0157-rust-backend-root-layout.md) 使用 Axum 和 Utoipa。MCP 与 HTTP 复用正式业务操作和授权边界。

```text
External Actor
    ↓ HTTPS / JSON
OpenAPI Product Contract
    ↓
Axum Adapter
    ↓
Command / Query Boundary
    ↓
OnlyAlpha Kernel
```

基础库不依赖 HTTP 框架、请求对象或产品 DTO。

### 5. API DTO, Domain model and Persistence schema are distinct

Public HTTP models are transport contracts. Domain values remain framework-neutral. Persistence models remain infrastructure contracts.

Explicit mapping is required:

```text
API DTO
  ↓
Application Command / Query
  ↓
Domain / Authority
```

No public API DTO may become a second Strategy/Research/Execution semantic authority.

### 6. Command and Query are separate product semantics

A Command requests an authoritative state transition. A Query observes existing facts/projections.

HTTP resources MUST express domain intent rather than generic CRUD state mutation. For example, a client may request Freeze/Promotion/Cancellation; it may not PATCH a Strategy or Run into an arbitrary state.

Queries MUST NOT create hidden state transitions.

### 7. Long-running work is durable and detached from HTTP request lifetime

Research, Backtest, SIM and later Deployment are durable lifecycle resources. HTTP acceptance ends after the authoritative command is durably admitted; execution continues under Kernel/Worker/Runtime lifecycle authority.

### 8. Product mutation is idempotent at the transport/application boundary

Network retry MUST NOT create duplicate authoritative mutations.

A retained `Idempotency-Key`/External Command identity binds to a canonical Command fingerprint and prior outcome. Same key + same command replays the same outcome; same key + different command conflicts.

Transport/audit identity (request ID, idempotency key, actor, HTTP metadata, API version) MUST NOT enter Dataset, Calculation, Candidate or Strategy semantic fingerprints.

### 9. Kernel lifecycle is explicit and fail-closed

The target lifecycle is conceptually:

```text
CREATED
→ BOOTING
→ VERIFYING
→ RECOVERING
→ READY
→ DRAINING
→ STOPPED

any unrecoverable verification failure
→ FAILED
```

Mutation Commands are rejected before `READY`. Startup validates semantic namespace, operational schema compatibility, registered implementations, durable state and required projections. Startup does not silently migrate or repair semantic truth.

### 10. First implementation uses one logical Control-Plane Authority

P9.K V1 is a modular monolith/control-plane service, not a multi-master system.

Running multiple independent HTTP server processes that each host a mutation-capable Kernel is forbidden unless a later ADR introduces explicit leader election, epoch/fencing and recovery semantics.

Research Workers may remain separate execution agents because they do not become the Research Run lifecycle authority.

### 11. Kernel state is partitioned by authority

Stateful does not mean serializing the whole process or placing all state in PostgreSQL.

```text
Immutable Semantic State
→ content-addressed semantic stores

Operational Lifecycle State
→ PostgreSQL authorities

Runtime Mutable State
→ deterministic memory state + explicit checkpoint/durable facts

External Execution State
→ Broker/Venue authority + reconciliation evidence
```

Recovery proceeds by authority. Pickling/restoring a complete Kernel object is not an accepted recovery model.

### 12. Internal Kernel communication remains direct and typed

The deterministic Trading chain remains explicit direct calls:

```text
Observation
→ Strategy
→ StrategyDecision
→ Portfolio
→ Risk
→ Order Intent
→ Execution
```

P9.K MUST NOT replace this chain with HTTP or a generic asynchronous event bus.

### 13. Control Plane and Data Plane are different

OpenAPI is the public product Control Plane. High-frequency market data and broker execution streams are Infrastructure/Data Plane concerns and are not forced through REST.

Provider adapters continue to enter stable Kernel-defined ports.

### 14. Remote infrastructure RPC uses a separate contract when required

For future process/OS boundaries such as Linux Kernel ↔ Windows QMT Gateway or Kernel ↔ CTP Gateway, the preferred direction is Protobuf + gRPC.

This is an infrastructure protocol, not a second public product API and not a P9.K requirement to implement every gateway.

### 15. AsyncAPI/message infrastructure is deferred until a proven need

If future Market/Broker/Runtime streams require multi-process, multi-consumer event contracts, AsyncAPI may describe that contract and a transport such as NATS may be evaluated.

P9.K MUST NOT introduce Kafka/NATS/Redis/event-bus infrastructure merely for architectural appearance. Deterministic in-process business pipelines remain direct typed calls.

### 16. 正式产品操作边界

命令行客户端、Web 和 Agent 复用正式应用层行为与权限。运维命令与业务操作各有授权范围，不能通过库入口直接修改已受理的产品事实。

### 17. OpenAPI is governed as a product contract

OnlyAlpha uses code-authoritative, contract-frozen API governance:

```text
Axum routes + public DTOs + Utoipa
        ↓
generated OpenAPI
        ↓
canonical contract
        ↓
lint / breaking-change check / client generation
```

The generated contract is a versioned projection of the HTTP adapter, not a hand-maintained competing authority. Breaking public changes require an explicit compatibility decision or new API version.

API contract fingerprints/version metadata MUST NOT enter Strategy identity.

## Consequences

- Web、命令行客户端和 Agent 使用已授权的正式产品契约。HTTP 适配器独立于内核。
- Kernel internals remain network-free and strongly typed.
- 市场、券商及实盘接线均须遵守产品权限和交易边界。
- Future QMT/CTP gateways can use a machine-to-machine protocol without polluting the public OpenAPI surface.

## Non-goals

P9.K does not by itself implement:

- Binance market integration;
- QMT or CTP live trading;
- real Broker submission;
- Portfolio/Risk redesign;
- LIVE execution permission;
- Kubernetes or service mesh;
- multi-master Kernel HA;
- generic workflow engine;
- Temporal/Celery as lifecycle authority;
- Kafka/NATS as mandatory infrastructure;
- GraphQL as product control plane;
- full microservice decomposition.
