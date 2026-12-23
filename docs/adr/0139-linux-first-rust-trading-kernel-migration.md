# ADR 0139: Linux-first Rust Trading Kernel migration

- Status: Accepted
- Date: 2026-10-16
- Decision maker: repository owner, through the explicit GrillMe decisions and instruction to persist and publish the resulting plan.
- Related: PROJECT_CONSTITUTION.md; ADR 0057, 0067, 0099, 0101, 0106, 0117, 0130, 0135.

## 适用范围

Rust 交易内核按业务职责组织。每个库通过公开接口暴露其职责，独立验证依赖方向、正常结果、输入错误和恢复。产品接线和部署验收分别遵循 [ADR 0157](0157-rust-backend-root-layout.md) 与 [ADR 0159](0159-linux-container-deployment-and-verification.md)。目录和组件边界见 [Rust 内核开发](../rust-kernel-development.md)。

## 契约等价与独立验证

正确性以正式契约、不可变输入和独立预期为准。发现差异时追溯所属模块与证据，禁止复制已知缺陷或削弱断言。

Canonical identifiers, bytes/digests, decimal monetary/quantity values, rounding, event ordering, state transitions, rejections,
UNKNOWN outcomes, evidence relations and restart/replay results require exact equivalence under the same declared semantic inputs.
Artifact identity must identify the actual executable used.
Comparison normalizes only explicitly implementation-specific diagnostic fields; it does not discard causal or authority fields.
Numerical tolerance is allowed only where the existing owning calculation Contract explicitly defines it. No implicit f32/f64
conversion, lossy timestamp, platform-sized integer or unordered iteration may alter canonical results.

Tests must cover successful, denied, incomplete, unavailable, cancelled, failed and UNKNOWN outcomes, plus duplicate/late/ordered
facts, ownership mutations, crashes at durable boundaries, replay and reconciliation. Fault fixtures use deterministic barriers
and controlled inputs. Validate product behavior through the corresponding authorized entry points.

## 依赖与构建

Prefer Rust std and official Rust toolchain facilities, then an already admitted dependency, before introducing a new crate.
Publication on crates.io or ownership of a rust-prefixed organization is not proof of official maintenance. A necessary third-party
crate needs an explicit assessment of maintained releases, responsible maintainers, license, security history, transitive graph,
features/build scripts/native code, Contract fit and replacement cost. Record the rationale at the dependency declaration/design
that owns it; do not create a second approval/status registry. Minimize features and pin the committed lockfile/toolchain.

No crate or numerical/serialization default becomes OnlyAlpha semantics automatically. Upgrade verification includes debug/release
parity, overflow and panic behavior, canonical bytes and exact numeric vectors. Do not use std Hash/DefaultHasher as durable
canonical identity. Do not implement cryptography/TLS from scratch to avoid a maintained necessary dependency. Do not preselect
an async framework, decimal crate or serialization stack before the first consumer's requirements are established.

## 市场与接口

MiniQMT 适配器不在可用范围内。A 股市场插件、独立参考数据与交易语义回归保留各自职责。无法取得绑定工件时明确拒绝，不改绑已封存事实。

## Web 交付的性能验证

Measure the whole Shipping UI path for both warm history and cold/missing history. With existing verified bars, show only the
current exact context's proven history while gaps fill. For new instruments, a bounded recent batch may paint first, followed by
completion of the required window. Partial history has presentation-only identity; it cannot grant complete input readiness,
Research Evidence or realtime handoff. Indicators await their complete admitted inputs. Auth/proof/context failures withdraw
untrusted display; absence is never invented and acquisition is not a manual extra user step.

Report first verified paint, complete 2000-bar readiness and all required indicators separately. The previously agreed warm P95
budgets remain 1s/2s for one-page K-line/three-indicator display and 2s/4s per page for two simultaneous pages. Errors, busy and
unfinished attempts count; partial paint cannot satisfy complete-load budgets. Cold external acquisition/restart baselines and
monitoring overhead are separate; do not invent a guaranteed public-network budget. If the agreed goals prove difficult, return
the measured limiting phases and options to the owner instead of silently relaxing them. Rust correctness is not a latency PASS.

## Engineering references and derived protection

- [Rust std Hash portability](https://doc.rust-lang.org/std/hash/trait.Hash.html#portability): std hashing is not a persistent format;
  require independent canonical-byte and digest vectors, varied field ordering and repeated-process runs.
- [Cargo build profiles](https://doc.rust-lang.org/cargo/reference/profiles.html): build profiles can change overflow/panic behavior;
  test checked arithmetic and error semantics in both debug and release, including boundary values and worker termination.
- [rust-lang/rust issue 150323](https://github.com/rust-lang/rust/issues/150323): discussion of unspecified-precision floating-point
  operations is a reason to make numeric requirements explicit, not evidence that arbitrary tolerances or an entire crate are safe;
  test existing exact Decimal/rounding envelopes and reject unintended binary-float conversions.
- [FP-RUNTIME-001](../engineering/failure_patterns/FP-RUNTIME-001-generation-contamination-and-fallback.md): isolate exact worker
  generations; test missing/corrupt artifacts and simultaneous different generations without ambient/latest fallback.
- [FP-STORAGE-001](../engineering/failure_patterns/FP-STORAGE-001-trading-projection-without-durable-history.md): test crash/replay
  from durable causal facts; a matching final projection alone does not prove recoverability.

References are advisory evidence, not OnlyAlpha Authority or a crate adoption decision.
