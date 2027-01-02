# 回测结果、完成候选与正式发布

本契约依据 [ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md) 定义正式回测的完成候选、原子发布与读取。完整成员和接口见[有限作业契约](job-execution-contract.md)。

## 经济归属

结果组合只观察各owner的事实和计算结果，不重算费用、Account经济、Ledger收益或制造对账调整。Account拥有runtime_performance，StrategyLedger拥有cluster_performance；后者不合成为虚假的Account收益。保留所属金额／数量／收益精度，因子的新数值规范不改变这些边界。

最终持仓、Allocation、完整订单生命周期和交易／费用、Account和各Ledger时间线（含实际genesis）、诊断以及因果事实必须留存。不是只保存PnL。原close_curve的NAV／高水位／回撤／账户序号、已观察sample和同数量buy-and-hold比较由ResultPlan明确绑定；短样本不凭空年化，无成交时仍保留完整合法空集合和轴。

### 分钟回测结果与持有基准

持有基准使用固定数量，或在首根开盘用初始权益、首开价和冻结规则将动态规模一次性折成数量。期间不按策略信号调整。

分钟回测仍发布 `causal_evidence`、`close_curve`、`economic_result` 和 `execution_facts` 四件。因果证据的 `body.contract` 为 `ONLYALPHA_MINUTE_CAUSAL_V2`。其中 `body.input.bars` 与 `body.evidence.observations` 都是按原顺序排列的页数组。每页只含从零开始的全局行号 `first`、行数 `count`、压缩正文 `body` 和未压缩规范 JSON 数组的 UTF-8 字节摘要 `sha256`。每页 128 行，尾页按实际行数。页宽不限定执行分段、样本长度或成员总量。

正文只含 `encoding`、`bytes` 和 `data`。编码固定为 `ZLIB_BASE64_V1`，`bytes` 是未压缩长度，`data` 为单个 zlib 流的标准 Base64。每页独立解码，先按所属记录的上限检查长度，再核对解压长度、流终点、原文摘要和规范编码。拒绝多余字段、尾随数据、截断、拼接流和旧的字符串正文。

现货分钟双均线的逐柱观察在 `close` 外另存 `factors.fast`、`factors.slow`，预热缺值为 null。按各自完整窗口检查预热边界。根据留存的快慢值核对决策、目标数量和 `decision.blocked`，按订单与仓位复核实际意图。期末到期回报必须指向原挂单，受同一场所轨迹、账户复演与结果摘要约束。

冻结现货分钟回测的经济原件按以下关系复核。

- `execution_facts.inputs` 保留全部执行输入。原件容器含版本号 `schema_version`（固定为 2）、总行数 `count` 和页数组 `pages`。估值输入通过从零开始的页号、全局行号及 `bar_sha256` 绑定行情。V2 现货检查点按执行次序引用输入，同一券商日志位置的连续估值可合并记录行数，恢复仍逐行执行。
- `economic_result.facts` 标明 `source` 和总行数，每页仅引用对应原件的起点、行数和摘要。`trades[].input` 通过页号、全局行号和原文摘要指向对应的成交输入。
- `economic_result.account_equity_timeline` 保存期初及逐步权益原件，`runtime_performance.timeline` 引用这些页。账户检查点分别按命令顺序和回执键序分页，保留完整 V5 检查点摘要。复核从原始执行输入独立重放账户并核对全部输出。

冻结永续分钟回测按以下页目录绑定原件。安装探针的执行输入及因果配置仍按原受控格式保留，绑定分钟输入的经济结果与普通任务共用同一项配置校验。

- `execution_facts.inputs` 记录实际应用顺序的目录，`source` 为 `economic_result.facts.input`。`economic_result.facts` 按 128 行一页保存实际应用的经济事实，解码后每行的 `input` 是对应的原件。先核验 Broker 原始轨迹、应用锚点、账户及执行结果，再从核验后的输入逐页重算目录。
- `causal_evidence.body.evidence.configuration.perpetual.source_rows` 记录冻结参考行情目录，`source` 为 `input.minute.references.MARK+INDEX+FUNDING`。`input.minute.references` 只保存一套分页原件，按 MARK、INDEX、资金费的顺序拼接全部行，跨角色延续行号。完整配置指纹和来源摘要仍从展开的原文计算。复核时从同次读取的冻结输入重建，不信任目录自报的摘要。
- `economic_result.scope.perpetual.source_rows` 的 `source` 为 `configuration.perpetual.source_rows`。Execution 按完整冻结配置计算该目录。冷读从冻结输入独立装配配置，先核对整个作用域，再以原配置验证交易和账户，禁止把目录当作行情输入。

