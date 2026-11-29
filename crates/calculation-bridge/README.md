# onlyalpha-calculation-bridge：计算桥接

## 目的与职责

提供 Gateway 协议绑定、算法通信客户端和原生 Rust 策略的 `NodePort` 适配。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

宿主负责产品准入、任务调度、进程创建、部署和权限校验，通过显式端口接入算法通道。算法安装目录、发行清单以及从安装文件核验实际执行工件的流程均由宿主管理。

直接依赖 [`onlyalpha-calculation`](../calculation/README.md)、[`onlyalpha-strategy`](../strategy/README.md) 和 [`onlyalpha-domain`](../domain/README.md)。测试夹具通过 [`onlyalpha-market-data-construction`](../market-data-construction/README.md) 构造行情生成规则。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`ProgramNodes`、`ProgramFactor`](src/program_nodes.rs)把已绑定的 Rust 因子程序、原生算子和谓词接入原 Strategy `NodePort`。构造时核对精确定义、参数、端口、数值类型、实现与工件绑定；执行使用 `BoundProgram`／`OperatorStream`／`PredicateCalculation`，不解析 Python AST。程序事件序号从零开始，适配层的 Calculation receipt 样本计数从一开始。缺值、输出规范化及窗口语义沿用所属数学 owner。

原生算子、谓词、因子程序声明及工件身份由[计算库](../calculation/README.md#原生计算适配器)提供。`ProgramFactor::new` 和 `ProgramNodes::new` 校验传入的数学绑定值。PostgreSQL 证书、READY、私有资产权限和发布资格由宿主核验。

宿主通过 [`Worker::from_stream`](src/process.rs) 接入已连接的私有通道，提供 generation、工件摘要和 `ProcessControl`。`Worker` 在每次请求时核对响应身份，`ProcessControl` 负责进程状态查询与终止。[`protocol`](src/protocol/mod.rs) 提供 Gateway 协议绑定，`fingerprint` 计算原始字节的 SHA-256。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub use process::{
    Cancellation, ProcessControl, ProcessState, Result, Worker, WorkerError, serve_chart,
};
pub use program_nodes::{ProgramFactor, ProgramNodes};
pub mod protocol;
```

库根直接声明：`fingerprint`。

## 状态与生命周期

`ProgramNodes` 按作用域、标的和节点管理状态。恢复时先构建独立候选，核对绑定、游标、回执与窗口。执行结果未知时，Worker 保留取消、排空与回收的责任边界。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
cargo test -p onlyalpha-calculation-bridge
cargo doc -p onlyalpha-calculation-bridge --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
