# Rust Kernel development

> 目录组织见 [ADR 0149](adr/0149-flat-rust-library-layout.md) 和[仓库架构](repository-product-architecture.md)。原 Python 文件和迁移依赖只用于追溯职责，当前开发与验证入口见[工程指南](../AGENTS.md)。

策略采用 Python／Rust 回调，因子通过已认证算子组成的 DAG 计算。公开接口与冻结边界见[策略契约](strategy.md)。

## Time responsibility map

下表用原 Python 实现说明职责来源。当前代码以 Rust 列及所属契约为准，正确性以独立预期结果为依据。

| Responsibility | Python implementation | Rust implementation |
|---|---|---|
| UTC normalization and absolute instant values | `domain.time`, `core.time` | `domain/src/time.rs` |
| Exact nanoseconds to microsecond datetime | `core.time.only_unix_ns_to_datetime_utc` (default) | `OnlyTimestamp::to_datetime_exact` |
| Explicit lossy datetime projection | `domain.time.OnlyTimestamp.to_datetime`, `core.time` with `allow_truncation=True` | `OnlyTimestamp::to_datetime` |
| Immutable UTC half-open interval and interval algebra | `core.ranges` | `domain/src/ranges.rs` |
| Mutable clock, advancement, Timer scheduling and lifecycle | `core.clock` | `clock/`: independent scheduler, virtual driver and native boundary |

Strict projection rejects any sub-microsecond remainder. Explicit lossy projection floors signed nanoseconds to microseconds,
including before the epoch. Neither silently changes the authoritative nanosecond value. Datetime results cover years 1..9999;
unrepresentable inputs fail. Pure conversion never reads a clock. The shared `instant-conversion-v1.tsv` corpus exercises both
Python conversion policies and Rust against independent boundary expectations. Rust's canonical UTC text parser remains strict;
normalizing external aware datetime input is distinct from accepting noncanonical record text.

Time ranges use UTC microsecond datetime endpoints and require `start < end`. Membership is `[start, end)`, touching ranges do
not overlap, intersection can be empty, and subtraction returns ordered nonempty fragments. Merge sorts input and coalesces
overlapping or touching ranges, including duplicates. Missing ranges subtract merged coverage from the requested interval;
out-of-request coverage cannot extend the result. Operations are immutable and need no market, clock, Runtime, persistence or
provider. `time-ranges-v1.jsonl` uses explicit integer microsecond offsets from the epoch for test transport only; it introduces
no persistent record/schema or serialization compatibility promise. No new official writer or Runtime selection follows.

Core 指整体交易内核。原 Python `onlyalpha.core` 和 Rust 谓词库属于历史布局。纯时间值、区间和日历归 Domain，时钟推进、调度与系统时间边界归 Clock。

The owner-approved [Rust Clock design](clock-rust-design.md) and [implementation plan](superpowers/plans/rust-clock.md)
apply the owning [Clock Contract](clock.md). Building the library does not claim parity or Runtime admission.

## Toolchain and build boundary

开发、编译和单元测试在可用宿主机上原生进行，工具链以 [rust-toolchain.toml](../rust-toolchain.toml) 为准。仓库当前运行 [scripts/unit_tests.py](../scripts/unit_tests.py) 发现的 `crates/` 和 `plugs/` 库模块自测。原应用镜像与容器验证入口已退役。某一平台的结果只证明当次构建与测试，不能作为跨平台、产品集成或性能证据。

## Engineering references and derived protections

