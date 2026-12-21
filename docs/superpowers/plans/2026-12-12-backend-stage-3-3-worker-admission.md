# Backend 3.3 手工策略准入与原预约消费

本文件保留[主计划](2026-12-12-backend-stage-3-3-worker.md#八手工策略准入原件与原预约消费增补)第 8 节原文。适用范围、检查清单和替代顺序按主计划的后续条款执行。

## 八、手工策略准入原件与原预约消费增补

本节在第六、七节基础上提请增补 W33-SPOT、W33-QUEUE 和 W33-EVIDENCE 涉及的持久内容与读验行为。待本版独立预审和直接批准后实施。沿用原 T1 至 T9、[十项检查][清单]、配对环境和停止条件。Constitution Impact 为 NO。仅处理已授权的 BTCUSDT 现货双均线手工路径及共用来源读取，不扩大策略种类或开放外部接口。

### 8.1 对照现有契约

[ADR 0148][ADR148]要求发布者正向取得执行验证证明。[0070](../../../database/postgres/migrations/0070_manual_backtest_strategy_validation.sql)和[0097](../../../database/postgres/migrations/0097_backtest_recorded_preparation.sql)证明原准备和签发关系。[0072](../../../database/postgres/migrations/0072_manual_backtest_freeze_origin.sql)已明确手工 Freeze V5，[0071](../../../database/postgres/migrations/0071_manual_backtest_qualification_promotion.sql)支持 Promotion V3。[0020](../../../database/postgres/migrations/0020_strategy_qualification_authority.sql)登记资格命令及决定摘要。仅靠这些记录，无法从任一原准备重新取得并核对验证正文、策略原表示和逐项资格决定。

按[ADR 0151 第 1、7、8 条][ADR151]及[准备契约][手工]，策略、验证、资格仍由原业务模块解释，需持久化的业务正文随既有记录存入 PostgreSQL。旧迁移关于独立文件的注释保持历史原字节，新契约明确适用版本。ClickHouse 继续持有 K 线，Registry 留存原发行工件和生命周期绑定。禁止以准备 JSON、回执、孤件或一次成功的探针代替任何原件。无新服务、依赖、角色、登录、签发能力、通用写权限或新的业务文件账本。

### 8.2 持久内容和迁移

拟从 0098 开始沿[原迁移清单](../../../src/storage/migrations.rs)追加。保持现有主键、外键、授权和不可变约束，先检查存量形态，拒绝为缺原件的旧行填充默认凭据。新格式只在具备同一组正文和精确关系时可写入、验证和执行。

| 归属 | 新增内容与唯一性 |
| --- | --- |
| 原准备与验证 | 在 `strategy_validation_publication` 增加版本和不可变规范正文。V1 的身份含域、语义库、原准备及 accepted 指纹、预约 Run、原作者和发布修订、因子精确参数与构建证书、程序、回调及工件、实际 Generation 与工作绑定、Dataset 和来源修订、窗口及轴摘要、规则验柱与模拟模型、实际输入校验的实现和结果摘要。记录真实生产者结束和回收凭据，运行时诊断与确定性正文分开。保留原 preparation 主键、validation 指纹唯一约束和 0097 的双输入版本关系。 |
| 策略与冻结 | 在 `strategy_catalog` 保存一份原规范修订表示和可重验的 Source 绑定，沿用 [StrategyDefinition](../../../crates/strategy/src/definition.rs) 的唯一指纹公式。同语义重复冻结先核验已存首份表示，各次来源沿 `strategy_freeze_record` V5 独立关联原准备和验证，不改首份来源。手工记录的 Research 专属列保持 NULL。由 [FreezeMaterial](../../../crates/strategy/src/freeze.rs) 对原定义、作者版本、构建来源和原验证绑定执行 prepare 和 verify。 |
| 准入策略和决定 | 由策略配置归属显式提供固定 `manual-backtest/1` 的规范内容，复用[现有规则签名和配置核验][统计]，与另两项政策严格区分。按 [ADR 0118](../../adr/0118-evidence-backed-qualification-and-promotion-authority.md) 在 `qualification_command_admission` 增加新版本的原决定正文、政策全文和指纹、准备与精确 Freeze 关联。手工记录在完成评估的事务中一次 INSERT 为 COMPLETED，禁止改写该版。按决定指纹去重并核对原件。旧 PREPARED 流程不能授予手工资格。 |
| 晋升和复用 | 原 `strategy_promotion_record` V3 只准 `MANUAL_BACKTEST`、FROZEN 到 BACKTEST，证据集合包含原验证和资格决定。锁住原 Strategy，按既有链头和首条唯一约束处理并发。已有同一确切策略获准时重验原策略和整条授予关系。本次准备仍有自己的验证、冻结及输入证明，分别绑定本次来源和已存在的授予来源，不拼接两次证明，不追加同阶段晋升。 |
| READY 与 Run | 原 `research_preparation.outputs_payload` 增量保存版本化结果。最终准备指纹绑定原受理、原准备及未来命令、预约 Run、验证、精确冻结、有效授予、行情及执行模型、工作绑定。确认时使用 `backtest_run` 规格 V4 和准入解析 V3，前向扩展原版本约束。沿用 [0078](../../../database/postgres/migrations/0078_job_publication.sql) 的 BACKTEST 冻结绑定和 262144 字节上限，只持有精确引用及摘要。冻结正文不含 K 线、WASM 字节、路径或密钥。 |

每个新增内部记录固定字段集、版本、规范编码、领域分隔和 SHA-256。只排除该记录自己的指纹。决定身份排除命令分配的随机数、操作人、时钟和进程诊断，保留类型化证据的原准备与 Freeze 身份。沿用既有更小限制，新增单条验证、策略或决定正文各不超过 256 KiB，空值、未知字段、重复键、非规范十进制、长度及数量溢出均拒绝。摘要、精确来源、版本组合及唯一性由数据库约束和重开校验共同保证，内部记录不用 JSON Schema。迁移对新增正文、版本和关联限制写入，既有无正文行只能按原契约观察。表级 INSERT 已授权的控制角色仅由对应生产者使用，禁止扩大 UPDATE。同步维护 [schema 核验](../../../src/storage/postgres/schema.sql)、[权限核验](../../../src/storage/postgres/grants.sql)、触发器正文和迁移摘要检查。若实际需新增权限或改变事实归属，停下另报。

### 8.3 从受理到确认

下列准备、验证、原预约消费和实际执行均沿用本次工作自己的绑定。按 §14.4，只有新 `/2` 工作使用配置 5。已绑定 `/1` 的准备、READY、预约确认、回执重放和执行资格仍按原绑定、原件及原授权分别裁决，禁止改绑、补签或用新配置覆盖。

1. **受理和进度。** 保留 [prepare_backtest](../../../src/admission/backtest.rs) 和只读 `validate_backtest_input` 原语义。沿用当前认证 [operator](../../../src/admission/operator.rs) 增加 `advance_backtest_preparation`、`read_backtest_preparation`、`admit_backtest` 及下述 `cancel_backtest_preparation`。推进和读进度以原准备命令和原完整输入定位，推进 V2 另带原验柱操作已要求的修订、周期和区间，V3 只用原输入。确认只接受原准备命令、原未来命令和最终准备指纹。只读和重放不发命令、不计算新资格。禁止从请求接收主体、批准结果、路径、执行能力或自选 Run。保留原操作对 FROZEN_STRATEGY 和非本批策略缺证拒绝的边界。重复使用已晋升的策略从原手工修订进入。
2. **固定输入。** 原写会话先锁两条原命令、主体和准备行，按 [0063](../../../database/postgres/migrations/0063_research_preparation.sql) 的 revision 精确后继从 ACCEPTED 进入 RUNNING。验证首次选择的 V2 数据确由同一次授权的插件或本地导入产生，复核活动配置、Acquisition 与 COMPLETE Attempt，固定修订、周期及窗口后再返回。V3 重开指定原修订。由[录制行情读取方](../../../src/market_source/recorded.rs)核验来源、Seal、完整 Segment、每根 Bar 和实际可见轴。V2 或 V3 任一阶段发现原输入缺失时保留原选择，禁止重新选窗。继续使用原准备的 Generation、工作绑定和第七节 V3 原签发关系。预检旧记录前先按原身份观察，旧发布凭证不可推进。
3. **验证生产者。** 锁外核对原因子发布命令、程序和精确参数证书、预热、实际输入及回调装配，按[作业契约][作业]重开原受控构建证明及逐节点关联。真实数值子进程仅持本次冻结材料，复用第七节的身份核验、传输上限和进程监督。准备验证另以 `BACKTEST_PREPARATION_VALIDATION` 标识用途，绑定语义库、原准备命令、已持久化 revision、唯一验证代次、预约 Run、Generation 工作绑定和输入指纹。只允许一个持有者，经准备行锁和 revision 比较登记后启动。父子均拒绝混用执行协议。此时尚无 Run 和 Attempt，不分配尝试号、不构造 Claim、不签发交易派发许可、不撮合或输出交易结果。用同一执行映像、原回调及统一 Runtime 对实际窗口执行所要求的数值与因果校验。实际作业不重做构建样本全集，不把模拟收益作为准入依据。只有原验证生产者核实身份、输入、完整输出、状态、EOF 和正向回收后才能构造不透明证明。写入前锁住原准备重查同一代次、revision、状态、未取消和原绑定。并发推进只观察已登记代次，迟到、错代次、已取消、失权或未知时一律不得签发。若现有证书不能证明必需的构建、前缀或恢复关系，拒绝推进并报告，不扩造认证。
4. **签发与恢复。** 准备方在不可覆盖的原输出中一次分配 Freeze、资格、晋升所需的独立 UUID4 操作标识，按实际使用的命令类型走原登记、指纹和回执，互不冒用，不占用未来命令。按 [ADR 0104][ADR104] 先取用到的命令锁，统一排序，再取主体、准备、原策略和涉及的来源锁，最后核验 Registry 绑定。分配后须另起按全序加锁的事务，禁止持有准备锁再补取较小命令锁。内部生成的未使用标识没有受理效力。各阶段先读回已有结果再决定是否可继续。锁内重验原版本、权限、业务关系及预读不可变材料，按精确生产者把验证、冻结、决定、晋升和 READY 结果在同一持久事务落定，拒绝部分成功。重复命令内容不同即冲突。提交未知保持原身份，只做权威观察。已产生生命周期绑定的处理沿第六节，不以 SQL 空读推断无绑定。
5. **资格与发布。** 策略域核验 `MANUAL_STRATEGY_TO_BACKTEST` 对应的 `STRATEGY_VALIDATION`，唯一条件为 `strategy.execution_validation_passed EQ 1`、ALL、缺证拒绝。只从重开通过的原验证和手工冻结推导指标。记录指标、比较、阈值、结果和证据，按相同输入重评。确定不满足不能晋升，证据未知不能造一份否决。不可复用的批准、其他策略和 SIM、LIVE 全部拒绝。已存在原授予时核对旧链全部原件和当前验证，缺一不可。READY 仅说明准备完毕。无额外 Research Run、Research 结果或自动确认。
6. **原预约消费。** 准备输出只追加，确认按 READY → RUNNING/CONFIRMING → READY 的合法后继保留原指纹，携带同一原确认回执引用。原未来命令必须属于该准备且与预约公式一致。扩展[受理存储](../../../src/storage/postgres/admission.rs)为受限的原预约消费操作，通用入口继续拒绝预约。事务内核验完整原授权、工作持有和执行能力，由原应用一次写入创建命令、唯一 QUEUED Run、原冻结绑定、回执及确认关系。重放在已受理分支上核对全部原关系，不能随新配置改写既有事实。观察不明、权限拒绝、证据缺失和确定错配分别返回，不以查空、取消、丢回复或超时创第二个 Run。
7. **实际执行。** 原宿主按 Run 重开证明、重建 [spot 输入和绑定][现货]，执行及接管都用同一条第七节分帧和复算路径。先将双工件、确认、Worker 执行与接管真实接通，再由真实探针结果宣告能力。安装能力校验采用脱离业务库的固定探针，发布和消费仍分别要求原 V3 与有效授权，不能让业务 Run 成为安装探针的前置条件。复用 Attempt 控制和两槽调度，Backtest 严格递增 fencing_token、原子维护 last_attempt_number，在线取消走相同认证管道的 `cancel_backtest` 和原单写会话。候选在 3.3 只在内存核验与交接。

#### 预约尚未消费时的取消与回收

沿用 [0068 的准备取消命令](../../../database/postgres/migrations/0068_backtest_preparation.sql)，在原认证 operator 增加 `cancel_backtest_preparation`。只接受独立 UUID4 取消命令、原准备命令与原未来命令，指纹绑定语义库、主体、原 accepted 和预约身份。原准备、确认与取消使用同一锁顺序。只增加一种持久取消记录 V1，原准备输出按不可覆盖键保留请求与最终回收证明，并与原回执交叉核验。先读回已有取消和创建结果，冲突或读证不完整时不得重发确认、撤销已受理 Run 或释放持有。确认已提交时返回原 Run 的可核对身份，运行后取消另按 `cancel_backtest` 走原创建命令。取消先提交则禁止原预约再次确认，也不允许换命令补建。只允许同一控制宿主串行裁决，通过其认证管道受理准备取消，不能另开有写权限的进程抢锁。

- 对 ACCEPTED、INPUT_PENDING、BLOCKED 和尚未消费的 READY，先证明无活动生产者和无受理 Run，再按 0063 的合法分支转 CANCELLED。对 RUNNING 原子登记 CANCEL_REQUESTED，停止新增派发，保留原验证进程身份。UNKNOWN 先查证原提交和子进程归属，按允许的后继登记取消请求。已发出请求或已终结时重读原操作。首次受理取消命令在同一事务写入指纹、`CANCEL_BACKTEST_PREPARATION` 登记与 `RESEARCH_PREPARATION_OPERATION` 回执，引用原取消请求的规范摘要。请求回执只确认意图。
- 所有生产者在启动前把原准备、工作绑定、执行代次及监督归属记在原准备输出的独立不可变键中。锁外执行期间监督者继续处理取消。原 operator 读循环将未完成的推进交给同一宿主监督，单写会话仅处理短事务。取消使用有界接收位置，超额明确拒绝。只有取得对应代次的实际 kill/wait/join 或自然退出与回收证据，才允许从 CANCEL_REQUESTED 或 UNKNOWN 以 OWNER_DRAINED 和 `outputs_payload.cancellation` 收尾。确定拒绝按合法后继保留 BLOCKED 及原因，可显式取消。控制宿主丢失且缺乏正向回收证据时保持未决，保留工作持有，禁止由 PID 消失或经过固定时间推断回收。
- 仿照[原释放顺序](../../../src/admission/release.rs)，持有单写权，先在 PostgreSQL 查证完整已提交取消、无已消费预约和无未决生产者，提交确定后再对原 BACKTEST 工作、主体、Generation 及原时间执行精确释放。绑定后数据库结果不明时先重开原绑定，不能凭空读决定释放。未绑定时不补建。释放回复丢失只观察同一身份，已完成不得重复追加。保留原受理、不可变验证、冻结及授予事实。测试分别在并发推进、绑定前后、验证启动、迟到结果、回收未决、READY 确认与取消争用、取消提交和释放回复中断处核对重入、失权与无重复副作用。

### 8.4 资格决定与 Research 来源复核

[现有来源][切面]核对旧文件目录为空，[历史读取](../../../src/research_novelty/postgres.rs)还只接受初始 QUEUED 和无 Attempt。移除空目录断言，或忽略更新行，都无法证明来源完整。拟作以下同归属演进。

- 在现有 `research_source_history` 和 `research_source_closed_cut` 允许 `QUALIFICATION_DECISION`，沿 [0023](../../../database/postgres/migrations/0023_research_source_closed_cut.sql) 的同一事务记录机制，增加资格专用触发器并复用单一连续序号与 frontier。仅新的已完成手工资格插入一次，locator 用其原 UUID4 资格命令。只记录精确定位、版本和内容摘要，正文始终从原资格记录及证据链重开。校验原表与最新日志双向一致，拒绝漏行、重号、未知类型、旧表存在未覆盖决定或原证据不可验。普通读者不能发布或补日志。保持原命令、Run、Attempt 的序号和既有摘要。
- 新资格枚举版本 3 使用同一数据库 frontier 和原切面算法，成员逐条沿原验证、Freeze 与政策重评，不把手工拒绝投影为 Research 的失败。规范配置按本节下述独立显式扩展操作登记新政策，常规读取不改写配置。旧枚举 1、2 的原清单、文件封闭证明和原截止点按各自版本查验，两个原目录继续检查，不接纳暗中追加的文件。旧边界重开只读当时的前缀。新旧解析依据已绑定的枚举版本，不按缺件尝试其他路径。
- 按事件顺序重建各 Run 的准确 revision 与 Attempt 链，核对原命令、授权、规格、归属和不变字段、编号、唯一 ACTIVE、租约、终态、失败与取消。核对首次创建和后续更新的区别，不能把同一 Run 的更新行当成第二次创建。历史切面按前缀校验，新切面与同事务的实际行双向核对。已完整确认无关的历史允许其他主体继续；同一研究意图、相关运行失败或取消继续按[原策略][统计]和既有冲突规则处理。只有证明完整且无匹配才可生成 CERTIFIED_NO_MATCH。缺发布证据、未支持的状态或关联不完整一律拒绝，绝不以放宽断言换取下一次受理。3.4 的已发布结果复核范围不前移。

#### 显式启用资格枚举 3

依[原部署扩展契约](../../research-factor-input-preparation.md#explicit-strategy-research-owner-extension)，基础 profile、语义库绑定、`.onlyalpha-strategy-research-owner-extension-v1.json`、两个原 Policy 和枚举 1、2 的证明保持原字节。已提交 V1 的 `extend-strategy-research` 继续只读核对。禁止在旧命令重入、普通启动、验证、重放或 Worker 中安装策略。

提请沿用 [Runtime Generation 管理入口](../../../src/runtime_generation/operator.rs)增加唯一显式操作 `runtime-generation extend-manual-backtest`。仅在既有 Node 静止、原物理 AuthoritySession 持单写锁且新迁移、语义库、原 V1 标记及两条旧政策均通过验证后执行。按既有顺序先持有旧来源屏障，再锁 PostgreSQL frontier，重验两处文件源均无未纳入的决定，旧闭合切面可查。先检查存量库无不受支持的资格事实，再在原 `research/strategy/qualification-policies/manual-backtest/1/manifest.json` 位置按不可覆盖方式安装规范政策。最后由原扩展所有者对 `research/.onlyalpha-strategy-research-owner-extension-v2.json` 暂存、同步并无覆盖发布。新标记绑定版本 2、原语义库、基础 profile 指纹、V1 扩展指纹、固定政策指纹、资格族、原 PostgreSQL 决定归属、源记录版本及枚举 3，规范摘要排除自身。这里只保存部署配置，禁止用文件登记业务决定。

首次中断只在验证原阶段、原政策完全相等且无发布冲突后续做同一显式操作。提交不明只观察原标记。已存在标记时只读原位核验，缺政策、改内容、错命名空间、损坏或有新资格事实却缺标记一律拒绝，禁止重置成空源。新迁移和本版执行入口要求 V2 才能创建当前资格、采集新切面或授予新 Research 准入，原 Run 查询、原回执恢复和人工取消仍按原授权独立处理，无 V2 时不得降级到枚举 2 生成新决定。旧部署在新版本启用前必须停写，旧二进制因原迁移账本精确匹配失败不得继续写。历史 1、2 仅按原依赖重开，不能要求后来 V2 标记或手工政策。历史 3 重开验证原 V2 的确切绑定。本次同步修订前述部署扩展契约。补测首次安装、已提交重入、未提交的策略目录、政策落盘后断线、标记发布后丢回复、删除或替换标记与政策、互换 namespace、非空未支持历史拒绝、历史 1 和 2 独立读及新枚举防回退。

### 8.5 实施顺序和必需验收

沿用现有脚本，先登记并实际编写下列 Rust 用例，保留先失败、再通过的证据。新增场景与所有旧场景同等必需。只登记名称、发现但未执行、跳过、超时、单轮通过或手写 SQL 伪造业务原件均不通过。

| 次序和入口 | 检查要求 |
| --- | --- |
| A．迁移与权限，`--preflight`、`storage-admission` | 先核对原 PostgreSQL 迁移、权限、映像与空间。新增 `storage_manual_authority_preserves_ownership` 验证全新隔离库、已有受理但缺正文的历史库、迁移失败无半套对象、原有权限和只读角色拒写。核验原触发器、不可变列、指纹及错关联拒绝。没有获准隔离空间或原件就停止环境验证，不在普通启动时安装或修补。 |
| B．验证、冻结、资格与重开，`storage-admission` | 新增 `storage_manual_preparation_reopens_evidence`。走真实原件创建、独立进程重开和资格重评。覆盖另一合法准备或策略的验证、同语义不同来源、政策更换、来源离线、未完成验证、丢失原件、重新封装错关联、重复晋升、禁止跨主体或取得 SIM／LIVE。每次拒绝独立核对无新授权、无新 Run。 |
| C1．资格切面，`storage-admission` | 登记 `storage_novelty_rechecks_manual_decision_history`，只在受理组核对资格决定前后和不同 frontier 的切面、旧政策与旧枚举独立读取、配置扩展中断和只读重入、并发提交恰好落在边界一侧、日志截断或原决定缺失拒绝。本组不得启动认领 Worker。 |
| C2．作业历史，`storage-takeover` | 另登记 `attempt::storage_takeover_rechecks_research_attempt_history`。依第六节仅在接管组的空闲隔离队列验证真实认领、续租、失败、接管或取消后，再提交无关研究和同一研究意图，逐项核验完整历史与策略结果。每次启动核实全部工作集，逐例收尾到无可调度 Run 或 ACTIVE Attempt 后再进入下一例。不得借用受理组的待执行工作。 |
| D．READY 与确认，`storage-admission` | 新增 `storage_backtest_consumes_only_original_reservation`。插件、CSV、JSONL、Parquet 与指定录制修订均经 T1。分别在工作绑定后、验证签发提交前后、确认提交前后切断原会话，重开同一身份。并发推进、准备取消与迟到验证、不可确认回收、并发确认与取消、取消及释放丢回复、换配置、换 G2、换主体、错最终指纹、原预约重复占用、已授予重复使用均核对精确副作用和未知结果。 |
| E．执行接管，`storage-takeover` | 完成第七节必需的 `attempt::storage_takeover_spot_replays_original_run` 真正实现。双映像 正反能力、固定 WASM 和真实 V3 分别核验。无故障与接管按同一冻结 Run 比对经济成员、两次不同 Attempt 和递增 fence。核验旧宿主迟到、跨规则重放、分帧错序、伪造结果、取消、证据变化、压力、超时与回收。核对未发布且无部分成员。 |
| F．复核 | 保留七项代码发现，按当前代码审查补齐剩余反例。复跑第七节全部脚本和 Guard 十项检查，连续两轮并独立复审当时的精确源码。原环境三次停点仍有效，仅在配对条件实质恢复并具备继续授权后再跑预检。 |

每步同步更新 [ADR 0148 的现行补充][ADR148]、[手工准备契约][手工]、[发布与权限](../../postgresql-job-publication.md)、[测试说明][测试]和受影响库说明。技术选择一旦需要第二个事实来源、额外角色权限、§17 外的构建证明格式、超出本节的持久协议或调整时限，停止受影响部分。新版本没有得到独立预审和摘要批准前，只维持原版本已授权的实现，正式证据不足时不得开放现货执行资格。

### 8.6 同批控制层复验条件

原七项代码发现继续适用。以下为第七节要求的具体修复和反例，随本次增补一并评审，不新增状态、权限或重试额度。

- **W33-CTRL。** 两类取消按各自原命令和主体授权分派，复用单写、排队及回收协议。将信号就绪判断与认领 BEGIN 放在同一调度顺序。认领屏障直接优先轮询已就绪信号并同步置位，不能依赖一次 `yield_now` 的执行顺序。另一个用例让信号和同步持久性回复均就绪，在不先等待 draining 回执的情况下放行，证明没有新 BEGIN。已在途的 COMMIT 继续核实，停机期间拒绝新请求并答复已接收请求。
- **W33-QUEUE。** 将并发执行槽和可见队列分离。首次读取按当前 Generation 和原队序确定本批上界，按稳定游标逐页查证，两类作业以入队时间、类型和 Run 身份打破同刻并列。一次最多保留两个已装配输入，其他只保留有界定位信息。按已处理的键向后推进，排除本批已尝试项。缺证、锁忙、收敛取消或额度耗尽时继续选取后项。已有活动作业时，分页控制读占用空闲控制位置，耗时准备离开写会话和调度线程，保留固定截止时间。长队扫描不能用总行数上限伪造空闲。用前两项连续缺证或锁忙、第三项合法的真实队列验证，兼测同时间戳、跨页及不同 Generation。
- **W33-FAILURE。** 在原 [进程监督][进程] 区分握手未收齐的 EOF、错误映像证据及完整拒绝。原进程异常退出或信号导致的未完成传输记录实际退出信息，按原暂时故障上限处理。已证明映像不符禁止派发。覆盖描述帧之前中断、握手成功后中断、完整拒绝与重算冲突、成功帧后异常退出、重复尾帧和三次真实失败。单凭 EOF 不认定业务错误。
- **W33-REAP。** 从启动请求入槽起计 120 秒，覆盖阻塞启动、握手、计算、重放和 Join。监督者在任何阻塞步骤前先持有原尝试、启动任务和停止端，超时停止接单，继续接管迟到句柄并终止、回收。不能以丢弃 Future、进程不存在或被阻塞线程的 Drop 证明已回收。未决操作始终占用原槽，限时内向控制侧明确报告并禁止业务交接。用启动未决、已取得退出状态但验证未完成和回收异常的屏障核实另一槽仍可续租，正常路径必须 wait 和 join。
- **W33-IO。** 回收后先独立保存并发送原 Run、Attempt、PID、退出状态和耗时，再做事务性收尾。保留独立的终结与控制答复容量，收尾事务失败、撤销连接和排空错误不得丢失原退出证据。分别验证满管道三轮心跳、持续积压跨原租约截止以及不恢复读取的失败退出。跨租约用连续受监督的不同进程及续租证据，单个进程不得延长 120 秒。未能交付诊断时宿主报错，不能把管道故障写成 Run 的业务失败。
- **W33-SPOT 与 W33-EVIDENCE。** 按 8.1 至 8.5 补齐正式调用方与对应真实用例。保留现有精确发行与能力断言。不得屏蔽未接通代码的警告、删除必需用例或把 静态编译当作进程接管通过。

[ADR148]: ../../adr/0148-manual-strategy-admission-for-experimental-backtest.md
[手工]: ../../manual-backtest-strategy-validation.md
[ADR104]: ../../adr/0104-product-command-idempotency-and-kernel-recovery-closure.md
[ADR151]: ../../adr/0151-postgresql-business-publication-and-memory-work.md
[清单]: 2026-12-12-backend-stage-3-3-worker.checks.json
[进程]: ../../../src/worker/process.rs
[现货]: ../../../src/worker/spot.rs
[测试]: ../../testing.md
[作业]: ../../job-execution-contract.md
[统计]: ../../../src/research_novelty/profile.rs
[切面]: ../../../src/research_novelty.rs