`close_curve.rows`、`close_curve.equity_points` 和 `close_curve.benchmark.margin.maintenance` 分别保存有序原件页，按各自的实际行数复核。`benchmark.funding.slots` 仍按时间列出全部结算槽。安装探针沿用受控曲线。

三个目录均按 [page_reference](../crates/domain/src/execution_history/pages.rs) 生成，含 `schema_version`（2）、`source`、`count` 和 `pages`。每 128 行记录 `first`、`count` 和紧凑原文数组的 `sha256`，末页按实际行数。旧的重复数组、错源、乱序和缺页均拒绝。成员正文及其派生发布摘要随之变化，执行输入身份和经济语义不变。

权重组合的 `factors` 按原策略别名逐项记录，允许有名为 `close` 的成员。该成员的值由因子定义决定，与交易柱的 `close` 分开核对。各成员在自己的预热期内为 null。回调依据冻结权重、已知仓位和在途订单决定开平，卖单未成交时不得将目标清仓当作实际平仓。

冷读按冻结时间窗核对页数、行号、行数、摘要和规范编码。还原的 K 线数组必须匹配原始 `bars_fingerprint`。逐根关联输入身份、闭合时刻、因子值、回调前账户与订单、决策和实际意图。缺页、换序、替换原件、未分页的旧分钟证据都不能通过。安装探针的少量受控样本保留独立格式。未发布候选仅在内存中保留。