- [Official Rust 1.99.1 release](https://blog.rust-lang.org/2026/10/15/Rust-1.99.1/): upstream fixes include an x86-64 FFI Boolean
  return miscompilation and a target linker-symbol regression. Pin the patch release and test both profiles on each certified
  target. Reject assuming native scalar tests certify a future FFI/ABI; none is exposed here.
- [Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html): release defaults differ for overflow checking.
  Keep overflow checking and panic strategy explicit; run the same exact vectors in both profiles, not release-only smoke.
- [Generation contamination](engineering/failure_patterns/FP-RUNTIME-001-generation-contamination-and-fallback.md): record exact
  compiler/source/lock/artifact identity, refuse ambient wrappers and toolchain fallback. Build records never confer Runtime admission.

- [System V ELF header specification](https://gabi.xinuos.com/elf/02-eheader.html): validate the declared ELF64 header envelope
  with standard-library byte/struct operations; do not infer loadability, GNU ABI or compiler provenance from a header.

References are engineering evidence subordinate to OnlyAlpha Contracts. No floating stable channel, third-party compatibility
wrapper, hand-built cryptography, Rust Hash-based persistent identity or per-node RPC is adopted.

## Retained native diagnostic artifacts

The existing immutable Distribution Artifact manifest and Artifact Store also retain a narrowly bounded Linux diagnostic artifact.
Its role must be SUPPORT, distribution name `onlyalpha-kernel`, provenance authority ONLYALPHA_GIT with an exact source revision,
and logical name `onlyalpha_kernel-<normalized-version>-<target>.elf`. Targets are exactly `aarch64-unknown-linux-gnu` and
`x86_64-unknown-linux-gnu`. The logical target is identity metadata; it is not inferred from the current host or substituted.
A native diagnostic cannot declare a tested Core execution fingerprint, Provider, asset or Calculation admission binding.

The retained executable Distribution identity above belongs to historical diagnostic artifacts;
crate/path relocation does not rewrite retained artifact manifests or create a second diagnostic interface. Native build
versions come from the library release authority in the root Cargo manifest, independently of the backend Python resource version.

The existing manifest schema/byte digest remain the identity authorities. `native_target` is derived from the logical name and is
not a second serialized field. Existing wheel manifests, fingerprints and `artifact.whl` store locations are unchanged. Native
bytes use `artifact.elf` in the same content-addressed store; new files are created with non-executable permissions. Put/fetch verify exact
size and SHA-256, then the ELF64 little-endian header envelope: version 1, executable/shared-object type, target machine and
64-byte header. This is format/declared-architecture validation, not an ELF loader, GNU ABI/dependency proof, signature,
trust decision, executable behavior verification or Rust compiler provenance certification. Malformed bytes fail even when their
declared digest matches. Missing/corrupt exact artifacts fail without a locator/latest/old-format fallback.

Both new and historical Python Generation construction reject a native diagnostic before venv/pip/process execution. Historical
preflight failure preserves a pre-existing environment; cleanup applies only after the current invocation atomically creates
its own environment directory. A competing directory creation fails without deleting the other invocation's files. Retention does not admit a native Kernel, activate a Generation, bind work, publish equivalence Evidence or
create a second official writer. Existing generation/work-binding authorities remain unchanged. [历史比较契约](predicate-comparison.md) 记录当时如何核验工件、输入、Generation 和作业归属。File retention alone is not Python/Rust equivalence, compiler provenance or performance evidence.

This is an additive development-period manifest domain extension. Older readers refuse the new native logical name; no historical
wheel is rewritten, no schema fallback is added, and no deployment of mixed readers is certified by these storage tests.

## Kernel source organization

Each Kernel library is a direct member of the root Cargo workspace. See the [full source map](repository-product-architecture.md).

```text
crates/
├── domain/  # package onlyalpha-domain: canonical Domain types and pure operations
├── clock/   # package onlyalpha-clock: mutable Clock/Timer mechanics
└── event/   # package onlyalpha-event: immutable envelopes and serial observation
```

Each member owns its `Cargo.toml`, `src/lib.rs` and tests. Thus `src/onlyalpha/domain/identifiers.py` corresponds to
`crates/domain/src/identifiers.rs`. The crate boundary retains independent builds and dependency enforcement.
The allowed dependency direction is Core → Domain, never Domain → Core, Runtime, Application or concrete plugins.

Domain 职责在 `crates/domain/` 内组织。仓内依赖边和路径声明按 [工程指南](../AGENTS.md#2-架构边界与工程目录)核对。

Rust Instrument uses composition: `OnlyInstrumentSpecification` holds common immutable fields, while
`OnlyInstrumentKind` retains each built-in subtype and its exact derivative terms. The enclosing `OnlyInstrument` validates
both together and keeps Python's flat, schema-versioned `model_type` record. This does not require reproducing Python
inheritance. `OnlyInstrumentCatalog<I>` admits an explicit concrete extension reader through `OnlyInstrumentModel`; unknown
tags fail closed and cannot be dynamically guessed or replaced by base fields. These types remain pure definitions and
queries, not Runtime activation or a second source of instrument authority.

## Domain numerical and record dependencies

The Domain library uses the following pinned community-maintained dependencies for its financial-value, record and time readers:

- `bigdecimal = 0.4.11` (Andrew Kubera, MIT/Apache-2.0): arbitrary integral magnitude and exact finite operations. Its ordinary
  division, default Context and Display are not the OnlyAlpha numerical or wire Contract. Domain preserves signed zero/scale and
  applies ADR 0140 precision and rounding explicitly. The unconditional `libm` dependency remains even without calling math APIs.
- `num-integer = 0.1.46` (rust-num, MIT/Apache-2.0): directly used gcd and div/rem for reduced rational division. Terminating ratios
  become exact decimals; non-terminating ratios round the integer quotient once to 28 digits/HALF_EVEN, without a rounded inverse.
- `serde_json = 1.0.154` (serde-rs, MIT/Apache-2.0): only `std` and `arbitrary_precision`. Financial fields remain strings;
  machine-width integer probes and floating-point conversion are not validators for arbitrary integer facts. Map keys use the
  default sorted representation. `preserve_order`, `unbounded_depth` and derive features are not admitted.

- `jiff = 0.2.38` (Andrew Gallant, MIT/Unlicense): only `std`; civil Gregorian dates, wall times and checked date arithmetic.
  Its `Timestamp` range excludes part of Python's final supported UTC day, so it does not own absolute time or timezone conversion.
- `tz-rs = 0.7.3` (x-hgg-x, MIT/Apache-2.0): only `alloc`; UTC instants and explicit TZif bytes from the same tzdata 2026.3 /
  IANA 2026c dataset as Python. Zero transitive dependencies, no build script or native code, MSRV 1.85, and `forbid(unsafe_code)`.
  Its exact archive SHA-256 is `4fc6c929ffa10fb34f4a3c7e9a73620a83ef2e85e47f9ec3381b8289e6762f42`.
  `std` remains disabled, excluding system-zone discovery and clock APIs. Gap `Skipped` results are rejected; normal fold
  candidates require explicit disambiguation. The library permits year zero and leap seconds, which Domain rejects.
  TZif v4 is unsupported; a future dataset containing it must fail admission rather than be rewritten or downgraded.
  This community project's maintenance breadth is smaller than Jiff's; its upstream history, exact source, license and RustSec
  entries require renewed review on upgrade. [Upstream](https://github.com/x-hgg-x/tz-rs),
  [explicit TZif API](https://docs.rs/tz-rs/0.7.3/tz/struct.TimeZone.html#method.from_tz_data).
- `sha2 = 0.11.1` (RustCrypto, MIT/Apache-2.0): no default features; standard SHA-256 for existing canonical fingerprints.
  The historical sha2 0.9.7 AVX2 issue (RUSTSEC-2021-0100) is outside this version's affected range; known-answer tests still apply.

原依赖审查覆盖当时锁定的 40 个节点及其上游归档校验和。当前完整依赖以 [Cargo.lock](../Cargo.lock) 和实际 Cargo 清单为准。版本、来源、校验和、依赖关系或已接受的 feature 变化时需重新审查。

Locked `serde`/`serde_derive`/proc-macro nodes through `cfg(any())` are distinct from the actually compiled target closure.
`bigdecimal`, `num-traits`, `libm`, `serde_core`, `serde_json` and `zmij` have configuration/probe/generated-Rust build scripts.
The inspected packages contain no C/C++ source or precompiled native libraries; this is not a claim that all transitive code is
unsafe-free. MIT is an available license choice for the active closure; locked `unicode-ident` additionally requires Unicode-3.0
notices, which must be retained on distribution. Consult each exact crate's included license files when packaging.

The public RustSec advisory database query found the historical sha2 advisory above, outside the selected version range,
and no matching entries for the other locked package names. This is not an
absence-of-vulnerabilities guarantee; future changes need a fresh query and exact manifest/source review. Upstream references:
[BigDecimal](https://github.com/akubera/bigdecimal-rs), [rust-num](https://github.com/rust-num/num-integer),
[Serde JSON](https://github.com/serde-rs/json), [RustSec](https://github.com/rustsec/advisory-db).

当前在宿主机使用 [Cargo.lock](../Cargo.lock) 和 [Rust 工具链](../rust-toolchain.toml)。原开发镜像和锁文件导出入口已退役。Unicode 15.0.0 字符数据保留于 Domain，按原参考字符域解释。

The 22 additional exact archives for time and digest support were checked against the lockfile. New active dependencies include
Jiff's `jiff-core` and RustCrypto's digest/block-buffer/crypto-common/hybrid-array/typenum chain; Linux ARM additionally uses
`libc` through cpufeatures. libc's build script probes rustc/platform configuration. Inactive defmt, portable-atomic and thiserror
nodes also contain build scripts; locked presence does not imply execution. Optional log/defmt, non-pointer-atomic target helpers
and jiff-static/proc-macro dependencies remain part of Cargo's legitimate complete lock graph. Keep all applicable license notices.
Rust keeps upstream timezone resources owned by their consuming source under
`crates/domain/src/resources/tzdata/2026.3/`, including their licenses and `dataset.json` checksums.
The resources remain inside the Domain crate so its isolated build includes the complete input closure.
时区资源的上游版本和校验和记录在 [dataset.json](../crates/domain/src/resources/tzdata/2026.3/dataset.json)。Rust 使用这些固定规则进行换算。

时区资源版本不可变。升级时核对上游来源，成套更新 Rust 资源、清单、索引与数据集身份，保留许可文件并核对相关 Rust 单测。当前仓库没有原 Python 生成和交叉校验入口。历史工件身份和升级约束继续遵循 ADR 0140。

## Clock build and dependency boundary

`crates/clock/` owns package `onlyalpha-clock`. Its local dependency is Domain. Its only direct registry dependency
is `num-bigint = 0.4.8` (`default-features = false`, `std`), already present in the reviewed Domain registry closure. This direct
edge introduces no new registry package/checksum, scheduler library or async runtime. Native synchronization/time/thread facilities
use Rust std; the fixed toolchain and existing registry-closure digest remain authoritative build inputs.

Clock 的依赖以[实际清单](../crates/clock/Cargo.toml)为准。当前仓库单测脚本核对工作区依赖并运行 Clock 的库单元测试。


## Event responsibility and isolation map

`event/model.py` and its record conversion correspond to Rust Event `model.rs` / `record.rs`; Python `bus.py` corresponds to
Rust `bus.rs`, with capability and bounded-diagnostic responsibilities separated into `capabilities.rs` / `diagnostics.rs`.
Python marker subclasses add no independent semantics; Rust retains their stable event-type values without duplicating empty
classes. `event/ports.py` corresponds to interface-only `ports.rs`; actual Runtime Router/Gate/Outbox owners are unchanged.

Event depends on Domain and the shared JSON library. The owner is intentionally non-Send; immutable Event values can traverse owning ingress
boundaries. There is no event worker, hidden time/random input, Clock/Predicate edge or new deployment boundary.
Event 的依赖及当前测试入口分别见 [Cargo 清单](../crates/event/Cargo.toml)和[仓库单测](../scripts/unit_tests.py)。共享参考数据位于 `test-data/event/`。
See the [owning Event Contract](event.md) and [selected design](superpowers/specs/2026-10-18-rust-event-design.md).


## Market Data State responsibility map

The State module lives in `crates/market-data/src/state/`. Python `market_data/cache.py` corresponds
to `state.rs`; immutable snapshot queries and restriction correspond to `snapshot.rs`; strict current records correspond to
`record.rs`. This is a responsibility map, not a one-file/class translation: Pipeline/Construction/Dispatcher orchestration,
Indicator/Factor state and durable market history retain their owning boundaries. `model.rs` defines only scope/config/errors.

State 属于 [Market Data 库](../crates/market-data/Cargo.toml)。独立参考数据位于 [test-data/market-data-state](../test-data/market-data-state/README.md)。[行情契约](market_data_pipeline.md#rust-state-library-boundary)说明组件记录和历史运行绑定的边界。

## Market Data Construction responsibility map

`crates/market-data-construction/` (`onlyalpha-market-data-construction`) separates model/record, resolution, compiler, executor,
TIME_BAR and manager responsibilities. Python reference locations are `market_data/resolution.py` and
`market_data/aggregation/{compiler,base,time_bar,manager}.py`; this is a responsibility map, not a file/class translation.
Subscriptions' delivery/primary selection, completed-boundary product queries, Pipeline/State/calculation/Runtime integration
remain separate. Rust audits and corrects boundary/identity/recovery defects rather than preserving Python accidents.

Construction 依赖 Domain 和统一 JSON 基础库，具体特性见 [Cargo 清单](../crates/market-data-construction/Cargo.toml)。独立参考数据位于 `test-data/market-data-construction/`。[行情构建契约](market_data_pipeline.md#rust-construction-library-boundary)定义组件记录、错误和恢复语义。

## MarketData business organization and delivery

State and Delivery are modules of `crates/market-data/`. Construction remains independent in
`crates/market-data-construction/` for Strategy and plugin consumers. Source guards enforce lower-layer dependency direction.

Python `market_data/subscriptions.py` and the planning part of `dispatcher.py` correspond to `crates/market-data/src/delivery/`.
Subscription/model and non-Clone owner/record concerns stay internal to the Delivery module; callback execution, calculation
barriers and Pipeline coordination remain separate. Explicit IDs, pure scoped plans, bounded active cursors and atomic
configuration-bound recovery replace implicit UUID generation, unbounded handled-slice history and permissive readers.
Shared common routing vectors use real Python Pipeline/Dispatcher behavior and Rust State/Delivery APIs; they do not certify
whole-module parity, readiness or official Runtime admission. See the [owning Contract](market_data_pipeline.md#rust-delivery-planning-boundary).


## Calculation responsibility map

原 Python `calculation/{definition,graph,compatibility,registry}.py` 用于追溯职责。现行 [Calculation](../crates/calculation/README.md) 依赖统一 JSON 库和 Operators。基础库不反向依赖 Runtime、Market Data 或具体插件。

Rust Definition component schema3 explicitly corrects untagged Decimal/string fingerprint collisions and scale-sensitive Decimal
identity. Tagged normalized sorted-key records are both persistence and hash input; Graph schema1 uses these exact Definition3
identities. Python Definition2 and its official consumers are untouched reference behavior. Rust3 is not an admitted replacement
writer/reader, a history migration, a Runtime Generation or an execution/readiness capability. Do not infer schema2 hash parity,
full Python-module equivalence, product activation or scientific Evidence from these common semantic vectors. Actual promotion
requires the existing exact consumer/history and Runtime admission gates. See the [design](superpowers/specs/2026-10-18-rust-calculation-foundation-design.md).

### Calculation 的作用域与执行游标

`calculation/src/execution.rs` owns exact execution bindings, ordered prepared batches and a cursor committed only by complete
matching receipts. It has no Domain, process, plugin or transport dependency and never infers algorithm readiness. Six exact
fingerprints bind generation, worker artifact, component Definition3, native Definition2, native implementation and input context;
instance scope is explicit. These identity domains remain distinct.

策略状态、谓词、结果和检查点核验由 [Rust 策略库](../crates/strategy/README.md)负责。原 Backend 的 Python 子进程技术探针及 Gateway v1 协议投影已退役，见 [ADR 0153](adr/0153-retire-gateway-v1.md)。当前 CI 运行[仓库 Rust 库单测](../scripts/unit_tests.py)。

### Scoped state and readiness

`crates/calculation/src/state.rs` 保存各实例已提交的执行游标和输出状态，`readiness.rs` 根据调用方指定的精确输入位置判断依赖是否就绪。两者区分当前可用、过期、缺失和不确定状态。原算法客户端的检查点封装和进程续跑属于[历史设计](superpowers/specs/2026-10-18-rust-calculation-state-design.md)。现行边界见[Calculation 状态和就绪检查](indicator_registry.md#rust-scoped-calculation-state-and-readiness-boundary)。

### Composed MarketData preparation

The pipeline in `crates/market-data/` composes State and Delivery and depends on Domain, Calculation, Construction and the shared JSON library.
It owns deterministic preparation ordering and composed component recovery through the supplied calculation port. Explicit `NoCalculations` is a declared program, not automatic fallback. The public Construction/State/Delivery reexports
refer to the same canonical types and do not create wrappers or duplicate records. Source/artifact identity, scoped expectations,
actual pure-consumer receipts and fresh atomic restore are specified in the owning
[Pipeline Contract](market_data_pipeline.md#rust-composed-preparation-boundary). Independent offline builds include only this
admitted semantic closure.

## Strategy decision responsibility map

`crates/strategy` 提供 Python／Rust 作者回调所需的 Rust 类型、冻结定义和工件绑定。Runtime 负责因子推进、只读上下文和目标到意图转换，经济与执行端负责准入、成交及恢复。[策略契约](strategy.md)说明身份和发布边界。

## Order responsibility map

`crates/order/` reuses Domain Request/Fill/Snapshot, owns deterministic component lifecycle, receipt identities,
submission uncertainty and complete fresh restoration. Its source dependencies never point to Strategy, Risk, Position, Account,
Broker or Infrastructure. Owning Contract: [Order](order.md#rust-component-canonical-lifecycle-and-recovery). Actual broker submission,
durable cross-authority transaction and economic projection remain separate; no component outcome confers Runtime admission.

## Position responsibility map

`position/` groups account Position, Cluster Allocation/Unallocated, sell Reservation, explicit settlement/restrictions, Broker comparison and fresh recovery. Its local dependencies are Domain and the shared JSON library. The [owning boundary](position.md#rust-component-ownership-and-recovery-boundary) specifies the component's duties.

## Account responsibility map

`account/` groups cash state, exact order cash Reservations, authoritative fee/Position inputs, settlement facts, valuation/Broker observations and atomic recovery. It depends on Domain, Margin, Position and the shared JSON library. See [Account](account.md#rust-component-ownership-and-recovery-boundary).

## Strategy Ledger responsibility map

`strategy-ledger/` groups fixed capital, Cluster cash/fee entries, order holds, attributed Position inputs, exact linear valuation, immutable equity points and atomic complete replay. Its local dependencies are Domain, Position and the shared JSON library. See [Strategy Ledger](strategy_ledger.md#rust-component-ownership-and-recovery-boundary).

## Risk responsibility map

`crates/risk/` 管理风控模型、决策证据、敞口预留、风控状态及恢复候选。风险预留与资金、仓位使用各自的事实所有者，详见[风控与恢复边界](risk.md#rust-component-ownership-and-recovery-boundary)。

### Execution source navigation

`crates/execution/` owns bounded pure execution planning and ordered commit/recovery coordination using the isolated Order/Position/Account/Strategy Ledger/Risk libraries. Its [owning boundary](execution.md#rust-component-execution-boundary) retains one durable Store authority, exact frozen projections, admission-only resource budgets, mandatory economic evidence and at-least-once Events. Library construction does not activate a Runtime, certify a deployment upgrade or replace R3–R8 admission/history gates.


Execution 通过公开端口依赖 Broker，工作区依赖以 [Execution 清单](../crates/execution/Cargo.toml)和 [Broker 清单](../crates/broker/Cargo.toml)为准。原 Python 券商对照与独立进程检查属于旧验证环境。当前产品持久化和外部券商装配的边界见[仓库架构](repository-product-architecture.md)。


## Rust Fee component boundary

`crates/fee/` depends on Domain and the shared JSON library. It owns exact scoped rule binding, assessment/estimation, per-component accrual/application, typed queries, external evidence lineage, forward adjustments and Fee risk blockers. Concrete schedules and basis translation remain plugin inputs. The schema1 component IR uses explicit day ordinals, UTC nanosecond instants, exact source snapshots and bounded Decimal inputs. Fixed rules retain their exact binding when current schedules expire; effective families require one matching scoped version. Decimal spelling and registry order do not create new semantic identities.

Execution consumes Fee applications and freezes the Fee checkpoint in Execution metadata schema5 within the existing ordered commit. Its explicit admitted cumulative-target port remains subject to owning Runtime source authentication; an integrity digest does not prove producer authority. Aggregate targets do not manufacture detailed component evidence. Fee adjustment outputs are immutable instructions; they do not themselves write Account/Strategy Ledger state or authorize trading. Official full fee-reconciliation transaction admission remains an R3–R8 Runtime integration gate.

The Python formula/rounding/accrual/reconciliation responsibilities are audited references; concrete factory/provisioning, policy selection, storage and Runtime transaction orchestration keep their existing owners. Split estimates use a conservative full-basis upper bound and reserve gross charges; no rebate offsets funding. Explicit zero rules do not require a meaningless split assumption. These are scoped correctness decisions, not claimed whole Python implementation parity. See the [design](superpowers/specs/2026-10-19-rust-fee-design.md).

## Rust Settlement responsibility and admission boundary

`crates/settlement/` handles cash-security settlement and depends on Domain and the shared JSON library. Execution coordinates settlement transactions with other economic owners. Source Calendar and compiled policy remain explicit plugin or adapter inputs. Six distinct booking/availability/withdrawal/legal dates use the versioned Domain Calendar and exact trading-day advances, with bounded coverage and search. Instruction identity binds owner, economic, policy/calendar and Position/Allocation lifecycle inputs. Direct snapshots never grant authoring authority.

Resource admission reserves worst-case canonical Fill slots before submission from exact Order quantity and Instrument quantum. Existing records plus all remaining quanta cannot increase on a valid positive Fill. Orders are replayed by their immutable admission ordinal, installing preceding frozen instruction histories before later resource admissions. Capacity remains at most 512 instruction slots, with a 32 MiB checkpoint bound; individual inputs, records and receipts are bounded so all six pending transitions retain space. New-risk admission can fail closed without discarding observed in-budget facts or suppressing maturity.

Execution metadata schema5 freezes the Settlement owner in its existing six-group transaction, and `SETTLEMENT_MATURITY` updates exact Position/Allocation buckets, Account receivables and the Ledger's non-economic Allocation version/evidence witness atomically. Ledger refresh cannot alter quantity, identity/cycle, cost or PnL; no version/before-proof guard is relaxed. Supported cash execution requires immediate booking and cash trading availability, with explicit T+N asset availability, cash withdrawal and legal settlement. Other economic shapes are rejected explicitly.

The library represents all six axes, including delayed booking; it completes only when all six flags are effective. Strict ID/venue, duplicate/restore and complete-booking behavior are independently tested corrections/extensions, not asserted whole Python parity. Source digest is integrity rather than authenticated producer authority. Native codecs and comparison identities do not decode official Python history. Formal Runtime admission, durable storage drivers, deployment upgrade/old-history activation, futures daily MTM, LIVE and Shipping UI acceptance remain separate R3-R8 gates.


## Rust Margin responsibility boundary

See [Margin Contract](margin_model.md#rust-margin-responsibility-and-consumer-boundary) for complete reservation/quantity/recovery semantics and real Order/Execution/Account consumption. Construction of the isolated library does not admit an official Runtime or retire Python; R3–R8 remain unchanged.

Account 的 Margin writer 仅接受 `onlyalpha_margin::Effect`，不接受可写 derived before/after。Account 依赖 Margin，后者依赖 Domain 与统一 JSON 基础库。Account journal 保存 producer config/capacity、完整 producer checkpoint before/after digest 和 canonical input，每次消费及 fresh recovery 都由 Margin 重推导并校验完整历史连续性。

## Valuation responsibility map

Valuation lives inside `position/`, the existing canonical quantity/cost owner, rather than a new crate. Its opaque source-derived effect is consumed by Account; Execution binds the current Position checkpoint and complete immutable mark set, then atomically revalues Account and every Cluster Ledger without creating a Fill or cash flow. See [Valuation contract](valuation.md) for exact residuals, version/time/source watermarks, schema2 Account config, schema4 Account checkpoint and schema5 Execution replay, and R3–R8 boundaries.

## Runtime Portfolio Performance responsibility map

Python `account/performance.py` is the classified reference for Account-owned timeline/summary. Rust `account/src/performance.rs` replays the complete owning journal; `execution/src/performance.rs` adds complete Ready source binding. Ledger performance remains with Strategy Ledger. See [the owning Contract](runtime_portfolio_performance.md); no new crate, persistence format or official Runtime admission follows.

### Backtest Result responsibility mapping

[Backtest Result / Final Seal](backtest_result.md) maps Python Result/RunPlan business assembly to a read-only Execution composition adapter. It reuses Account/Ledger owners and Ready-source proofs; it does not introduce a Runtime driver, result writer or Analytics/Artifact dependency.


### Native persistence Infrastructure dependency closure

[Runtime 持久化契约](rust-runtime-persistence.md) 按 [ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md)定义内存中的有限作业会话及持续交易的持久化端口。业务 SQLite 和文件日志已退役，原产品的 Dataset 驱动、编译镜像及验证接线也已退役。

当前 [Rust Runtime](../crates/runtime/README.md) 提供库接口，[BTCUSDT 回测示例](../examples/backtest/README.md)展示用冻结数据和市场工件装配有限回测。现行验证范围见[测试指南](testing.md)。
