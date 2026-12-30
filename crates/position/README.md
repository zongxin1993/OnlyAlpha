# onlyalpha-position：持仓状态

## 目的与职责

维护规范持仓、可用数量、预留、估值和对账投影，处理显式成交及持仓相关输入。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不访问券商、不授予交易权限，不替代账户资金或策略账本；外部持仓观察与内部投影分清归属。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[有限现金检查点摘要](src/checkpoint.rs) 在命令和回执索引页上复用未变的规范字节。已关闭的持仓周期每 32 行共享一页，尾页只追加。页边界不进入正文，仍按原键序、原行序和完整节点计费。

[`Manager::new_finite_cash`](src/finite.rs) 由已核实的 Execution 配置 5 选择，仅接受配置 schema 1、单簇、单现金标的和单位乘数。成交必须属于该簇并整笔终结，平仓还须与本单剩余预留精确匹配。普通 `Manager::new` 保持原有行为。两条路径都按同一套规则处理成本、已实现盈亏、可卖量和重复成交。

[`ValuationReplay::rederive`](src/valuation.rs) 按完整 Position 原件和当次意图重新估值。每轮独立复演创建空实例，仅保留最近一次完整恢复并成功估值的持仓。原件逐项相等才复用，持仓变化时重新恢复。成交关系只从同一份不可变日志推导，标记价、时间和估值结果每次重新核验和计算。

[`ValuationEffect::finite_valuation_for`](src/valuation.rs) 对照 Account 的只读成交索引和 Position 的完整成交关系，仅相等时借出本次估值字段。调用方在同一候选内保留 `TradeRelationMatch`。独立恢复重新核对全部绑定。

[`ValuationEffect::position_prefix`](src/valuation.rs) 在有限现金路径返回 Position 签发的只读 [`PositionPrefix`](src/finite.rs)，由 Account checkpoint6 消费。`continues` 允许同一持仓版本重复估值，新增命令须接在同一配置、逐项相同的原命令之后。`record` 输出一份分段原件。`replay_input` 保留原估值意图及配置、首末序号、状态版本、命令前缀、成交关系和检查点的精确引用。`replay_input_ref` 只读借用同一份输入。恢复时由 Account 从字典原件按序重建到引用版本。普通估值仍携带完整 Position 检查点。

[`Manager::checkpoint_fingerprint`](src/finite.rs) 返回完整检查点 2 规范字节的 SHA-256。有限现金估值按原顺序延续配置和日志的哈希计算，复用未变的历史和预留行编码，对完整字节和节点做受检累加，索引与原命令逐项核对。预留按订单号排序，分页保存。修改只使本候选的该行及所在页的编码、守恒检查和余额标记失效。余额为零的页仍完整导出和恢复，计算冻结量时按原键序累加非零项。计量溢出或编码失败返回 `POSITION_CHECKPOINT_ENCODING`。摘要不能代替原件，导出和恢复仍逐项核验完整记录。

现金现货成交 payload schema 4 同时保留毛成交量和基础币费用。买入的可售量增加净收到的基础币，买入成本按原报价币本金计。卖出按毛成交和基础币费合计减少可售量，再按实际本金与释放成本计算盈亏。Settlement 原指令身份和原成交关系由 Execution 绑定。

[`TradeEvidence`](src/trade_evidence.rs) 由 `Manager::trade_evidence` 从首次已应用的原 TRADE 重放取得。其身份绑定原 Broker 成交摘要、经济时间、价格、数量、费用、相关订单和配置，另带该成交的实际投影结果供 Account 和 Ledger 核对。`trade_input_digest` 生成原命令身份。恢复发现经济字段变化而身份未随之变化时返回 `POSITION_TRADE_EVIDENCE_CONFLICT`。

FundingEffect 除配置和来源外，还携带由 Position 原指令重放得到的紧凑成交 lineage，供 Account 与 Ledger 从各自真实交易记录独立核对；effect 及 Funding 命令不复制整套交易历史。`funding_at_trade_prefix(cut, reference, trades)` 供这两个真实恢复消费者重推旧 Funding：输入是接收方重放到该条时已有的成交 ID，只允许本 Position 原 Journal 的完整连续成交前缀，未知、缺失或非前缀报 `POSITION_FUNDING_TRADE_PREFIX`。它不接收金额或调用方摘要；金额仍按该前缀中经济时间不晚于边界的成交推导。

[`Manager::funding`](src/funding.rs) 是线性永续 FundingEffect 的唯一生产者。它从冻结 MarketSourceCut 的同一原行读取原 Mark/Funding，核对账户、标的、来源、边界及 lineage，从本 Position 原始交易经济时间重建边界数量，按精确乘数与费率求金额后舍入。FundingEffect 没有公开金额构造器，Account 和 Ledger 消费同一 effect；处理时持仓不能替代边界持仓。

