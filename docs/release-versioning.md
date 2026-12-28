# Release units and compatibility

[ADR 0142](adr/0142-library-product-boundaries-and-independent-releases.md) records the original owner-selected release model,
updated by [ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md);
[repository architecture](repository-product-architecture.md) defines ownership. AGENTS.md governs execution/validation.
This document explains release policy, not implementation status or a second version/acceptance ledger.

## 发行工件

开发期替换接口、认证方式或工件时，当前分支同步切换调用方，清退旧读写入口与兼容别名。既有发布记录、标签和审计原件保持不可变。组件摘要变化时，正式部署独立核准各用途，不能凭同一版本号继续使用旧授权。[本机测试自动交接](adr/0159-linux-container-deployment-and-verification.md#决策)仅适用于已认证组件和隔离开发库，不能用于正式部署或发行。

遵循[工程基本准则](repository-product-architecture.md#工程基本准则)。后端按目标平台发布 Rust 编译的 `OnlyAlpha` 可执行文件。独立插件发布编译后的 `.wasm` 二进制。一个插件含多个组件或独立核验器时，逐件绑定所需的 WIT 接口版本、内容摘要及构建来源。宿主按实际装载的工件校验兼容性与授权。

运行成品无需源码、编译工具链或 Docker。Docker 镜像可封装这些工件，部署时另行绑定镜像摘要。重新封装不改变内部相同字节的工件身份，也不自动授权升级或接管历史作业。下表列出现有版本来源。后端发行入口尚未启用，本规则不分配新版本或标签。

## 发版检查

用 `python3 scripts/release_tests.py --list` 只读查看关键点。保留升级、安装和 Linux A/B 双映像检查。只有负责人明确指示发行验证并指定范围后才执行。日常开发、章节验收、issue 回归及常规 CI 均不触发这些检查。

| 选择命令 | 前置条件 | 核对结果 |
| --- | --- | --- |
| `python3 scripts/release_tests.py --check admission-upgrade --linux` | 正式受理空间为全新 V1 | 核实 0098 权限、新建与回滚账本，首次启用 V2 后重开原决定 |
| `python3 scripts/release_tests.py --check storage-installation --linux` | 受理参考空间已启用 V2，另备全新 V1 安装空间 | 独立核对相同迁移原件、权限和升级结果，拒绝重复安装或错用受理空间 |
| `python3 scripts/release_tests.py --check runtime-ab --linux` | 已授权的现货诊断空间及同批 A/B 安装原件 | 核对两份不同的可执行文件、能力、清单、Generation 和安装证明，队列零增量 |
| `python3 scripts/release_tests.py --check runtime-ab-business --linux` | 独立的 V2 受理诊断空间及空队列 | 在 A/B 上联合核对 HTTP、CLI 和 MCP 的受理、取消、发布及冷读，每批一次 |

[配对与迁移夹具](testing.md#配对隔离与完整验证)只能证明实际核对的版本组合。预置迁移的检查与真实部署升级分别取证。未执行的组合明确列为未验证。验证通过不授予发行权限。

对照上次发布与待发版本的接口、结果、变更依据及适用范围。经确认的变化按最新契约同步修改调用方、夹具、独立预期与旧输入拒绝用例，再执行检查。未解释的差异按回归处理，禁止从本轮输出自动刷新黄金或改写已发布工件。

## Independent metadata authorities

Keep one repository and root Cargo workspace; independent versions do not require independent repositories or a lock per worker.

| Release unit | Single version metadata authority after cutover | Tag |
|---|---|---|
| Reusable Rust libraries | Root `Cargo.toml` workspace package version, inherited by the selected library set | `libs-vX.Y.Z` |
| Concrete plugin distribution | Its own package metadata; multi-language projections of one distribution derive from one selected authority | unambiguous `plugin-<name>-v<distribution-version>` |

Rust 基础库和独立发行的插件按对应元数据管理。根 Rust Backend 的包与可执行目标见 [ADR 0157](adr/0157-rust-backend-root-layout.md)。规划中的 Web 独立构建与发行，具体版本和可用组合以发布证据为准。

SemVer release lines use actual declared support/compatibility boundaries and ADR 0130 breaking-change classification. During
`0.y.z`, classify all changes explicitly and do not pretend initial development means permanent patch compatibility. Major-zero
breaking public changes advance minor rather than being hidden as patch; stable supported breaking changes require major,
compatible public additions minor, compatible fixes patch. First versions for the new lines require checking actual published
history; example version numbers in discussions do not assign them. Private asset/provider versions retain ADR 0115, including
positive-integer semantic/provider identities and existing private distribution rules rather than forced SemVer conversion.

Only selected changed release units advance. A source PR may change multiple units in one atomic commit; unrelated units and
pure documentation changes do not force a release. An actual release requires explicit selection and authorized publication,
not every mainline merge. Do not create a version registry duplicating package metadata or an automatic post-merge version commit.
Tags, versions and artifact identities are immutable. Exact reruns may finish/reuse the same matching publication; conflicting
content, tag targets, unknown boundaries or ambiguous existing publication fail closed without overwrite or tag movement.

## Source and dependency locking

开发依赖使用实际 workspace 路径及各工程提交的锁文件。同版本的路径依赖也须核对源码字节。正式构建须满足以下要求。

1. Select exact released library/plugin source artifacts and their immutable content identity; verify all relevant source,
   manifests, generated inputs, resources and build configuration in their dependency closures, excluding credentials.
2. Verify the actual source used in the frozen build equals that selected content. Same version plus changed source is a failure.
   A new library change requires a new selected library release before backend can formally claim it.
3. Bind dependency locks/registry checksums, compiler/toolchain, target, profile, features and relevant non-secret configuration.
   Preserve isolated package/dependency proofs and reject undesired feature/registry changes; no automatic latest resolution.
4. Build/install from those exact inputs and record actual artifact bytes and provenance through existing artifact manifests.
   Source-only tags are not proof of a correctly built binary/Python environment.

Start with immutable source bundles and content verification, without a private Cargo registry. Source/build provenance extends
existing Distribution Artifact records where needed; it is not another work-binding or activation Authority. A path/registry URL
is an operational locator, never semantic identity. Artifact retention/availability is independently required by bound history.

新插件发布只建立该发行单元的工件，采用它的宿主还须精确选择并验证实际装配内容。独立插件的运行环境与依赖仍须按各自的发行工件锁定。
Private Factor/Strategy Draft/Revision remains DB-native under ADR 0129. Exact algorithm plugins and materialized Revisions enter
isolated environments through existing artifact/Catalog/Generation admission. Keep base runtime and author code identities
separate; changing a Factor does not require a backend release. Retain the original exact environment for already-bound work.

## Compatibility and activation

| Domain | Governing rule |
|---|---|
| Future clients and backend | Accept only explicitly verified combinations against the formal Product API. Report unsupported combinations clearly and preserve the original release identities. |
| Libraries/backend/plugins | Exact build selection plus public API/SPI/capability checks. Equal versions alone do not prove compatibility; independent versions alone do not prove incompatibility. |
| Provider/Calculation/private assets | Existing semantic version, Provider content, implementation fingerprint, Catalog and StrategyRevision authorities; software releases do not rewrite them. |
| Persistence/checkpoints | Owning schema, integrity and recovery contracts; apply supported history/upgrade gates. Disposable local dev data follows AGENTS.md, not a fabricated migration PASS. |
| Runtime/deployment | Actual artifact/image content, source provenance and immutable Generation/work binding. Fixed `:dev` tags are convenience, not execution identity. |

Release publication, deployment, Generation activation and LIVE authorization are separate. New-work activation/rollback uses
the sole existing Generation ledger; running work is never rebound to the current pointer. Preserve UNKNOWN and risk-reduction
paths. Already-bound history is read using its original release version and exact artifacts. A smaller version string does not
prove a persistence downgrade safe. Formal release and recovery obligations follow the governing contracts.

当前开发按[工程指南](../AGENTS.md#5-兼容发行与质量规则)只维护当前契约。同批切换有效调用方并清退旧接口、旧格式读写、兼容层和回退路径。

## 发行选择与证据

按实际清单选择发行单元并核对版本变更。当前主线没有产品宿主或 Web 客户端的发行清单、安装程序和可验证的发布组合。
PR selection uses explicit labels for eligible release units. No label means no release;
selected units must equal changed version units. Multiple units can select their own level. Minor/major retains explicit human
Owner label-action proof; generic approval or a later post-merge label does not authorize an earlier transition. Validate exact
current base/head and strictly ordered historical events before the exact merge. Actual transitions are reported even when
historical authorization proof is unavailable. Unknown/conflicting labels and stale/skipped/downgraded versions fail closed.

发行负责人从 GitHub REST API 读取仓库元数据、目标 PR 和该 PR 对应的全部分页 issue events。
将原始对象分别放入 `release-context.json` 的 `repository`、`pull_request` 和 `events` 字段；
`events` 保留按 ID 严格递增的 `labeled`、`unlabeled`、`merged` 原始事件，不手工补造、改写或省略历史。
将文件放在源码树外或固定验证环境的 `test-results/` 下，不提交文件或凭据。
合并前核对当前源码等于 PR 的 `head.sha`，且包含远端当前 `master` 的精确 SHA；以该 SHA 作为 `EXACT_BASE`。
合并后依据实际合并提交与对应事件核对历史授权。
任一来源不全、身份不符或无法确认时停止发行；当前标签或人工重写的输入不能补足历史证据。

### 不可变源码和构建输入

候选源码工件必须绑定所选单元、精确提交、实际内容摘要和权限位。若引用标签，应核对标签已存在且指向该提交与版本。构建前后复核全部非秘密输入、工具链、目标、profile 和 feature 的冻结选择。
The ZIP uses sorted entries, fixed metadata/timestamps and no compression. Its canonical manifest records the unit/version,
commit/tag, file hashes and exact execution bits. Same inputs yield identical bytes. Consumption verifies the selected SHA-256,
canonical archive, complete payload and actual frozen unit source; it never extracts archive paths into the working tree.
Links, duplicate/escaping paths, missing/extra payload and same-version source drift fail closed.

依照实际依赖闭包清点编译资源、协议、许可、锁文件及工具配置。源归档的身份必须与最终工件、实际使用的源码、构建回执相互印证。历史 Backend 与算法安装环境按原始发行证据解释，不能将当前仓库重建物冒充原工件。

产品服务重建后，正式组合还须绑定前后端各自选定的版本、实际二进制和 Web 内容摘要，核对 HTTP 与 WebSocket 契约以及真实运行的兼容性。发行、安装、Generation 激活和实盘权限各自需要对应证据。

未来 [Web 工程](architecture/web-workbench.md#构建产物与发布)发行时，核对源码、Node.js 与 pnpm 的实际版本、依赖锁文件、生成所用的契约与客户端、构建配置和静态资源。不得把构建机的凭据或缓存作为发行输入。单端升级也要核对实际组合及旧页面访问新服务时的拒绝与恢复行为，不因浏览器刷新而重发原命令。当前未设 Web 发行入口。

运行恢复必须读取原 Generation 绑定的确切工件。缺失或不匹配时拒绝恢复，不从当前源码重建替代件。
