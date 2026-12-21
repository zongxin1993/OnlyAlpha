# ADR 0117: Immutable Distribution Runtime Generation and New-Work Activation

> Component-placement supersession: [ADR 0142](0142-library-product-boundaries-and-independent-releases.md) places the Generation manager in backend modules and the minimal Python base environment in backend release artifacts. The existing sole ledger/binding Authority, exact artifacts, activation/draining and historical-resolution rules below remain unchanged. The old package path is not the final layout.

- Status: Accepted
- Date: 2026-09-05
- Decision maker: repository owner through the B2.4 implementation authorization
- Related: ADR 0064, 0069, 0097, 0111, 0112, 0115, 0116

> Compatibility note: ADR 0129 makes database Revision the intended Private L3/L4 authoring Authority. This ADR remains the exact
> executable materialization and Runtime Generation contract after an admitted Revision is converted into runtime artifacts; it does
> not make Git, a wheel or a package the required production authoring Authority.

## Context

ADR 0115 freezes private source, semantic, implementation, Provider, distribution, Catalog and StrategyRevision identities. ADR
0116 binds controlled authoring Research to one exact process composition. Production release bytes, executable process
generations and the durable selection used by new formal work remain unspecified. An installed package, mutable path or in-process
Catalog pointer cannot prove which exact bytes execute, cannot survive restart as activation Authority, and cannot resolve the
implementation fingerprints of a historical StrategyRevision without a forbidden latest-version fallback.

## Decision

OnlyAlpha defines a locator-independent immutable Distribution Artifact manifest. Artifact byte identity is its SHA-256 and size;
the manifest additionally binds exact distribution identity, source repository/revision, Provider identity/version/content,
admitted asset inventory, Calculation implementation fingerprints and the exact tested Core execution identity. Storage paths,
registry URLs and credentials are operational locators and never identity. A content-addressed Artifact Store implements put-once
and exact fetch/verification; same declared artifact identity with different bytes or manifest fails closed.

OnlyAlpha also defines one immutable Runtime Generation manifest. It binds the exact Core execution artifact identity, complete
artifact set, exact Provider identities and contents, Catalog generation fingerprint and exact Calculation implementation
fingerprints. Its fingerprint excludes host, PID, process start time, environment/cache path, container ID, registry URL, clock
and random identifiers. A candidate is built in a clean isolated environment, from exact verified artifacts, and becomes READY
only after installed entry-point discovery recomputes and matches its Provider, Catalog and implementation closure.

The independently buildable `packages/onlyalpha-runtime-generation-manager/` component owns artifact transport, isolated
construction and the durable operational generation ledger. Core owns only the stable market-agnostic DTOs and validation
semantics. Core does not install packages, create environments, scan private paths, know Gitea or activate a deployment.

The generation ledger is append-only and hash chained. Its deterministic projection is the sole Authority for READY state,
`ACTIVE_FOR_NEW_WORK`, DRAINING/RETIRED state and immutable work bindings. Activation is an expected-current compare-and-set under
one durable commit boundary. A validation failure or crash before commit leaves the old pointer unchanged; restart after commit
replays the committed activation. Retrying the exact committed transition is idempotent. Competing transitions from the same
expected current generation yield one winner and one `GENERATION_ACTIVATION_CONFLICT`.

New formal work reads the active pointer exactly once and records an immutable `work_id -> runtime_generation_fingerprint`
binding. Later activation or rollback affects new work only. An old generation drains while bound work remains; process stop and
artifact retirement/deletion are separate. Rollback is another guarded new-work activation and never rebinds existing work.

Historical resolution matches every Research and TRADING implementation fingerprint in the verified StrategyRevision against
immutable Runtime Generation manifests. It never selects by semantic version, package version, availability order or latest. A
missing exact closure fails as `HISTORICAL_IMPLEMENTATION_UNAVAILABLE`; an ambiguous closure must be disambiguated by an explicit
exact generation identity rather than guessed.

The identity and Authority boundaries are permanent:

```text
CatalogGeneration != RuntimeGeneration
StrategyRevision != RuntimeGeneration
Artifact identity != artifact locator
active Run binding != current active generation pointer
Git admitted source != released artifact != deployment activation
```

Agent may author, research, inspect Evidence and prepare release metadata. Artifact publication and Runtime Generation activation
remain explicitly authorized release/operator actions; neither grants Agent or deployment infrastructure LIVE trading Authority.

## Consequences

