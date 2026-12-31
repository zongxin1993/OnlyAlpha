# 长周期分钟回测的开源案例与回归设计

调研对象是 Binance 现货分钟双均线和 USD-M 线性永续定时策略。核心问题是把同一段历史分批交给引擎，哪些事实必须保持相同，哪些差异来自输入身份或真实窗口终点。本文按[开源工程证据方法](open_source_engineering_evidence.md)整理设计和反例，供测试设计使用。正式语义由[分钟作业契约](../job-execution-contract.md)、[策略契约](../strategy.md)、[结果契约](../backtest_result.md)及相关 ADR 定义。

## 先分清三种对照

| 只改变什么 | 应该比较什么 | 容易误判的地方 |
| --- | --- | --- |
| 同一冻结请求只改变 Runtime 每次推进的长度 | 同一任务跑到排空，按原顺序比较因子、决策、订单、成交、记账和四个逻辑成员的规范正文 | 一段结束时提前清仓、撤单、清空均线或再次预热 |
| 相同原始行情和模拟规则，仅在两种选择均合法时对照单修订和连续多修订 | 先独立验证每个选择的授权、原件和有序摘要，再按可见时刻比对经济事实和因果关系 | 来源选择变了，要求 Run、原件引用和整份摘要相等会误报。永续仍按完整 UTC 日逐日授权和封存 |
| 共享前缀，改变尚不可见的后缀或提前结束窗口 | 比较共同前缀内、终结处理前的逐点状态，另验各自的终结事件 | 短窗的到期事件不能出现在长窗中段。成交时刻也不能代替发出信号的时刻 |

