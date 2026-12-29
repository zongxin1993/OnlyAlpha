# Margin Model

合约名义金额按 `价格 × 数量 × 合约乘数` 计算。[Margin](../crates/margin/README.md) 管理保证金预留、占用、释放和维持保证金要求。在线性永续回测中，Account 将现金与未实现盈亏相加得到抵押权益，再扣除费用预留、预留保证金和已占用保证金，得到可用抵押。预留转为占用时不会重复扣减。

A 股、Generic T0 和加密货币现货采用现金模型。以 Generic Futures 为例，若初始保证金率为 10%、维持保证金率为 8%，名义金额为 1,000 时，两项要求分别为 100 和 80。线性永续回测按标的冻结的分段规则计算保证金。

[BACKTEST 线性永续净仓](execution.md#backtest-线性永续净仓)采用全仓模式（`NETTING/CROSS`），仅受理限价单。开仓按委托价计算入场预留，平仓成交释放对应的保证金占用。标记价（`MARK`）用于持仓估值和重算维持保证金。

资金费（`FUNDING`）按结算截点的净仓位、合约乘数、该截点的标记价和费率计算，由账户和策略账本各记一次。抵押不足时仍结算已确认的资金费，同时阻止新增风险。该回测模型不支持逐仓（`ISOLATED`）。

### 全仓受控减仓

单标的全仓回测在冻结的 [`ONLYALPHA_CROSS_MARK_V1` 模型](execution.md#全仓受控减仓)下模拟强平和自动减仓（ADL）。模型只使用当时可见的事实。普通限价撮合不具备这一能力。模拟结果不能用来证明交易所实际执行过强平或选中了某个账户。

- 当前净仓非零、维持要求有效、抵押权益小于或等于维持保证金时，撤单确认并重算后按可见标记价全平。直接比较结算币金额。可用抵押为负、舍入后的比率或单独的风险标志均不能代替这个条件。
- ADL 必须有冻结的外部减仓指令，并匹配原仓位周期、方向和标记价事实。按指定张数减仓，上限是当前净仓。指令缺失时不推断对手方排位，也不宣称已重现历史 ADL。
- 撮合使用原模拟券商，以冻结费表的 TAKER 费率计费。交易、保证金释放和损益仍通过原经济事务入账。期末不得为取得完成状态而补造减仓。

其他委托规划场景中，保证金预留依次取委托价、显式规划价或非实时引用场景的回调价格，不单独读取实时行情。支持实时引用的市价单在风控、[费用估算](fee.md)和现金预留时使用同一规划价。估值独立于委托规划。采用已收盘 K 线估值的场景不会因单笔成交而重新估值。

## Rust Margin responsibility and consumer boundary

`crates/margin/` owns immutable collateral reservations, exact RESERVE/OCCUPY/RELEASE_RESERVED/RELEASE_OCCUPIED, directional quantity conservation, initial/maintenance state and deterministic replay. Its local dependencies are Domain and the shared JSON library. Market `OnlyMarginModel` rate compilation remains outside this library.

Scopes bind full Engine/Runtime/Account/Gateway/Generation/kind/Cluster/Revision/Instrument/Request and immutable mode/isolation/position side. A release names its opening reservation and actual closing Order/Trade; another order's unfilled reservation is never a close source. Partial release allocates integer minor units with HALF_EVEN and consumes the exact final remainder. Explicit zero occupancy increments may follow front-loaded compiled requirements; absent inputs never imply zero.

Before submission, reserve two future instruction slots per canonical quantity quantum plus reserve/terminal slots, with at most 512 total history slots. Valid positive fills and closes cannot increase this bound. Configuration/scope, commands, state and records have explicit structural/byte limits under a 32 MiB checkpoint. The immutable history, not snapshots alone, reconstructs a fresh receiver atomically; alternate contexts, incomplete histories, aliases and derived-state substitutions are rejected. These native component codecs/identities do not decode official Python history.

Execution metadata schema5 freezes Margin alongside existing Fee/Settlement state in the same six-group transaction. Required collateral NONE/MARGIN declarations make missing proof explicit. ADMIT reserves before dispatch; FILL occupies or releases from exact Order/Trade and Position/Allocation lifecycle relations; terminal remainder releases never follow UNKNOWN or cancellation request alone. Account checkpoint schema4 retains exact before/version-bound collateral projections, reducing availability without changing cash/equity. Account and Cluster fixed-capital admission both include held collateral; a joint check reads existing Ledger and Margin owners without creating a second balance authority.

现金证券的 LONG/NETTING 调用方要求每个 Position 范围只有一个活动的保证金模式和隔离池。平仓输入显式指定 `RESERVATION_ID_ASCENDING`、保证金模式、隔离范围和方向，由此派生分配指令。

Margin 库可以独立处理 CROSS、ISOLATED 与 LONG、SHORT 的四种组合。保证金预留、占用和释放必须匹配原模式、隔离范围和仓位方向。恢复时按原指令重建并校验历史。来源摘要只能证明内容完整性，外部生产方的授权需另行核验。线性永续回测实际接入的组合见[线性永续的入场与标记价](#线性永续的入场与标记价)。

Account 的 Margin writer 仅接受 `onlyalpha_margin::Effect`，不接受可写 derived before/after。必要依赖为 Account → Margin → Domain；Margin 仍只依赖 Domain。Account journal 保存 producer config/capacity、完整 producer checkpoint before/after digest 和 canonical input，每次消费及 fresh recovery 都由 Margin 重推导并校验完整历史连续性。

## 线性永续的入场与标记价

BACKTEST 线性 NETTING/CROSS 的多空开仓先预留初始保证金，实际成交按名义增量转入占用。最终成交或可证场所终态释放未用预留。确定的平仓成交释放其对应的原占用，Mark 按剩余总名义重算分段维持保证金。Account 从 Margin 效果更新抵押视图，抵押权益为现金加未实现盈亏，可用抵押再减费用预留及预留和占用的保证金。抵押不足阻止新增风险，已证实的资金费仍正常入账。

显式 BACKTEST 的新 Margin 配置包含 observation_capacity。检查点 schema 2 独立保留履约历史、最多该数量的维护额更新，以及缺证的开始和恢复来源。每条记录仍受总检查点 32 MiB 字节上界约束。RESERVE 不能占用已经用尽的观测额度，已准入订单仍能成交、释放及重建。额度耗尽并首次需要重新定价时，Margin 记录原 reservation、来源及版本，Account 将 maintenance_status 置为 UNAVAILABLE，当前维护额和比率为空，并保留上一次整笔事务已确认的维护额、时间和来源。此后完整 Mark 和资金费继续入账。历史现金配置仍读取原 schema 1。

若原冻结最后一档有上限，Margin 按已开仓数量乘以当前 Mark 的单位合约名义，与同一配置的 model_notional_limit 核对。超过该上限使用 MARK_OUTSIDE_MODEL，当前维护额为空。恢复需新标记事实落在模型定义域内、观测仍有余额，并由所有相关 reservation 重新计量。相邻缺证不重复占用历史；每次恢复至少消耗一次有限观测。新委托纳入原未终结的全部剩余限价名义、已成交总额和当前敞口。若不同成交顺序可能令原预留不足，准入拒绝新增风险。

配置 3 选择 `entry_profile=LINEAR_NETTING_CROSS`。入场累计基数按 Position 的剩余精确成本乘合约乘数，仅明确无仓位时取零。冻结曲线的精确初始原点与维持原点为零。

OCCUPY 在同一 CROSS 池核对累计入场维护额不超过累计初始占用。池由归属、资金簇、策略版本、标的、保证金模式、隔离范围及仓位方向确定。Mark 独立更新当前维护额。RELEASE_OCCUPIED 按原开仓占用与实际平仓量分摊，使用整数最小货币单位和 HALF_EVEN，末笔清尽余量。恢复依原指令前驱重建入场证明、标记维护额和释放流水。