[第五阶段分钟回测](job-execution-contract.md#双市场分钟回测的冻结与交接)的 `statistics` 携带 `profile` 和独立 `benchmark` 摘要。永续按 USDT 金额给出净资金费 `funding`、期末占用 `margin`、峰值占用 `peak_margin` 与期末维持需求 `maintenance_required`。统计取自已核验的正式成员，按成交事实报告成交笔数，按最终分配簿扣除未平仓轮次后报告闭仓周期 `closed_cycles`、现金与权益、按币种费用。现货资金费和保证金不适用。永续的零资金费须有完整结算槽和截点仓位等证据，缺失估值、费用或保证金证据不得填零。

`CLOSE_CURVE` 保留同数量持有基准，标为 `ANALYTICAL_ESTIMATE`。按首根样本柱开盘价假设买入冻结数量，按冻结费率计一次开仓费。现货扣除买入本金，以末柱收盘价估值。永续假设开多，期末权益为期初现金减开仓费、加已计资金费净额和按末根普通 MARK 计算的未实现损益。初始占用和逐次标记的维持保证金按冻结分段规则单列，不从现金扣除。仅分析基准的名义金额超出已冻结档位时，相应保证金字段标明 `OUTSIDE_MARGIN_DOMAIN`，不向外推算费率。实际交易的额度和准入规则不变。基准不生成订单、成交或账本流水，期末不假设平仓。

永续基准在 UTC 零点先截仓，再假设建仓，首槽保留零仓和零资金费。持有期间每槽只计一次，精确结算毫秒、费率和结算 MARK 须来自同一官方原行。以负净张数乘合约乘数、结算 MARK 和费率，逐槽按结算币精度 HALF_EVEN 舍入。保留截点、可见及模型入账时刻。此顺序只适用于分析基准，策略在截点同毫秒的成交仍须由[原 Broker 顺序](../crates/domain/src/funding.rs)证明。

冷读按冻结窗口、首开、末次估值、费用政策和逐槽原件独立核对基准。末柱在次日零点闭合仍属本日，次日零点结算槽不计入本日。

## 完成候选和Authority

经济内部transcript只能证明自身范围，不证明Dataset耗尽、信号／Broker／Event drain、子进程回收、权限或Product发布。只有真实执行owner完成实际输入、经济不变量、drain和ResultPlan成员后才能产生私有CompletedBacktest。Backend监督者正向回收原子进程后，才能组合私有CompletedJobCandidate。manifest、客户端hash／boolean／DTO均不可构造此权限。

内存未发布候选可在取消、失败或进程中断后释放，不能被Freeze／Qualification／Promotion消费。诊断日志不替代正式结果。当前`BACKTEST_RESULT@1`内部transcript与旧BTR／Evidence身份不改写为新格式，也不建立旧reader兼容。

## 身份和完整内容

FrozenJobBinding包含原Run scope、完整配置／初始状态、策略／程序／精确参数、Kernel和规则工件以及有序输入身份。ResultPlan声明全成员的逻辑键、类型、schema、轴和计数要求。最终结果身份绑定全正式内容与该冻结绑定；Attempt、主机、PID、耗时／当前时间不参加经济身份。

canonical编码使用既有规范化指纹算法、精确整数时间和十进制字符串，不用float或展示标签替代原事实。重复引用和错误关联拒绝；成员缺失不能默认空表，读取不可用不能当作确定不存在。集合规范序与因果事件顺序分开。

## 原子发布和查询

全部正式内容、唯一publication及Run／Attempt终态在同一PostgreSQL事务写入。事务核对Run、修订、有效claim／lease／fence、精确绑定和完整成员；相同Run的冲突必须比较全部绑定，不可ON CONFLICT后直接称成功。普通应用角色不得改删正式内容。

写侧在同一事务中读回正式正文，复用冷读的验证入口。验证从保留的输入和所属组件事实核对订单、成交、记账、权益和曲线，通过后才允许提交。详情、结果、证据和下载在只读快照中校验权限、完整正文和成员关联。下载返回经验证的原成员字节，读取期间执行次数保持为零。

提交确认后才能返回完成。COMMIT 结果未知时，先观察原事务和原 Run 并保留其控制状态。只有确认未发布并取得合法新 Claim，才允许从原冻结输入重算。

### 查询成交和收盘权益

从已复核的发布中按原顺序读取成交。每笔成交用执行事务核对来源，用原订单确定方向。分钟现货从原成交记录读取分币种费用，无收费项时为 `{}`。下一开盘现货和线性永续按同一执行事务、订单和成交核对账户入账的手续费。资金费、预留、估值和分析基准均不混入成交。部分成交按实际成交笔数返回。

资金曲线每根 K 线只交付一个收盘点，保留原时间、账户和执行位置。期初余额和柱内变化可影响账户统计，不额外插入收盘序列。末笔持仓可能尚未平仓，核对曲线终值时应使用期末权益。详情与双 Run 对照都回到原准备记录和冻结的策略版本核对参数。分页、可比条件和精确差额见[产品传输契约](architecture/product-transport-contracts.md#回测详情成交资金曲线与版本对比)。

交易分析复用核验后的成交、订单方向和实际入账费用。持仓从零变为非零时开始一轮，部分平仓仍在同一轮，全部平仓才计入统计。开闭时间取到账户应用成交时的 UTC 纳秒，同刻按执行序号区分，持有时长允许为零。当前三种模型均为单标的、单位乘数多头。整轮毛盈亏等于卖出额减买入额，净盈亏再减本轮全部成交手续费。未闭仓一轮的剩余数量、首次开仓时间和已计费用单列。永续资金费单列在 `statistics.funding` 中。结算舍入、资金费和余仓估值均不计入闭仓净盈亏。

持仓变化以实际入账为界，`change` 为成交后的持仓数量减去成交前的持仓数量。买入为正，卖出为负。首轮 `cycle` 为 1，分页不会重置仓位或周期计数。未成交委托、资金费和单纯的估值变动不产生持仓变化。

逐日按 UTC 日界切分，零点收盘归前一日，下一日从该收盘权益开始。首日从原期初权益开始，末日截止最后收盘。盈亏为期末与期初的权益差，收益率为该差额除以期初权益，按八位小数 HALF_EVEN 舍入。分母非正时收益率为 null。策略权益沿用已入账的手续费、资金费和持仓估值。持有基准按原数量连续估值，沿用原开仓费和基准资金费入账时间，每天不重开仓。超额收益为同期策略收益率减基准收益率，任一项不可用时为 null。全窗直接取原样本首尾计算，不累加日收益率。

现货下一开盘模型沿用原件中的全窗基准。若日界处空仓且没有留存该收盘估值，当日基准期末和次日基准期初均为空，不以相邻成交或下一开盘推算。缺少必需的正式成员仍按缺证处理。

交易胜率以全部闭仓周期为分母，含平局。盈亏比是平均净盈利与平均净亏损绝对值之比，利润因子是盈利总额与亏损总额绝对值之比，单轮期望为平均净盈亏。无闭仓时返回空明细，缺少分组或分母为零的指标返回 null。分页只拆明细，按[分析库](../crates/analytics/README.md)的完整样本约束汇总，超过 10 万个闭仓周期或数值预算时拒绝该分析，不能截取一部分作为完整统计。

多策略曲线按收盘时间并集排列，跳过所有策略均未覆盖的时段。某列在其窗口外返回 null，窗口内缺点则拒绝整组查询。各列的简单收益率按期末权益相对期初权益计算。最低收盘权益、最差已定义收盘回撤、低于高水位的收盘次数及最长连续次数按各自完整样本计算。高水位沿用账户在该时刻记录的值，包含柱内变化，低于高水位按原金额比较。原账户最大回撤仍在各列统计中保留。短样本不年化，不从缺失点推算收益。

### 订单和策略差异

分钟回测对每个闭仓周期按成交身份关联原始开平信号。`entry`、按成交顺序排列的 `partial_exits` 和 `exit` 分别保留信号时间、原因、条件、成交原件与名义金额。减仓数组可为空。`partial-take-profit` 和 `partial-take-profit-2` 分别表示卖至第一档和第二档。跳档只记录一笔实际成交。按回调可见的持仓数量乘收盘价与平均成本之差，以零为起点记录最大浮盈和最小浮盈（负值为浮亏），不推断柱内价格路径。单位乘数下，原有 `net_pnl` 是整轮卖出额减买入额再扣手续费。永续把资金费截止时点严格落在开仓与最终平仓成交事件之间的已入账现金流按符号相加，现货资金费为 null。`pnl_after_funding` 是净盈亏加该现金流。`return_rate` 为该金额除以开仓名义金额的比值，半偶舍入保留十二位小数。未平仓的末轮不参与已闭仓统计。

分钟轮次的 `attribution.risk` 记录入场 ATR、预算、按买入限价与委托数量计算的计划止损和风险额，以及持仓初始止损、最后可见的保护线和首次激活时刻。`risk_multiple` 为含资金费净盈亏除以计划风险，保留十二位小数。`excess_loss` 为亏损超出计划风险的正差额，未超出记零。没有计划止损时两项均为空。未闭仓的 `open_position.detail` 单列入场、已成交的 `partial_exits`、成本、最近持仓收盘、浮盈、持仓柱数与风险状态。缺少持仓可见回调时不推算收盘或浮盈。

信号的 `management.risk_progress` 和轮次的 `risk.risk_progress` 记录每单位初始距离 `initial_risk_distance`、收盘浮动 `current_r`、最大有利变动 `max_favorable_r` 和最大不利变动 `max_adverse_r`。浮动 R 为收盘减实际开仓成本再除以初始距离。极值从零起，分别取最大值与最小值，只统计持仓可见的收盘，按轮累计。没有持仓或没有初始止损时该对象为空。已平轮次保留最后可见的持仓收盘。

持仓的 `risk_progress.giveback_r` 是已回吐单位浮盈除以初始风险距离，`giveback_rate` 是已回吐单位浮盈占最高单位浮盈的比例（0 至 1）。按实际开仓成本与可见收盘计算，最高浮盈和当前浮盈都以零为下限。尚无正浮盈时回吐 R 为零、比例为空。跌破成本后回吐比例最多为 1，亏损仍由 `current_r` 和 `max_adverse_r` 反映。先按原价计算，再按十二位小数中点取偶。

信号和轮次风险的 `profit_lock` 给出当前最高生效档位、价格和两档首次激活时间，未激活时为空。移动止损和按比例回吐共用 `trailing_stop`。减仓撤单确认期间出现新高或更高锁盈档位时，延续清仓的触发价保留首次触发的线。清仓委托遭拒或未成交后，新单重新确定触发价。

信号的 `management.time_exit` 和同轮 `risk.time_exit` 返回[时间退出](strategy.md#分钟回测策略)状态。未启用达标、停滞或减仓后限时三类规则中的任何一类，或没有可见持仓时为空。仅设置 `max_holding_bars` 时仍从 `management.held_bars` 查看持仓柱数。记录 `held_bars`、最长持仓剩余柱数 `max_holding_remaining` 和最近一次严格收盘新高 `last_high_ns`。进度检查 `progress` 逐档说明期限、最低 R 千分倍率和首次达标时间，达标后剩余柱数为空，未达标且到期时为零。停滞检查 `stagnation` 给出启动条件、启动时刻和未创新高柱数。余仓期限 `partial` 按相应档位实际成交时间启动。两者未启动时剩余柱数为空。

`due_reason` 为当前收盘到期的首项时间规则，仅含限时未达标、盈利停滞和余仓到期。最长持仓单列为 `max-holding`，不产生 `time_trigger_ns`。价格退出和撤单延续仍按策略优先级决定实际原因。时间退出成交腿的 `time_trigger_ns` 给出触发收盘，撤减仓单后延续清仓保留原触发时刻。平仓被拒或未成交后重新触发使用新时刻。其他成交腿该字段为空。对比结果的 `first_divergence.time_exit_ns` 指出时间管理状态首次不同的收盘。

`management.reentry` 从首次可见实际清仓至下一次开仓成交前显示，未启用时为空。`exit_reason`、`exit_ns`、`exit_price` 记录上一轮清仓原因、可见时刻和成交价。`cooldown_bars` 是该轮适用的冷却总数，`cooldown_remaining` 是当前收盘后的剩余数。最后一根冷却柱仍受限。`recovery_price` 和 `pullback_price` 至多一条有效，`required_bars`、`confirmed_bars` 和 `price_confirmed_ns` 记录价格确认进度。`rearm` 仅表示本次退出原因对应的重置开关，它与开仓组的 `rearm_after_close` 只要有一项开启，就要求开仓条件先失效。`fresh_confirm` 表示解除限制后重新确认，实际进度见 `conditions.waiting_for_reset` 和 `conditions.entry.confirmed_bars`。

`blocked_reason` 依次报告 `cooldown`、`reentry-recovery` 或 `reentry-pullback`。`released_ns` 记录冷却和价格限制均已解除的首根收盘。此时可能仍在等待信号或其他风控解除。`REENTRY_BLOCKED` 筛选受限柱，`REENTRY_RELEASED` 筛选解除当根。`first_divergence.reentry_ns` 定位再入场状态或其信号确认进度的首次差异。

启用调仓时，逐柱 `management.size_control` 记录 `exit_reason`、`exit_bps`、`consecutive_losses`、`loss_stage`、`loss_bps` 和 `effective_bps`。档位 0 表示未降档。单独设置缩量比例不产生再入场解除事件。退出比例省略和显式填写 10000 在调仓行为对比中等价。比例按万分比计，仅有退出和连亏限制时 `source` 为 `EXIT`、`LOSS` 或两项同样严格时的 `BOTH`，未受限时为空。仅开仓计算当根填写 `original_quantity`、`adjusted_quantity` 及相应的 `original_budget`、`adjusted_budget`。固定数量没有金额预算。风险模式按止损风险金额报告，`risk_budget` 反映本次可用预算，`planned_risk` 按最终意图数量计算。

启用[日内开仓缩量](manual-backtest-strategy-validation.md#日内开仓缩量)时，`management.size_control.daily` 的 `loss` 和 `drawdown` 分别记录日亏损和日内回撤。未启用日内缩量时 `daily` 为空。未生效的来源为空。生效的来源保留当前最深档 `stage`、本轮进入该档的 `trigger_ns`、当时的基准和触线权益 `basis_equity`、`trigger_equity`、触发幅度 `threshold_bps` 和开仓比例 `size_bps`。`jumped` 表示直接进入二档，`binding` 表示当前比例等于所有限制的最小值，含并列。日内单项最严时 `source` 为 `DAILY_LOSS` 或 `DAILY_DRAWDOWN`，至少一个日内来源与其他来源并列最严时为 `MULTIPLE`。仍须核对禁开仓原因和实际委托。

`loss`、`drawdown` 内的 `restore_bps` 和 `required_bars` 分别为当前档恢复线和所需连续收盘数，未开启时为空。`confirmed_bars` 是已确认根数。`retriggered` 表示本轮从已退回的档位再次收紧。例如首档解除后再次触及首档计入，随后首次从首档升至二档不计入。二档退回首档时重新显示原首档依据。仅在退档收盘，`daily.loss_recovery` 或 `daily.drawdown_recovery` 记录 `from_stage`、`to_stage`（0 表示本来源已解除）、原档 `trigger_ns`、退档时的 `basis_equity`、`equity`、`restore_bps` 及完成的 `confirmed_bars`。当前档确认进度随即归零。

`DAILY_SIZE_CONFIRMING` 选出仍在确认的收盘。`DAILY_LOSS_SIZE_RECOVERED`、`DAILY_DRAWDOWN_SIZE_RECOVERED` 分别选出两类退档当根。`DAILY_SIZE_RETRIGGERED` 仅返回退档后重新触线的当根。`DAILY_LOSS_SIZE`、`DAILY_DRAWDOWN_SIZE` 筛选各自触线或升档的收盘，`DAILY_SIZE_JUMP` 只返回直接进入二档的当根，`DAILY_SIZE_ACTIVE` 覆盖任一日内档生效期间。`DAILY_SIZE_RESTORED` 只返回上一日存在有效档位时的新日首根收盘（`daily.restored`），不保证其他限制都已解除。`first_divergence.daily_size_ns` 比较已生效的日内档位、触线证据、是否为最严比例、确认进度、日内退档、再次触发和换日恢复。恢复线或所需根数本身不同，尚未改变确认进度或行为时不提前产生首差。

`SIZE_REDUCED` 只筛选取整后确实缩量的收盘（`reduced`），`SIZE_RESTORED` 筛选盈利退档当根（`restored`），`SIZE_BELOW_MINIMUM` 筛选缩量后低于交易下限的收盘（`below_minimum`）。`restored_ns` 保留最近一次实际退档的收盘时间。`minimum_reason` 按顺序区分不足数量步长 `BELOW_STEP`、低于最小数量 `MINIMUM_QUANTITY` 和低于最小名义金额 `MINIMUM_NOTIONAL`。缩量可以与低于下限同时出现。计划、受理与成交分别核对，未成交不计入持仓。对比用 `first_divergence.size_control_ns` 给出降仓或恢复状态的首次差异，可能早于下一笔委托。

若缩量后超出目标精度，策略维持空仓，复盘仍保留缩量前后的数量。原计划已超精度时不再缩量。对比时，原计划与调整后的数量、预算差异都计入 `sizing_ns`，即使最终手数相同也能定位原计划的差异。超精度维持不产生委托或成交记录。

启用权益回撤降仓时，`management.drawdown_control` 返回收盘权益高点 `high_water_mark`、严格创新高的时刻 `high_ns`、当根是否创新高 `new_high`、低于高点的连续收盘数 `underwater_bars` 和相对该高点的有符号回撤率 `drawdown`。当前权益在 `management.equity`。策略只用每根收盘时的账户权益更新高点。正式账户曲线按账户事件更新高水位，分钟内一度创新高又回落时，两者的高点和回撤率可能不同。首柱建立高点，平高时清空连续回撤计数并保留高点时刻。

`stage` 为 0、1 或 2，正常档的 `size_bps` 和 `restore_bps` 为空。`confirmed_bars`、`required_bars` 记录当前确认进度和所需根数，退档后从零重新累计。`reduced` 和 `restored` 标识当根加深和解除档位，`reduced_ns`、`restored_ns` 保留各自最近一次发生时刻。回撤档位与实际缩量可以发生在不同收盘。`size_control.source` 增加单独生效的 `DRAWDOWN` 和并列最严格的 `EXIT_DRAWDOWN`、`LOSS_DRAWDOWN`、`ALL`。`BOTH` 仍仅指退出和连亏两项并列。

`management.drawdown_control.pause` 在首次触发深度回撤前为空。触发后 `phase` 依次可取 `PAUSED`（暂停）、`PROBE`（允许试探）、`RECOVERING`（盈利后仍受试探比例限制）或 `RESUMED`（已解除本项限制）。`paused_ns`、`pause_equity`、`remaining_bars` 记录最近一次暂停的时刻、当时总权益和含当根的剩余柱数。计时归零后，原增险单尚未终结，或原仓尚未清空且未达到解除线时仍暂停。重新暂停和解除分别记录 `repaused_ns`、`resumed_ns`。

`probe_count` 为本轮实际试探建仓次数，进入下一轮试探时归零。`probe_opened_ns` 为最近一次建仓可见的收盘，`probe_closed_ns` 和 `probe_pnl` 对应最近一次已清仓试探及其净盈亏。可试探时 `probe_size_bps` 为额外开仓上限，`probe_binding` 表示它是否为当前最小值（含并列）。试探独自最严时 `size_control.source` 为 `PROBE`，与日内缩量并列时用 `MULTIPLE`，其余并列情况保留其他限制的来源。实际开仓的数量、预算及成交仍从对应买入信号读取。

`management.drawdown_control.position` 在本轮实仓首次触发持仓保护前及归零后为空。`reduce_trigger_ns` 和 `exit_trigger_ns` 分别为首次减仓、清仓触线收盘，跨两线直接清仓时只记清仓。`basis_quantity` 是两档共用的减仓基准，`stage` 是最深已触发档，直接清仓时为空。`jumped` 表示两档在同一收盘首次触发。`stages` 仅列已触发档，每项用 `stage` 和 `trigger_ns` 标出档位和首次触线收盘。顶层目标、达标和成交字段取最深档。

逐档记录中，`target_quantity` 是按步长计算的目标余仓，不足一步时为空。`reached_ns` 表示实际余仓达到目标的首个可见收盘。只有回撤减仓单的成交才填写 `filled_ns`、`filled_quantity`。减仓腿按 `drawdown-reduce` 或 `drawdown-reduce-2` 计入 `partial_exits`，不推进止盈档位。直接跳档时首档可达标，成交只计入二档。`first_divergence.drawdown_position_ns` 包含逐档目标、达标、成交与等待动作的首次差异。回撤清仓归因于 `drawdown-exit`。

每笔卖出腿的 `trigger_price` 为对应退出线，`trigger_r` 与 `fill_r` 分别将触发价和成交价相对成本的变动折算为 R。没有价格触发线时前两项为空，没有初始风险时两个倍数为空。价格倍数最多保留十二位小数，按最接近值取整，中点取偶。比较两个相同输入的发布时，`risk_progress_ns` 单列上述持仓风险状态首次不同的时刻。

对比中的 `left_risk`、`right_risk` 分别按全部已平轮次统计，`by_exit` 按最终清仓原因分组。`partial_exit_count` 单列窗口内实际减仓次数，含未闭仓轮次。`first_divergence.partial_exit_ns` 给出持仓中的各档状态或减仓动作首次不同的收盘时刻。没有分批止盈档位时仍比较回撤减仓动作，清仓及其等待不计为减仓。动作按目标余量、委托量和限价比较，现货准入拦截时仍核对原目标。最大连续亏损轮数和最大单轮亏损金额均按含资金费净盈亏计算，持平会中断连续亏损。平均风险倍数和累计超额损失只计有计划风险的轮次。输入一致时，`first_divergence.sizing_ns` 和 `protection_ns` 分别指出首个仓位计算差异和保护价格差异。

日内减仓首次触线后，`management.entry_control.daily_reduction` 给出两类日内风险共用的实仓基准 `basis_quantity`、原买单在途标记 `pending_buy` 和已触发的 `stages`。逐档读取 `reason`、`stage`、`trigger_ns`、`trigger_equity`、`basis_equity`、`threshold_bps` 和 `cumulative_close_bps`，可复算 `target_quantity`。二档与首档同时触发时二档的 `jumped` 为真，`carried` 表示首次触线早于当前 UTC 日。实仓达到目标时记录 `reached_ns`。只有该档原单实际成交才记录 `filled_ns` 和 `filled_quantity`。成交归入当轮 `partial_exits`，保留原单原因。

信号筛选支持 `DAILY_LOSS_REDUCE`、`DAILY_DRAWDOWN_REDUCE`、`SECOND_DAILY_REDUCE`、`DAILY_REDUCE_JUMP` 和 `DAILY_REDUCE_BELOW_MINIMUM`。跳档按触线柱筛选，减仓决策不计入 `SIGNAL_EXIT`。同输入对比的 `first_divergence.daily_reduction_ns` 定位日内减仓依据、委托或成交证据的首次差异，实际减仓动作也参与 `partial_exit_ns`。

当 `management.entry_control.daily_exit` 有值时，`reason` 表示本轮首次日内清仓原因。`trigger_ns`、`trigger_equity`、`basis_equity`、`threshold_bps` 保留触线收盘时刻、总权益、基准权益和门槛。`pending_buy` 表示增险单在途，`carried` 表示跨日继续处理。清仓单的成交时间和卖量以实际成交记录为准。原增险单结束且实仓归零后该字段为空。

`DAILY_LOSS_EXIT` 和 `DAILY_DRAWDOWN_EXIT` 分别筛选两类清仓决策，均排除在 `SIGNAL_EXIT` 之外。`first_divergence.daily_exit_ns` 标出日内清仓依据、在途处理或清仓委托条件的首次差异。清仓归因按实际归零委托记录 `daily-loss-exit` 或 `daily-drawdown-exit`。

两侧的 `entry_control` 按整个窗口的收盘回调独立统计暂停次数、暂停柱数、恢复次数、被拦截的开仓次数和风险撤单请求数。多条限制重叠时连续暂停只计一次，暂停期间发生的平仓照常计入交易。相同输入下，`first_divergence.entry_control_ns` 取有效开仓限制、拦截或风险撤单首次不同的时刻。未生效的阈值差异仅出现在配置对比中。

[信号与对比查询](architecture/product-transport-contracts.md)按委托身份把分钟限价单的后续撤单和成交关联回原决策，等待柱数从下一根开始计。比较两次固定发布时，先核对相同输入，按收盘时刻、终态时刻和成交入账时刻分别定位差异。回调差异包括现货目标仓位或永续合约意图的方向、数量和限价。未获准入的意图没有对应委托。终态核对委托方向、委托数量、实际成交数量、终态及原因。作业自身生成的委托号或成交号不同不会单独造成业务差异。

## 终止规则

COMPLETED必须拥有完整发布。CANCELLED、FAILED只保留真实控制／错误原因，不发布前缀结果、假空成交或全零收益。UNKNOWN保留原身份和观察路径，不能映射为已失败／已取消／未提交。CANCEL_REQUESTED是意图，完成竞争沿原状态机裁定；迟到取消不撤销已完成结果。

只有真实经济不变量通过才可完成；开放／UNKNOWN订单、未处理Risk hold、保留现金／Margin或对账错误不能凭终止标签消除。合法持仓和未结算状态按所属契约判断，不能虚构强平取得完成。

## 回归与证据

验收覆盖真实 Worker、PostgreSQL 事务与权限、COMMIT 结果未知、同 Run 恢复、经济结果、取消和正常 Web 操作。写侧拒绝充分重封的错误正文后，从独立连接核对原 Run 修订、ACTIVE Attempt、Claim 及零发布，再用同一 Claim 发布合法候选。正式读侧通过详情、结果、证据和下载拒绝变造；恢复原正文及发布身份后，两次冷读得到相同结果和原下载字节，执行次数保持为零。