依据见[跨修订选择](../market_data_source.md#分段增量导入和跨修订读取)、[统一事件引擎](../adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)、[运行分段和观察记录](../../src/worker/minute/calculation/execution.rs)及[原件冷读](../../src/worker/minute/calculation/retained.rs)。父进程按冻结输入独立复演，冷读只验证已发布原件。用同一个有误的程序跑两次也能得到相同结果，所以还要有独立算术预期。

## 开源实现和已知问题

| 参考设计 | 上游证据与适用范围 | 在 OnlyAlpha 中如何使用 |
| --- | --- | --- |
| [NautilusTrader 流式执行](https://github.com/nautechsystems/nautilus_trader/blob/develop/docs/concepts/backtesting/apis-and-runs.md)在批尾暂停，最后才调用 `end()` | [#5054](https://github.com/nautechsystems/nautilus_trader/issues/5054) 修正零点快照定时器用旧价撮合。维护者另说明终止时处理尾单属于其有意行为。[#3920](https://github.com/nautechsystems/nautilus_trader/issues/3920) 修正停机后继续消费数据 | 保留同一个 Runtime 任务。分别测段尾、真实终点、取消及失权。零点、MARK 更新、计时器和排空都不能凭旧价制造成交 |
| [LEAN 同步器](https://github.com/QuantConnect/Lean/blob/master/Engine/DataFeeds/SubscriptionSynchronizer.cs)按可交付时间归并各订阅 | [#10359](https://github.com/QuantConnect/Lean/issues/10359) 的费率字段正确而通用读值为零，已由 [#10373](https://github.com/QuantConnect/Lean/pull/10373) 修正。[#9801](https://github.com/QuantConnect/Lean/issues/9801) 报告数据结束后沿用旧费率，按[退市支持问题](https://github.com/QuantConnect/Lean/issues/9795)重复关闭，不能据此断言已修复 | 让成交价、普通 MARK、INDEX、结算 MARK 与费率取不同值，逐层查证读取角色。缺行、真实零费率与零仓分开验证 |
| Freqtrade 的[前视分析](https://www.freqtrade.io/en/stable/lookahead-analysis/)和[递归分析](https://www.freqtrade.io/en/stable/recursive-analysis/)通过重跑对照揭示未来数据依赖和预热差异 | [#12168](https://github.com/freqtrade/freqtrade/issues/12168) 中延迟入场触发误报，[#12229](https://github.com/freqtrade/freqtrade/pull/12229) 调整诊断的订单模型。[#11346](https://github.com/freqtrade/freqtrade/issues/11346) 展示诊断通过仍可能错误对齐未闭合柱 | 保留冻结限价、初始资金和在途单。改变后缀时逐点比较可见前缀，单独检查首个有效值。不能换成市价来取得一致结果 |
| Freqtrade 的资金费采集与仓位调整 | [#12583](https://github.com/freqtrade/freqtrade/issues/12583) 提醒不同标的和时期的费率间隔会变化，[#12599](https://github.com/freqtrade/freqtrade/pull/12599) 增加动态处理。[#7978](https://github.com/freqtrade/freqtrade/issues/7978) 的细粒度回放错算已有[修复](https://github.com/freqtrade/freqtrade/commit/89eb1b0) | 现有 [USD-M 模型](../../src/worker/minute/calculation/model.rs)冻结 28,800 秒间隔。按该模型检查槽与官方原行一一对应。遇到不兼容时段要报告并拒绝，不能推断 BTCUSDT 必然改频，也不能自动切换规则 |
| [vectorbt 的交易与持仓视图](https://vectorbt.dev/api/portfolio/trades/)区分未平仓与已闭合记录 | [#810](https://github.com/polakowo/vectorbt/issues/810) 经维护者解释后关闭，属于交易收益率分母和统计范围的理解差异 | 分开核算成交笔数、闭仓周期、现金、持仓市值与总权益。末仓继续估值，不为凑完整周期添加平仓，持有基准不进交易账本 |
| [Backtrader 的滚动缓存](https://www.backtrader.com/docu/memory-savings/memory-savings/)按最小计算周期保留工作集。NautilusTrader 减少[账户快照](https://github.com/nautechsystems/nautilus_trader/pull/5237)与[资金费结算](https://github.com/nautechsystems/nautilus_trader/pull/5238)对历史的重复复制 | [#3889](https://github.com/nautechsystems/nautilus_trader/issues/3889) 的泄漏位于跨语言批次缓冲交接，维护者已修复。这不能证明 Rust Worker 存在同一泄漏 | 分开测滚动状态、临时副本和必须保留的证据。减少重复分配时仍保留原始事实、父端复演和完整冷读 |
| PostgreSQL 客户端读取与提交 | [rust-postgres #840](https://github.com/rust-postgres/rust-postgres/issues/840) 解释未读完大结果流就在同连接等待下一条 SQL 的阻塞。[pgx #2110](https://github.com/jackc/pgx/issues/2110) 说明客户端超时与服务端提交可以同时发生 | 原路径已逐块读取。改成批量读取时先消费完一批，保持同一快照。提交不明时查原 Run，不能按失败重发 |

## 先验证样本，再扩大时间窗

[Binance 官方归档说明](https://github.com/binance/binance-public-data)明确现货自 2025-01-01 起用微秒，归档也可能在同一路径更新。[上游 #483](https://github.com/binance/binance-public-data/issues/483) 报告多标的 USD-M 一分钟 MARK 和 INDEX 缺行，包括 2024-08-12 10:02、10:03 UTC。报告者称相关归档校验和可通过。这是复查线索，不能据此断定本批原件有缺口，也不要使用 issue 附件作为行情。

1. **按角色清点。** 先固定 UTC 左闭右开窗口、标的、原件、解析版本、授权和规则。按开盘时刻逐槽核对现货成交柱、永续成交柱、MARK、INDEX，按结算规则另查资金费。覆盖上述日期时优先查相邻分钟。对照删除中间一行、重复邻行使总数不变、交换角色，均应拒绝。禁止前值填充、插值或改用五分钟线。复用[行情窗口](../../src/market_source/history.rs)与[参考序列校验](../../src/worker/minute/calculation/curve.rs)。
2. **核对跨年和跨修订。** 若跨越时间单位切换，先按[插件原始单位](../../plugs/onlyalpha-data-source-binance/src/spot_archive.rs)校验两侧首尾时间，再核对归一后的连续分钟轴。错标单位或闭合时间偏一原始单位必须拒绝。只有满足[原准备约束](../manual-backtest-strategy-validation.md)的相邻段才能组合。按同名路径换入不同摘要后，原 Run 只能按原修订查证，缺原件不得借用新文件。跨段交易规则变化应拒绝整窗。
3. **区别日数与容量。** 两年窗口按实际日期计算。730 天有 1,051,200 根，731 天有 1,052,640 根。每份安装清单和操作员命令按真实 UTF-8 字节分别核对。[安装测试](../../src/integration/frozen.rs)构造 730 个配置，[管道测试](../../src/worker/pipe/minute_pages.rs)用 731 天整数序列验证现货分页并核对永续计数。两者都没有验证双市场两年真实回放。官方归档读回也不能代替[本仓库 #164 的公网采集专项](https://github.com/zongxin1993/OnlyAlpha/issues/164)。

## 能直接落到本仓库的用例

### 现货同一买单在三个终点的不同结果

沿用[现货双均线用例](../../src/admission/strategy/minute.rs)的 `mean_window` 和 [2026-12-01 官方 CSV](../../test-data/crypto-backtest/binance-2026-12-01/spot/original.csv)。按原始顺序从 1 编号，冻结 MA5/MA20、初始 2,500.25 USDT、目标 0.003 BTC、买限价 59,900、卖限价 59,000 和零手续费。用原列十进制独立计算完整均线，只在下一根合格柱触价后按委托价计账。

| 最后保留的柱 | 预期行为 | 成交 / 闭仓周期 | 期末现金 USDT | 期末权益 USDT |
| --- | --- | --- | ---: | ---: |
| 119 | 快线 59,418.876 高于慢线 59,410.213，买单在真终点后 1 ns 到期，释放预留 | 10 / 5 | 2,486.75 | 2,486.75 |
| 120 | 原买单在第 120 根成交，持有 0.003 BTC，按 59,397.46 估值 | 11 / 5 | 2,307.05 | 2,485.24238 |
| 132 | 跨第 128 根页尾，原持仓按 59,640.71 估值 | 11 / 5 | 2,307.05 | 2,485.97213 |

前五轮现金为 `2500.25 − 5 × (59900 − 59000) × 0.003`。第六次买入扣除 179.70 USDT，权益加回实际持仓乘以末收盘价。第 119 根只作为中间切点时，不能出现短窗的到期回报。对 132 根分别按 119、127、128、129 根推进，与连续结果比较。保留已有的 19/20 根预热、反向目标阻塞、末柱无下一根和证据篡改测试。

另用 [Runtime 前缀用例](../../crates/runtime/src/tests/backtest_input_prefix.rs)对照可见时点前后，改变尚未交付的后缀，核对已见因子、订单和成交不变。迟到的上一柱即使最终闭合，也不能追溯命中订单尚未合格时的开盘。

### 五个完整 UTC 日把四种边界叠在一起

[单映像 HTTP 用例](../../tests/api/test_http_publication.rs)保留首日开头 132 根和零点两侧各 66 根的现货请求。两窗行情不同，即使成交数和期末现金相同，也不能据此证明分段等价。保留永续 2,880 根对照，并为两个市场各取完整五日，核对第 4 组日封存后的换页。各窗预期见[分钟双均线单映像开发验收](../testing.md#分钟双均线单映像开发验收)。

按 [Worker 分页](../../src/worker/pipe/minute_pages.rs)和[执行分段](../../src/worker/minute/calculation.rs)，行情每 128 行一页，常规每段推进 1,440 根。只有多日永续另传日封存，每帧至多 4 组。从 UTC 零点起取连续五天，前三天末在页内偏移 32、64、96 行，第四天末恰为第 5,760 根和第 45 个完整页尾。让第四天和第五天分属不同修订，永续就能一次覆盖页、段、日封存和修订交接，前面三次零点提供错位对照。

- **现货**选能让订单跨缝的合规冻结输入。检查第 5,760 根闭合发单后，下一合格柱成交一次，回报在该柱闭合可见。另选未触价限价，核对挂单、预留、反向阻塞和期末释放。真实行情不具备触发条件时，将相应反例放入明确标识模拟时钟与规则的受控用例。
- **永续**使用当前定时策略，开多并跨过第四个零点，再于第五天平仓。核对 7,200 根合约柱及各 7,200 条 MARK、INDEX，按冻结八小时规则核对 15 个名义槽。第四日末柱闭合与第五日首槽分开归属。漏掉第五日任一封存、重复第四日最后一行或换用其他修订的同价记录都应被拒绝。
- **预期计算**沿用[整日独立核算](../../tests/support/storage/minute_economics.rs)的算法。该夹具写死了起点和 1,440 根，保留原断言，长窗另按日期和原件逐日核算并传递仓位、现金、资金费和回撤峰值。不要每天重置本金后拼接收益。

### 资金费与成交的顺序

使用[官方资金费金样](../superpowers/plans/2026-12-09-backend-phase-one.md#资金费与分钟模型配置)校准。名义槽 16:00，原始截点 16:00:00.007 UTC，模拟入账 16:01。多仓 0.002、乘数 1，按 `−0.002 × 60998.32397826 × 0.00008935` 以 HALF_EVEN 保留八位为 `−0.01090040` USDT。买卖费用分别为 0.06105 和 0.06106，平仓后现金为 `1000 + 0.02 − 0.06105 − 0.06106 − 0.01090040 = 999.88698960`。

- 把该槽放在跨日窗口内部，核对事实身份、截点仓位、同一原行的结算 MARK、Account 与策略账本各一次。将实际时间截成整秒、交换结算与估值 MARK、重复计费或缺一槽，都不能通过复核。
- [Backend 分钟复核](../../src/worker/minute/calculation/curve.rs)当前拒绝截点同毫秒成交。先后可证、不可证、迟到 MARK 与恢复分别在 [Runtime 受控用例](../../crates/runtime/src/tests/perpetual_backtest.rs)验证。不要用底层能表达的顺序放宽 Backend 样本。

### 多块发布、取消与重启

按 [ADR 0151](../adr/0151-postgresql-business-publication-and-memory-work.md)和[原子发布契约](../postgresql-job-publication.md)复用[分块编码测试](../../src/storage/postgres/publication/blocks.rs)、[结果读取](../../src/storage/postgres/publication/readback.rs)和[提交故障入口](../../tests/support/storage/attempt/wire.rs)。

| 故障位置 | 预期可观察结果 |
| --- | --- |
| 4 MiB 前后各一字节、UTF-8 字符跨界、单成员超过 128 MiB | 核对每块顺序、长度、块摘要及整件摘要。编码往返与真实数据库写入、重启冷读分开取证，不能用四件合计体积代替单成员大小 |
| 中间块缺失、乱序、跨 Attempt 替换，或读取末块时断连 | 不交付不完整统计。区分已证明内容错误和暂时无法读取，恢复后按原身份查证 |
| 事务持锁未决、确定回滚、服务端已提交但响应丢失 | 持锁时不能读到部分发布，回滚不留正式结果。分别截断 [`COMMIT` 回执与后续事务状态查询](../../src/storage/postgres/session.rs)的响应。未知时停止派发并按原 Run 观察，已提交时只有一个获胜 Attempt、四个逻辑成员和一致终态 |
| 批间取消生效、租约失效、宿主重启 | 已取消作业不发布候选，旧持有人不能覆盖新赢家。已完成发布不被迟到取消撤销。重算用原冻结输入，重启冷读不重跑策略 |

## 如何限制长回测的内存

### 开源工程的做法和反例

| 一手证据 | 对本工程的启示 | 要验证的故障 |
| --- | --- | --- |
| NautilusTrader [多路输入问题 #4832](https://github.com/nautechsystems/nautilus_trader/issues/4832) 和[修复 #4897](https://github.com/nautechsystems/nautilus_trader/pull/4897)将多路行情改为惰性归并。[回放实现](https://github.com/nautechsystems/nautilus_trader/blob/0cb395908b1f7b7fc7886284aaf54217cc870624/crates/backtest/src/node.rs#L614-L821)维持同一引擎，并延续边界上的同刻事件 | 成交柱、MARK、INDEX、FUNDING 要一起限量。以原始可见时间和既有排序交付，保留跨片订单、保证金、结算去重与因子状态 | 单路能流式，多路却先全取。边界切开成交和结算，导致漏记、重复入账或提前排空 |
| LEAN [订阅生产](https://github.com/QuantConnect/Lean/blob/master/Engine/DataFeeds/SubscriptionUtils.cs#L143-L204)和[调度](https://github.com/QuantConnect/Lean/blob/master/Engine/DataFeeds/WorkScheduling/WeightedWorkQueue.cs#L130-L170)按积压量控制读取。[#10418](https://github.com/QuantConnect/Lean/issues/10418)报告读者内存耗尽后交付了不完整的数据 | 下游未归还额度时暂停预读。仅在行数、末时点、全部原件摘要及结束标记同时匹配时承认完成 | 读取中断、末页缺失、取消、慢写。检查错误传递、预留归还、无残缺发布 |
| Backtrader [exactbars](https://www.backtrader.com/docu/memory-savings/memory-savings/)按指标所需历史长度保留窗口。Freqtrade [回测装配](https://github.com/freqtrade/freqtrade/blob/fd9507962be699bd37c31e6c92c92d4c4b40579d/freqtrade/optimize/backtesting.py#L510-L564)还有数据表转列表的物化步骤 | 保留算子内核的滚动状态，避免把已经分批读取的输入再次收集成全长多份对象。原始证据独立保留 | 预热跨片、长期持仓、没有交易的长区间。检查读者释放后是否仍有会话或结果持有全量副本 |
| [DuckDB 内存管理](https://duckdb.org/2024/07/09/memory-management)区分流式输入和会随历史增长的中间状态。[DataFusion 预留](https://docs.rs/datafusion/latest/datafusion/execution/memory_pool/struct.MemoryReservation.html)让额度跟随所有者并在释放时归还 | 复用现有 MemoryManager，分别计量解压、解码、在途、执行和输出。外存暂存受正式部署和恢复约束 | 等行数不同字节、多个队列同时占满、提交前失败、独立复核时重新拼回大对象 |

NautilusTrader [#5237](https://github.com/nautechsystems/nautilus_trader/pull/5237) 和 [#5238](https://github.com/nautechsystems/nautilus_trader/pull/5238) 分别移除快照和结算时的历史复制。[#5242](https://github.com/nautechsystems/nautilus_trader/issues/5242) 还报告了去重键随资金费边界增长的问题。验证时同时比较空仓、跨槽持仓和密集成交，核对重复结算拒绝、每槽现金流与持仓。减少一次复制只能消除对应开销，仍须量测长期持有的对象。

### 在现有契约内验证切片

1. [离线读者](../../src/worker/minute/calculation/slices.rs)按 UTC 日对齐四路，封存每日摘要和全窗成交柱摘要。月档按当前月份读取，三份资金费响应按时间索引。策略执行和独立复核分别从原件重开，重新核对日界、整窗身份和结算顺序。正式任务另按[日封存](../../src/market_source/references.rs)核对来源。
2. 成交柱、MARK、INDEX、资金费共用 [1 GiB 逻辑预算](../../src/worker/minute/market_memory.rs)。同时计入当前解压和交付缓冲、压缩页、来源索引、结算记录和回放游标。验证额度差一字节、刚好用满和超过一字节时的行为。计量按同时存活的对象计算。压缩原件、身份索引和结果仍随历史增长，不能用行情额度推断进程峰值。
3. [输入管道](../../src/worker/pipe/minute_pages.rs)交付压缩页。[Runtime](../../crates/runtime/src/trading/backtest/minute_replay.rs)按需重开成交柱窗口，按时钟归并参考行情，只有真实终点才能排空。交易、Broker 和复核端各自核对所使用的原件。比较原始顺序、规范摘要、账户及统计，不能按页重置仓位或策略。进程丢失后按冻结输入重算。
4. [分钟结果页目录](../backtest_result.md#分钟回测结果与持有基准)将执行输入和因果配置绑定在四个逻辑成员内。经济事实和曲线按页生成与核验，发布仍按同一事务提交。完整候选和[冷读预算](../../src/publication/query.rs)另行核算。离线扩窗与实库发布、重启读回分别取证。

## 优化先看哪几处

1. **永续参考价装配。** [`reference_rows`](../../src/worker/minute/calculation/curve.rs)按窗口分钟数及最多可能出现的结算槽数核算容量，一次预留 MARK、INDEX 和资金费行。逐条核对实际时间与完整性。执行候选共享只读配置，独立恢复仍重新验证。扩窗时结合[离线输入核验](../testing.md#永续分钟回测离线扩窗)区分单份记录下界、多个副本共存和进程峰值。
2. **输入和冷读峰值。** [管道接收](../../src/worker/pipe/minute_pages.rs)会重组完整输入，[块读取器](../../src/storage/postgres/publication/blocks.rs)会拼回完整正文。分页限制单次交接大小，不保证整个任务内存恒定。分开记录父端、子端、复演、四成员编码和冷读峰值。若 SQL 往返占主导，再比较同一快照内按块号和字节预算有序分批读取。
3. **资金费重算成本。** [`check_funding`](../../src/worker/minute/calculation/curve.rs)逐槽遍历成交并查找原订单。当前定时策略交易稀疏，先记录实际扫描量。只有量测支持时才考虑按原序推进仓位游标、一次建立订单索引。保留同毫秒拒绝、原件绑定和逐槽独立复核。

建议先跑可手算的短窗，再用五日重叠边界定位差异，最后扩到经核实的两年窗口并验证大成员发布。按[计时口径](../job-execution-contract.md#分钟现货的快速计量)分别记录准备、交易、输出、复核、数据库提交和重启冷读，固定样本、策略、成交密度、构建和机器。每秒一万根是交易阶段的诊断目标。任何加速都要保留每笔成交和每次入账的可追溯性。
