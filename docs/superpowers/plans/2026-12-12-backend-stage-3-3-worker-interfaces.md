# Backend 3.3 前置验证与职责分工

本文件是[主计划](2026-12-12-backend-stage-3-3-worker.md)第 2、3 节原文。适用范围与替代顺序按主计划的后续条款执行。

## 二、开工前需要验证的实际缺口

### 1. 回测从准备到运行

[首次准备](../../../src/admission/backtest.rs#L31-L78)保存原命令、未来命令和预约，仅支持手工策略与 `BTC_SPOT_NEXT_OPEN_BACKTEST_V1`。[行情校验](../../../src/admission/operator.rs#L155-L207)实读封存与规则，尚不足以启动回测。

- **原准备。** V2 插件、CSV、JSONL、Parquet 绑定实际修订、周期、范围及额外校验窗口归属，保持活动配置校验。V3 按指定修订，供应商离线仍可读已授权封存。重开核原权限、目录、Seal、Segment 全文、时间轴及规则。新修订或规则不能补旧证。
- **取得 READY。** 依[手工策略准入 ADR 0148][ADR148]和[准备契约][手工]，核实回调、参数证书、执行、冻结、资格、仅 BACKTEST 晋升、工作绑定和准备指纹。手工不建 Research。确认另发命令，READY 不下单或派发。
- **消费预约。** [通用写入口](../../../src/storage/postgres/admission.rs#L470-L497)目前拦截任何占用预约的命令，[回执读取](../../../src/storage/postgres/admission.rs#L530-L588)遇到 Backtest 仍返回 `MissingEvidence`。建议在原命令登记边界增加仅由核验成功的原预约授权的创建路径。保持两条命令的锁顺序，锁后复核主体、语义库、请求、原 READY、授权和预约 Run。在同一持久事务提交 Admission、原 Run、冻结绑定和 Receipt。普通命令仍拒绝占用预约。重放核对所有关系，关联残缺不能补造。保持[原命令幂等契约][ADR104]。
- **市场。** 先验[双均线][均线]现货 Worker。[一期双市场](2026-12-09-backend-phase-one.md#阶段关口)保留。USD-M 独立验证签发、冻结及 MARK、INDEX、资金费等完整输入，离线不代证。

### 2. 研究从受理到时序统计

[Research 受理](../../../src/admission/research.rs#L265-L317)已写入 Run 和冻结绑定。[当前研究计划](../../../src/admission/research.rs#L421-L487)分开发段和样本外段，定义未来收益。[结果计划](../../../src/admission/research.rs#L527-L585)每段冻结一条统计，内含指标与诊断，不按指标增行。

[ADR 0147](../../adr/0147-time-series-association-and-dependent-uncertainty.md)要求单标的**时序** Pearson、Spearman 和配对平稳自助法区间。现有[截面统计及分期](../../../crates/research-statistics/README.md)与[移动区块推断](../../../crates/research-statistics/src/inference.rs)解决的问题不同。基线 `study` 中未见完整比较族、预期块长、重复次数、置信水平及 32 字节种子。未找到能直接满足这套契约的正式执行链。

研究准入授权前绑定版本化统计计划并核对命令指纹、授权、[Novelty 决策](../../../src/admission/research.rs#L493-L523)、冻结登记、结果引用和资源预算。[统计契约](../../research-time-series-statistics.md)规定方法和边界，[ADR 0152][ADR152]规定计算经 Runtime 调用。旧 Run 缺证保留原回执并报告，不补默认值、重签或改写。

**现有样本可直接区分两类计数。** [固定样本](../../../test/storage/research_novelty.rs#L16-L70)取 2026-12-01 UTC，因子为 `Mean($close, 3)`，预热 2 行，观测 10 行，预测跨度 1 分钟。以下容量按无缺行推导，实际配对还需扣除缺值。

| 计数范围 | 可配对的观测时刻 | 上限 |
| --- | --- | ---: |
| 整窗 [15:56, 16:06) | 15:56 至 16:04 | 9 |
| 开发段 [15:56, 16:01) | 15:56 至 15:59，16:00 的标签落到 16:01 | 4 |
| 样本外段 [16:01, 16:06) | 16:01 至 16:04，16:05 无窗内标签 | 4 |

保留 [Dataset 的 9 个标签断言](../../../test/storage/research_dataset.rs#L263-L279)。两个分段各自核对完整配对数、排除项、缺失和方差。短窗可有点估计，但达不到至少 40 对且至少 `10 × L` 对的区间要求。另选同一官方原件中足够长的窗口，冻结合规计划，验证非退化区间。仅用短窗会漏掉整个区间计算路径。

**长窗对照。** 长窗示例用 200 个连续观测点，预热行另计。两个区间各 100 根分钟线，预测跨度为 1 根。若无缺值，每段保留 99 对。取预期块长 `L=5`，满足至少 50 对的要求。两段各登记 Pearson 与 Spearman，比较族合计 4 项。族置信水平 95% 时，单尾概率为 `(10000−9500)/(20000×4)=0.00625`。下列两份计划分别预先固定种子与重复次数，不根据结果调整参数。

| 重复次数 R | R × 单尾概率 | 预期行为 |
| ---: | ---: | --- |
| 4096 | 25.6 | 通过尾部精度门槛。若无缺口和退化，取有序结果的第 25 与第 4072 项，序号从 1 开始。 |
| 400 | 2.5 | 低于 20，区间不可用。保留合法点估计和原因，不自动追加抽样。 |

区间内有缺失对时不得拼接为连续序列。每次重抽一整对，按本次样本重新计算并列秩。抽样退化按指标分别报告。比较族仅校正预登记的四项比较，不涵盖此前的反复试验。

### 3. 两个必须先做的接口验证

- **跨进程验证。** [回调回测的完成校验](../../../crates/runtime/src/trading/backtest/callback.rs#L541-L719)使用原请求、策略、执行绑定、经济结果、曲线与 `CompletedMemoryVenue`。[模拟券商](../../../crates/broker-virtual/src/memory.rs#L294-L339)导出轨迹仍需父端重建校验输入。[ResearchReport](../../../crates/runtime/src/research.rs#L186-L257)也是内存类型。真实小样本往返，正文及关联分项篡改、重封摘要，原模块须拒绝。缺验证能力时按 [ADR 0157](../../adr/0157-rust-backend-root-layout.md) 提交原模块最小扩展方案。禁止开放私有完成对象的反序列化、在宿主重写交易校验或只信子进程自报成功。
- **续租与单写会话。** [ADR 0090][ADR90]写明 Research 心跳使用独立连接和短事务。[ADR 0104 第 13、14 项][ADR104]要求单控制宿主并保留原 Worker 协议。[发布契约](../../postgresql-job-publication.md#权限和连接)要求发布和观察共用原物理连接，禁止另开业务写连接。现有 [ControlWriter](../../../src/storage/postgres/session.rs#L55-L107)会串行执行借用写会话的整个操作。开工前应明确心跳的连接归属，将结论写回原契约或补充 ADR。

| 续租方案 | 优点与风险 | 进入实施的条件 |
| --- | --- | --- |
| A．独立调度、原写会话短事务 | 保留撤销和角色保护。异步仍受长事务阻塞。 | 先修订 ADR 0090，证明事务、排队、锁等待和往返总和有余量，否则暂停认领。 |
| B．独立心跳连接 | 隔离排队，可能跨失权续租。 | 明确单写边界，数据库保证同宿主且失权不续租，无认领、发布、终态权限。仅查锁或进程标志不足。 |

**先证实 A。** 从最近成功续租算，120 秒租期减 30 秒心跳，调度、排队、锁等待和提交共余 90 秒。3.3 验同宿主作业与角色切换，3.4 加大结果发布。须有上界和余量，均值不足，无上界先停再另审 B。

均限一个控制宿主，默认不改角色、登录和拓扑。超时先停该 Attempt 派发和终结，按原身份查证。归属或失权屏障不明即停。

## 三、建议的执行顺序和职责

| 顺序 | 负责模块及交付 | 进入下一步的证据 |
| --- | --- | --- |
| 1．确认边界 | 研究统计、回测准入、Runtime、数据库和部署各自核对上节缺口。冻结统计计划、Worker 工件范围、连接职责和测试入口。 | 小样本能证明合法正文可复核、伪造关联被拒绝。现有公开接口不足时先审议所属层方案。 |
| 2．接通可执行输入 | `src/admission/` 与 `src/storage/postgres/` 负责原命令、原 Run 与冻结登记。[行情读端](../../../src/market_source/recorded.rs#L335-L361)、Dataset 及 [Generation][ADR117] 各自重验授权、内容与版本。 | T1、T7 的输入部分。同一命令同一 Run，缺证无新增 Run，旧预约仍可查。 |
| 3．认领与接管 | `src/storage/postgres/` 复用原 [Research Attempt](../../../database/postgres/migrations/0003_research_run_attempt_authority.sql)、[Backtest Attempt](../../../database/postgres/migrations/0016_backtest_run_attempt_authority.sql) 和[回测尝试序号](../../../database/postgres/migrations/0086_backtest_run_last_attempt.sql)。实现锁后判定、租约、失败分类、取消及恢复观察。 | T2、T3、T4。即使只接通部分发布观察能力，凡是不能完整查证的既有发布都阻止接管。 |
| 4．运行真实进程 | 根 [CLI](../../../src/cli/mod.rs) 增加 `OnlyAlpha worker`，Backend 监督计算子进程，通过继承的专用管道交付冻结输入。只在宿主持有派发和发布许可。 | T4、T5、T6。父子实际映像一致、异常可定位、业务写凭据和可写数据库连接均未继承。 |
| 5．执行与复核 | [OnlyAlphaRuntime](../../../crates/runtime/src/lib.rs) 经向量研究和回调回测入口执行，统计与交易组件提供自己的完成证据。Backend 校验关联、收回资源、交付内存候选。 | T3、T6、T7、T8、T9。重算内容一致，执行者历史可追溯。3.4 再验证真实发布、唯一胜者、提交未知与冷读。 |

### 认领与故障决策

[ADR 0090][ADR90]的尝试及租约规则和[ADR 0108](../../adr/0108-agent-ready-research-backtest-product-boundary.md)的回测归属继续适用。按 [ADR 0151][ADR151] 的 PostgreSQL 单事务发布裁决终态。恢复使用[原冻结输入重算](../../execution_runtime_recovery.md)，不从第 N 根 K 线续接。

1. **取得控制权。** 预检通过，宿主取得单写会话锁并核验数据库、权限和运行映像，再进入恢复与认领。进程重启生成新 Worker ID。新宿主不能沿用旧会话的权限。
2. **选候选与认领。** 依 [ADR 0116](../../adr/0116-authoring-execution-generation-and-research-binding.md#L41-L44) 和 ADR 0117 在认领事务内先筛选与已核验进程相符的 Generation。已绑定 G1 的工作不随 G2 激活而改绑，错误映像不能消耗尝试次数。每类队列按 `(queued_at, run_id)` 选择可锁候选。跳过忙行只用于调度。按原 Run、关联 Attempt 的顺序加锁，锁后取得 PostgreSQL `clock_timestamp()`。锁内核对发布、修订、取消、活动尝试、冻结绑定、Generation 和次数。短事务递增尝试号、登记唯一 ACTIVE，首次认领同时将 QUEUED 变为 RUNNING。计算期间不持行锁。
3. **派发。** 仅在认领提交确认且资格仍有效时，宿主私下签发一次性 `DispatchPermit`，绑定 Run、Attempt、Worker、有效序号、Generation 和输入摘要。Research 用 `attempt_number`，Backtest 用 `fencing_token`。每次续租、失败、取消、终结及后续发布都重查有效身份。消息不能恢复本地许可。
4. **观察与接管。** 复用 [PublicationRepository 的观察语义](../../postgresql-job-publication.md#接口与原子性)。先在合法写会话中锁定原 Run，区分原发布、确认未发布和仍未决。同一锁内恢复控制角色、重新核对条件再变更。普通读空、租约过期或进程消失单独都不足以确认未发布。

| 已观察事实 | 允许的动作 | 禁止的动作 |
| --- | --- | --- |
| 认领 COMMIT 结果未知 | 撤销不可信会话，按原身份观察。即使后续发现 ACTIVE，也按原控制事实等待或恢复。 | 从数据库行重造许可，重新派发或标记失败 |
| 读取失败、锁忙、缺证、确定不匹配 | 分别报告不可用、未决、缺证或不一致。错误不等于查询结论。 | 新建 Attempt、推断无发布、重取最新输入 |
| 确认未发布，原租约仍有效 | 保留当前执行权。进度停滞可诊断。 | 仅凭进度或 PID 接管 |
| 锁后时间达到到期点，确认未发布且允许重试 | 旧 Attempt 记为 EXPIRED，按锁内现状、额度和取消意图决定能否创建新 Attempt。 | 续活旧身份、重置原 Run 或沿用旧 fence |
| 排队时取消，或运行中已要求取消 | 排队取消无 Attempt。运行中在确定边界停止、收尾并核验。失联且已无活动 Attempt 时，查明未发布后收敛到 CANCELLED。 | 因取消再认领一次，发布部分结果或伪造零收益 |
| 明确暂时故障或确定的语义错误 | 按原失败分类和次数决定重试或终结。确定性错误不重复计算。次数耗尽且确认未发布、无 ACTIVE 后记 FAILED。 | 把操作故障当成研究结论，超过原重试预算 |
| 完整发布已证实 | 跟随原发布和唯一赢家。迟到取消、清理失败仅按所属事实记录。 | 重跑、覆盖终态或回写旧 Attempt |

Research 默认租约 120 秒、心跳 30 秒、最多三次尝试。回测的租期、心跳和尝试上限按回测所属契约单独核定。建议在 T9 中以三次为有界重试样例。租约使用数据库时钟，进程预算使用单调时间，交易仅消费冻结事件时钟。等于到期点即不得续租，参见仓内[锁后时钟先例](../../../database/postgres/migrations/0050_chart_native_execution_entry.sql#L278-L285)。

### 子进程与候选的交接

- **先分配预算，再启动。** 预检行数、声明字节、实际读取量和分配上界。按[有限作业契约][作业]与[发布预算](../../postgresql-job-publication.md#预算与错误)核对冻结绑定 256 KiB、成员上限 1,024、全部正式正文合计 128 MiB。管道另外限制帧长、累计字节、并发在途量和时限。先检长度再分配，避免把正文上限当作进程内存上限。记录实际峰值与各阶段耗时。
- **身份和顺序。** 建议进程握手核对协议版本、原工作绑定、实际目标和映像。每个 Attempt 独占管道，校验消息次序、输入摘要、成员数和结束标志。拒绝错尝试、重复、截断、尾随数据、超量及超时。内部消息用受约束的类型表达，不新增内部 JSON Schema。诊断输出单独有界读取，不能阻塞结果或续租。
- **心跳与进度。** 监督者独立调度续租，数据加载、计算、结果解码、核验和等待进程退出不占用写会话。记录上次成功续租、最近进度、当前阶段和资源占用。检测到丢锁立即停止新增派发与写操作。取消、超时或通讯中断后发出停止请求，并确认原进程已退出和被回收。失权时只清理自己的资源。
- **候选资格。** 输入耗尽、执行事件排空、原对象的完成校验、完整结果正文、子进程正常退出和正向回收缺一不可。宿主在交接前复核当前资格，后续发布仍须再次锁内验证。收到最后一帧后进程异常退出、退出码为零却没有完整正文，都不得签发 `CompletedJobCandidate`。失去回收证明时保留句柄和容量。若监督宿主本身退出，新宿主按数据库权属恢复，旧管道不能给新 Attempt 签发候选。
- **正常退出。** 按[排空契约][排空]，收到停机信号后不再开始认领事务，已开始的认领按在途事实处理。继续为安全收尾的任务续租，完成回收后释放写锁。排空属于宿主生命周期。进程退出本身不构成业务取消。
- **成员交接。** Research 交付 `CALCULATION_VALUES`、`STATISTICS`、`RESEARCH_REPORT`、`CAUSAL_EVIDENCE`。Backtest 交付 `EXECUTION_FACTS`、`ECONOMIC_RESULT`、`CLOSE_CURVE`、`CAUSAL_EVIDENCE`。核对真实正文、角色、轴、摘要和行数。动态成交序列按冻结的轴规则重建，空成交仍有完整结果。按[回测结果契约](../../backtest_result.md)保留订单、成交、费用、持仓、账户和策略账本原始口径。不得用余额、汇总数字或退出日志替代。

[ADR148]: ../../adr/0148-manual-strategy-admission-for-experimental-backtest.md
[手工]: ../../manual-backtest-strategy-validation.md
[ADR104]: ../../adr/0104-product-command-idempotency-and-kernel-recovery-closure.md
[均线]: ../../../examples/strategy/moving_average_strategy.rs
[ADR151]: ../../adr/0151-postgresql-business-publication-and-memory-work.md
[ADR152]: ../../adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md
[ADR90]: ../../adr/0090-research-execution-attempt-lease-fencing-and-recovery.md
[ADR117]: ../../adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md
[作业]: ../../job-execution-contract.md
[排空]: ../../operations/research-service.md#shutdown
