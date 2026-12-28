# onlyalpha-risk：风险决策与预留

## 目的与职责

维护市场无关的风险决策、预留及对应状态，按显式配置和输入判定风险操作。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不定义具体市场政策、不发送订单、不拥有产品激活或 LIVE 授权；不能绕过订单、资金和持仓所属组件。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`Manager::checkpoint_state`](src/recovery.rs) 返回风险状态与完整检查点的 SHA-256。摘要覆盖原配置和逐条命令，供有限执行收尾使用，恢复仍须提供完整检查点。

[`Manager::new_finite_cash`](src/manager.rs) 用于单簇、单标的有限现金回测或冻结分钟回放。`NO_CUMULATIVE_LIMIT` 明确移除按历史条数、字节和累计预留实施的背压。活动风险、显式约束和 Kill Switch 仍逐笔判断。通用 `new` 保留四项正上限。两者均将配置绑定至检查点 1，按外部配置完整重放。错配、重复身份冲突及无效历史均不能替换原状态。

Manager::new / apply 接收配置与规范输入，返回带 Status 的 Outcome；state / snapshot 及预留相关方法提供可核对投影。Error / digest 用于失败与摘要，具体恢复方法由 Manager 暴露。

现金现货的报价币市价买入用已知报价币本金做名义额和现金风险检查，委托的基础币数量为未知。启用强制数量上限且无法证明满足上限时拒绝准入。成交按实际数量和名义额消耗预留，终态证明由 Execution 提供。见[风险规则](src/pipeline.rs)和[预留](src/reservation.rs)。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use manager::Manager;
pub use model::{Error, Outcome, Status, digest};
```

[恢复入口](src/recovery.rs) 支持按原文字节和调用方持有的摘要恢复。`restore_record` 用于已经持有记录的组件，校验规范表示和同一摘要，并复用所属 Manager 的配置、重放和候选安装检查。

## 状态与生命周期

分段回放按订单保留已确认的终态预留，候选通过不可变索引共享这些原件。未确认、部分成交和撤单中的预留继续逐笔参与适用的风控。重交仍先核对归属和事实别名，完整状态和冷恢复保留所有预留、原始决定和审计顺序。

Manager 保存可恢复内存投影；错误或证据不足时不能视为通过风险检查。Execution / Runtime 负责记录及跨组件提交，恢复继续保留观察、撤销和降低风险的路径。

候选状态按页共享不可变的请求、决定、订单关联、回执、事实别名和来源绑定。预留的消耗和释放仍在候选内完成。检查点 1 保存完整映射，冷恢复时从原命令重建索引，逐项核对状态。

Risk 管理器按规范命令的实际编码长度累计完整 journal 数组大小，包含方括号和逗号。通用配置新增 OPEN 评估或预留时，按同一检查点格式测量当前配置、候选状态和空日志，再用完整数组长度替换空数组长度。命令数、日志字节、检查点字节和预留数分别受限。计量溢出时拒绝新增风险，保留已受理风险的控制、成交、平仓和终结路径。导出时仍编码完整检查点并计算摘要，恢复时逐条重放并重建计数。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --package onlyalpha-risk
python3 scripts/func_tests.py --package onlyalpha-risk
cargo doc -p onlyalpha-risk --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
