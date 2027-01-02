# 有限作业的冻结身份、结果计划与接口

本契约落实 [ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md) 与 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)。[Runtime](../crates/runtime/README.md) 负责内存执行。构建准入、任务认领、冻结输入与[原子发布](postgresql-job-publication.md)归产品宿主。

当前 Rust Backend 已接入[准入](../src/admission/)、[认领与租约](../src/storage/postgres/attempt.rs)、[输入读取与执行](../src/worker/)和[有限作业发布与读回](../src/publication.rs)。Worker 在原控制会话提交完整结果。候选和创建回执都不证明已发布。当前 CLI、HTTP 和 MCP 的查询范围见[产品传输契约](architecture/product-transport-contracts.md)。

## 事实归属和权限

PostgreSQL 拥有资产版本、构建程序／认证、Command／Run／Attempt／租约／取消及正式结果。ClickHouse 拥有 K 线及其精确版本。有限作业内存保存计算状态和未发布过程；持续交易正式意图、场所观察、成交、资金及因果事实逐步写 PostgreSQL。

冻结绑定、因子证书与结果清单的结构核对只能验证内容和引用，不能单独授予认证、数据源访问、发布、定版、晋升或实盘许可。调用方提供的 READY、布尔值、摘要和 JSON 不能代替所属模块的真实证明。运行角色不能直接通过写数据库绕过正式命令。

## 冻结身份

