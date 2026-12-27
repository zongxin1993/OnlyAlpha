# Rust 内核开发与依赖

目录与职责见 [ADR 0149](adr/0149-flat-rust-library-layout.md) 和[仓库架构](repository-product-architecture.md)。库只能按公开接口依赖其他基础库。插件和产品宿主负责实际装配。

## Time responsibility map

| 职责 | 归属与约束 |
| --- | --- |
| 时间值、区间和交易日历 | [Domain](../crates/domain/README.md) 处理 UTC、精度、时区、时段与日历，转换使用固定时区资源。 |
| 调度与时间推进 | [Clock](clock.md) 负责虚拟与原生时钟、定时器顺序和关闭。 |
| 行情与事件 | [行情构造](market_data_pipeline.md#rust-construction-library-boundary)按给定时段聚合，[状态](market_data_pipeline.md#rust-state-library-boundary)与[交付](market_data_pipeline.md#rust-delivery-planning-boundary)按显式事件时间推进。[Event](event.md) 传播事实。 |
| 运行与恢复 | [Runtime](../crates/runtime/README.md) 驱动事件源和时钟端口，冻结输入、排序和恢复必须可复核。 |

用[独立参考数据](../test-data/README.md)核对时间精度、边界、夏令时和事件顺序。构建工件与回放输入分别证明。

## Toolchain and build boundary

按 [rust-toolchain.toml](../rust-toolchain.toml) 和 [Cargo.lock](../Cargo.lock) 构建。[单元测试入口](../scripts/unit_tests.py)运行 `crates/` 各库及根包单测，[功能测试入口](../scripts/func_tests.py)运行各库集成测试、Rust 文档测试及根包常规功能测试。两者均支持[按包、目标和用例选择](testing.md#库测试)。插件及产品验证按[测试规范](testing.md)选择，库测试不能代替这些证据。

## 依赖补丁复核

核对 [RustSec](https://rustsec.org/advisories/) 的受影响版本和修复区间，再按锁文件、目标和 feature 检查实际依赖链。用 `cargo tree --locked -p onlyalpha -e normal -i <包名>` 核对宿主的普通依赖，插件和 WASM 按实际包、目标分别检查。开发依赖、构建依赖与业务调用路径分别记录。例如 `ctutils` 还经 `digest`、`hmac` 和 `postgres-protocol` 进入 PostgreSQL 客户端，单查插件签名会漏掉这条路径。

审查结论区分锁定版本命中公告、当前构建包含相关功能、产品实际路径可达、已观察到影响四种证据。公告评级沿用上游出处。仅有版本和依赖链时明确写出尚未在产品中复现，不据此声称攻击成功。使用受支持的安全补丁无需等待利用复现。

保留直接依赖的精确版本和既有能力范围，同批更新必要的清单与锁文件。核对新增节点、来源和校验和、许可、工具链、功能开关及受影响的调用方。按[工程指南](../AGENTS.md#31-复用简化和选型)处理新增依赖和权限变更。补丁影响数值、原件、插件或恢复时，复验对应的固定预期、拒绝路径和实际工件。

### 安全补丁与依赖门禁

已获准范围内的修复可单独提交，记录公告或撤回原因、受影响的目标和 feature、锁文件差异及直接调用方的复验结果。若旧版本已撤回且被精确锁定，先改根包及各成员的直接声明，再用 `cargo update -p <包名>` 定向更新。一并核对受约束的传递依赖。补丁引入新的依赖、权限或超出已批准范围时，按工程指南另行确认。升级后重新构建并认证受影响的 WASM，按原始输入独立核对经济预期。

[CI](../.github/workflows/quality.yml) 在独立任务中校验固定版本工具的发布摘要，使用仓内 [deny.toml](../deny.toml) 检查工作区依赖图，包含插件、构建和开发依赖。检查不按平台过滤。公告库和注册表索引需要联网刷新，离线业务回归继续使用自己的入口。已安装 cargo-deny 0.22.3 时可在仓库根目录复核。

```sh
cargo fetch --locked
cargo deny --config deny.toml --workspace --all-features --locked \
  check --warn unmaintained --deny index-failure --deny index-cache-load-failure \
  advisories licenses sources
```

- RustSec 漏洞与 `unsound` 公告、已撤回版本、索引读取失败、未知注册表和未批准的 Git 来源均阻断。停止维护的公告保留警告与依赖链，跟踪上游替换进度。审计工具检查解析出的依赖图，按前文四种证据判断产品影响。
- 外部依赖按 SPDX 表达式检查。双许可按可选条款核对，组合许可须满足全部必需条款。`MIT-0` 和 `Apache-2.0 WITH LLVM-exception` 分别显式列入允许范围。仅跳过不发布的工作区成员自身，仍检查它们引入的外部包。新增许可须先确认分发义务。发布时仍需按实际交付物核对许可证文本、版权声明及适用的 NOTICE。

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

## Kernel source organization

库的公开模块、依赖和生命周期以各库中文 README 和公开入口为准。目录和单元测试布局见[工程指南](../AGENTS.md#2-架构边界与工程目录)。

Rust Instrument uses composition: `OnlyInstrumentSpecification` holds common immutable fields, while
`OnlyInstrumentKind` retains each built-in subtype and its exact derivative terms. The enclosing `OnlyInstrument` validates
both together in a versioned `model_type` record. `OnlyInstrumentCatalog<I>` admits an explicit concrete extension reader through `OnlyInstrumentModel`. Unknown
tags fail closed and cannot be dynamically guessed or replaced by base fields. These types remain pure definitions and
queries, not Runtime activation or a second source of instrument authority.

## Domain numerical and record dependencies

The Domain library uses the following pinned community-maintained dependencies for its financial-value, record and time readers:

- `bigdecimal = 0.4.11` (Andrew Kubera, MIT/Apache-2.0): arbitrary integral magnitude and exact finite operations. Its ordinary
  division, default Context and Display are not the OnlyAlpha numerical or wire Contract. Domain preserves signed zero/scale and
  applies ADR 0140 precision and rounding explicitly. The unconditional `libm` dependency remains even without calling math APIs.
- `num-integer = 0.1.46` (rust-num, MIT/Apache-2.0): directly used gcd and div/rem for reduced rational division. Terminating ratios
  become exact decimals; non-terminating ratios round the integer quotient once to 28 digits/HALF_EVEN, without a rounded inverse.
- `serde_json = 1.0.157` (serde-rs, MIT/Apache-2.0) uses `std` and `arbitrary_precision`. Financial fields remain strings.
  Machine-width integer probes and floating-point conversion are not validators for arbitrary integer facts. Map keys use the
  default sorted representation. `preserve_order`, `unbounded_depth` and derive features are not admitted.

- `jiff = 0.2.38` (Andrew Gallant, MIT/Unlicense): only `std`; civil Gregorian dates, wall times and checked date arithmetic.
  Its `Timestamp` range does not cover the full Domain UTC range, so it does not own absolute time or timezone conversion.
- `tz-rs = 0.7.3` (x-hgg-x, MIT/Apache-2.0): only `alloc`; UTC instants and explicit TZif bytes from the same tzdata 2026.3 /
  IANA 2026c dataset. Zero transitive dependencies, no build script or native code, MSRV 1.85, and `forbid(unsafe_code)`.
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

当前在宿主机使用 [Cargo.lock](../Cargo.lock) 和 [Rust 工具链](../rust-toolchain.toml)。Unicode 15.0.0 字符数据保留于 Domain，按原参考字符域解释。

Rust keeps upstream timezone resources owned by their consuming source under
`crates/domain/src/resources/tzdata/2026.3/`, including their licenses and `dataset.json` checksums.
The resources remain inside the Domain crate so its isolated build includes the complete input closure.
时区资源的上游版本和校验和记录在 [dataset.json](../crates/domain/src/resources/tzdata/2026.3/dataset.json)。Rust 使用这些固定规则进行换算。

时区资源版本不可变。升级时核对上游来源，成套更新 Rust 资源、清单、索引与数据集身份，保留许可文件并核对相关 Rust 单测。历史工件身份和升级约束继续遵循 ADR 0140。

## 组件装配与事实归属

| 执行阶段 | 公开契约 |
| --- | --- |
| 行情准备 | [来源与标准化](market_data_source.md)、[流水线与准备回执](market_data_pipeline.md#rust-composed-preparation-boundary) |
| 因子与策略 | [声明式因子](factor.md)、[就绪检查](indicator_registry.md)、[策略回调](strategy.md) |
| 下单与风控 | [订单生命周期](order.md#rust-component-canonical-lifecycle-and-recovery)、[风险预留](risk.md#rust-component-ownership-and-recovery-boundary)、[券商端口](../crates/broker/README.md) |
| 经济状态 | [执行](execution.md)、[仓位](position.md)、[账户](account.md)、[策略账本](strategy_ledger.md)、[费用](fee.md)、[结算](settlement_model.md)、[保证金](margin_model.md) |
| 结果与核对 | [估值](valuation.md)、[账本对账](runtime_ledger_reconciliation.md)、[组合绩效](runtime_portfolio_performance.md)、[回测结果](backtest_result.md) |

以各组件的公开契约和独立预期核对输入、身份、顺序、输出与失败后的状态。单库恢复无法证明跨组件事务、运行代际、正式授权或进程恢复。
