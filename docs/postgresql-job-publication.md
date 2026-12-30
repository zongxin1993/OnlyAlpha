# PostgreSQL 构建内容与有限作业发布

本说明落实 [ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md) 与[有限作业契约](job-execution-contract.md)。Rust Backend 从[准入登记](../src/admission/)和[执行尝试](../src/storage/postgres/attempt.rs)接入[发布事务](../src/storage/postgres/publication.rs)与[独立读者](../src/publication/reader.rs)。正式发布覆盖单标的纯因子研究、现货下一开盘回测和[现货与 USD-M 线性永续分钟回测](job-execution-contract.md#双市场分钟回测的冻结与交接)。宿主内部接口不对外开放，实库取证按[存储计划](superpowers/plans/2026-12-10-backend-stage-3-storage.md#34-原子发布与独立读回)执行。

## 表与事实归属

迁移 [0077](../database/postgres/migrations/0077_factor_program_bindings.sql) 保存不可变程序容器、精确参数证书，引用原 `private_factor_revision` 的版本与源码摘要。程序和证书分别按规范正文计算身份；参数正文有自己的摘要。同一程序可对应多个精确参数证书。`StoredProgram`／`StoredCertificate` 只表示经仓储核对的内容，不能作为可执行程序或认证许可。

迁移 [0078](../database/postgres/migrations/0078_job_publication.sql) 增加 `job_frozen_binding`、`job_result_member`、`job_publication`，直接关联原 Research／Backtest Run。没有第二套 Run、Attempt、lease 或 fence。原 Run 完成状态和结果引用、原 Attempt 成功状态、完整成员正文及唯一发布在一个事务中提交。三张内容表和两张构建内容表拒绝 UPDATE、DELETE、TRUNCATE；同一 Run 最多一个发布。未发布作业可有冻结绑定，遗留结果成员和孤立的成功 Attempt 均违反发布约束。[0085](../database/postgres/migrations/0085_job_successful_attempt_publication.sql) 要求已冻结作业的每条 `SUCCEEDED` Attempt 对应唯一发布记录中的获胜 Attempt。`COMPLETED` 必须有完整发布。已绑定作业的终态和 Attempt 终态不可被回写。冻结登记和仍看不到冻结绑定的成功 Attempt 写入共同更新原 Run 的物理行版本。持锁冲突以及 Repeatable Read 的旧快照会令其中一笔事务失败。此更新保留原 revision 及所有逻辑字段，不记入 Research Source 历史。正式读回只接受唯一一条成功 Attempt，并核对它与发布记录一致。

成员保存实际正文，而非文件路径或只存摘要。清单 `PG_JOB_RESULT_V1` 绑定完整冻结身份、成员键、描述符摘要、正文摘要。结果消费者必须使用这组表签发的完整读取证明，不能用文件协议包装或伪造新结果。K 线仍归 ClickHouse，未发布的逐事件过程不写这组表。

## 权限和连接

有限作业按 [ADR 0158](adr/0158-worker-heartbeat-and-control-session.md) 在原控制会话中独立调度续租短事务。单写锁、角色恢复和提交确认均纳入同一操作时限。交接资格检查和正式发布共用一个收尾窗口，须实测与其他作业续租及控制请求并发时的预算。

构建、读取、发布和 Node 控制分别使用 `onlyalpha_factor_builder`、`onlyalpha_job_reader`、`onlyalpha_job_publisher`、`onlyalpha_node_control`，均为 NOLOGIN、NOINHERIT、无管理权限的组。构建组追加程序和证书，并推进构建请求；读取组只读；发布组插入结果及更新原 Run／Attempt 的必要终态列，没有认领、心跳或任意 Source 历史写权限。Node 控制组的表与列权限从 [0081](../database/postgres/migrations/0081_node_control_permissions.sql) 起由迁移定义，按[当前权限清单](../src/storage/postgres/grants.sql)核验。[0105](../database/postgres/migrations/0105_research_blend_revision.sql) 只为组合修订表增加 Node 的 SELECT 和 INSERT。保存命令、回执和不可变修订同事务提交，每个主体的同名组合只有一个根，每个父版最多一个直接后继。Node 不直接获得构建／发布内容权限，不更新结果指纹。PUBLIC 无新表和封闭辅助函数权限。

仓储要求真实认证的 `session_user` 是无管理权限 LOGIN，`current_user` 是获准的组；管理员连接 SET ROLE 不能伪装普通运行连接，RESET ROLE 也不得升为管理员。Node LOGIN 仅继承控制组，不能 SET 到该组；reader／publisher 成员关系为 INHERIT FALSE、SET TRUE、ADMIN FALSE，不获得 builder 成员关系。迁移管理员和独立 builder 账户继续分离。权限是受信 Backend 服务边界，不是允许客户端任意选择 owner 的租户 API；owner 不能取未鉴权请求字段。

正式宿主持有实际连接及其 driver 时，须只读核对 `session_user`、配置用户、默认角色、成员关系、列 ACL、PUBLIC 的有效权限、GRANT OPTION、对象所有权、角色配置、源码读取和封闭 Chart 入口。失败、取消或超时应撤销连接。启动不得自动授权，未知角色和权限污染须拒绝。

发布和观察复用原 `AuthoritySession` 物理连接，不另开业务写连接。角色作用域在首个 await 前取得连接与 driver 的独占所有权，操作结束后确认默认角色及原锁；取消、未知提交、恢复角色失败或锁失效均不能复用连接。认领事务需要暂时读取发布内容时，原 Run 锁贯穿临时角色、恢复普通 LOGIN 和控制 CAS。

嵌套在原控制事务中的事实查询，显式携带实际 `AuthoritySession` 签发的私有连接作用域句柄，核对原 driver、PID、backend_start 和原锁。作用域在首个 await 前建立撤销守卫；完整恢复确认前发生失败、取消或丢弃，均将共享撤销状态置为不可恢复并中止原 driver。外层事务回滚、错误码转换或后续锁检查不能清除此状态。该句柄只管理原连接资源，不授予 Run、READY 或业务权限。纯只读消费者使用独立持有 driver 的固定 reader，将元数据事务和不可变构建事实事务显式传给共享校验，不能从普通 Transaction 推定控制连接所有权。

每个仓储借用同一条物理连接，核对原语义数据库 namespace；不自行重连或切库。构建记录的版本／源码外键也必须匹配。Research 原有控制历史继续通过仅绑定真实 Run／Attempt 行的 SECURITY DEFINER 触发器记录；固定 `pg_catalog` search_path、显式 public 引用，调用原转换逻辑。发布角色不能直接调用历史写函数或注入事件。这是业务控制历史，不是逐 Bar 持久化过程。

## 接口与原子性

- `FactorBuildRepository::put` 接收私有 `BuildPublication`，原子保存程序与精确参数证书；重复写入核对完整内容，冲突拒绝。`read_program`／`read_certificate` 按确切身份读取并核对正文、关联与摘要。
- 研究受理与回测确认在原事务中登记冻结绑定。迁移 [0099](../database/postgres/migrations/0099_job_result_plan.sql) 检查当前结果计划、四项角色与描述符，拒绝缺字段导致的 SQL 未知值。同一作业不得按新输入重建旧绑定。
- Worker 先在事务外用原监督任务的退出、回收与独立复核证明构造 [Prepared](../src/publication.rs)。只有确认交接资格后才报告 `candidate_verified`，该事件不证明已提交。研究围栏沿用 attempt_number，回测沿用 fencing_token。
- `publish` 在原会话内锁定原 Run，核对绑定、修订、取消、执行者、当前 Attempt、围栏、Generation 和有效租约。切换到发布角色，逐项保存正文与清单，在同一事务更新原 Attempt 和 Run，立即执行约束并逐件读回比对。Attempt 依据数据库租约时钟收尾，Run 按业务时钟收尾，分别检查各自时序。相同赢家重放须核对所有引用和原文，相同返回 `AlreadyPublished`，不同返回 `Conflict`。其他尝试返回 `OwnershipLost`。
- `publication::read` 接收可信主体、作业种类和原 Run ID。用独立 reader 登录开启只读 Repeatable Read 快照，查证授权、唯一赢家、终态、原绑定与引用，先核逻辑成员数、块数、最大物理行和合计字节，再按成员和块序号取齐描述符、正文和摘要。调用方须消费完一件的查询结果再发下一条 SQL。当前隔离测试环境只需 `ONLYALPHA_POSTGRES_READER_DSN`、`ONLYALPHA_POSTGRES_DATABASE` 和 `ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID`。不要求写端凭据、Worker 或策略复跑。
- 对已发布的结果，独立读者和恢复观察者结束原事务并释放会话后，只用本次快照取齐的原件复算清单、内容摘要及业务关系。验算成功前不得交付结果。验算失败不能证明未发布。写者提交前的逐件比对仍在发布事务内完成。
- `publication::observe_readonly` 只在原作业存在且快照内无正式结果时返回 `Unresolved`，部分发布或孤立成功按损坏拒绝。控制端 `observe` 持单写锁并在原行上执行 `FOR UPDATE NOWAIT`，原连接失效后必须重新取得单写锁。锁忙保持未决。获锁且核对成功后才可返回完整发布，或带绑定、修订和状态的未发布观察。未发布观察不授予新认领或重算许可。

发送 COMMIT 前取得当前事务的 xid，驱动返回后查验该 xid 的提交状态并检查原角色和会话。仅在确认提交后报告 `published` 和发布摘要。提交应答丢失、提交期间超时或提交后无法确认时返回 `OutcomeUnknown`，Worker 报告 `publication_unknown` 并停止派发，按原 Run 查证。禁止将未知写成 FAILED、清理原件或直接重发。实库代理分别核对未转发即回滚、持锁未决、已提交但应答被截断三个窗口。

注册、构建保存和正式发布在事务内要求 fsync、full_page_writes 开启，并将 synchronous_commit 至少设置为 on，保留更强的 remote_apply；调用方 off 不会使正式结果异步确认。设置只在当前事务有效。依据 PostgreSQL [WAL 配置](https://www.postgresql.org/docs/18/runtime-config-wal.html)、[行锁](https://www.postgresql.org/docs/18/explicit-locking.html)和[权限](https://www.postgresql.org/docs/18/sql-grant.html)语义；这些设置不能替代部署的实际磁盘可靠性。

## 预算与错误

复用原 PostgreSQL statement_timeout／lock_timeout 预算，保留调用方更小值，系统设置查询限定 pg_catalog，避免临时同名表扩大预算。冻结绑定至多 256 KiB，研究和回测按冻结计划各有四项成员，单描述符至多 8 KiB，发布清单至多 1 MiB。构建程序和证书各至多 8 MiB，解析后参数至多 256 KiB。

[0103](../database/postgres/migrations/0103_job_result_member_budget.sql) 将 128 MiB 限制留在单条 PostgreSQL 记录上。四个回测成员各自按原始 UTF-8 字节规划[分块](../src/storage/postgres/publication/blocks.rs)。至多 4 MiB 的成员由第 0 行直接保存。更大的成员逐块取不超过 4 MiB 的最长完整字符前缀，从 1 开始编号。第 0 行以 `OA1:` 开头，后面依次写入各块的 64 位十六进制 SHA-256。清单固定第 0 行摘要，经济证据和成员之间的引用继续固定整件原文摘要。研究原件沿用单行。

所有目录、正文块、清单和终态只在同一获胜事务中落库。[永续分钟页目录](backtest_result.md#分钟回测结果与持有基准)只可引用同一获胜结果内的原件，核验时从冻结原件逐页重建对应的完整来源序列和应用顺序。四路行情解码与回放共用 1 GiB 逻辑预算，报告原文及其余成员均按同一快照的物理长度计量，包含块目录。分钟复核结束后才会编码响应，两阶段共用按较大值预留的工作区。页目录不能独立发布，也不能替代完整摘要或原件复核。未发布的候选只留在内存。数据库核对同一成员的总块数、描述符、序号和各块摘要。读者在同一授权快照中逐块检查顺序、内容、边界和完整性，再核对整件及正式业务关系。缺块、错序或摘要不符均拒绝交付。写者按已预留的候选、目录及物理行缓冲逐块核对，不再套用独立查询的响应额度。独立读者按快照中的实测长度追加预留。冷读和响应同时受[宿主逻辑预算](job-execution-contract.md)约束，额度不足不能裁剪事实或交付部分结果。

同一发布事务复用参数化写入语句。分块成员先写目录，再按序提交最多两块正文，核对每次写入恰好一行。两块均已确认才能继续，任何错误都终止整笔事务。若数据库支持内置 LZ4，分块发布仅在本事务内选用该 TOAST 压缩方式，表定义、分块原文、摘要和时限保持不变。写者和独立读者各在本次事务内复用读回语句，单次只读取一行。写者逐块比对完整原文、描述符和摘要，读者按原目录重建并复核。

PublicationError 区分 Denied、MissingEvidence、Unavailable、Integrity、Mismatch、Conflict、OwnershipLost、OutcomeUnknown、BudgetExceeded。服务不可用、锁或语句超时、操作性数据库错误不能被解释成内容不匹配。

Research 受理和 Worker 重开输入时，来源核验先经过 Dataset 的错误分类。内部 Operator 对缺证和权限拒绝沿用 `MISSING_EVIDENCE` 和 `DENIED`，对研究输入超限返回 `RESEARCH_INPUT_BINDING_BUDGET_EXCEEDED`。存储不可用与 owner 失效保留不可用语义，未知保留原 Command 的未知语义，完整读取后确定原件损坏才报告损坏。行情采集独立按已发布来源的能力检查请求，周期与该来源冲突时返回 `CONFLICT`，不得创建采集意图。以上均属内部诊断，对外接口应按[作业契约](job-execution-contract.md#生命周期和失败分类)单独定义错误并核验授权。

## 验证与阶段边界

恢复验证须使用隔离测试数据库、真实低权限 LOGIN 和实际事务。分别验证准备、锁、终态与成员、COMMIT、独立读取和不确定结果，不得用 Rust 内存完成或存储夹具替代正式发布证据。

在[受限启动诊断](testing.md#存储用例的定向验证)中，仅对编译期分配的研究作业 D，在首次提交已确认后保留原许可至重放结束。此时只允许命中原赢家并比较完整内容。诊断不接收外部许可，不要求回测签发或行情规则快照。常规 Worker 不附加这笔事务。异正文与过期执行身份分别在仓储比较逻辑做反例，真实接管另验旧进程不能改写新赢家。提交结果未知、命令重投和重启只读查询均不得当作已确认的发布重放证据。

构建、受理和执行结束分别由负责该事实的模块核验。外部 JSON、布尔值或任意摘要均不能授予许可。[研究受理](../src/admission/research.rs)核对纯因子修订、参数与认证、研究标签、数据集及封闭行情元数据，绑定来源、运行环境、输入轴和执行证据，在原 Run、授权与回执的同一事务内登记。重复受理只读取原登记。缺证或不匹配时不得从当前输入补写。冻结登记不证明物理行情已加载、执行已结束或结果已发布。

恢复被拒绝时保留原观察，拒绝原因不能证明未发布。终结控制或重新认领须在原 Run 锁内重新核实发布、状态、修订和执行权。按[认领事务](../src/storage/postgres/attempt.rs)处理原有尝试，已过期的 Attempt 须先正式终结。仅当确认未发布、没有 ACTIVE 执行者、未进入取消且仍有资格与剩余尝试次数时，才可认领重算。本地估计超时、锁忙或跳过行都不能证明原执行权已解除。认领不替代构建认证或来源授权，提交结果不明时不得派发。

有限回测用尽三次 Attempt 后，由原 Node 控制会话将同一 Run 明确结为 `FAILED`；取消收尾同样不产生结果。两者须在原 Run 锁内重新核对已确认未发布、没有 ACTIVE owner 的证明，拒绝旧观察。迁移 [0082](../database/postgres/migrations/0082_backtest_failure_control.sql) 只补齐既有失败控制职责所需的三个失败字段 UPDATE 权限，不授予结果指纹或发布权限，普通启动仍不自动授权。

Research Run 的 `calculation_execution_evidence_fingerprints` 引用当前 PG 发布中的 `CAUSAL_EVIDENCE` 成员正文摘要，按字典序去重；它不包装旧文件协议。成员保留实际计算完成、真实 join 和其他结果成员的精确关联，引用列表不能独立授予完成许可。[0083](../database/postgres/migrations/0083_research_publication_causal_references.sql) 将已批准的 publisher 结果写职责补齐到该引用列，并以延迟约束要求引用精确等于原发布的全部因果成员。Node 控制角色仍无该列 UPDATE 权限。发布写入、完整读取、原 Run 与 Source history 必须一致，缺失、外来引用和非完成态提前写入均拒绝。

执行侧 READY 因子的声明元数据由构建者写入精确参数证书 `execution_metadata`，纳入证书 canonical 身份和原有读取预算。执行 reader 不读取私有因子源码表，不获得额外列权限；读取时仍验证元数据版本、源码摘要、接口和程序签名。开发阶段直接要求当前证书形状，旧证书缺失该字段时明确拒绝，不做兼容补读或执行时构建。

## 手工现货准备与授权

[0098](../database/postgres/migrations/0098_manual_backtest_evidence.sql) 在原验证、策略目录和资格记录保存规范正文。单条上限为 256 KiB。跨修订分钟回测的验证记录只保存区间段数、有序选择摘要、采集身份数组摘要和适用的逐日参考封存摘要。重开时按原受理的修订顺序，在同一事务中逐批取回确切的采集身份与永续参考封存，再逐项检查完整原件及摘要。禁止截断、换用最新修订或把缺失封存当作空值。验证的身份不含进程号和耗时，另存的生产者记录同时绑定验证指纹、代次、结果摘要与回收凭据。策略身份仍由 StrategyDefinition 确定，目录保留首份来源，手工 Freeze V5 关联各次原验证。资格决定正文不含自身摘要，政策原件包含经核验的政策指纹。首条晋升 V3 只从 FROZEN 到 BACKTEST。重开手工准备时缺少任一必需正文即拒绝，不得补签。

控制角色沿用原表 INSERT 和限定列 UPDATE。资格记录完成时由触发器在同一事务追加 `QUALIFICATION_DECISION`，保留原命令定位和决定、政策、冻结、准备的关系。读者从原行重开。新枚举要求显式启用[手工资格来源](research-factor-input-preparation.md#explicit-strategy-research-owner-extension)。数据库迁移不会安装政策。

确认在准备锁内消费原预约，写入规格 V4、准入解析 V3 和创建回执。只有冻结绑定登记切到原作业发布角色，之后恢复控制角色。冻结登记只保留身份与摘要，行情由封存的 Segment 重开，规则从原发行工件重开。认领与接管按同一 Run 递增尝试号和 fencing token。3.3 只在内存核验候选，正式结果发布另按有限作业发布协议完成。