正式回测支持单标的现货下一开盘模型，以及[现货和 USD-M 线性永续分钟模型](#双市场分钟回测的冻结与交接)。各模型独立核对执行契约、映像探针及签发清单。现货下一开盘模型要求 [ADR 0117](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md) 的执行契约 `onlyalpha.backtest.spot-next-open-execution/2`、探针 `ONLYALPHA_SPOT_EXECUTION_PROBE_V2` 与核准的当前组件。退役或混合声明整组拒绝，不能产生新认领或 Attempt。当前契约下原工作仍绑定原 Generation、冻结输入和授权。提交结果未知时查证原操作，不得另建 Run 重发。

冻结作业的身份按所属版本的规范编码校验。下表按语义列出需要直接保存或经不可变引用核实的内容。不同作业的实际记录结构由各自的准入契约定义。

| 字段 | 含义 |
|---|---|
| kind | RESEARCH／BACKTEST 有限作业类别，不是新的 Runtime 经济模式 |
| scope.namespace／owner／run_id | 原语义数据库 UUID4、原所有者、原 Run UUID4；复用既有身份语言 |
| strategy_revision | 仅 BACKTEST：不可变策略版本（Python／Rust 回调的工件与冻结定义）；Research 不绑定策略修订或信号图 |
| factor_bindings | Research／Backtest 共用：不可变因子版本、因子表达式的规范化内容、算子注册表版本、解析后精确参数、数值规范及精确认证引用 |
| target_expressions | 仅 RESEARCH：评估标签 `TargetExpr` 的规范化内容与版本；严禁进入交易路径 |
| kernel_artifact／runtime_generation | 实际 Kernel 工件和既有 Generation 绑定 |
| initial_state／execution_configuration | 完整初始状态及执行配置的确切内容引用 |
| calendar／fees／market_rules | 影响结果的日历、费用、规则绑定；不从当前最新环境推断 |
| market | 原 Dataset snapshot、source revision、Bar 语义、商品集合、时间范围、版本／Seal／segment、轴、行数和内容摘要 |
| result_plan | 下文完整正式结果成员的声明 |

[研究受理](../src/admission/research.rs)直接绑定 `factor_bindings` 和 `target_expressions`，不要求策略修订或信号图。[手工回测确认](../src/admission/backtest/confirm.rs)通过原准备、策略规格、准入与输入指纹关联精确版本。不能把两类作业拼成统一的客户端请求体，也不提供旧信号图的兼容入口。

已有 Dataset／Source／策略版本指纹保持其所属算法，本模型只组合引用，不重新铸造这些事实身份。除已有 UUID4 身份外，摘要采用64位小写十六进制。引用完整性、真实内容和访问权限仍须 owning reader 验证，格式正确不是真实性证明。

每份绑定最多256 KiB；成员／引用列表各至多1024项，超限明确拒绝。版本、Seal、segment、商品以及成员集合按规范顺序编码，重复键拒绝；行情内容的时间顺序由 axis／content 精确绑定，不用集合排序重新排列事件。时间为 i64 纳秒，start < end；row_count = warmup_rows + sample_rows，使用检查加法，首版 sample_rows > 0。

Run 属业务 scope，不能随重试替换。Attempt、lease、fence、PID、主机、耗时和审计时间属于控制／观察；它们不进入该经济绑定。新 Attempt 必须加载原绑定引用的确切工件及输入，不能升级版本或替换 K 线。未知字段拒绝，不能借扩展 JSON 偷带隐藏输入。

### 双市场分钟回测的冻结与交接

[第五阶段执行能力](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#双市场分钟回测执行能力)由映像分别声明并验证。两市场回测分别受理。原准备、确认、命令重放和 Run 绑定须核对同一市场、签发 profile、精确执行契约、策略修订和[冻结执行政策](strategy.md#分钟回测策略)。同一提交身份改换市场或政策按冲突处理。

现货核验现货成交柱，永续分别核验合约成交柱、MARK、INDEX 和资金费原件。逐路验证授权，冻结 Binance 官方来源、原件摘要、解析版本、时间轴和可见规则。报告窗口由冻结配置给出，独立核对各路完整覆盖和永续应结算槽。一期整日 Research 和两个市场的定时策略共用同一冻结 `$close` 修订，在各自相同的可见输入上逐点核对。

成交柱继续通过 BAR 目录封存。常规 MARK 和 INDEX 在各自价格角色下核实。资金费由行情采集所属模块独立封存，绑定已授权的请求范围、分页与相邻记录、原始响应和逐行摘要、精确毫秒及同一行结算 MARK。不得按分钟补齐、冒充 BAR、以测试文件路径代替来源修订或从成交柱授权推断其他角色授权。

[现货分钟双均线](manual-backtest-strategy-validation.md#现货分钟双均线)按别名分别核对快慢线的参数、修订和证书，使用策略修订绑定的限价及目标数量。[分钟权重组合](manual-backtest-strategy-validation.md#分钟权重组合)还冻结组合修订及原配置指纹，按别名排序核对成员与权重。各项预热分别连续推进，首个完整观察由最长预热决定。原始柱收盘价和名为 `close` 的因子分别记录。父端独立按冻结信号、权重、在途订单和实际持仓核对决策，期末未成交单到期后不得凭空平掉持仓。

[独立开平策略](manual-backtest-strategy-validation.md#独立开平信号)分别冻结两份信号。订单管理按已闭合成交柱和实际回报推进。撤单必须先关联唯一在途委托，再按命令身份、时间、原因和券商终态复核。持仓计时从开仓成交可见时开始，止盈止损以持仓均价为基准。撤单回报与期末到期分别核对。各档止盈按买入原件、冻结步长和卖出限价复算累计目标，再从实际余仓核对本次卖量。跳档只接受一次合并委托，按同一委托的成交推进档位。实际减仓后继续按原始成本、峰值和持仓起点复核余仓，净仓归零才结束本轮。减仓委托与清仓冲突时先核对撤单回报，再按第一次清仓信号及实际持仓复核原因和数量。定时策略的撤单确认可能落在末根收盘，冻结规则覆盖该决策时刻。未能成交的末根委托仍按原定时刻到期，不延长行情窗口。

Worker 重开原件，按原执行契约装配 Runtime。父端以同一冻结输入独立复演，核对策略决策、券商原始轨迹、账户检查点、[经济结果与基准](backtest_result.md#分钟回测结果与持有基准)。确认子进程已退出并回收、Attempt 仍持权后，沿用下文四成员原子发布。`CAUSAL_EVIDENCE` 与 `EXECUTION_FACTS` 须能关联原可见轴上的逐点因子值、回调决策、订单意图、原券商顺序、应结算槽、截点仓位、入账及账户序号。冷读只按原契约核实留存事实，不执行因子、策略或撮合。

按 R 倍数退出时，冻结策略定义和分钟执行模型均绑定正整数千分倍率、初始止损及所选保护模式。复核从原开仓成交取成本，从开仓信号取当时已闭合的 ATR，按[策略退出顺序](strategy.md#分钟回测策略)逐柱重建保护线与目标量。用原订单核对实际成交推进的档位，报告中的 R 值不参与决策或恢复。 锁盈按原始最高可见收盘或已核实的实际减仓档位激活，两档独立复算。移动距离可以按初始 R 或最高单位浮盈的比例计算。撤单期间保留首次退出原因和触发线，撤单确认后按实际余量发单。

时间退出规则随策略和执行模型冻结。Worker 复核从原始收盘、开仓成交、入场 ATR 和实际减仓档位逐根重建[持仓计时](strategy.md#分钟回测策略)。不能从回调声明的达标时刻、减仓委托或预期余量反推成交。分段、跨日和等待撤单不重置本轮计时，归零才重置。

再入场参数随同一策略修订冻结。执行端入账后才可使用清仓成交。Worker 从原已核对的卖出决策、受理委托、同单全部成交、实际余量及空仓快照独立重建退出原因和价格。按已闭合的分钟柱、上一轮初始风险和当前信号重算再入场条件。未确认清仓、归属冲突或复演不一致时，不能据此认定可重新开仓。

[开仓比例](strategy.md#分钟回测策略)与规模模式、价格及数量网格随同一份输入冻结。按相邻轮次开仓前与清仓后的已核对空仓权益判断净盈亏。退出原因和连亏档位按较小比例限制下一次开仓，只有实际建仓才消耗本轮退出原因。Worker 从账户快照、同单成交、冻结限价和止损距离复算，逐项核对目标、调整后的意图、准入或拒绝结果和实际成交。买入持有基准不使用后续调仓状态。

账户回撤档位、恢复线和确认数随策略修订冻结。执行与 Worker 复验分别按有序收盘的已核对账户权益推进跨日高点及确认进度。达到回撤触发线时，按回撤、退出原因和连亏三者最小比例换算下一笔空仓净多买入。另行启用[深度回撤暂停](manual-backtest-strategy-validation.md#深度回撤暂停与试探恢复)时，按相同收盘时序推进暂停期限，沿用风险撤单和未知回报观察规则。试探只在实际建仓时计次，按清仓后的账户净变化判断恢复或再次暂停。试探上限与上述比例取最小值。不能用事后完整曲线、舍入的展示比例或当日局部高点代替当时可见的权益历史。见[账户回撤模板](manual-backtest-strategy-validation.md#账户权益回撤降仓)。

[日内开仓缩量](manual-backtest-strategy-validation.md#日内开仓缩量)按冻结定义独立启用日亏损、日内回撤两套档位。Worker 按成交簿和同刻账户快照复演每个收盘的日初权益、当日最高值、各档原始触线、连续恢复确认、单档退回和再次触线。不得从结果中的开仓量反推确认进度。换日重置日内比例及确认进度。按当时所有有效限制的最小值重算下一笔新开仓，与决策、实际受理量和成交原件核对。缺证或不一致时拒绝结果。

[日内减仓](manual-backtest-strategy-validation.md#日内减仓)随定义冻结触发幅度和累计卖出比例。Worker 从逐笔入账和同刻账户快照重建日初权益、当日高点和实际余仓，逐源核对档位、最严余仓目标、撤单与整单成交。报告按原受理单归因，不能从已达标的余仓倒推成交原因。

[日内清仓](manual-backtest-strategy-validation.md#日内清仓与恢复)的开关、阈值和再入场参数随策略版本冻结。Worker 用每根可见账户总权益和成交簿独立重建 UTC 日初与当日高点、首次触线、原单状态和实际余仓。回调自报原因、目标量或撤单与重建结果不一致时拒绝发布。日界保留未完成清仓和未终结的增险单。

[回撤持仓保护](manual-backtest-strategy-validation.md#账户回撤减仓与清仓)与开仓降档分别判定。Worker 按账户快照、受理单及对应成交核对高点、各档首次触线、同一实仓基准下的累计余仓目标与实际差额。按原单原因独立核对两组卖出的档位顺序，跳档成交只记一笔。回撤卖出不推进分批止盈档位。只按实际归零的清仓委托选择再入场规则。

## 构建身份和参数认证

因子只依赖行情与显式参数；不读仓位／资金／风控／成交，后续交易环节消费因子并负责这些状态。Research 与 Backtest 使用同一份因子定义与规范化精确参数：Research 走 `VectorKernel` 列式批处理，Backtest／SIM／LIVE 走同一因子的 `EventKernel` 增量推进，逐点结果一致，不比较经过交易过滤后的结果。

构建身份绑定规范化因子表达式、编写接口版本、算子注册表版本、类型程序、原语实现和数值规范；精确参数绑定身份独立。`FactorExecutionBinding` 引用 revision／program／parameters／numeric_policy／certificate。parameters 指向现有参数解析器按类型、默认值和约束解析后的完整规范化内容，不能把未解析的用户 JSON 或展示格式当成精确参数。

BUILDING／READY／FAILED 仅表示这个精确认证绑定的状态，不是整个参数域或作业状态。READY 且所有绑定相同才满足值一致谓词；真实证书存在、签发 owner、程序内容、关联和状态由 PostgreSQL owning reader 在准入时验证。版本创建自动构建并认证默认参数；新参数只做绑定和受影响认证，同一表达式版本不重新解析为另一份程序。未就绪作业明确拒绝，不在 Research 热路径补跑认证。

[算子数值规范](../crates/operators/src/registry.rs) `DECIMAL28_HALF_EVEN_Q12_V1` 采用 28 位有效数字、HALF_EVEN、输出量化到 12 位小数、统一正零。空值、预热、错误和除零行为由原语与输出类型明确。不能用二进制浮点或运算重排改变值，也不能据此修改资金、数量或账本的所属精度。

## 正式结果成员和消费者

`ResultPlan` 使用逻辑键、MemberKind、schema 指纹、axis（适用时）和行数约束，身份与物理文件名无关。

| 作业 | 必需角色 | 必须留存的实际内容／消费者 |
|---|---|---|
| Research | CALCULATION_VALUES | 冻结因子各节点／商品的类型值、轴和缺失标记；结果复现、因子检验与 Backtest 因子输入 |
| Research | STATISTICS | 因子统计计划（IC、RankIC、分层收益、换手率、相关性等）的实际值、NULL／INSUFFICIENT 和样本／方法绑定；Research 报告／Qualification |
| Research | RESEARCH_REPORT | 当前研究结果计划、报告、candidate／执行绑定及各结果成员引用；结果读取和定版溯源 |
| 两类 | CAUSAL_EVIDENCE | 输入、版本、实际执行者结束／资源回收、信号与交易因果关联和结果清单；完成／读取／恢复核查 |
| Backtest | EXECUTION_FACTS | 真实有序意图、拒绝、订单、成交、费用及资金／仓位因果事实；经济复核和审计 |
| Backtest | ECONOMIC_RESULT | 既有 owning Account／Ledger 结果、完整订单／交易、最终仓位／Allocation、账户及Ledger时间线、诊断；回测报告及Qualification |
| Backtest | CLOSE_CURVE | 实际 sample Bar 对应的NAV／高水位／回撤／account sequence，原同数量buy-and-hold比较及样本边界关联；Web结果和图表 |

Research 不再发布 `SIGNAL_VALUES`；该角色随策略纯信号图退役，策略只存在于 Backtest／SIM／LIVE 的统一事件链。当前纯因子 Research 与回调策略链路均使用各自的现行结果契约。

冻结时已知的序列采用精确rows；EXECUTION_FACTS允许rows=null，表示由真实执行owner产生最终计数，而非预知成交数。其实际事实轴也可能执行后才知道：这时axis=null，并必须冻结axis_rule（规范排序、事件身份和分区规则的确切内容摘要）；其他序列仍冻结已知精确axis。最终inventory必须保留相同axis_rule，并由实际owner从全部真实事实计算具体axis、给出实际rows；缺失轴／计数或错规则拒绝。check_inventory只能核对这些描述符，后续完成／发布owner还必须按冻结规则重算实际正文的轴并核对摘要，不能用任意hash代替。不得将“动态计数”误解为可以删事实。经济／报告／因果根各为一条完整结构化内容；带逐行序列的角色必须绑定轴。允许一个角色按逻辑键拆出多成员，但成员全集必须在计划中声明，不能在读取时以缺省空表补齐。轴、schema、行数、逻辑键不同都不能作为相同成员接受。

最终成员的内容摘要、唯一发布身份和终态由正式发布事务负责，计划不是完成证据。`check_inventory` 只能检查描述符全集，不证明正文、数值、因果或真实完成。Freeze／Qualification／Promotion 只能消费 owning reader 已验证的正式发布，不能消费构建证书、Command回执、内存候选或诊断日志。

### 当前四成员的身份与校验

本期按逻辑键的 UTF-8 字节序固定四件。记 `H(x)` 为对既有紧凑规范 JSON 的 UTF-8 字节取 SHA-256，正文摘要直接取已核对的规范原字节。描述符中的 `schema` 为[成员格式身份](../src/admission.rs)，内部内容由所属 Rust 类型校验。因果成员保存 `axis`、原绑定摘要 `binding`、Runtime 原件 `body`、汇合身份 `join` 和另外三件的正文摘要映射 `members`。汇合身份包含 Run、Attempt、Worker、序号、围栏和 Generation。完整发布清单由仓储另行构造，避免循环引用。

**[纯因子研究](../src/publication/research.rs)** 留存含预热的逐点因子值与标签、开发段和样本外段的 Pearson 与 Spearman 报告、研究报告和因果原件。行情轴逐点使用 `[instrument_id,bar_start_ns,bar_end_ns,ts_event_ns,revision]`。计算轴为其有序数组摘要，统计轴为已登记的两段 `study.samples` 摘要。空值保留为 null。

- 科学计划为 `H(["ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_PLAN_V1",dataset_snapshot,axis,rows,warmup_rows,sample_rows,expression,expression_fingerprint,parameters,numeric_policy,target_canonical,target_fingerprint,horizon_bars,execution_configuration])`。因子图指纹含算子语义版本，参数使用精确参数指纹，执行配置为原统计计划摘要。
- 按原段顺序构造 `projections`，每段为 `[sample,pearson,spearman,diagnostics]`。科学内容为 `H([["calculation_values",calculation_schema,axis,H(values)],["statistics",statistics_schema,statistics_axis,projections]])`。读者按原观测复核统计计划、输入、诊断和点估计，核对置信区间状态、端点和精度，不重新抽样。
- `research_result_fingerprint` 为 `H(["ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_RESULT_V1",科学计划摘要,科学内容摘要])`。报告精确引用统计计划、两类原件和科学计划。Run、Attempt、执行进程、部署和回执不进入科学投影。`artifact_content_fingerprint` 为本 Run 的发布摘要，计算完成引用为因果成员正文摘要全集。历史防重只核对原切点、发布关联和赢家，不能据此签发完整读回证明。

**[现货下一开盘回测](../src/publication/spot.rs)** 的收盘轴为样本内逐柱十进制纳秒字符串对 `[bar_start_ns,bar_end_ns]` 的有序数组摘要。执行事实轴按单标的、从 1 连续编号的 `[sequence,family,H(body)]` 数组取摘要，保留冻结规则。逐柱核对开盘与收盘、执行事件、唯一 END、场所协议链和经济结果。允许全程无成交，禁止以空表表示行情未耗尽。Run 的 `result_fingerprint` 为发布摘要，`evidence_fingerprint` 为因果成员正文摘要，`determinism_fingerprint` 为 `H(["ONLYALPHA_SPOT_DETERMINISM_V1",经济轨迹摘要])`。轨迹复用[原经济核算口径](../src/worker/spot/economic_trace.rs)，冷读不运行策略、撮合和交易主循环。

## 生命周期和失败分类

沿用所属模块的 Run、Attempt、租约时钟、领域生命周期时钟和执行权校验。研究和回测各自核对终态与完整发布的一致性，不另建状态机，不混用持久化状态。

COMPLETED 必须同事务拥有完整正式结果；CANCELLED／FAILED 不发布部分结果或假零结果；活动状态不对外暴露正式候选。CANCEL_REQUESTED 是取消意图，不能自行撤销已完成发布。完成／取消竞争由正式 owner 在受控事务中裁定，不能靠本模块的值谓词改变状态。

内部错误按原因区分非法输入、缺证、暂不可读、确定不匹配、未就绪、结果未知、超出预算及结果异常。结果未知不能充当失败终态。公开 HTTP 错误须按真实操作另行定义，不能直接复制内部枚举。

## 分阶段接口和权限约束

产品宿主准备冻结输入时，须核对以下身份。`market.source_revision` 使用既有 Revision fingerprint，读取 `market-data-revision:<fingerprint>`；`seals` 使用既有 `seal:` 后的摘要；`segments` 使用每个完整 `[segment_id, content_hash]` 引用的 canonical fingerprint；`versions` 使用原 data_version 字符串的 canonical fingerprint，不要求外部版本字符串本身是摘要。`bar_semantic` 使用原语义记录摘要，`axis` 使用有序 `[instrument_id, bar_start_ns, bar_end_ns, ts_event_ns, revision]` 行列的 canonical fingerprint。完整原值仍由所属 Revision／Seal／segment 证明，不用这些摘要推断权限。

`MemoryBudget` 同时限制行数、传输／保留的逻辑字节及声明分配量；加载前检查计数、整数运算和向量槽位，再从 owning reader 读取精确不可变程序／证书／参数的声明字节数，按当前加载和绑定路径预留工作区，不对每个小因子机械预留存储最大值。该查询只计费、不产生 READY；正文仍需独立完整核验。物理读取使用更小的每次上限，不修改共享 Host 配置；加载中继续计费，超限不 spill。该预算不是操作系统 RSS 限额，RSS 单独实测。正式 Run／Attempt 与完成发布不在输入模块内创建；其后续接线仍须真实 owner 证明。

受控图证明须由产品构建方在明确的构建准备中写入 PostgreSQL `calculation_build_proof`，精确绑定图／参数、实现／工件、Source 构建语义和固定合成语料；六类案例及逐节点覆盖完整保留。实际作业携带原证明引用，`restore_strategy_inputs` 和恢复缺证只拒绝，不构建、不选择最新证明。Formal Run 和手工策略验证的 owning 读取事务核对该原始不可变事实；逐节点 Witness 使用相同完整正文派生。合成语料不是实际行情事实，不能替代 ClickHouse 切片验证或 Source 权限。

同一精确构建键在明确的 Read Committed 自有事务内通过 PostgreSQL 非等待事务锁隔离在途构建，已忙时结构化拒绝，只有正向 join 后才原子持久化证明。事务锁的生命周期参考 [PostgreSQL 18 锁文档](https://www.postgresql.org/docs/18/explicit-locking.html#ADVISORY-LOCKS)；平台行为不替代 OnlyAlpha 的正文校验与事实归属。历史工件保留原严格验证，新作业没有旧受控执行回退。

### 作业内存管理

每个 Worker 控制宿主共享一份 [MemoryManager](../src/memory.rs)。读者保留原件和分项检查，交接输入时先按 [MemoryBudget](../src/memory/budget.rs) 核对当前作业的行数、传输、保留和声明分配量，再原子调整宿主总量。不可复制的 [MemoryReservation](../src/memory/reservation.rs) 按所有权归还，多个持有者共享一份预留。[MemoryUsage](../src/memory/usage.rs) 记录逻辑用量、可用额度和预留峰值，不能推算实际进程驻留内存。

Worker 的 `JobMemory` 在重开研究或回测原件前按原 Run 准备。仅需收尾的记录不加载计算输入。排队不释放输入额度，取得原 Claim 后才关联 Attempt。资源申请不等待控制位，不授予执行权。容量暂时不足时保留未认领作业，继续处理在途任务、续租和取消。计算进程仍受独立并发许可约束。原件、规范编码、交接时重叠的工作区和复核期间并存的候选都要纳入预算。已知上限复用现行读取及传输契约，现货正文按实际分块增长，不能依据对端声明扩容或裁掉合法交易历史。

部署方可在启动宿主前设置 `ONLYALPHA_JOB_MEMORY_MIB`，使用无前导零的正十进制整数，单位 MiB。进程首次读取后固定。未配置时每个内存池的逻辑预算为 6 GiB，在指针宽度不足的平台取可表示的 `isize` 上限。按需预留，不预先分配。显式配置可以调低或调高，配置非法时拒绝作业。计算子进程不继承此变量，请求不能覆盖额度。Worker 执行槽共享同一个池，准备阶段的独立历史读者使用单独的池。每段历史在追加前要为原件和装配副本预留，分配失败不改变已有预留。报告读者单独计量。先为头部及其核验副本预留，再按同一授权快照内各成员的物理字节总和计算原件及复核副本，另计最大物理行、最大成员两倍的转义空间及响应封套。分钟回测凭已校验的冻结绑定分阶段复用额度。原件、两份头部、最大物理行和封套全程保留，复核副本与响应转义按二者较大值一次性预留。复核退出后才允许编码响应，预算随交付或放弃归还。额度不足时保留原预留，禁止交付残缺内容。部署时需为同时工作的各池、完整经济事实、进程开销和复核留足实际内存。

[分钟输入](../src/worker/pipe/minute_pages.rs)按成交柱页、参考行情页、逐日封存的顺序传输。永续按 MARK、INDEX、资金费的顺序组成一条连续编号的参考序列，跨角色不重置页号。每个分钟作业的成交柱和参考行情共用 1 GiB 逻辑预算。现货只计成交柱，永续合计四路。计入压缩页、逐日封存、解码缓冲、交接时重叠的目录、逐帧摘要、来源索引和回放窗口。准备验证还需保留供最终授权核对的封存副本。准备端在签发前校验，发送端在交接至响应结束期间持有预留。额度不足按输入资源不足处理，不能截断历史。宿主另行核对完整作业额度。每帧传输一页（最多 128 行）或最多 4 组日封存，按固定顺序和实际窗口验证长度，再校验全量规范摘要和输入结束。

父端持有冻结元数据、整件长度与摘要，并对发出的规范帧逐一留存摘要。子端接收时核对完整请求并确认输入结束。准备校验或执行完成后，子端按原顺序归还原件，发送方每交出一页即释放该页。父端先按原摘要核对归还帧，再解码并重核整件。执行响应以内含的输入摘要指代已归还的原件。父端核对响应身份后用归还的原件独立复算，按规范分帧逐字节比对结果和 EOF，正式因果证据仍持有完整原件。缺页、换序、替换、断管或非正常退出均不发布。原件移交不授予结果发布资格。

回测按每段 1,440 根已闭合分钟柱推进同一个 Runtime 任务。跨段保留因子窗口、策略回调、未结订单、可用资金、持仓和永续资金费状态。仅在真正排空后收尾。任务进程丢失时仍从原冻结输入重算。永续的参考来源和执行输入按[分钟结果页目录](backtest_result.md#分钟回测结果与持有基准)引用同一候选内的原件。生成端按实际顺序计算摘要，复核端从原件逐页重算。复核完成前保留四个逻辑成员，页界不产生独立完成状态。

当前[作业预算](../src/worker/job_memory.rs)初次申请取每类作业准备和输入交接两个阶段的较大值。准备期包含行情读取和原件复核副本，重开后按实际输入收缩，另保留握手、传输和结果缓冲。该口径覆盖 Worker 管理的输入和交接对象。运行时映像和工件核验的临时缓冲由各自的读取模块单独限额，不计入作业预算。该预算也不覆盖全部 Rust 堆分配、数据库驱动、计算内核或其他独立进程。预算检查不能替代各读者的原件长度预检。额外的进程监测和业务缓存按需接入。

[计算进程监督](../src/worker/process.rs)保留 120 秒启动、握手与请求交接保护，派发许可仍可提前到期。冻结分钟回测从启动开始的总时限按冻结半开区间向上取整的日数计算，首日 120 秒，此后每增加一日加 10 秒。串行准备页共享 120 秒基础时间，仅累加需要实际执行的分钟任务的额外时间。验证回执按同一窗口复查。其他任务沿用原时限。租期、续租、取消、失权和强制回收窗口仍按[原控制契约](adr/0158-worker-heartbeat-and-control-session.md)执行。

现货子端对同一份完成证明先取长度和摘要，再以单帧缓冲发送，策略只执行一次。父端按自己复算出的块申请剩余额度，逐字节核对原协议，不设单独的累计正文长度门槛。进程回收与复核汇合前保留预留，成功交接时由候选继续持有。资源不足导致无法独立复核时保留未知状态，沿原身份查证，不能记为交易拒绝或发布成功。取消请求、超时通知、移除缓存索引都不能单独证明内存已释放。

冻结绑定和研究五列轴由父端保存，连同原输入一起核算。原监督任务、槽内保留的输入和候选共享该 Attempt 的预留。回收和复核汇合后在控制事务外准备正式成员，按原文、传输缓冲、解析工作区和绑定换算逻辑额度。回测由父端按独立复算的成员长度和固定封套边界[从内存块拆出正文](../src/publication/payload.rs)，消费完的块立即释放。传输预留覆盖未释放的尾块，不申请整份连续副本。单帧研究沿用原计费方式。分拆后计入正式正文总量、块目录、传输缓冲和清单空间。单行成员只预留最大物理行，分块写入则按目录与两块正文传输空间中的较大值预留。不能通过提前归还额度、拆开事务、裁掉经济历史或溢写磁盘处理资源不足。准备失败保持原尝试可查，已发送提交但无法确认时按原 Run 观察。正式结果仍受[仓储预算](postgresql-job-publication.md#预算与错误)约束。

可重建缓存由所属模块用确切来源、版本、窗口及授权范围管理。复用前仍须满足原件、权限及独立读回要求。研究工作区按作业隔离，运行中的算子、订单、仓位和资金状态由对应业务模块管理，不能按缓存过期策略清退。首版不引入通用数据缓存、独立服务、磁盘溢写或新的对外接口。

### 内部接口职责

下表定义目标职责与核验要求，接口名用于说明分工。发布、观察和结果读取由产品宿主的同一仓储边界提供。尚未接入的操作不得返回伪成功。

| 所属模块／接口 | 输入和输出 | 必需的真实检查 |
|---|---|---|
| 构建 owner：request／resolve_ready_binding | 精确版本＋解析参数 → 构建请求／确切就绪绑定 | 真实程序与证书、权限、版本和参数；不发明全域认证 |
| 输入 owner：JobInputLoader::load | FrozenJobBinding＋MemoryBudget → PreparedJobInput | CH切片正文、引用、轴／行数／摘要及权限，内存分配预算 |
| 交易 owner：Session::new／apply | 纯RunBinding＋RunConfiguration／TradingInput → 当前typed会话／AppliedEvent | 不依赖Backend或DB；信号后执行完整经济规则 |
| 结束 owner：Runtime 有限回测／Research 收尾 | 输入耗尽、事件排空、完整经济状态和只读核验 → 已完成的内存结果 | 客户端不能构造完成证明；宿主另证真实子进程回收与发布资格 |
| 仓储 `publish` | 原 Claim、执行证明和私有 Prepared → Published／AlreadyPublished／取消／失权／明确错误或未知 | 原 Run 锁、修订、有效租约和围栏、全成员与冻结绑定、唯一发布、终态同事务 |
| 恢复 `publication::observe` | 可信主体、种类和原 Run → Published／Unpublished／Unresolved | 持单写锁和原行锁查证。低权限 `observe_readonly` 不能返回 Unpublished |
| 恢复：JobRecovery::resolve | 原Run观察 → 已发布复用／新Claim重算／完成取消／等待／拒绝 | 保留Run、遵循现有重试规则；缺工件／数据不能换最新 |
| 查询 `publication::read` | 可信主体、种类和原 Run → 验证后的 Published | 独立登录、权限、完整类型、正文摘要和成员关联，不重跑回测 |
| 持续交易：DurableFactPort | 原PreparedTradingFacts／TradingBinding → durable receipt／恢复事实 | PG正式事实、committed-unready投影、外部未知对账；receipt不是LIVE权限 |

AttemptClaim 继续由现有认领模块私有构造，不新增可由客户端反序列化的 claim。CompletedJobCandidate 只由真实 owner 和 joined 证明构造。Backend 派单还要求正式仓储确认提交及既有准入后产生的私有 DispatchPermit；内存结果、任意port实现及外部布尔值不可转换。第一阶段不新增这些权限对象的伪构造器。

## 性能计量边界

以下名称是后续观测接线的统一口径；第一阶段没有新增已生效span，也不以契约测试耗时宣称引擎性能。

| 口径 | 起止和分母 | 所属后续阶段 |
|---|---|---|
| factor.build／factor.certify | 表达式解析、静态因果校验与算子 DAG 编译／精确参数认证，各自总耗时；不计入每Bar执行 | 一、三 |
| job.input | READY绑定解析至CH实际内容／轴／摘要验证和加载完成；实际输入rows／bytes | 四 |
| factor.batch／factor.event | 同一因子定义与输入的向量／事件计算；注明warmup与sample | 一、三、五 |
| trading.execute | 已准备输入至完整交易输入消费与drain，不含CH准备／PG发布；实际K线数，不是OPEN／BAR step数 | 五 |
| result.prepare | owner结束检查、成员整理、canonical编码和子进程正向回收；分别记子项和墙钟 | 五、六 |
| result.publish | 原Run锁等待、全成员插入／校验、终态和COMMIT确认；不能漏SQL写入 | 二、六 |
| result.read／response | 正式GET读取／校验至后端响应，再至浏览器可见；不触发回测执行 | 六、九 |
| trading.restore | 持续PG事实读取、typed状态重建、投影与对账；与有限作业重算分开 | 七 |

[基准清单](../test-data/backtest-benchmarks/inventory.json)按 `crate` 和 `target` 登记。Runtime 的 `retained` 和 `recovery` 测量内存会话、结果读取及恢复。算子、计算和经济组件保留各自基准。PostgreSQL 正式发布、恢复和产品查询耗时须由产品宿主恢复后的实际链路测量。

总墙钟按排他阶段及真实并行等待解释，嵌套span不相加；准备、交易、收尾各单列，未闭合耗时明确列出。冻结代码／工件、机器／资源、输入／版本、样本数、缓存、内存预算和观测开关。既有300/120秒门槛不放宽，不新增硬吞吐阈值；新长时专项须有单独预算。

### 分钟现货的快速计量

[现货定向测试](../src/admission/strategy/minute.rs)按[同一单调时钟](../src/worker/minute/calculation/timing.rs)报告四段排他墙钟。数据准备包含原件读取或受控构造、数据绑定和策略装配。交易从开始消费事件至排空，包含因子、策略、准入、撮合、记账和分段交接。结果输出计入检查点、内部复演、经济结果构造和内存编码。结果校验明确区分 CSV 黄金答案与完整独立复演。数据库写入、交付和冷读另测。重复改变分段宽度的确定性对照不计入一次回测。

每根已闭合柱只计一次。有新订单意图的柱归入信号组，无新意图但有订单回报的柱单列，其余归入普通组。信号和回报两组合计可观察下单至后续回报所涉及的处理开销。另报有成交回报的柱数，不重复累加。跨段整理与最终排空计入交易总时间，不归到下一根。各组吞吐都以本组实际柱数除以本组墙钟，不对各组速度取平均。

正常回测的性能目标为交易阶段至少每秒 10,000 根，两年 1,052,640 根对应 105.264 秒。五分钟目标另按整条回测流程核对。比较需固定样本、策略、交易密度、优化级别和机器。两项目标均不改变交易准入、监督时限或发布校验。

## 验证边界

一期按 [ADR 0159](adr/0159-linux-container-deployment-and-verification.md) 在目标平台上使用同一目标的已安装静态 ELF。重启容器、切换镜像或增加副本不产生写权或执行许可。父子均应核对真实运行身份与冻结工件，进程句柄、原管道、原工作和 Attempt 必须相符。缺证时禁止认领或接纳候选。另行证明进程已退出且已回收。跨平台切换不产生对原 Run 的接管资格。见 [原生执行绑定](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#有限作业执行能力与原工作绑定)。

契约回归用于核对规范化身份、精确绑定、错误分类和结果计划。数据库原子性、证书真实性、ClickHouse 正文、进程恢复、回测性能和 Web 产品行为分别通过相应的实际入口验证。