Exact executable bytes can be validated, activated, rolled back and reconstructed without mutating Strategy identity or active
work. Immutable manifests provide a rebuildable implementation-to-generation index rather than a second semantic Authority.
Artifacts needed by historical Evidence or StrategyRevision remain retrievable even after their process generation drains.

Public L3/L4 examples and private repositories consume the same artifact and generation contracts. A private-only installation,
Catalog or runtime path is forbidden. Runtime construction costs an isolated environment/process per candidate, which is accepted
to preserve exactness and fail-closed behavior.

## Rejected alternatives

- Package `latest`, newest mtime, highest version or ambient installed packages as execution selection.
- Extending StrategyRevision with wheel, process, host, registry or environment details.
- Replacing CatalogGeneration with RuntimeGeneration or maintaining a second Provider registry.
- Mutable status files/databases that are not derived from durable generation facts.
- In-place `sys.path` mutation, directory watching, `importlib.reload` or active Run rebinding.
- Blindly choosing one of multiple historical generations with an incomplete exact binding.

## Native Research input runtime composition

The native backend may be retained as a `RESEARCH_RUNTIME` artifact in the same immutable artifact
set, independently of `BACKTEST_RUNTIME`. At most one of each role belongs to a Generation. This is
an auxiliary backend artifact with the backend's version, not another package or release line.
Its native logical name is `onlyalpha_backend-<version>-<target>.elf`, distribution `onlyalpha-backend`,
OnlyAlpha Git provenance, and mandatory `tested_core_execution_fingerprint` equal to this exact
Generation's Core identity. It is not installed as a Python wheel. The existing clean builder checks
its actual `--describe-research-runtime` response against protocol `onlyalpha.research.executor/1`,
actual artifact SHA, declared target and version before retaining it as an executable runtime.

Native input admission re-verifies the selected runtime's physical bytes and its original manifest
relation. Its managed algorithm process verifies that every used pure SDK semantic resource matches
that selected Core wheel's actual bytes, without importing Core business modules. The minimal SDK
package bootstrap remains separately pinned in its installation artifact; bootstrap differences do
not assert whole-Core execution equivalence. The precise supported contract is native Factor
Definition/source/input preparation with the declared algorithm ABI and ADR 0147 statistics, not
Python Trading Kernel equivalence or an unrestricted executor capability.

READY and matching package versions alone are insufficient. Missing runtime/Core resources,
substituted native bytes, different tested Core or unavailable original resources refuse admission.
This composition does not grant Human Research permission, create a Run, activate a Generation,
certify scientific quality, or authorize publication/SIM/LIVE. Actual Run execution still binds this
same selected artifact and must preserve the existing Command, lease, cancellation and recovery gates.

## Native backend Calculation capability binding

Distribution Artifact Manifest2 adds the `BACKEND_RUNTIME` role for the single native
`OnlyAlpha` executable. It retains Manifest1's source, byte, distribution and tested-Core bindings,
and adds the strict `execution_capabilities` array of exact `kind` and versioned `contract` pairs.
Calculation implementations use the existing complete ImplementationManifest1 and Artifact summary
format. A Calculation capability is not an execution, work-admission or publication grant.

Each native Predicate implementation binds its actual logical Rust entrypoint and the SHA-256 of
the complete linked backend executable as an implementation resource. Parameters and input edges remain
in the Calculation Definition. Rebuilding the backend may conservatively change implementation
identity even when a Calculation's semantic identity is unchanged. A metadata or source digest
cannot substitute for this actual executable resource.

One artifact SHA continues to have one immutable manifest. When the same backend image supports
more than one execution capability, those capabilities belong to that one `BACKEND_RUNTIME`
manifest; the bytes must not be republished under a second runtime role or as a synthetic wheel.
Each requested execution capability must resolve to exactly one artifact in the exact work-bound
Generation. An advertised capability must be actually implemented by that image. TRADING
Calculation registrations do not themselves imply a Backtest execution capability.

The backend's versioned native descriptor derives from the verified executable backing the running process
and the finite adapters compiled into that image. The existing Research descriptor retains its
four-field wire. Native admission verifies the selected sealed release, stored Artifact2,
complete native implementation summaries and actual loaded-image SHA/target/version before
consuming native capabilities. New Generation preparation retains that actual observation in
Installed Research Environment V2 proof and checks its complete artifact/private-Factor
implementation closure. The unchanged RuntimeGeneration1 wire binds these new exact values.