显式毫秒回放的资金费配置绑定冻结报告区间及规则分段。Position 使用该名义槽当时生效的日程核对原配对关系，恢复也使用同一配置。

冻结切片含受控毫秒截点时，金额按指定截点和原成交摘要筛选。恢复旧流水同样读取冻结切片和该条流水前原有的逐笔交易，晚到时点的最终净仓不参与原金额计算。

估值配置 schema 2 对线性永续净仓采用 MARK。数量、可平量和成本按绝对值记录，短仓投影携带 `position_side=SHORT`。原开平腿决定已实现和未实现盈亏方向。平仓消费本单预留，终态才释放未用量。资金费按已证实原成交时间前缀计算带符号净仓。

[`Manager::cash_position_values`](src/valuation.rs) 从当前现金持仓和完整估值意图读取每个非零持仓的标记市值。它沿用 `value` 的检查点、价格来源及完整性校验和所属货币舍入，返回 `CashPositionValue`，缺失或过期标记及非现金模式返回错误。调用方负责核实估值已在指定运行切点入账。

Manager::new / apply 接收配置及规范输入并返回 Outcome；state 输出整体状态，account / cluster / reservation 查询对应投影，估值入口返回 ValuationEffect；预留与恢复能力通过 Manager 方法暴露。Status / Error 描述状态与失败。

[`Manager::reservation_remainders`](src/manager.rs) 按订单 ID 顺序只读返回指定标的每笔预留的簇和剩余量字符串。返回值与 `state` 的预留记录一致，包含已确认、待释放和终态零余额项。未知标的返回 `POSITION_UNKNOWN_INSTRUMENT`。Execution 在平仓准入时逐笔核对和返还同一批预留，无须展开完整持仓历史。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use finite::PositionPrefix;
pub use valuation::{CashPositionValue, ValuationEffect, ValuationReplay};
pub use manager::Manager;
pub use model::{Error, Outcome, Status, digest};
```

[恢复入口](src/recovery.rs) 支持按原文字节和调用方持有的摘要恢复。`restore_record` 用于已经持有记录的组件，校验规范表示和同一摘要，并复用所属 Manager 的配置、重放和候选安装检查。

[`Manager::new_minute_replay`](src/manager.rs) 接收现货或永续回测的单标的单簇持仓配置。原命令按顺序分段保存，历史条数和已结束的持仓周期不占用新增风险名额。活动分配、预留、可卖量和对账仍按原规则检查。配置不支持、命令超限或回放不连续均拒绝。[恢复](src/recovery.rs)沿用已选的账本，按原序逐笔重建，核对所有命令与终态。

## 状态与生命周期

有限现金估值按完整键顺序计算检查点摘要。[命令和回执索引](src/checkpoint.rs)把规范编码保存在不可变的键值绑定中。成员与非首项分隔符一起送入 SHA-256。每次遍历按当前键序确定首项，拆页和候选分叉可复用同一绑定的字节。每次计算仍计入全部成员、字节和节点，核对深度和对象首键。完整导出和冷恢复从原始键值重建。

Manager 持有内存状态并校验恢复引用；持久化、跨组件一致性和交易提交由 Execution / Runtime 负责。不可用或对账缺证不能推断持仓已匹配。

有限现金路径在内存中共享已封存的命令段和已结束的持仓周期。历史数量不占用新增风险名额，未释放预留仍扣减可卖量。`checkpoint`、`checkpoint_record` 保留 Position 检查点 2 的全部字段与原件顺序。候选按完整键共享命令和回执的只读索引，检查点仍导出两个完整对象。恢复按接收实例的独立配置重放，序号溢出、超出技术预算或历史不一致时，原状态保持不变。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

现有示例：[`valuation`](examples/valuation.rs)；可在仓库根目录用 `cargo run -p onlyalpha-position --example <示例名>` 运行。

[有限现金单测](src/tests/finite_cash.rs) 核对第 129、130 个周期、跨段预留、整笔成交和冷恢复。运行 `python3 scripts/unit_tests.py --package onlyalpha-position` 验证本库单测，运行 `python3 scripts/func_tests.py --package onlyalpha-position` 验证生命周期功能。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --trading-golden position
cargo doc -p onlyalpha-position --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

永续估值意图的 MARK 带有来源价格的 precision。Position 按该精度校验标记价，独立使用合约乘数和持仓成本推导盈亏；成交价和现金模式 CLOSED_BAR 仍验证冻结的委托价格规格。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
