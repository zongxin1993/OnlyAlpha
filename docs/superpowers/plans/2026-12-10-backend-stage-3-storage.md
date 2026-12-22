# OnlyAlpha Backend 第 3 阶段实施计划

基线为远端 `master` 的 `f68af1e8989d65fdc0e461af559a016b45a05d51`。规划工作树为 `/Volumes/workspace/.codex/worktreee/be21/OnlyAlpha`。开工前重新获取并核对远端基线，有变动先复核差异和计划。Constitution Impact 为 NO。依据 [一期五阶段计划](2026-12-09-backend-phase-one.md#阶段关口)、[有限作业契约](../../job-execution-contract.md)、[PostgreSQL 发布契约](../../postgresql-job-publication.md)、[ADR 0104](../../adr/0104-product-command-idempotency-and-kernel-recovery-closure.md)、[ADR 0151](../../adr/0151-postgresql-business-publication-and-memory-work.md)、[ADR 0152](../../adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0157](../../adr/0157-rust-backend-root-layout.md)。

## 需求复盘

第 2 阶段已交付实际 CLI 参数契约及币安官方离线整日分钟模型。第 3.2 步目前已接通因子确认、不可变版本发布、构建和 READY 查回。根 Backend 已登记 CLI、预检和存储测试目标。原 Run 观察入口能核对原准备记录，在缺完整关联时返回 `MissingEvidence`。Dataset V2、两类 Generation 的确切关联、Novelty 决策和原 Run 原子受理是本次修订待实现的链路。

| 需求 | 交付与关口 |
| --- | --- |
| S3-1 环境 | 从 Mac 宿主用实际 Backend 配置及驱动只读核对既有隔离服务，错连接、错库、越权、迁移错配或不可达时阻止应用与测试继续。 |
| S3-2 受理 | 以已授权主体和规范命令创建一次原 Run、冻结绑定和 Receipt。并发重复可读回原回执，冲突或越权无副作用。确定未受理可证明，在途或缺证继续观察。 |
| S3-3 执行与恢复 | Research 和 Backtest 共用受理与生命周期接线，按各自 Runtime 入口执行。失联恢复保留原 Run、精确输入及 Generation，新 Attempt 取得现行 lease/fence 后才可工作。进程退出后能完成原 Run，旧 Attempt 不能提交。 |
| S3-4 原子发布 | 一个 PostgreSQL 事务保存完整四成员正文与唯一发布、获胜 Attempt 和 Run 终态。提交结果未知时按原 Run 观察。独立低权限读者可在进程退出后重验全套结果。 |

范围限于应用用例、宿主与存储。第 4 阶段负责正式 HTTP、OpenAPI、MCP 和 CLI 正常接线及 HTTP 回执丢失。第 5 阶段负责正式入口的双市场整日闭环、重启和示例清退。高保真历史规则、真实截仓和首次可见专项沿用已批准口径。禁用第三方行情、旧 Backend 转发、增加数据库拓扑或第二套交易循环。

## 开源实现与故障

| 工程 | 实现、实际故障及本阶段采纳 |
| --- | --- |
| PostgreSQL、tokio-postgres | PostgreSQL 在 Read Committed 下的 `ON CONFLICT DO NOTHING` 可能因本语句不可见的赢家跳过插入。冲突路径用锁后的新语句核对原 Admission/Receipt。行锁的 `NOWAIT` 可辨明锁忙，`SKIP LOCKED` 仅用于扫描候选。驱动的取消测试检查 COMMIT future 丢弃后连接状态，业务是否提交仍须按原身份核对。PostgreSQL 曾修复 `pg_xact_status` 提前报告提交的问题，本阶段以原关系和锁证明为准。 [事务隔离](https://www.postgresql.org/docs/18/transaction-iso.html#XACT-READ-COMMITTED) · [锁定子句](https://www.postgresql.org/docs/18/sql-select.html#SQL-FOR-UPDATE-SHARE) · [事务状态修复](https://www.postgresql.org/message-id/E1o5hFk-0020zS-1R%40gemulon.postgresql.org) · [驱动回归](https://github.com/rust-postgres/rust-postgres/blob/master/tokio-postgres/tests/test/main.rs) |
| Temporal | Workflow Update 将已受理结果记入历史并允许按原引用轮询。官方实现记录了持久化后、答复前故障，若重提落到更新后的 Run，可执行两次。OnlyAlpha 以已持久化的同一命令和原 Run 回读，结果未知时禁止隐式重提。 [Workflow Update 处理与竞态](https://github.com/temporalio/temporal/blob/main/docs/architecture/workflow-update.md#race-with-workflow-completion) |
| Airflow | 调度器在 Celery 已收到任务、外部任务 ID 尚未入库时退出，接管端无法找到原任务并重复派发。修复将该 ID 和 QUEUED 一次落库，随后按该 ID 派发。OnlyAlpha 先确认 Claim，再启动工作，崩溃后从原 Run 的冻结绑定接管。 [#58570](https://github.com/apache/airflow/issues/58570) · [合入修复 #65594](https://github.com/apache/airflow/pull/65594) |
| River、Vercel Workflow | River 的救援扫描曾覆盖在扫描后已完成的任务，修复在写入时复核状态和尝试时点，测试扫描后完成及重新认领。Vercel 的 PostgreSQL 测试真实杀死已认领子进程，核对新尝试与原任务，并验证旧完成不能删新持有者记录。本阶段所有写入以数据库中的当前 Attempt、lease 及 fence 裁决，验证旧进程晚到也不能改变结果。 [River #1302](https://github.com/riverqueue/river/issues/1302) · [River 修复和回归 #1373](https://github.com/riverqueue/river/pull/1373/files) · [Vercel 子进程回归 #4759](https://github.com/vercel/workflow/pull/4759) |
| Apache Iceberg | Catalog 按原快照指针执行条件提交。REST CREATE 的 503 曾被误判为可清理，实际提交可能已发生。修复保留工件并加回归。OnlyAlpha 对未知发布保留原回执和候选关联，待原 Run 观察解决，正式正文与提交点统一归 PostgreSQL。 [并发提交规范](https://iceberg.apache.org/spec/#optimistic-concurrency) · [#15050](https://github.com/apache/iceberg/issues/15050) · [修复与测试 #15051](https://github.com/apache/iceberg/pull/15051) |
| ClickHouse | 跨分区和分布式写入的原子边界有限，物化视图有崩溃后源表存在而部分派生表缺行的报告。OnlyAlpha 通过精确版本及 Seal 读取并重验正文、轴、行数与摘要，正式结果发布使用 PostgreSQL 单事务。 [INSERT 事务边界](https://clickhouse.com/docs/concepts/features/operations/insert/transactions) · [ClickHouse #104661](https://github.com/ClickHouse/ClickHouse/issues/104661) |

事务失败后执行 COMMIT 可能收到 `ROLLBACK` 命令标签。psycopg 有驱动返回正常但独立读无行的复现，pgx 有检查标签并拒绝的实库回归。本阶段传播所有事务步骤及强制约束错误，提交后的正常成功也按原持久化关系核对，测试代理以原消息标签定位故障时点。 [psycopg #1453](https://github.com/psycopg/psycopg/issues/1453) · [pgx 回归](https://github.com/jackc/pgx/blob/master/tx_test.go) · [tokio-postgres 消息处理](https://github.com/rust-postgres/rust-postgres/blob/master/tokio-postgres/src/simple_query.rs)

## 实施顺序与内部关口

### 3.1 宿主与只读预检

- 根 `src/storage/` 管 PostgreSQL、ClickHouse 连接与读取。固定 PostgreSQL 连接、driver 及角色作用域，释放时核对原会话。角色恢复失败、连接关闭、取消或 COMMIT 未知时撤销该连接。沿用已选的 tokio-postgres 及 reqwest，根包直接接线。当前锁文件已有 reqwest 和 tokio，未登记 tokio-postgres。实施先核对要加的锁定版本、最小 feature、现有 feature 并集、许可、相关公告和 Rust 1.99.1；共享升级、换驱动和额外服务超出本案。
- PostgreSQL 核对实际数据库名与独立配置的精确预期、`_test`、数据库语义 namespace、真实 LOGIN、有效角色、列 ACL、角色继承和 PUBLIC、对象所有权及授权选项。有序迁移账本的编号和摘要需与现行 SQL 原件相符，核对现行发布和控制约束实际存在。ClickHouse 核对 `currentDatabase`、有效用户／角色和获准测试命名空间内所需权限及结构。区分正常运行读角色和隔离测试数据准备身份。正常启动只读，缺前置记录具体服务、权限或迁移差异。只使用已授权的测试库与命名空间，现有宿主端口及凭据尚待实际核验，配置中无可假定的宿主转发端口。若缺隔离服务接入或原迁移账本的受控准备入口，停在本关并记录明确依赖，禁止以默认口令、管理员替代、放宽校验或开第二套拓扑填补。
- 关口 `STORAGE-PREFLIGHT`。真实连接正例，缺配置、错库、PG 角色无权限或权限过宽、CH 错命名空间、迁移摘要不符和不可达各为负例。错误不输出凭据，预检无数据库修改。精确核对现有迁移包括命令、Run/Attempt、Job 发布、权限和胜者关联。仅实施所需的最小增量迁移，若发现正式契约与现存 SQL 冲突，提供差异和样本后按工程指南处理。

### 3.2 原命令受理与独立观察

- 在共用仓储事务边界校验 `fsync`、`full_page_writes`。构建保存、受理连同冻结登记、发放派发许可前的 Claim 认领、发布均要求事务内 `synchronous_commit` 至少为 `on`，保留 `remote_apply`。验证会话原先为 `off` 时提升事务强度、`remote_apply` 不降级、事务结束不污染会话，配置不合规时不发正式回执或 Claim。只读检查实际服务配置，在受控配置输入中验证拒绝，无须调整运行中数据库的全局参数。
- 应用层接收受信主体与类型化意图，复用 `onlyalpha-json` 对实际 JSON 边界的规范表示。遵循全局 UUID4 Product Command ID，命令种类和 canonical 指纹绑定原 Admission。现有 Command Receipt、对应 Run 和冻结登记同一事务写入。鉴权主体由已授权上下文提供，禁止把请求给出的 owner 当身份。重提同正文时复核原 owner、命令种类、摘要、回执和 Run 的原冻结关系。不同正文或种类冲突，跨主体读取不得泄露原回执或 Run。
- 本阶段接通纯因子 Research 的应用路径。以仓内 `TIME_SERIES_FACTOR_RESEARCH` schema 6 为受理基线，核对原确认命令、原因子提案及不可变版本、Authoring Generation 和主体授权。受理 owner 依 ADR 0127 验证本次命令的决策与来源证明，在持同一 subject 控制锁时复核当前授权，为本次原 Command 和新 Run 推导并原子落库 novelty admission 与授权，和本次冻结登记、Run、Receipt 同事务。原同命令重放精确读回该组事实。其他 Run 的 admission 不参与此次准入。测试以实际授权主体调用应用用例完成确认、READY 查询及受理，准备只提供原资产及实际 owner 签发的授权前件，禁止预写回执、确认、准入、Run 或发布行充当验收。覆盖错主体、原证明缺失或错归属，以及同主题并发。退役的策略绑定、信号图与旧 Python builder 不进入当前 Research 路径。如现行 0077—0084 的内容形状需要收敛，写前向增量迁移并同步实际调用方，保留上述权限和原事实关系。 [Novelty 准入契约](../../adr/0127-novelty-and-experiment-memory-authority-identity-projection-and-decision-contract.md) · [原命令与 Run 关联](../../../database/postgres/migrations/0024_research_novelty_admission.sql) · [现行 Research 约束](../../../database/postgres/migrations/0073_native_factor_authoring_generation.sql) · [构建内容表](../../../database/postgres/migrations/0077_factor_program_bindings.sql)
- 构建用例由 Backend 持获准的独立 builder 身份从确切因子版本读取声明式定义，经 Calculation 的实际编译和参数绑定，运行批准的原子算子及其明确组合认证，覆盖受控 golden、向量／事件逐点一致、前缀、空值与 warmup、恢复和独立实例。由构建 owner 签发精确的程序及参数证书，按 0077/0079/0080 内所需职责读写和查证。READY reader 核对授权、程序实现与工件、精确参数、认证和版本。错误参数、错版本、无真实认证及读取失败无法获得 READY。该用例只建设一期所需的构建和认证链路。
- 同一原命令的写者在写之前共用按全局 Command ID 定位的 PostgreSQL 事务级锁，完整身份由原 Admission 唯一键与正文核对。独立观察在同一 authority 上尝试原命令锁，锁忙返回 `Unresolved`，取得后用新语句快照精确读原关系。完整已证回执返回原 Run，只有同一观察区间已排除在途写入、具备按该主体查询的授权且原关联确定无受理时，返回截至该观察的 `NotAccepted`。若 Admission 存在而回执缺失、事务状态不清、读失败或关联损坏，保持独立错误语义，禁止返回确定未受理。该证明不授予自动重提。
- 关口 `STORAGE-ADMISSION`。同一合法宿主的两个应用调用按确定屏障并发提交，同主体同命令同请求读回同一 Receipt／Run，库存只有一份。覆盖同 ID 异正文、异命令、异主体，持锁在途与释放后的查证、确凿未受理、已受理但未发布、回执错配，以及读失败不签出已知结果。数据库受理提交回执丢失后，仅用原身份查回同一成功回执。使用真实应用命令与查询端口，测试准备仅提供原数据、环境和调用身份。

#### 3.2 修订的环境与工件决定

- 同一台 Mac、同一个 Docker Desktop、同一个 `onlyalpha-dev` Compose 项目。已只读检查 Docker daemon 为 Linux arm64，PostgreSQL 18.6 和 ClickHouse 26.3 健康，`onlyalpha-dev-database` 为原内部桥接网络。Mac 原生开发、构建、库单测、CLI、现有预检及离线回归照常执行。Mac 有库验证复用此前实测通过的宿主机专用回环转发及工程外配置，开跑前通过 Backend 预检核对实际目标、角色与语义库。原转发已退出时，授权恢复同一服务的短时固定上游回环转发，保持原网络和服务端口配置，无须重启两库。现有缓存未核实有可用的 Linux Rust 构建和验证镜像，交叉编译目标与链接工具也尚未就绪。
- **本计划请求批准的例外**为 Docker Desktop 中一次性的 Linux arm64 工件构建和正式 API 功能验收，限定 3.2 的 ADR 0117 证据。批准后先按 ADR 0157 一期验证边界及工程指南记录例外，再接线。构建从隔离工作树冻结只读源码，使用仓内 Rust 1.99.1、`Cargo.lock`、已核对并按 digest 固定的 arm64 构建镜像与系统工具，锁定 target、features 和静态链接参数，构建时无数据库凭据。生成当前根包的正式 `OnlyAlpha` Linux arm64 ELF，目标优先采用 `aarch64-unknown-linux-musl`，检查 ELF 架构、静态链接、来源提交加冻结源码摘要、锁文件摘要、工具链、SHA-256 和大小。原始构建报告保留。镜像或静态链接闭环无法按上述要求建立时，停止工件验收。
- Linux 工件验收进程只读挂载冻结源码和工件，使用独立受保护的文件根及最小测试角色。接入现有内部网络，用进程网络域内的固定上游字节转发提供本地回环 PostgreSQL 和 ClickHouse 连接。时序故障代理只用于原会话和正式 API 测试，核对它与实际服务、角色及语义命名空间的关系。容器无外部端口、Docker socket 或特权模式，构建和运行均使用短时任务。保留 Backend 现行明文地址约束与服务权限。
- **本计划请求批准的测试数据范围**为在上述两库内建立一组新的逻辑验收命名空间，配套受保护的文件根和唯一语义库 UUID。原 `onlyalpha_storage_test` 已有正式命令历史，当前缺同一 UUID 的文件 owner 原件。显式部署操作负责初始化并核对新配对状态，保留原测试库和数据并复用原服务与卷。缺原 owner 的已有语义库继续报缺证，拒绝将新目录绑定为它的历史。在新命名空间发布两份经完整验证的正式 Linux 工件及其两份 Generation。由同一 operator 先激活第一份，再按账本 expected-current CAS 激活第二份，分别验证原 work 和后续 work 的准确绑定。两份工件均从同一冻结源码以显式记录的不同受控发布构建配置生成，以实测的不同工件、Core 闭包和 Generation 身份为准。获准的 operator 还在同语义库、控制宿主停止时走一次现有 `extend-strategy-research` 语义，核验原 V1 profile、owner 和政策，按原契约发布 extension、启用现行 Qualification enum2 和签出的 `experimental-backtest@1`。用同一作用域的缺 extension 或旧 enum1 输入验证拒绝。启动和普通业务调用由已有记录恢复。正式部署另行授权。 [部署 owner 合约](../../research-factor-input-preparation.md#product-preparation-and-deployment-owners) · [Qualification 扩展](../../research-factor-input-preparation.md#explicit-strategy-research-owner-extension) · [ADR 0157](../../adr/0157-rust-backend-root-layout.md)
- **纯 Rust 工件契约补充提案**。当前原生路线采用 ADR 0117 的单一 Manifest2 `BACKEND_RUNTIME` ELF，按实际已实现的 Research 能力注册。由 Backend 工件 owner 核验实际 Linux 进程的 `/proc/self/exe` SHA、大小、target、版本和能力描述。通过正式本地 operator 的描述、验证与构建入口驱动同一应用用例，使正式因子证书绑定该 ELF 的真实构建与原语工件。Cargo 功能测试进程负责调用和断言。绑定的 tested Core 来自该 ELF 实际静态接入的 Rust Runtime／Calculation／Operators 的源码及依赖闭包、构建参数和经核验的能力及实现清单，与同一 Generation 的 Core execution identity 精确一致。先明确规范编码和可独立重算的内容，版本化新增当前 Rust proof，沿用原 RuntimeGeneration1 账本、工件身份与历史解释。实际工件 SHA 作为独立字段进入绑定，核心闭包摘要不能取代工件 SHA。ADR 0117 的旧 Manifest1、历史四字段描述和旧 Core 关联继续按原身份解释。批准范围包括将这条当前纯 Rust 证明规则写入现行 ADR 0117 和输入契约，旧 Python 后端、wheel 及运行器不接回。若发现现行规范不能在保留确切 tested-Core、安装验证和原工作绑定的前提下表达此路线，报告 `PLAN_CONFLICT` 并提交具体契约差异。
- 功能正例须实际启动并复核所选 `OnlyAlpha` ELF。**新受理由与本次 Runtime Generation 绑定的实际 Linux ELF 单写宿主执行。** 在本次受理消费能力前，宿主从当前进程重新读取 `/proc/self/exe`，核对加载映像、原工件、验证记录、精确证书及本次 work 绑定。使用同一正式 ELF 的本地 operator 会话承载正式 Rust Backend API，经进程继承的专用管道传递有界请求和结果。宿主使用已认证的 operator 上下文构造主体，应用负责相同权限和原命令校验。测试驱动经该正式入口在同一宿主用确定屏障发起两个并发调用，并用真实连接故障验证独立恢复。在保留工件 A 的有效静态证明时，用工件 B 运行、或 A 不在并且尝试在其他映像受理原 work，必须拒绝新受理。已提交回执由独立观察按原授权、原命令和持久关系查回。测试进程自身的摘要、Mac Mach-O 认证和 ELF header 各自记录。此次 operator 接线限部署、工件验证和本地应用受理，阶段 4 的 HTTP、OpenAPI、MCP 及面向产品用户的 CLI 提交流程按原阶段安排。 [ADR 0117](../../adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#native-backend-calculation-capability-binding) · [Docker 内部桥接网络](https://docs.docker.com/engine/network/drivers/bridge/) · [Linux 进程可执行文件](https://man7.org/linux/man-pages/man5/proc_pid_exe.5.html)

#### 3.2 生产链路与验收顺序

| 顺序与关口 | 实现与证据 |
| --- | --- |
| 1 · `STORAGE-DATASET-V2` | 恢复根 Backend 历史锁定的 `arrow-array`、`arrow-schema`、`parquet` `=59.3.2` 和原校验和。关闭默认 features，Parquet 使用原 `arrow,zstd,crc`。核对传递依赖、许可和已知风险，限定锁文件变化。生产 Binance 插件校验 BTCUSDT Spot 2026-12-01 UTC 官方 1m ZIP、官方校验和、归档成员和原行时间。Backend 通过 MarketData owner 持久化原采集意图、封存 WAL、用范围受限的写者发布 ClickHouse 物理行并实读核验，随后提交 PostgreSQL 覆盖、Revision 和 Seal。Dataset owner 从原 Seal 精确读回样本，生成现行 27 列 Arrow／Decimal(38,18)、规范行摘要、Snapshot 和 materialization lineage。Parquet 物理摘要独立。保护目录内完成同步、原子且不覆盖发布，回执不明时按原身份读回。验收覆盖完整官方日源以及固定分钟子窗、错归档／Seal／标的／轴／摘要、缺行和恢复。 |
| 2 · `STORAGE-GENERATION-BINDING` | 通过正式 Backend/部署 owner 验证原确认、修订、精确参数、程序及证明，签出 ADR 0116 因子 Authoring Generation。按 ADR 0117 验证 Artifact2 的实际加载映像、tested Core、Provider／Catalog／实现闭包及校验记录，显式激活；从唯一哈希链账本绑定本次原 work ID 的 `NEW_WORK`。按原身份持有共享生命周期锁至 PG 受理提交得到确定结果，未知时保留原绑定、从精确读回收敛。测试覆盖双工件、错误 ELF／Core／版本／参数／work ID、缺失与已撤销绑定、激活更新后原工作保持原绑定。 |
| 3 · `STORAGE-NOVELTY-DECISION` | 现有语义库 owner 明确安装并核对 `ONLYALPHA_FACTOR_RESEARCH_OWNER_PROFILE_V1` 与原 `onlyalpha.factor-research@1` 的精确政策正文。四个 PostgreSQL 事务历史来源与五个保护目录中的七类文件来源分别通过各自 owner 提供封闭切点，现行 Qualification 走同一语义库已验证的 enum2 extension。保存不可变原 Decision、query witness、政策及来源引用，由独立 reader 验证完整性、归属和确切匹配。受理在同一 subject guard 内复验授权、原命令、意图和切点之后的冲突。用正式 API 产生非空来源历史，验证相同原命令仍为原决定，同主题新命令受同一政策裁决。拒绝缺 extension 或用旧 enum1 代替当前证明，缺来源、历史断裂、跨库、篡改、旧见证和未知结果按契约拒绝／待查。 |
| 4 · `STORAGE-ADMISSION` | 同一单写控制宿主以全局原命令锁、同主题锁和现有来源屏障固定顺序；取得锁后优先验证已受理的原关联，再处理新工作。新受理在原物理 PostgreSQL 会话的一次耐久事务中提交 Admission、原 Run、Novelty admission／授权、冻结绑定及 Receipt。冻结表写入依法使用同连接的有界 publisher 角色，恢复并核对后提交。已有文件工件保留原身份和 owning reader，PG 事务只原子发布其绑定与受理事实。独立观察先证明本主体的原准备授权，尝试同一命令锁，再用 Read Committed 的新语句快照核对原关系。实际提交前断流、锁内在途、确凿未受理、已受理未发布、实际 COMMIT 回执丢失分别取证。重复、错配、读失败和未知结果按原契约裁决。 |

Dataset 的独立数值用例使用 `Mean($close,3)`、观察区间 `[15:56,16:06)` UTC 和标签步长 1。验收 2 行 warmup、10 行观察、9 个可用标签，最后一行无可用标签。Source Scope `(15:53,16:05]` 对应 Dataset 事件轴 `[15:54,16:06)`，首末收盘为 `60893.84000000`、`61089.78000000`。源保留官方原微秒收盘表示，标准分钟轴按已批准的闭合时点模型产生。独立期望取自冻结原件，业务导入、转轴、封存、签发均经正式 Backend API。3.2 的单标的研究固定样本沿用第 2 阶段独立整日现货和永续验收。

受理功能测试还须证明同主体异命令由同主题规则裁决。跨主体查询给出不泄露原 Run 或命令存在性的拒绝，错种类、正文及回执关联均拒绝。经正式 Backtest V2 准备入口产生原预约和回执，验证已获授权但尚未受理的原命令观察，以及错版本、错预约、错语义库的拒绝。Backtest 作业写入、认领和执行仍按 3.3 接入。以真实会话验证 `synchronous_commit=off` 在本事务提升、`remote_apply` 保留、退出后恢复和不合规配置拒绝。测试可控制连接和设置，通过正式 Backend 应用 API 断言业务结果，通过传输观察点核对实际事务时点。所有准备回执、Seal、Generation 记录、Run 和 Receipt 由正式 owner 签发。 [有限作业绑定](../../job-execution-contract.md) · [Dataset V2](../../research-factor-input-preparation.md#native-immutable-dataset-boundary) · [行情来源采集契约](../../market_data_source.md) · [Novelty](../../adr/0127-novelty-and-experiment-memory-authority-identity-projection-and-decision-contract.md)

#### 3.2 单独验收

在现有 `scripts/func_test.py` 增加严格的 `--area storage-admission`。它先验证现有两库，要求 Mac 上已有的因子与观察回归、Linux 实际工件和上述四个关口的具名实测，覆盖现有 storage 目标内全部 3.2 受理与观察要求。工件和本轮验证输入必须与同一冻结源码、语义库、原命令及实际进程关联。缺原件、工件或运行器、用例缺失、跳过、零执行、关联错配或非零退出均使关口失败。传输工件或外部缓存必须由实际独立验证及重跑证明，不能提交预生成 JSON 代替执行。

新增测试至少分别具名覆盖 `storage_dataset_v2_seals_and_recovers_official_input`、`storage_dataset_v2_rejects_inexact_source_or_content`、`storage_generation_binds_loaded_linux_artifact_and_exact_work`、`storage_generation_rejects_mismatched_or_released_binding`、`storage_novelty_issues_and_rechecks_original_decision`、`storage_novelty_rejects_incomplete_or_superseded_cut`、`storage_admission_rejects_partial_commit_and_preserves_durability` 和 `storage_admission_observes_exact_backtest_v2_preparation`。原 `storage_admission_*` 所列五个尚缺场景及已有因子回归全部保留。每项由测试入口声明并核对执行结果。Mac 检查与 Linux 工件检查各保存实际平台、完整命令、退出码及原始日志。

本次 [检查清单](2026-12-10-backend-stage-3-storage.checks.json) 用 `--area storage-admission` 结算 3.2；其他已批准的检查命令仍适用。已有 `--area storage` 保留全部 3.2、3.3、3.4 必需用例并随新增覆盖扩充，供第 3 阶段总验收。3.2 的 Guard PASS 和当前源码独立复审只证明 3.2。旧发现以实际同源证据逐项处理。3.2 通过后才交接 3.3。

#### 3.2 补齐 Backtest V2 首次准备

本补充解决正式 `prepare_backtest` 首次调用缺少权威输入的问题。当前入口能查回已受理记录，合法的新请求返回 `MissingEvidence`。仍使用原 3.2 的 `STORAGE-ADMISSION` 关口、具名用例与检查清单。本次新增路径限于 `BTC_SPOT_NEXT_OPEN_BACKTEST_V1` 的 `MANUAL_STRATEGY` 原准备受理。插件查询和本地文件继续使用 V2 的输入字段、原预约公式及历史回执。第三种输入需显式指定行情修订和窗口，采用下文的版本化准备正文。两种 origin 的既有精确读取语义继续适用。新 `FROZEN_STRATEGY` 请求缺原 Freeze、Qualification 和 Promotion 证明时拒绝。 [现行准备入口](../../../src/admission/backtest.rs) · [V2 准备契约](../../manual-backtest-strategy-validation.md#preparation-and-original-identity)

| 顺序 | 实现与职责 | 通过条件 |
| --- | --- | --- |
| 1 · 私有策略修订 | Backend 私有资产 owner 复用 `private_strategy_asset/draft/revision`、`private_strategy_authoring_outcome` 及原保存、发布命令。先在现行策略契约明确针对回调的版本化修订正文与规范指纹。正文固定接口版本、确切工件和入口、因子别名及精确 Factor Revision、参数和算子注册表身份。采用现有单标的双均线 Rust 作者示例，通过实际已安装 Linux ELF 的静态入口表和 `NativeInstrumentRegistry` 核验；发布、查回和准备都核对原修订、原作者版本与发布关系和正式授权。保留已有记录的身份与解释；当前写入只产出现行回调正文。 | 正式 Backend API 保存、发布并独立查回同一修订。内容、工件、因子版本或参数错配，或者主体未授权，拒绝给新准备出具原策略输入证明。回调的实际运行及 Freeze、Qualification、Promotion 证明归后续阶段。 |
| 2 · 选择回测行情输入 | Backend 拥有 Integration、受信部署目录与授权、采集和封存。统一入口按配置加载已核验的数据源，使用其声明的历史 Bar 能力。供应商原件的格式和归一化由插件解释。本地文件由独立数据源插件解析。已录制行情由 Backend 按冻结修订读取。三种输入共用标准 Bar、配置选定的市场规则校验和 Runtime。12 月 1 日样本固定为币安官方 BTCUSDT 现货分钟线。 | 通过正式 Backend API 和配置完成登记、发布、取数、独立读回和精确来源授权。具名用例验证原始证据与标准 Bar 的绑定、两次修订的事实一致性，以及来源撤权、Integration 停用和修订切换的事务顺序。详细输入和拒绝条件见下节。 |
| 3 · 原准备原子受理 | `src/admission/backtest.rs` 装配策略与来源 owner 的证明。沿用已安装并验证的原发布 manifest 与 Generation 账本，在新受理时查证请求所钉发布和观察到的 CAS 前任，复用持有验证的原会话与生命周期屏障。仓储复用原 UUID4、`backtest_run_id`、`prepare_original`、原 admission／preparation／receipt。统一准备命令与未来命令的加锁顺序，检查全局身份占用并保留跨主体信息保护。一个持久事务原子写入命令准入、含原输入版本和冻结选择的 `ACCEPTED` 准备、原预约关联及回执。首次及原命令重放使用同一可独立核验的回执投影；重放先读原关系，保留原受理时点。 | 同一主体、同一原命令及正文并发提交只产生一份准备记录、原预约和回执。真实提交回执丢失后按原命令查回相同回执及预约。提交结果未知时保持 `OUTCOME_UNKNOWN`，独立观察收敛。错版本、错预约、错语义库、命令互占、异正文、身份错配或受理证明关系损坏时拒绝。已授权且完整证明未来原 Backtest 命令尚未受理时，经正式查询得到 `NOT_ACCEPTED`；锁忙或缺证遵循当前契约。 |

原准备命令与未来 Backtest 命令分别保留身份。沿用准备记录中的未来命令唯一约束。全部正式命令写入，包括现有 Research、因子确认及私有资产发布，共用同一 PostgreSQL 命令登记边界与事务锁。首次准备在两把锁内检查全局登记和既存预约。其他命令在同一把原命令锁内检查该 ID 是否已被 Backtest 准备保留，冲突时原子拒绝。检查必须使用取得锁后的视图。盘点并接入目前所有正式 Admission 写入路径，保留原业务命令权限和错误语义。未来 Backtest 命令的预约归原准备记录，实际受理前仍可独立证明 `NOT_ACCEPTED`。3.3 核验原预约及原准备关系后才使用该身份创建 Run。本轮用正常因子或 Research 命令实测其他命令先占用、原准备先预约两种顺序及并发争用，核对唯一赢家和无附带写入。 [原命令契约](../../adr/0104-product-command-idempotency-and-kernel-recovery-closure.md) · [原准备表和约束](../../../database/postgres/migrations/0068_backtest_preparation.sql)

在现有正式本地 operator 加入独立只读的 Backtest 准备观察，由原准备命令 ID 定位并核对主体、完整规范输入与摘要、未来命令、准备状态及原回执关系、语义库和确定性预约公式。该查询使用独立 PostgreSQL 会话。锁忙、读失败或关系缺证保留相应未决、不可用或缺证状态。以原准备命令锁内的完整查证判断是否有原回执，同时保留现有 `observe_run` 对未来 Backtest 命令的观察。测试在原写会话退出后通过只读入口查证实际提交前中断无原回执，实际提交成功后丢回执仍能独立查回原回执及预约，再以未来命令断言 Run 受理状态。请求中的 `expected_active_generation` 是观察到的前任。后续实际运行所绑定的 Generation 仍由其所属阶段建立。 [工件与 Generation](../../adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md)

验收沿用同一台 Mac、同一套 `onlyalpha-dev`、现有隔离语义库及冻结源码实编 Linux arm64 ELF。以现有正式本地 operator 和拥有者 API 完成策略发布、来源发布与授权、原准备首次受理、并发重放和独立观察。正式数据链仅用此前冻结的币安官方原件。测试代码限夹具准备、故障控制和断言，经真实连接验证提交前中断与提交回执丢失。具名 `storage_admission_observes_exact_backtest_v2_preparation` 纳入上述正反例，保留 Research、Dataset、Generation、Novelty 和临时角色撤销已有回归。修订后仍须通过八项 Guard 检查及当前源码独立复审才结算 3.2。

Constitution Impact 为 NO。产品与存储接线位于 Backend，`crates/` 继续提供通用回调、工件核验和交易语义，插件继续拥有 Binance 来源身份。补充范围限于原预约前的正式归属和 `ACCEPTED`。回测行情封存与 READY、创建 Run、Worker 认领和执行按 3.3 的原阶段安排。阶段 4 继续负责 HTTP、OpenAPI 和 MCP 接线，阶段 5 继续负责正式入口整体闭环和 `examples/backtest` 清退。出现无法表达精确策略、来源或发布身份的契约冲突时，记录 `PLAN_CONFLICT` 并停止受影响实现。

##### 3.2 三种回测行情输入、市场规则校验与 Runtime 交接

Backend 接收标的、查询起止时间、K 线周期和所选数据源。插件查询和本地文件导入由相应的数据源插件执行。选择已录制行情时，由 Backend 市场数据模块读出指定封存修订的标准 Bar。ClickHouse 由 Backend 管理，承担录制持久化和历史读取。Backend 管理授权、工件、生命周期、持久化和调度；用于回测的 Bar 再交给配置选定的市场规则插件校验。校验通过后，Backend 按冻结的规则描述装配统一 Runtime。通用交易语义归 crates。[数据源 WIT](../../../contracts/wasm/v3/source.wit) · [市场规则 WIT](../../../contracts/wasm/v3/market.wit) · [统一 Runtime](../../adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)

| 回测输入 | 执行方与职责 | 本期样本 |
| --- | --- | --- |
| 向数据源查询历史 Bar | 按发布的 Integration 配置接收标的、时间窗和 K 线周期，声明支持的周期及来源，执行查询，解释供应商回报并返回标准 Bar。 | Binance 插件走实际 history 接口，运输可重放冻结的官方直连报文；整日证明由同一插件读取冻结的币安官方日档。 |
| 读取本地文件 | 新建独立数据源插件 `plugs/onlyalpha-data-source-local/`。Backend 接收文件路径、格式选择及请求范围，向本次插件调用授予受限只读文件访问。CSV、JSONL、Parquet 的解析和标准 Bar 转换均在 local 插件内完成。 | 三种格式用同一官方样本派生的冻结文件。仅安装 local 数据源和所选市场规则、关闭外部网络，也能完成文件输入与规则验证。 |
| 使用已录制行情 | Backend 接收并冻结已选 Market Data Revision 和请求窗口，通过原行情目录验证覆盖、Seal 及实际 ClickHouse 行，返回标准 Bar。该入口只读，可在行情供应商离线时使用。 | 重用原 2026-12-01 UTC 币安官方样本封存的修订，读完整日及已登记的分钟子窗，保留原来源、事实 ID、事件和可见时间。 |

1. **配置与统一调用。** 沿用原 Integration、发布命令、不可变修订和回执。产品类型由 Backend 目录持有，受保护部署配置将类型映射到插件、WIT world、版本、核验器、能力及精确配置。前两种输入按已发布的插件修订和能力取得会话。读取已录制行情使用独立的 Backend 仓储读端，沿原采集关系鉴权。宿主核对实际工件字节、metadata、配置校验结果和 create 后的 profile，插件解释自己的配置。数据源和市场规则分别选择、分别授权，两个选择都要绑定原工件和版本。产品调用、通用宿主和数据库授权层均不按供应商分支解释产品数据。正式本地 operator／Rust API 承载本阶段调用。[Integration 契约](../../integration_type_configuration_contract.md) · [现行宿主契约](../../plugin-wit-host-contract.md)
2. **历史查询和冻结原件。** 复用现有 WIT 的标的、历史请求、Bar 语义和标准返回值。现行查询已有 history 接口，现行 Spot 日档仍由装配方读快照。为已安装的数据源补一项版本化的冻结输入能力，登记实际执行及独立核验 world，与同一 Integration 修订精确绑定。新接口向插件传入有版本且有界的配置正文和原件或只读句柄，返回 Bar、实际来源、数据版本、时钟及原件关联。在线插件继续按各自登记的 world 核验。限制原件、解压、行／页、输出、Wasm 内存和 fuel；分批绑定同一请求、原件、页序及完成状态。缺页、重页、截断或超限不能封存。在现行资源上限内先实编工件并以冻结样本实测完整输出，再切换调用方。[核验协议](../../../contracts/wasm/v3/source-verifier.wit) · [宿主预算](../../../crates/wasm-host/src/config.rs)
3. **币安官方原件。** Binance 插件复用现有 ZIP、官方校验和、成员、exchangeInfo、精度和分钟归一化。三份外部原字节为 ZIP、官方校验和和官方 exchangeInfo，另钉住从 ZIP 提取的准确 BTCUSDT 1m 成员摘要。独立核验器依据同一请求、原件与预期摘要核对完整输出。GLOBAL 会话身份用于证明部署选择，规范分钟事实保留原归档的来源、数据版本、微秒原始收盘表示与模型闭合时钟。[归档实现](../../../plugs/onlyalpha-data-source-binance/src/spot_archive.rs)
4. **本地文件功能。** local 插件定义版本化的 Bar 文件规范，三种物理格式映射到相同字段，涵盖标的、周期与价格语义、起止时间、事件与可见时间、闭合、修订、精确 OHLCV 及来源。规定 CSV 的列名、引号与十进制文本，JSONL 的逐行记录，Parquet 的逻辑类型、Decimal 精度和时间单位。按声明读取，缺字段或时间单位不明确时拒绝。宿主在获准文件根内打开路径，核对同一文件句柄、长度、物理 SHA-256 和不可变清单，固定可重开的原始副本；Wasm 在本次请求中只读该对象的有界字节或区段。插件不获得任意文件系统或网络权限。先核对实际 Wasm 目标能读取约定 Parquet 编码，复用已锁定的 Arrow／Parquet 版本；新增依赖按工程选型规则办理。文件物理摘要、采集身份和规范 Bar 内容摘要分别保存。声明币安历史来源还须有可独立核对的官方原件和转换关联，文件名或调用方自报来源均不足以证明。[现有列式依赖与读取](../../../src/research_dataset/columnar.rs)
5. **合流后校验。** 通用类型核对数值表示、OHLC 关系、身份和时间结构。Backend 将标的、周期、样本范围及标准 Bar 批次交给已选择的市场规则插件。现行 market WIT 有规则、订单和仿真接口，本次补版本化的历史 Bar 校验能力。规则插件按已冻结的市场、适用标的和时段核对交易日历、周期网格、闭合及该价格口径适用的精度。返回通过或可定位的违规项，绑定实际规则工件、快照、适用区间及所校验的完整 Bar 序列摘要。聚合成交量与订单最小下单量分别按各自语义验证。普通行情查询可返回标准 Bar；作为回测输入须通过该次校验。规则拒绝、缺证或区间未覆盖时，原采集证据可查，不能取得合格输入或启动回测。历史规则专项与 12 月 1 日冻结模拟规则沿用已约定的证据口径。[市场规则插件](../../../plugs/onlyalpha-market-crypto/README.md) · [分钟模型](../../testing.md#功能测试与专项验证)
6. **持久化、授权与恢复。** 由原 MarketData owner 管理 Intent、Attempt、WAL、ClickHouse 物理行、Source Revision 和 Seal。新绑定采集身份区分语义库、Integration／修订、能力版本和冻结原件清单；事实身份遵循原规范来源、标的、轴和修订。复核采集出处时沿采集协议查原件、WAL 和发布证据；已封存行情的正常回测读取按不可变目录和物理证明查验，允许原 WAL 已依法回收。首次采集以及未完成采集开始新 Attempt 前，均须复核确切已安装的原执行／核验工件；已有 Intent 不能替代这一证明。已完成的历史回执按原身份查回。已在隔离库登记的 0094、0095 采用前向迁移接通通用来源及出处，保留原迁移字节和历史身份。用受保护部署配置和数据库原件约束精确允许范围、实际签发者及来源撤销屏障，直接 INSERT 同样受控。清退根包中直接按供应商选择实现的依赖和入口，逐项核对 CLI、operator、Integration、配置、采集、WAL、SQL、预检和现有调用方。原 V1 采集按历史版本读取。WAL 的编码与 normalizer 取自受核验的来源描述。[授权迁移](../../../database/postgres/migrations/0094_backtest_deployment_authority.sql) · [采集迁移](../../../database/postgres/migrations/0095_official_spot_acquisition_source.sql) · [正式行情与封存](../../market_data_source.md)
7. **已录制行情的选择与读回。** 调用方通过正式 Backend API 选择配对语义库内的一份已发布行情修订，给出标的、Bar 语义／周期及请求窗口。市场数据修订与 Integration 配置修订有不同身份。仅提供标的、日期或“最新”不能形成冻结输入。目录提供原来源和可选修订；若按窗口找到多版，显式选定其中一版。ClickHouse 连接和读写权限由 Backend 存储层持有。对外不登记 ClickHouse 数据源插件或市场身份。读回时先按原来源选择授权核实主体、语义库、原 Integration 及其修订、用途和标的，再沿原 Acquisition、封存修订和 Seal 核对出处。原采集配置中的来源选择和归档中规范 Bar 的来源分别按其原件核对。缺少可证明归属的旧录制可按原历史契约查询，不能凭现存物理行补造回测权限。[行情封存与精确读取](../../market_data_source.md) · [Rust 读取入口](../../../src/market_source.rs) · [冻结身份契约](../../job-execution-contract.md)

   PostgreSQL 目录必须证明该 Market Data Revision 的完整范围、COMPLETE 覆盖、原 Seal、Segment 成员、摘要与物理证明。按目录指定的 Segment 从 ClickHouse 实读并重验物理列、规范事实身份与正文、数据版本、事件时间、可见时间及闭合轴。请求子窗须完整包含于原修订，按原范围核验数据后再裁取，使用既有分钟开盘／闭合边界。保留原 Bar 修订和顺序。数据缺口、查库失败、目录或物理证明不符分别返回对应错误；读取不创建采集、Attempt 或新 Seal，也不切换修订、向插件补拉或重新导入文件。补录须由显式采集命令生成独立记录。[版本目录与 Seal](../../../src/market_source/catalog.rs) · [物理事实核验](../../../src/market_source.rs)

8. **原准备与阶段交接。** 原 V2 的 source 字段绑定 Integration，无法区分重新取数和读取某一封存版本。为第三种输入提议在同一个 `prepare_backtest` 接受版本 3 的录制行情选择。其余策略、发布清单、Generation、原准备命令、未来命令和预约公式沿用原语义。版本 3 的 source 明确携带选择方式 `RECORDED_REVISION`、原来源授权所需的 V2 字段、Market Data Revision 指纹和确切的标的、Bar 语义及窗口；语义库由已认证上下文提供。原修订对应的 Seal、Segment、版本和覆盖以所属目录证明为准。版本、完整选择和时间窗进入规范意图摘要及 ACCEPTED 原正文，在同一持久事务中绑定原预约和回执。受理事务复核与来源授权相同的锁后视图和不可变目录关联；已受理后出现新行情修订无法改变原绑定。新准备的来源资格及撤销采用原关口，供应商网络离线不影响对已封存修订的读取。重放和独立观察先核对主体、原命令及原正文，同命令改修订、改窗口或改输入方式均拒绝。[现有 V2 校验](../../../src/admission/backtest.rs) · [准备文档与冻结关联](../../manual-backtest-strategy-validation.md)

   实施同步调整准备契约、版本化原件编码、精确读者、必要的前向 SQL 约束以及从准备、冻结到 Run 的有效调用方。新旧版本共用原命令锁、原预约和回执关系。V2 字节、指纹、历史读取及两类 origin 继续按原版解释。3.2 验收三种输入各自的正式受理与独立观察，并用已经封存的样本实测三者共用的规则校验。规则选择仍由请求中已钉住的 `release_manifest_fingerprint` 唯一确定。原作业在 READY 前重开其冻结行情及规则，3.3 依原预约把通过校验的输入交给同一 `OnlyAlphaRuntime`。查询型及本地文件型继续要求各自的活动配置和精确授权，local 修订钉住不可变文件清单。

**验收。** 复用现有 Dataset 正反用例及 `storage_admission_observes_exact_backtest_v2_preparation`。测试只传入配置、原件与请求，控制故障并断言公开结果。插件负责外部输入解析和市场规则校验，Backend 负责封存行情读取。三种输入共享同一正式 Backend API、同一套 onlyalpha-dev，沿用八项 Guard 检查及当前源码独立复审。

- **插件查询与文件输入。** 用真实已安装工件证明查询端实际收到了所给标的、时间窗和 K 线周期，核对 2026-12-01 UTC 完整币安官方现货日档的 1,440 根、时间轴、OHLCV、可见时点和来源。CSV、JSONL、Parquet 各从冻结文件取得同一组标准 Bar，用独立预期核对精度、顺序、边界及内容，确认无币安数据源安装也可读取。分别验证错文件摘要、错标的／周期、缺列、时间单位错、截断、越界路径和读失败。用仅有在线 history 能力或另一工件的安装申请冻结输入时，核对拒绝原因及没有本次成功 Seal。
- **相同的市场规则校验。** 让插件查询、本地文件和已录制修订三路的相同规范样本经同一市场规则校验，分别核对实际调用的插件、原工件、规则版本、输入及结论。提供不相容的市场插件、规则覆盖缺口、结构正确但违反所选市场周期网格的 Bar，要求独立观察到校验拒绝且输入不具备启动资格。验证更换数据源不会隐式更换市场规则，更换规则须重新校验。本轮以样本上的真实校验结果为证，真实启动与统计在原执行阶段验收。
- **本地来源正式受理。** 在 `storage_admission_observes_exact_backtest_v2_preparation` 中，以 local 自己登记的产品类型、source ID、环境、确切 Integration 修订和文件清单提交原 V2 准备。仅有币安来源授权时拒绝本地请求，授权方独立查证无该次回执或预约。经部署入口给同一主体签发准确的 local 授权后，通过同一正式 `prepare_backtest` 取得 ACCEPTED，用独立会话按原准备命令查回相同的回执、未来命令及预约 Run。反向使用 local 授权选择 Binance 也须拒绝。在 3.3 按三路原预约分别执行，以相同规范 Bar、策略、冻结规则及初始状态核对订单意图、成交、资金与权益统计；第三路引用已有采集与封存，各 Run 和回执保留自己的身份。
- **已录制行情正式受理与恢复。** 在同一具名准备场景，经正式采集产生 12 月 1 日的原修订 R1。关闭供应商连接、撤去原导入文件的访问，保留有效读取授权及行情库。在同一正式入口选择 R1，独立核对原准备回执、未来命令和预约 Run。另一次已授权的发布产生同标的同周期、覆盖同窗的 R2 后关闭原会话，原 R1 命令仍读回其原指纹、Seal 和回执；同命令改选 R2 冲突，新命令可明确选 R2。以来源和获取记录观察证明本次读取没有增加采集、Attempt 或 Seal。与独立官方期望逐根比对 R1 的 1,440 根及固定子窗的首末、数量、正文摘要和规范时钟。通过既有 Dataset、准备和存储故障场景覆盖越权／错语义库、错来源／标的／周期、窗口越界、缺 Seal、缺物理行及行摘要错配；读失败保持不可用。无资格或目录选择错配时无新受理，已受理后实读缺证仍可查原回执，但不能签出可回测证明或进入 READY。对未授权和不存在的选择避免泄露原记录。3.2 实测冻结读取与规则交接，实际 READY、启动和经济结果依 3.3 起的原关口结算。

  - **证明实际读取所钉修订。** 经正式发布取得同一标的、周期、窗口的 R1 和 R2，确认两者各有独立的 Segment，记录各自的物理证明。两版可以含相同的 Bar 正文。沿现有按 Segment 选择的物理读故障夹具，仅使 R1 独有的 Segment 无法完整读取，保持两版 PG 目录／Seal 及 R2 的物理数据完好。关闭原会话，经正式 Backend API 重开原准备并实际读取 R1 作为规则校验输入，此时必须报告原 Segment 缺证或不可读，不能交付合格 Bar。独立观察仍能取得原 ACCEPTED 回执和预约。同一故障期间，明确指向 R2 的获准准备能够实际读出并通过规则校验。恢复 R1 的原读路径后，按原 R1 准备读回原 Segment、完整分钟轴及规则结果。三次取数都检查实际 Segment 请求及所属修订，排除用最新 R2 填补 R1 的可能。[现有按 Segment 控制的读故障夹具](../../../test/storage/research_dataset/fault.rs)
  - **证明回放独立于已回收的录制日志。** 核对 R1 对应的物理写入、校验及 PG 封存均已完成，依现行契约确认该 WAL 段已具备回收资格。在隔离读端使这一段 WAL 不可访问，保留 R1 的目录、物理证明及 ClickHouse 行，供应商与原导入文件仍不可访问。用新 V3 准备明确选择 R1，实读并核验原 Segment、1,440 根标准分钟 Bar 和同一规则结论，另用独立会话查回原回执。前后核对同一作用域的采集、Attempt、Seal 和原修订，确认没有再次取得或写入行情。夹具只控制该段可见性，其他录制和恢复任务继续使用自己的 WAL。[WAL 回收条件与历史行校验](../../market_data_source.md)
- **规则切换与恢复。** 在同一 Generation、策略与数据源下，由部署 owner 分别签发选择有效规则 A、B 的两份版本化清单，两份指纹必须不同。用 A 受理原准备，首次规则校验之前把部署的当前选择切换到 B，关闭原写会话并恢复。以原命令及原清单重建 A 的绑定、校验与预约；移除 A 时查明缺证、不能进入 READY，原 ACCEPTED 回执仍可查。恢复确切 A 后可继续。钉住 B 的新准备用 B，交叉替换工件或规则快照应拒绝。3.2 验证原准备、独立查回及已封存样本的真实规则校验；原作业的 READY 与启动在 3.3 依同一证明复验。
- **来源修订、失败与重入。** 在同一具名准备场景依次发布 GLOBAL 配置 A、B，仅改变获准的 timeout。活动期间各经统一 API 使用相同的四份指纹和整日窗口导入，按各自原命令重放，独立观察到不同采集 ID、修订及出处。交叉核对双向拒绝。逐根比较归档来源、版本、事件与可见时间、规范正文、事实 ID 及摘要，合并仍为 1,440 个事实 ID。分别验证 US／Spot Testnet 配置、错误成员、未关联日档以及另一有效修订的拒绝。已提交 Intent 但尚无 Seal 时，移除或替换原工件后重入应拒绝，恢复同一正确工件后才可沿原 Intent 接续。授权撤销和准备仍按两种提交顺序验证。

- **单写者下的停用、切换与首次准备。** Integration 停用、当前修订 CAS 和首次准备共用 Backend 的 Node 写会话及 `ControlWriter`。三个操作仍锁定原 `integration_id` 对应记录，在 `READ COMMITTED` 中按锁后的新语句读取活动状态和精确当前修订，持锁至提交。保持命令、来源授权、Integration 与 Generation 既有锁顺序。经正式 Backend API 分别验证停用和 A→B 切换的两种提交顺序。夹具用独立物理会话持目标 Integration 行锁，以 PostgreSQL 等待事实确认先行请求到达该行。后续请求通过同一 Backend operator 调度，确认其请求已到达，随后释放夹具锁。提交顺序以原回执和独立观察到的持久状态确认。另以第二个 Backend 进程实测写会话租约，持锁期间其新命令返回 `UNAVAILABLE`，独立读端确认无新增准备或预约。首写者释放后，新写者用同一请求和身份按已知状态继续。来源撤销两序仍用专用部署写会话与 Node 写会话，在 PostgreSQL 观察来源授权范围内的实际等待及提交。 [Integration 的活动状态与修订指针](../../../database/postgres/migrations/0033_integration_configuration_authority.sql) · [Node 写会话租约](../../../src/storage/postgres/session.rs)

  变更先提交时，使用 A 的首次准备返回冲突，独立观察确认该请求未受理且未绑定预约。准备先提交时，变更后按原命令查回并重放同一份 A 回执和预约，另一个使用 A 的新命令返回冲突。切换到 B 后，使用 B 的新命令在授权前被拒，按同一精确作用域签出 B 的授权后可按原请求受理。四种顺序及租约用例均通过生产入口提交业务命令。夹具只持事务锁，独立会话查证当次命令、回执和预约。

##### 3.2 补充 Backtest V2 验收用发布清单

`release_manifest_fingerprint` 原来引用独立发布清单。当前纯 Rust Backend 已有 Artifact2、实际 Linux ELF、完整安装证明和 Runtime Generation 账本，现行发行规则尚无产品宿主发行组合。本次申请在原 `onlyalpha-dev` 隔离语义库内补一个可核验的版本化本地发布清单，由现有 Runtime Generation 部署 owner 通过获准的显式部署入口签发。适用范围是 3.2 的 `BTC_SPOT_NEXT_OPEN_BACKTEST_V1` 准备受理。实现时补充现行 Backtest 准备契约及 ADR 0117 的原生接线说明，保留旧发布清单与历史 V2 回执的身份、正文及原读取语义。 [发行现状](../../release-versioning.md#发行选择与证据) · [ADR 0117](../../adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#native-rust-research-input-admission)

- **签发。** 现有部署 owner 核对实际语义库、部署授权、目标 Generation 的完整账本和 READY 安装，重开 Artifact2、原安装与验证证据，核实实际加载的静态 ELF 及保存的原工件。按固定版本和规范字段生成清单，正文绑定语义库 UUID、获准用途和准备 profile、Artifact2 manifest 指纹、原 ELF SHA-256／大小／目标／版本、Runtime Generation 指纹、安装证明指纹及原验证证据指纹。用现行规范编码计算独立 SHA-256，即本地输入中的 `release_manifest_fingerprint`。重用原受保护文件根、锁和原子发布能力，按清单摘要不覆盖发布并同步目录。相同输入重读同一正文；发布未知时按原摘要复验，正文不完整或不匹配时拒绝使用。清单的签发沿用部署 owner 权限和文件保护。 本次把市场规则选择纳入新签发的本地清单版本 2。部署 owner 从受保护的 profile 明确选择市场规则插件和快照，核对实际工件与只读规则原件后，保存其版本、精确 WIT world、工件 SHA-256、规范规则配置及快照指纹、适用市场／标的／区间及模拟口径。全部成员纳入同一清单规范摘要，按原身份保留对应工件和规则原件。相同 Generation 可以签出选择不同规则的不同清单。已签发的版本 1 和历史准备继续按原格式独立读回；缺少唯一规则选择的清单仅可查历史，不能为新的准备提供规则证明。
- **受理。** 首次准备使用请求明确钉住的清单摘要读回同一版本和完整正文。按原账本生命周期屏障复核已安装映像、语义库、适用 profile、Generation 状态与 `expected_active_generation`。本阶段正例要求清单声明的 Generation、加载映像所属 Generation、账本当前激活 Generation 三者一致。保持该屏障直至原 PostgreSQL 受理事务提交结果确定，保护验证到落库之间的激活竞态。已受理请求先按主体和原命令核对精确原正文与回执；独立观察只查原历史关系，后续激活不会改写原准备。历史发布指纹继续按原格式解释。清单使用现有部署 ownership 和 Generation 账本，不新增激活指针或发布流水线。正式产品发行、生产部署和 Backtest 执行能力归后续独立授权。 首次受理须以请求中的清单指纹核对该版本 2 清单及其已签发凭证，按其规则引用重开工件、配置和快照。三种回测输入共用这条规则绑定。已接受的命令先查原受理关系；后续准备、执行和恢复均不能按部署当前默认值替代原清单。
- **验收。** 在同一台 Mac 的现有隔离库上以两份真实 Linux ELF 独立复核清单全部成员及摘要。经部署 API 签发、重放和独立读回。经正式准备与观察 API 验证正确清单能生成原回执，错误或缺失清单、正文错配、另一可核验 ELF、跨语义库、错误 profile 或过期激活前任均不能受理。使用实际 A→B 激活验证新请求应拒绝旧 A 清单，A 已受理的原请求仍可独立查回。延续已登记的 `storage_admission_observes_exact_backtest_v2_preparation` 与原八项检查。

- **持久性确认。** 清单首次发布先同步原文件，再原子挂接并同步完整目录链。新受理在同一个生命周期保护范围内，使用已核验的原文件句柄确认其身份和字节，完成必要的原文件与目录链同步，并复核仍是同一原件，再允许 PostgreSQL 受理提交。复用现有保护目录的原身份同步能力。文件虽可见但持久性未能确认、同步失败或路径身份变化时拒绝新受理。显式部署重放只按原摘要查验并重新同步；恢复后保持原清单身份。验收控制真实文件发布与同步之间的故障，要求未能确认同步时不产生正式准备回执，完成同一清单的同步恢复后才可受理。文件故障夹具只控制 I/O，签发与回执观察均走正式入口。 [现有发布和同步边界](../../../src/storage/protected_files.rs)
- **签发权限验收。** 同一具名场景用完整正确的工件和清单成员验证普通业务主体或只读身份仍不能签发，且独立观察确认没有新清单。普通 Backend 启动和业务准备只能消费精确已签发的清单。签发从部署入口受信的授权上下文取得，业务命令、普通 Node 写会话或请求字段均不产生签发权。授权部署 owner 的签发结果须可由独立入口按原摘要读回。

##### 3.2 部署 owner 的最小权限登录

现有 Generation 部署命令和普通 Backend operator 都从 `ONLYALPHA_OPERATOR_SUBJECT_ID` 读取主体，并通过同一 Node 登录访问 PostgreSQL。配对库 `onlyalpha_s32_01a259e3_test` 已有 Node、Builder 和 Reader 三个应用 LOGIN。仅凭主体字符串无法区分部署进程与业务进程。本次申请在同一套 `onlyalpha-dev` 为现有部署 owner 增加一个独立的 PostgreSQL LOGIN。授权限于本语义库的本地 Backtest 准备清单和精确来源选择。 [现有部署入口](../../../src/runtime_generation/operator.rs) · [实际会话核验](../../../src/storage/postgres/session.rs)

1. **配置身份与凭据。** 隔离库配置者在现有配对库中登记实际 LOGIN 身份、部署主体、语义库 UUID、用途和启用状态。配置由原部署管理权限维护。部署 LOGIN 及全部应用角色均无权修改该登记。显式签发或来源授权命令单独取得短期部署进程的连接配置，每次开独立物理会话，核对实际认证、`session_user`、有效角色、后端连接身份、数据库、语义库及登记的主体。请求字段、环境里的主体名称和连接自己的会话参数都不能授予资格。目标库名、预期主体和语义库由受保护部署配置独立提供。普通 Backend、只读观察、构建容器和计算子进程均不获得部署密钥、密钥挂载或可继承的部署连接。已获准的同一隔离环境按进程用途分别注入凭据。日志、源码、镜像、命令参数和冻结工件中均无凭据。
2. **限制数据库权限。** 原部署配置者执行具名迁移、登记与凭据配置。为该 LOGIN 仅授目标库连接、必要的 schema 使用、精确归属与授权记录查询、追加本地清单签发凭证和追加来源授权／撤销记录的列权限。签发者列由数据库从真实 `session_user` 写入，调用方无该列写权。约束绑定原语义库、部署身份、操作作用域及原内容指纹。授权原件不可覆盖。Node 对这两类授权原件仅可查询；业务表、Run、Receipt、来源行情和 Generation 激活仍走各自原有 owner。部署 LOGIN 无业务表写权限、对象所有权、建库建角色、授权选项、提升权限或切换为既有角色的能力；既有应用角色也不能切换为该登录。预检同时核对直接、继承、PUBLIC、函数及列权限，以及实际对象、约束和迁移校验和。配对库以外不授本次能力。 [登录权限](../../../src/storage/postgres/login.sql) · [原权限预检](../../../src/storage/postgres/grants.sql)
3. **绑定授权与原件。** 清单正文继续由原 Generation 部署 owner 在生命周期锁内生成、按摘要发布并同步。独立登录在同次操作中追加仅含精确语义库、用途、profile、Generation、清单摘要及签发身份的授权凭证。文件与凭证分别证明内容和签发权。先确认文件与目录持久，再提交凭证，持生命周期锁到提交返回或进入结果未知处理。独立观察和新准备同时复核两件原件。只见其中一件、关联错配或未能读证时不能据此受理。文件同步后数据库提交前中断可由有资格的原部署入口按同一摘要恢复；提交应答丢失时先独立查原凭证与原文件，使用原唯一键收敛。对已受理准备，仍按原命令及原回执查回。
4. **来源授权与撤销。** 使用同一部署登录在 PostgreSQL 中处理对业务主体的来源选择授权，原件钉住所属语义库、主体、Integration 及不可变修订、来源、环境、标的和操作。独立核对已发布 Integration 与经插件导入的官方归档之间的原采集关联。对同一作用域串行登记授权和撤销，依据原操作身份查回结果。新准备在原受理事务内按同一屏障重读有效授权并保持至提交。部署资格撤销也与正在签发的事务按该资格的同一屏障排序，取得屏障后以新语句复核有效登记与物理会话。关闭旧连接、命令结果未知和主体复用不能绕过这次核验。禁用 LOGIN 后另行撤销受保护登记，使已建立的连接也不能继续出具新授权。
5. **实测与结算。** 在原 `--preflight` 和 `storage_admission_observes_exact_backtest_v2_preparation` 中验证两份真实 ELF、同一配对库和正式 Backend 入口。正例用专用登录签发、独立查原清单、授权精确来源、完成原准备及回执恢复。反例给 Node 完整正确的输入和与部署者相同的显示主体，分别用 Node、Reader、Builder 实际登录试签发及授权，断言均拒绝，独立观察确认没有新签发或授权原件。验证请求伪造身份、替换连接、错库、角色继承越权、签发者缺席及已打开会话的资格撤销。另验发布文件后提交前失联、提交后丢答复、同一来源撤销与新准备并发的两种先后顺序；重放只产生一份原凭证和原回执。管理员只做受控前置配置，功能正例使用最小权限身份。采用现有测试对公开入口的调用、真实连接故障控制和独立观察，沿用原八项检查及独立代码复审。

授权记录的数据库写入保护与资格配置的更新保护共用事务锁，持锁后的检查以真实登录、启用的登记和用途为准。保护须覆盖直接 INSERT，检查触发器启用状态、固定函数正文和受保护的名称解析路径。部署会话中途失效不得转用 Node 写入。对未知提交，独立读者取得原操作屏障并读完整原件后才可判断已提交或确定缺席。凭证唯一键按语义库、用途和清单摘要定位；来源授权保留原操作、精确授权作用域和有序的授权／撤销关系。旧清单、旧准备与已完成回执继续按原版本解释。两份新工件均按本次新授权路径实测。

**撤权后的旧事务。** 数据库写保护在直接 INSERT 和正式命令两个入口均要求事务隔离级别为 `READ COMMITTED`。写保护使用 `VOLATILE` 触发器，先按数据库维护的资格键取事务锁，再用独立 SQL 语句取得新快照读取该登记，保持锁到本事务结束。来源作用域采用同样的锁后查证。资格维护和对应撤销持相同键的排他锁。通过现有预检入口做数据库权限专项探测，分别在 `REPEATABLE READ` 和 `SERIALIZABLE` 中建立撤权前的快照，以另一物理会话提交撤权，再让旧事务尝试写入，要求数据库拒绝。另让合法隔离级别下的写者在撤权锁上真实等待，释放后必须读到撤销。故障夹具只保留真实事务与控制提交顺序；正式签发和来源选择走部署／业务 API，独立观察确认零新增。用确定的锁等待事实定位，不用延时推测先后。 [PostgreSQL 18 事务隔离](https://www.postgresql.org/docs/18/transaction-iso.html#XACT-REPEATABLE-READ)

**凭据交付实测。** 在现有 `scripts/func_test.py` 的宿主编排中，将短时部署进程与普通 Linux 验证进程置于分开的进程与挂载命名空间，同用获准镜像、冻结 ELF 和原数据库网络。仅给部署进程挂载权限受限的专用凭据文件，连接配置显式读取这一文件。普通进程按用途白名单传环境并关闭无关文件描述符。普通验证容器、构建容器及其子进程均看不到该文件、相同凭据的其他路径、部署连接和可代其启动部署命令的控制端口。由宿主测试编排调用真实部署二进制；业务夹具只持公开的输入和回执。原门禁检查实际启动的部署、普通 Backend、独立观察、构建和本阶段已有子进程的环境键、挂载、可读权限和继承句柄。分别验证只有部署进程可用部署凭据建立经认证的连接；普通进程即使采用相同主体名和相同工件也无法取得该配置或调用签发。通过原启动路径对误注入凭据定位符或继承句柄做负例，要求拒绝启动或拒绝验收；输出只记录进程用途、存在性、权限及结果。3.3 的 Worker 在其接线阶段沿用同一启动隔离验收。 [现有 Linux 验证入口](../../../scripts/func_test.py) · [进程启动边界](../../../test/storage/research_operator.rs)

本次权限调整只申请上述登录、该库的授权记录、必要 ACL、预检及部署入口接线。获批后才在现有配对库配置新身份。3.2 的结算条件为同一源码通过八项 Guard 检查并通过独立代码复审。3.3 从该结算点之后开始。

##### 3.2 独立复审修复与复验

停用及切换采用上文单写者验收。以下工作落实原 3.2 的生产行为与实测要求，在同一 Mac `onlyalpha-dev` 上执行。测试只控制前置条件、故障或顺序，并通过正式 Backend 入口断言业务结果。沿用八项检查、当前源码独立复审和五阶段顺序。Constitution Impact 为 NO，写权、历史事实归属和阶段边界由原 owner 负责。

| 发现 | 实现及通过证据 |
| --- | --- |
| `S3-ADMISSION-READ-ERROR-SEMANTICS` | Research 首次准备锁内复核原因子发布时沿用因子 owner 的错误转换。有效主体分别遇到缺证、正文损坏、读端不可用时返回 `MISSING_EVIDENCE`、`CORRUPT`、`UNAVAILABLE`，确切权限拒绝返回 `DENIED`。以正式准备入口和受控读故障定位到锁内复核，查证无新回执或预约。恢复原读端后用原命令和正文重入。 |
| `S3-ADMISSION-OBSERVATION-AUTH` | 使用下面定义的本地准备观察结果。以两个各有独立策略、来源及准备资格的主体，通过正式入口对比空闲命令、他方准备命令及他方未来预约，分别覆盖对方已提交及仍在途。保留本主体的精确回执、正文错配、锁忙和读证错误。全局身份唯一性继续由正式写入口验证。 |
| `S3-DEPLOYMENT-REVOKED-HISTORY` | 区分当前签发资格与历史原凭证的读回资格。在新 Node 会话以及独立观察中，撤销唯一部署登记后仍可查回原发布和原 ACCEPTED 关系。正式签发与授权继续核对真实登录和启用登记。以独立会话证明撤销拒绝新签发、既有历史可查，隔离夹具恢复同一登记后复验。 |
| `S3-BACKTEST-RELEASE-ACCEPTANCE` | 已有同一 ELF A 钉住规则 A/B 的场景继续保留。另对实际 ELF B 签发并独立查回自己的清单，经正式 CAS 从 ELF A 激活到 ELF B。此后旧 A 清单不能受理新请求，原已接受 A 请求仍返回原回执和预约，精确 B 清单可以受理新请求。收尾按原激活回执恢复测试环境。 |
| `S3-DEPLOYMENT-ISSUANCE-EVIDENCE` | 按原权限和持久性条款，以实际 Node、Builder、Reader 登录分别覆盖清单签发和来源授权拒绝，独立核对无新增原件。实测原 issuer 会话撤权，以及发行操作在原文件同步后、数据库提交前断开和提交后丢回执。独立查证文件及凭证，由原正式签发重入确认唯一结果。隔离进程日志仅输出身份和故障元数据。 |
| `S3-SOURCE-NEGATIVE-EVIDENCE` | 正式入口补市场规则不相容、规则覆盖缺口及合法结构的 Bar 违反市场网格。仅安装 local 及规则工件时实测 CSV、JSONL、Parquet，覆盖错摘要、错标的或周期、缺列、错误时间单位、截断、越界路径及不能读文件。用只有某一来源精确授权的主体，双向证明跨来源请求拒绝且无回执和预约。沿用整日 1,440 根官方样本和独立期望。 |

**本地准备观察的证明范围。** `observe_backtest_preparation` 使用独立的 Backtest 准备观察类型。`ACCEPTED` 只返回当前认证主体、原命令及完整原输入相符的既有回执。`NO_PREPARATION_FOR_SUBJECT` 表示在当前语义库和当次观察屏障内，经验证的主体及精确授权输入没有本主体的准备记录。调用方保留原意图，按原命令继续观察。`UNRESOLVED` 保留本主体的观察屏障忙或结果未定。同主体的命令和预约错配、缺证、损坏、不可读及实际无权分别沿所属契约返回。已受理的原回执在来源授权变更后仍可按原身份和原正文查回。

本地观察用绑定语义库、认证主体及原准备或未来命令的事务屏障查证，同一准备的写事务持有相同的主体范围屏障。保留已有全局命令与预约锁作为正式写入的全局唯一性与冲突裁判。不同主体的稳定占用或在途锁等待，在本地观察中与该主体名下空闲命令得到相同的 `NO_PREPARATION_FOR_SUBJECT`。按两条身份分别验证原准备 ID、未来预约 ID、在途及恢复后持久状态。`observe_run` 仍负责未来原命令观察。第 4 阶段的正式 HTTP `NOT_ACCEPTED` 仍须单独持原命令屏障，证明 canonical Binding None 且没有操作行。本地准备观察的主体内缺席与 HTTP 的全局结论使用不同类型和状态。 [Backtest 原命令契约](../../manual-backtest-strategy-validation.md#preparation-and-original-identity)

单写者四序以依赖活动配置的 V2 首次准备取证。V3 已录制行情继续按原冻结修订与精确现行读取授权判断。

实现后先复验受影响的真实用例，再冻结同一源码执行完整 Guard。独立复审逐项核对原日志与持久证据，3.2 所有发现关闭且 Guard 记录通过后，进入 3.3。

##### 3.2 配对验收数据容量恢复

隔离库 `onlyalpha_s32_01a259e3_test` 已累积 200 个私有因子资产，达到正式因子确认的库存上限。当前 Guard 第六项在 Linux 的四个用例中确认新资产均返回 `UNAVAILABLE`，单独复验同样失败。库存上限继续按现有行为执行。 [因子确认库存检查](../../../src/factor_confirmation/authoring.rs#L200)

1. 在现有 Mac `onlyalpha-dev` 的 PostgreSQL 和 ClickHouse 实例内新建一组本轮专用的逻辑命名空间，配置一套新的 `_test` 库、语义库 UUID 和配对的受保护文件根。保留原配对库、原件及日志供查证，后续验收写入只使用新配对。复用现有容器、卷、回环端口和内部网络。Constitution Impact 为 NO。
2. 管理员按现行迁移和既有最小权限范围配置新配对。Node、Builder、Reader、ClickHouse 按实际用途隔离，部署签发者仅获该新配对的显式资格，凭据仍由各进程独立领取。初始化后只读确认因子库存为空、两库与文件根的身份匹配。保留原预检的正反例及退出规则。
3. 使用冻结源码的两份真实 Linux ELF，经正式 Backend 入口重新安装并激活 Generation，使用原官方 Binance 样本和已有格式夹具重新生成采集、封存、市场规则发布与授予的前置证据。准备、Run、Receipt 和观察证据由本轮正式入口实际产生。原配对的引用、原回执和通过记录保留原语义库归属。正式用例的第一项写入前记录因子库存和本轮配对身份，同一轮 Mac、Linux、独立部署与配对用例均核对这一组身份。
4. 在新配对上执行原八项 Guard 与同源独立复审。使用正式入口验证此前四个失败用例和此前未进入的 Mac／Linux 配对场景，保留本轮前后库存计数和真实退出码。源码、工件、回执及日志随该轮绑定。各项时限按检查清单执行，测试断言、生产限额、五阶段顺序和结算标准维持现行约定，全部通过后进入 3.3。

##### 3.2 Guard 第六项执行时限

源码 `14180a51f820ac177060091d1066891706b76c83e9aefeac4398c63ca6d6aa98` 的第六项中，只读预检、Mac 11 项及 Linux 11 项均通过，实际分别耗时 17.58、888.37 和 2,164.10 秒。随后执行的 Mac 配对用例达到 3,600 秒总时限时被中断，Guard 退出码为 `124`。用该轮保留的 Linux 原命令上下文单独复跑，Mac 配对用例通过，耗时 529.01 秒。四批测试合计 3,599.06 秒，整个检查还包括启动、用例发现、工件校验和收尾。

第六项 `storage-admission` 的总执行时限改为 4,200 秒。仍在同一配对环境串行运行原用例，保留实际退出码。全部八项以当轮 Guard 结果结算，随后对同一源码和对应工件做独立代码复审。其余七项时限、检查顺序、用例与断言、生产命令和锁等待时限、五阶段结算标准均按原约定执行。Constitution Impact 为 NO。

### 3.3 认领、执行与恢复

按 [3.3 §24.11](2026-12-12-backend-stage-3-3-worker-linux.md#2411-按二进制验收-worker) 和 [ADR 0159](../../adr/0159-linux-container-deployment-and-verification.md) 恢复开发验收。3.2 的分片和环境装配只作历史上下文，原断言和原件保留，按实际工件与角色验证。

Worker 实库接管按 [3.3 §27](2026-12-12-backend-stage-3-3-worker.md#二十七实库接管按需回归)归入按需执行的 issue 测试。未选择时，接管专项不阻塞 3.3，也不计为通过。以下认领、执行与恢复的业务约束仍须满足。

- 在 `src/` 以职责拆分应用用例、输入装配与 Worker，按实际调用定目录。复用原 research/backtest Run 和 Attempt 表。认领、续租、终态及接管校验原 Run 修订、活动 Attempt、Worker、Generation，以及 Research 的 `attempt_number` 或 Backtest 的 `fencing_token`。按既有顺序锁原 Run／Attempt 后再取 PostgreSQL `clock_timestamp()` 判断租约，包括锁等待期间过期。用短事务完成认领和恢复 CAS，计算期间不持 Run 行锁。原 Claim 提交未确认时不派发。新 Attempt 前锁内确认原发布结论，旧 Attempt 过期且按现行规则可接管才执行。 [锁后时钟与续租参考](../../../database/postgres/migrations/0050_chart_native_execution_entry.sql)
- 本阶段提供真实宿主进程入口 `OnlyAlpha worker`，由根 CLI 启动并监督有限作业。控制宿主启动时取得 ADR 0104 的 PostgreSQL 单写会话锁，确认同一 `AuthoritySession` 后接收应用命令、认领和发布。第二个控制宿主持有者未释放前拒绝启动。两个计算执行端可以竞争同一宿主的工作，计算端没有写权限。并发受理通过同一受权宿主的两个应用调用实测，测试连接可只持精确锁构造争用，不作为第二写者。恢复观察的写侧角色仍在当前持原单写锁的 AuthoritySession 临时切换，独立冷读用 job reader。原写连接撤销后，新会话只有重新校验并取得原单写锁才可继续观察和接管。
- Claim 确认后，由控制宿主在进程内签发私有 DispatchPermit，绑定原 Run、Attempt、Worker、fence、Generation 和冻结输入。同一正式二进制受宿主启动为计算子进程，使用继承的专用匿名管道交换有界的输入与候选结果。宿主构造无业务写凭据的子进程环境，进程消息不能反序列化成 Claim、DispatchPermit 或 CompletedJobCandidate。宿主核对实际子进程工件及原绑定，校验生产 Runtime 返回的真实完成事实、轨迹和结果，并确认该原进程正常退出并成功回收，才签发不透明的发布候选。失败、超时或断流按原 Attempt 收尾，未确认回收时保留原进程句柄与容量，拒绝发布。正常和重启场景通过实际 `OnlyAlpha` 二进制和已授权的应用边界运行，等待 `READY`／已确认认领等真实生命周期事实，使用有界 IPC 或数据库锁定位，不增测试开关。
- 测试先在进程内启动生产 Backend 的单写控制宿主，经真实 Rust 应用 API 受理并确认原 Run。随后该宿主关闭受理、完成自身收尾并释放写锁。测试启动实际 `OnlyAlpha worker` 加锁，执行已持久化的原 Run。下一次接管重复同一宿主生命周期。这样，第 3 阶段验收不依赖第 4 阶段传输，也不需要另一套提交程序。并发提交回归留在进程内生产应用入口。
- CH 的已封闭行情从 owning reader 按确切原版本、Seal 和 segment 读取并核对完整正文、标的、轴、范围、行数和内容摘要。PG 证书、定义、策略工件及参数按原身份精确读取，遵守取数与内存预算。Research 用向量 Runtime 和统计库，Backtest 用公开回放及完成验证入口。只用受控冻结数据证明归属、执行和恢复，二者各自产生规定成员。Worker 退出后由新 Attempt 重算原冻结输入，临时结果留内存。缺工件、版本或输入时显式失败或等待，不读最新替补。Research 按现行纯因子契约冻结绑定，移除实际接线路径已退役的 Research 策略字段和信号图。尚缺正式 owner 时在所属层补足并核对契约，禁止夹具签发 READY 或完成。
- 按需专项 `STORAGE-TAKEOVER`。同一合法宿主下用两个计算执行端竞争一份认领。另在真实宿主或执行端已持久化 Claim、尚未发布的窗口结束原进程，观察原连接消失、租约与单写锁，控制宿主故障时由新宿主先取得原写锁，再以另一 Attempt 保持同 Run、原冻结输入及 Generation 完成，验证发布前候选已正常 join。单列仍存活但丢失所有权时的迟到结果，旧 fence 续租、终态和发布全部拒绝。验证健康续租不被接管、第二写宿主被拒绝、丢失单写锁关停写入、续租锁等待跨过过期时点、Claim 提交结果未知不派发、取消与完成竞态、有限 Attempt 耗尽及无替换数据。应用用例和内存 Runtime 的测试不代替真实进程退出与接管。

### 3.4 原子发布与独立读回

- 在原 AuthoritySession 物理连接的合法 publisher 角色作用域内，使用 0078/0085 及相关角色、Research 因果关联迁移。只接收原 Claim 和实际执行结束签发的不透明候选。锁定原 Run，重新核对配置、当前 Attempt、租约和 fence。Research 保存 CALCULATION_VALUES、STATISTICS、RESEARCH_REPORT、CAUSAL_EVIDENCE。Backtest 保存 EXECUTION_FACTS、ECONOMIC_RESULT、CLOSE_CURVE、CAUSAL_EVIDENCE。冻结版本、成员描述符、正文、摘要及现行 `PG_JOB_RESULT_V1`、唯一发布、获胜 Attempt、Run 终态一起提交。运行内未齐备、取消及失败无正式部分结果。WAL 保留现行 `fsync`、`full_page_writes`、事务内至少 `synchronous_commit=on` 的要求。
- 恢复观察在持原单写锁的 AuthoritySession 内切换到合格角色。原连接失效时先撤销，再以重新取得单写锁的新连接观察。按同一原 Run 在事务内 `FOR UPDATE NOWAIT`。锁忙保持 `Unresolved`，可完整读到发布才确认为已发布，获锁并完成核对后才签发 `ConfirmedUnpublished`。重用原获胜许可和相同内容返回 `AlreadyPublished`，异正文冲突，其他 Attempt 返回 `OwnershipLost`。独立 job reader 用另一低权限 LOGIN、只读 Repeatable Read 精确读取，按授权复验绑定、所有成员的实际正文、轴及摘要、唯一赢家和终态。冷读不依赖 Writer 连接或 Worker 在场，不运行引擎。
- 同一读取快照内对照两类 Run 记录的正式发布引用与清单，复核 Research Run 的原 CAUSAL_EVIDENCE 摘要全集。实施时把以下当前纯因子公式写入现有有限作业／发布契约，由一个类型化科学身份实现供生产方和冷读方复用。科学身份为现有 canonical SHA-256 编码的 `[语义版本, 科学计划摘要, 科学内容摘要]`，语义版本采用 `ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_RESULT_V1`。科学计划分别绑定原 Dataset 科学快照、精确行情轴及样本范围、规范化因子定义与精确参数、算子及数值语义、规范化 TargetExpr 和统计计划。科学内容从实读的 CALCULATION_VALUES、STATISTICS 类型化正文取逻辑键、语义版本、轴、顺序、精确值和缺失/统计状态，按现有 canonical 规则排序成员并保留序列点顺序。RESEARCH_REPORT 校验对这两类内容及科学计划的精确引用；整份报告的运行元数据及 CAUSAL_EVIDENCE 进入发布关联与冷读校验。Run、Attempt、时间戳类运行观察、Worker、部署工件和回执属于发布或执行归属，行情轴时间仍进入科学内容。缺失、合规格式的科学身份错配或 Run 发布引用不匹配均拒绝。保留原历史证据的解释，当前纯因子 reader 只接受本公式对应的正式内容。 [Research 发布身份约束](../../../database/postgres/migrations/0084_research_result_scientific_identity.sql)
- 关口 `STORAGE-COMMIT`。本机受控 pgwire 代理只用于测试进程与获准 PG 测试库间的实际连接。一次绑定 `127.0.0.1:0` 并传出真实端口，使用确定时点和有界通道，按实际协议处理消息边界。分别验证 COMMIT 未转发且原事务回滚、事务保持原 Run 锁、服务端发出带 COMMIT 标签的 CommandComplete 后成功回执被截留并断连。代理不得改写业务 SQL、生成模拟回执或改变正式应用分支。测试使用获准的明文回环隔离连接或已授权的测试 TLS 端点，不能通过降低实际服务安全要求取得证据。服务端是否完成由原消息和独立连接读回共同确认。前窗证明无发布、无结果成员和成功 Attempt，中窗为 Unresolved，后窗调用端收到 `OutcomeUnknown` 而新 reader 找到唯一完整发布。连接释放后重新查原 Run，覆盖取消和关闭，禁止将未知写成失败或重试。
- 中窗有两项直接证据。代理让原发布事务继续持有 Run 行锁和宿主会话写锁时，独立低权限调用按已授权的原 Run 观察，当前无完整发布且不能取得合格写会话，状态为 `Unresolved`。该调用不尝试另开业务写连接。原事务结束并释放单写锁后，新控制会话才能做权威 `NOWAIT` 观察，分别验证释放后成功、回滚的收敛。另用隔离测试连接只持原 Run 行锁，控制宿主仍是唯一写者，实测 `FOR UPDATE NOWAIT` 自身遇忙返回 `Unresolved`。普通 SELECT 缺行在两种路径均不能证明未发布。
- 关口 `STORAGE-COLD-READ`。停止实际 Worker 并关闭写端连接后，从独立低权限读端核对两类结果的四成员及正文摘要、获胜 Attempt 和原 Run。覆盖缺成员、摘要或正文错配、两类 Run 的发布引用错配、非赢家和越权的明确拒绝。另构造成员及摘要均合法、Research Run 科学身份为另一有效 64-hex 的隔离反例，读者必须拒绝。测试原数据污染仅在隔离夹具中，正式不可变约束也须实测拒绝 UPDATE/DELETE 和孤立成功终态。通过预先固定的输入和独立预期核对内容，不用相同输出互相比对替代正确性。
- 科学身份回归使用独立固定的规范正文与期望摘要。两次同输入、同科学计划的不同 Run 取同一科学身份及各自的发布身份。改变确切参数、样本轴或实际统计值的受控场景须使对应科学身份变化。运行观察变化的正例与伪造合法摘要的反例分别实测。

## 阶段结算

- 在根 `tests/support/preflight/` 与 `tests/support/storage/` 登记显式 Cargo 测试目标。通过根 Backend 的实际连接栈、正式应用 Rust API 或实际 Worker 进程调用。测试只准备数据与权限、控制进程／连接和断言结果，生产用例、事务控制与回测计算分别按所属层实现。按[测试规范](../../testing.md#功能测试与专项验证)通过现行入口检测具名用例缺失、忽略、零执行及失败。无另建脚本、特供 HTTP 路由或运行时测试开关。
- 结算绑定当前源码、原始退出码和日志、脱敏环境指纹、测试进程及连接身份、同一命令／Run、各 Attempt、冻结输入、发布成员摘要。3.2 执行本次批准的检查清单。第 3 阶段总验收仍须覆盖预检和完整存储用例，包括实库接管及 3.4 提交与冷读。3.3 单独验收时不要求运行实库接管。旧的 `--area storage` 聚合命令仅供追溯历史批次。第 2 阶段离线回放、CLI 契约和全库单测须复验，独立审查 PostgreSQL 权限、原身份、事务边界及真实故障路径。
- 只有通过当前阶段门禁才形成独立交付。缺环境、准确契约、原证或独立复审时报告具体阻塞。达到本阶段关口即停止，按仓库规则本地提交。推送及下一阶段分别按负责人的指示执行。