Manifest1 and its existing `RESEARCH_RUNTIME` and `BACKTEST_RUNTIME` facts retain their original
semantics and bytes; they are not translated or amended into native Calculation grants.
Historical reads remain distinct from current executable admission. Missing exact Artifact2
capability or a different running image refuses native admission, without current/latest
substitution. Existing installed SDK resource checks remain necessary for the Python mathematical
nodes and grant no native Kernel equivalence. Complete graph execution and equivalence evidence,
Research permission, Run ownership, Freeze, Qualification and Promotion retain their own gates.

## Native Rust Research input admission

当前纯 Rust Backend 使用 Manifest2 的单一 `BACKEND_RUNTIME` 本机可执行映像。3.2 注册
`onlyalpha.research.input-admission/1`，覆盖实际具备的输入准备和受理能力。作业执行按下文独立核验。

原 CoreExecution1 的 distribution、version 和 artifact SHA 指向同一本机 Rust Backend 工件。
Artifact2 的 `tested_core_execution_fingerprint` 必须等于该 CoreExecution1 的规范摘要。
`ONLYALPHA_NATIVE_RUST_TESTED_CORE_V1` 保留源码及依赖闭包、锁文件、工具链、构建配置、Catalog、
算子与数值语义和实际运行的数值探针。安装证据
`ONLYALPHA_INSTALLED_NATIVE_RUST_RESEARCH_ENVIRONMENT_V1` 绑定这个闭包、实际加载映像、
Artifact2、原 RuntimeGeneration1 及原验证记录。构建来源从冻结快照及元数据重算，以当前目标的进程身份与只读实物互证，
并以实际发行清单核对。原单一生命周期账本持有激活和工作绑定。

### 本机构建与实际加载证明

按 [ADR 0159](0159-linux-container-deployment-and-verification.md)，一期 Linux 新工作只接受当前批次重新核实的 `ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V2`（版本 2）和 `aarch64-unknown-linux-musl` 静态 ELF。原 Mac V3 工具清单与代码签名不用于 Linux 新工作。保留原工作、回执、失败与未决原件，限按原身份、原平台和原授权查证。禁止通过更换交接、重新签发或复用同格式旧件取得新权限。

[构建闭包](../../src/runtime_generation/build_evidence.rs)保留 `repository`、`source_snapshot`、`source_revision`、`cargo_lock`、`cargo_target_graph`、`rustc_metadata`、`target`、`toolchain`、`cargo_arguments`、`post_link` 和固定构建镜像 `image`。诊断时仅另加下述 `diagnostic_scope`。交接内目标工件的 `image`、构建镜像和运行镜像各自独立核对。现货发布清单仍为 V3。

正式部署由核准方从可信来源独立复算平台清单、配置与层、实际工具及版本原文、sysroot、依赖图、链接、剥离、WASM 工具、包装器、配置及外部输入。构建和部署各自对照批准值与实际执行路径，证明使用期间不可替换。业务只读重开原件，核对批准绑定、安装和实际加载。若任何外部输入无法唯一关联到受保护的批准记录，禁止取得新工作。仅有镜像摘要、同机重复计算或自报清单不够。

