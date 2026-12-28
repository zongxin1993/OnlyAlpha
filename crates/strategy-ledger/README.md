# onlyalpha-strategy-ledger：策略虚拟账本

## 目的与职责

维护 Runtime 作用域内的策略虚拟资金与持仓账本、记账和估值投影，为归因和策略视图提供记录。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不替代真实账户或交易场所事实，不做外部 I/O，不授予 Runtime 准入；不拥有其他组件的私有状态。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-position`](../position/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`Manager::checkpoint_state`](src/recovery.rs) 返回原配置的借用、策略账本状态和完整检查点的 SHA-256。普通对账借用原始命令计算摘要，归因和恢复另取完整原件。

[`Manager::new_finite_cash`](src/manager.rs) 只接受 `BACKTEST`、配置 schema 1 和单个策略资金簇，分配本金须等于账户初始现金。该路径把命令按段写入内存，沿用原资金、费用、别名与成交归属。已结束周期可精确查回。通用 `new` 保留原准入限制。

现金现货配置 schema 3 按同一成交的 Position 投影和 Settlement 身份应用策略归属。报价币现款和原币费用各自保留，基础币费用随实际净到账或净出库数量计入持仓结果，第三币费用保持原币证据。

[`Manager::apply_position_trade`](src/manager.rs) 核对实际 Position 原成交的策略簇、标的、交易序号、金额及真实分配结果，把完整成交证据身份写入 Ledger 原 TRADE。Funding 在此有序原前缀复核，恢复时即使已有后续成交，也以该笔 Funding 入账时的前缀重建。

Funding effect 的紧凑 lineage 必须与本 Ledger 已记账的 TRADE、cluster、order、execution、原处理序列和 allocation_evidence 独立重推一致；配置相同不等于成交前缀相同。恢复在旧 Funding 处用当时已重放的交易 ID 选择 Position 原 Journal 的连续前缀，不把最终完整仓位误用作旧时点证明。原规范 Funding 重复仍走已保留命令的幂等路径。

BACKTEST 配置 schema 2 支持线性永续净仓多空开平。策略账本按仓位归属核对成交、以已实现盈亏和原费用更新现金、按实际方向计入未实现盈亏。`apply_funding` 消费 Position 的 FundingEffect。`restore_with_funding` 从真实 Position 和冻结 MarketSourceCut 重推原引用与金额。

`Manager::new` 和 `apply` 接收配置和规范记账输入，处理结果通过 `Outcome`、`Status` 和 `Error` 表达。`state` 和 `snapshot` 查询账本。[`Manager::equity_occurrences`](src/manager.rs) 按入账顺序借用各策略簇的权益发生记录，供调用方逐点核对。估值和恢复入口通过 `Manager` 暴露。`digest` 计算记录摘要。

[`realized_rounding_delta`](src/accounting.rs) 根据成交前后有符号成本差、按货币精度舍入的名义金额和已实现损益变化，计算该笔成交对舍入残差的贡献。线性永续的贡献为零。Ledger 记账和 Execution 正式回测正文复证共用此公式。[`equity_return`](src/model.rs) 计算权益相对基准的收益率，非正基准返回空值。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use accounting::realized_rounding_delta;
pub use manager::Manager;
pub use model::{Error, Outcome, Status, digest, equity_return};
```

[恢复入口](src/recovery.rs) 使用接收方的独立配置和预期摘要。有限现金与冻结分钟回放路径对外仍按检查点 2 输出完整有序的命令。`restore` 和 `restore_record` 分别从原文字节和规范记录重放，`restore_record_with_funding` 需要原 Position 与冻结来源证明。`restore_exact_extension` 和 `restore_record_extension` 还要求原命令前缀逐项相同且严格增长，每条新增命令须产生一条新回执。完整状态与摘要核对通过后才替换当前账本。

## 状态与生命周期

[`Manager::new_minute_replay`](src/manager.rs) 仅接收配置 2 或 3 的单簇 BACKTEST，必须绑定持仓配置摘要。冷恢复由接收方选择原账本模式并逐条重放。有限现金和冻结分钟回放先对本次变化及所有未决预留执行守恒检查，再归档已确证、剩余为零且无待撤或未知状态的终态。重交与冲突判定仍可按原身份查回完整记录。分录、费用和权益时间线按写入顺序共享整页，分叉后各自追加。页边界不进入检查点，也不影响通用模式的容量限制。

账本由内存状态和经过校验的恢复记录构成；Execution / Runtime 协调持久化和账户、持仓的关联提交。策略归属与执行身份必须保留，不能以汇总值代替原始引用。

候选按页共享不可变的回执、别名、订单归属、已入账成交关系和仓位分配归属。迟到的成交观察可以确认订单归属，费用调整仍须核对已入账成交、订单和策略簇。检查点 2 保留完整映射，冷恢复按原命令重建索引。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

执行组包含[有限现金账本延伸用例](src/tests/recovery_extension_tests.rs)。在仓库根目录可运行以下命令。

```sh
python3 scripts/unit_tests.py --package onlyalpha-strategy-ledger
python3 scripts/func_tests.py --package onlyalpha-strategy-ledger
python3 scripts/unit_tests.py --trading-golden execution
cargo doc -p onlyalpha-strategy-ledger --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
