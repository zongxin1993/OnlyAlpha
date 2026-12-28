# onlyalpha-order：订单状态

## 目的与职责

维护作用域内规范订单状态，校验输入、身份和状态迁移，提供应用结果及恢复能力。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不负责网络发送、执行权限或资金仓位投影；外部订单观察由 Broker 协议接入，经济影响由所属组件管理。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`Manager::checkpoint_orders`](src/recovery.rs) 返回订单数组和完整检查点的 SHA-256。`cached_checkpoint_record` 仅查询已有的本版本原件与摘要，缓存为空时返回 `None`。普通收尾无需另存完整日志，恢复仍使用完整检查点。

Manager::new 接收配置；apply 接收规范订单输入并返回 Outcome，ApplyResult 描述应用结果；get / snapshots / open / recent 查询订单投影，恢复方法见 Manager 实现。Error 与 digest 提供失败表示及规范摘要。

[`Manager::new_finite_cash`](src/manager.rs) 由核实有限现金配置或冻结分钟回放绑定的执行方选择。历史分段保存，订单和客户订单编号按成功创建顺序分配。`open` 只读取活动订单，`recent` 最多返回最近 64 笔，`snapshots`、原请求和客户订单号查询保留全部历史。终态释放活动名额，重复请求、冲突和未提交的预览不消耗编号。原 `new` 保留累计准入限制。两种构造均按所选策略重放第 1 版检查点，记录本身不选择策略。

[`Manager::apply`](src/manager.rs) 维护报价币市价买的本金预算和实际成交累计量价，拒绝超过本金预算的成交申请。订单尚有报价币预算时没有可确定的基础币剩余量，`executable_remaining` 返回对应错误。对已有成交且未用尽预算的报价币委托，调用方提交 `FILLED` 终态前须核对 Broker 的场所终态及成交前缀已经完成经济应用。

[`Manager::MAX_COMMAND_BYTES`](src/manager.rs) 为 32,768 字节。两种构造的 `apply` 均先计量整条命令的紧凑 JSON 编码。等于上限时继续校验，超出时返回 `ORDER_COMMAND_BOUND`，保留原订单、日志和下一可用编号。

[`Manager::recorded_commands`](src/manager.rs) 按提交顺序借用日志中的原始命令。调用方可以逐条核对操作和紧凑编码字节数。预览、拒绝和重复提交不增加记录，重开后保持原有顺序。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use manager::Manager;
pub use model::{ApplyResult, Error, Outcome, digest};
```

[恢复入口](src/recovery.rs) 支持按原文字节和调用方持有的摘要恢复。`restore_record` 用于已经持有记录的组件，校验规范表示和同一摘要，并复用所属 Manager 的配置、重放和候选安装检查。

## 状态与生命周期

订单预览共享原状态的不可变订单、日志条目及规范检查点编码。订单号按完整键绑定创建位置，实体按创建顺序分页，修改只替换受影响的页。`snapshots` 仍按订单号排序，`recent` 仍按创建顺序倒序查询。请求、客户订单、场所订单和成交回执按完整键分页索引。候选追加绑定时只复制目标页中的引用，命令写入成功后才安装新索引。检查点仍按原键序输出全部绑定，恢复时从命令逐条重建。容量检查使用规范编码的实际字节数。成功写入后，写入方独立生成新检查点，其他预览仍对应原状态。

同一订单沿原身份处理重复输入、取消及未知结果；恢复依赖验证后的快照和记录，由 Execution / Runtime 持久化与协调，不重建第二份订单事实。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --package onlyalpha-order
python3 scripts/func_tests.py --package onlyalpha-order
cargo doc -p onlyalpha-order --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