按 [ADR 0159 决策 2](0159-linux-container-deployment-and-verification.md#决策)，本机隔离测试使用受信开发准备流程自动核对来源、实际 A/B、两件 WASM 与冻结规则，固定当批每个用途的 `handoff-A.json`、`handoff-A.closure` 和 B 对应原件。两种环境都只读装配到 `/run/onlyalpha-approved`，实际业务与用例均不得写入、追加或自行生成原件。当前开发者可以准备测试原件，不能以此证明独立的发行来源或取得签发权。

默认和诊断 A 均保留符号，B 使用 `strip--strip-all`。复核 [ELF 实物](../../src/runtime_generation/native.rs)、后处理、进程原句柄、实际加载对象、父子关系和原管道。逐次绑定到实际进程、二进制、双探针与原工作，按[角色约束](../deployment.md#本机角色与工件交接)独立复核。各执行环境分别核对设备号、文件号及进程身份，跨边界用已核实的批次和实物摘要关联。缺工具基线、实际身份或隔离证明即禁止新工作。

正式宿主启动后先验工件。每次新受理消费 capability 前在该宿主内复核实际映像、原
`NEW_WORK`、因子 Authoring Generation 与 READY 关系。生命周期锁保留至原受理提交的确定边界。
已受理的原回执可由独立观察凭原授权和原关系查回。旧 Manifest1 的原格式和历史身份继续按其原契约解释。

### 有限作业执行能力与原工作绑定

一个原生 Generation 只选择一份 `BACKEND_RUNTIME` Artifact2。下列三项按表中顺序登记。
执行入口缺失时省略相应能力。已提供的探针失败时拒绝安装，禁止换用其他映像的证据。

| kind | contract | 适用范围 |
| --- | --- | --- |
| RESEARCH | `onlyalpha.research.input-admission/1` | 研究输入准备与受理 |
| RESEARCH | `onlyalpha.research.time-series-execution/1` | 纯因子时序研究执行 |
| BACKTEST | `onlyalpha.backtest.spot-next-open-execution/2` | BTCUSDT 现货下一开盘回测执行，配置 5、账户检查点 6 |

实际执行适配器用固定输入核对数值和错误拒绝行为。存在执行能力时，
`ONLYALPHA_NATIVE_RUST_WORKER_PROBE_V1` 保留原输入探针和每一对执行能力及其证据，
由原 Catalog 与 Tested Core 同时绑定。加载映像的描述、Artifact2、安装证明和 Generation
必须指向同一组证据。缺项、重复、错种类、错版本或多工件解析均不得取得相应执行权。
3.2 的原输入探针仍按原格式查询。历史观察只复核原件，不运行当前探针补齐历史能力。
发布清单、市场规则和算子认证各自只证明其原有用途。

现货能力 `/2` 只接受 `ONLYALPHA_SPOT_EXECUTION_PROBE_V2`。探针用实际市场组件、
模拟时钟和六根行情完成回放，再由独立实例复核完整正文。执行绑定、实际装配和结果作用域中的
配置必须一致，配置版本为 5，`admission_limits` 为版本 1 的 `NO_CUMULATIVE_LIMIT`，
配置指定和正文实存的账户检查点版本均为 6。探针记录实读的 `execution_config_version`、
`account_checkpoint_version` 和 `final_quantity`。第 4 根买入、第 6 根卖出，成交两次，
总费用 `0.00200000`，期末现金 `9999.99760000`，持仓已平且数量为 `0`。
同时核对组件长度与摘要、完成正文摘要，并拒绝修改现金或重封错误的市场绑定。

按 [Backend 3.3 §24.12](../superpowers/plans/2026-12-12-backend-stage-3-3-worker-linux.md#2412-现货重新认证与旧接口清退)，
开发期撤销旧现货执行声明及其探针的只读兼容。即使目录和测试证据一致，
只要出现退役声明、退役探针、旧组件、混合版本、重复声明或未知版本，整组拒绝。
查证当前契约的原凭证须从原
Generation、Artifact2、Catalog、Tested Core、安装与构建记录、留存 ELF 和原授权重建关系。
当前映像不得代旧工作计算或补签。新映像必须重新取得自身的安装证明和签发记录。
新进程仅使用 `ONLYALPHA_SPOT_PIPE_V2`，分别核验准备验证和回测执行的用途、
原请求及绑定、验证代次或 Attempt，拒绝协议降级。

同一生命周期账本按 Run ID 标识工作，以 `research` 或 `backtest` 记录类别。
绑定时核实原主体、类别和精确 Generation，首次绑定要求当前激活。跨介质提交中断时，
同一身份可复用未释放的原绑定。激活其他 Generation 后，原工作可继续在原 DRAINING 映像执行。
只有仍持有原授权的原映像可以处理该工作，切换不转移已预约的 READY 和已受理 Run。
原件缺失、映像不符或原授权已失效时，认领前即拒绝，不消耗 Attempt。原回执与取消沿用原授权。
业务持久事实证明已收尾且没有持有者时才允许释放。释放保留原事件和回执，永久结束该工作的执行资格。
数据库空读、未确认提交、进程退出均不能单独授权释放。

先取得适用的数据库锁，再取得生命周期锁。认领前在控制事务外重放账本并实读安装、构建与映像
原件，保存已查验的文件句柄。事务内核对锁定的工作身份，非阻塞取得共享生命周期锁，
复核原文件路径、身份和修改状态，持有到提交结果确定或会话撤销。账本即使仅因其他工作更新，
也须在事务外重新查验。旧观察不能用于认领或消耗尝试次数。监督端按自己持有的子进程句柄
核对实际加载的映像 和握手描述，交接候选时须重新核实原工作及执行资格。
子进程消息和描述中的能力声明本身均不授予派发或发布权限。

### 隔离诊断映像

Linux Worker 的[故障专项](../testing.md#本机故障专项)在原构建和授权链上进一步限定可处理的工作。
根包仅在经验证的 Linux 目标上允许以下两个互斥特性，默认均关闭。正式构建和 `storage` 均不启用。

| 用途 | 唯一根特性 | 预分配工作和故障 |
| --- | --- | --- |
| `launch` | `worker-launch-diagnostic` | RESEARCH 按 D、A、B、C 排列。只有作业 B 为 `ENOTDIR_FIRST_SLOT_1`，其余为 `NORMAL` |
| `completion` | `worker-completion-diagnostic` | BACKTEST 按 `limit`、`mismatch` 排列，均为 `COMPLETION_BYTES_65536`。仅此特性启用 Runtime 的 `completion-diagnostic` |

沿用冻结源码、锁文件和固定 Linux 工具基线。每个用途分别执行 `cargo rustc --locked --offline --target aarch64-unknown-linux-musl --release -p onlyalpha --features <单一根特性> --bin OnlyAlpha -- -C strip=none`。
在只读冻结源码根目录以 `cargo tree --locked --offline --target aarch64-unknown-linux-musl -p onlyalpha --features <单一根特性> --prefix none --edges normal,build --format '{p}|{f}'` 保存依赖和特性原文。
以批准的 Rust 1.99.1 Linux 工具基线逐字节核对 `rustc -vV`。禁止采用构建方自报数值替代该基线。

[作用域](../../src/runtime_generation/diagnostic.rs)在编译时由 `ONLYALPHA_NATIVE_BUILD_DIAGNOSTIC_SCOPE` 固化。仅诊断闭包在原 11 个字段之外增加 `diagnostic_scope`，首个 `=` 后是同一份单行、键有序的紧凑 JSON 原文。字段仅为 `version`（1）、`feature`、`allocation`（批号）、`purpose`、`semantic_store_id`、`actor`、`kind`、`jobs`。每项工作只含 `role`、`preparation_command_id`、`command_id`、`action`。使用已核实空间和主体，逐笔预分配互异的新 UUID，按原算法从命令派生 Run。缺项、额外字段、重复、错序和不规范编码均拒绝。

A 采用 `post_link=none`，`build_profile` 为 `diag-<用途>-v1-<作用域原文 SHA-256>-strip-none`。B 使用该平台登记的剥符号操作，后缀为 `strip-symbols`。同组两份闭包仅 `post_link` 不同。构建交接 V2 各自绑定整份闭包摘要。[构建证据](../../src/runtime_generation/build_evidence.rs)、[本机加载](../../src/runtime_generation/native.rs)与宿主分别核对源码、命令、依赖图、工具链、编译绑定、后处理和实际映像。默认映像沿用两个 `release` profile，拒绝诊断闭包和诊断执行。各组须经原部署主体重验双映像、探针、安装、激活及回执，现货另行签发 V3。

仅 A 映像办理本组业务。B 映像用于安装核验和错配对照。准备和受理前逐笔核对配对、主体、工作类别、命令、预约和 READY。认领前、持锁后、派发与交接复核原工作及 Generation，按原 Attempt、编号和 fence 约束执行。发现陌生待办即停止写入。只有作业 B 首次在槽 1 创建执行进程时以 `/dev/null` 作为工作目录，保留真实 `spawn` 结果。完成预算仅约束指定执行正文的收发和复核。安装探针、准备验证、来源核验、取消与恢复保持原行为，运行时消息不能启用诊断或改变预算。

### 本地 Backtest 准备发布清单

部署签发者通过 `OnlyAlpha runtime-generation issue-backtest-release <Generation>` 为
`BTC_SPOT_NEXT_OPEN_BACKTEST_V1` 签发 `ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3`（`schema_version=3`）。
新签发要求实际加载的已安装映像具备[现货下一开盘执行能力 `/2`](#有限作业执行能力与原工作绑定)。
清单 V3 只绑定原件，不能从清单版本推断执行能力。语义库、用途 `BACKTEST_PREPARATION`、profile、Artifact2、
加载映像 的摘要及大小、目标及版本、Generation、原安装证明和原验证证据共同进入清单。
`market_rule` 另绑定实际规则组件 ID、版本、完全限定 WIT world、工件摘要、规范配置与摘要、
规则原件摘要，以及组件从这些原件返回的规则版本、市场、标的、周期、适用区间和模拟口径。
同一 Generation 可签出多份清单。准备请求通过 `release_manifest_fingerprint` 选择其中之一。

选择文件 位于受控部署根目录的 `backtest-market-rule.json` 限 16 KiB。
字段为 `schema_version`（2）、`semantic_store_id`、`profile`、`plugin_id`、
`plugin_version`、`world`、`artifact_sha256`、`configuration`、`snapshot_sha256`、
`execution_market` 和 `simulation`。多余字段、缺项或非规范值均拒绝。
部署方提供两个 `market-rule-inputs/<工件摘要>.wasm` 和一个 `market-rule-inputs/<快照摘要>.json`。
选择文件和原件使用只读模式 0400，部署根目录使用 0700。每个组件至多 16 MiB，
快照至多 128 KiB，规范验柱配置至多 4096 字节。签发者核对工件实长、SHA-256、
零导入、WIT 类型以及各自的实际 metadata。两个组件同属 `onlyalpha-market-crypto`，插件版本一致。

| 选择字段 | 原件及核验要求 |
| --- | --- |
| 顶层规则字段 | 验柱 world 为 `onlyalpha:provider/market-history-provider@1.0.0`。以 `configuration` 原配置和共同快照绑定验柱组件。规则须覆盖 `BTCUSDT.BINANCE` 一分钟现货，日历为 `UTC_CONTINUOUS`。将返回的 profile 与配置互验。 |
| `execution_market` | 交易 world 为 `onlyalpha:provider/market-provider@1.0.0`。字段为 `plugin_id`、`plugin_version`、`implementation`（`rust-component`）、`products`（依次为 `CRYPTO_SPOT`、`CRYPTO_USDM`、`BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN`）、`selected_product`（仅最后一项）、`world`、`artifact_sha256`、`host_runtime_version`（`onlyalpha-wasm-host/3.0.0`）、`component_handles`（16）和 `budget`。产品列表中的永续声明不授予永续执行权。 |
| `execution_market.budget` | 按 [ResourceBudget](../../crates/wasm-host/src/config.rs) 写全 11 项并通过宿主限额验证。每次调用燃料 50,000,000，其余取本版默认值。验柱组件独立使用原预算。 |
| `simulation` | 按[手工回测准备契约](../manual-backtest-strategy-validation.md#回测行情与市场规则绑定)冻结现金、空仓、开盘倍率及报价币费率。 |

两个组件消费逐字节相同的单标的 `exchangeInfo`。来源固定为 `exchangeInfo#<原件 SHA-256>`。
以唯一的 `configuration.captured_at_ns` 无损转换 UTC 时间，要求可精确表示到微秒。
验柱侧保存原 profile，交易侧从 [市场组件](../plugin-wit-host-contract.md#市场政策和费用)
重建规则快照、标的模型及 `CRYPTO_UTC` 连续日历。两侧的标的、周期和适用区间必须一致。

清单中的 `market_rule` 增记验柱组件实长 `artifact_size`。`execution_market.installation`
完整保存所选交易声明和预算。`execution_market` 同时保存交易组件实长、原件摘要、
采集纳秒、原件引用、规范 symbol 摘要、规则指纹、标的模型（含币种、tick、step、精度和限额）、
日历、周期和半开覆盖区间。分别对 `execution_market`、`simulation` 的规范正文求
`execution_market_sha256`、`simulation_sha256`。去掉自身指纹后，对完整清单规范正文计算
`release_manifest_fingerprint`。清单不引用尚未产生的 Run 和策略执行身份。

部署签发事务先核对原登录及授权，再按指纹加锁，最后持有生命周期锁。
两个组件、配置和快照按摘要保存在 Generation 目录的 `backtest-rule-originals/`，
与清单一同确认持久化。以 [0094 签发凭证](../../database/postgres/migrations/0094_backtest_deployment_authority.sql)
核对语义库、用途、profile、清单、Generation 和原签发者。只见文件、登记缺失、主体错配或提交未决均不能授权。
签发结果未知时用 `observe-backtest-release <清单指纹>` 独立查证。

签发、准备、查证与验柱仅接受完整的版本 3 清单。准备输入版本 2、3 和部署选择版本 2 仍各按其契约核对。
恢复校验按原预约重开对应工件、配置和快照，不从当前部署目录补件。原准备命令重放先核对原回执。
规则原件缺失或不符时不能确认验柱通过，已提交回执仍可按原准备命令独立查证。
