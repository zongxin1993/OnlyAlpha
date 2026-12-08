# onlyalpha-domain：规范领域值

## 目的与职责

提供金融数值、身份、时间、行情、标的、日历、账户及执行相关的规范值与记录表示，是其他库共用的基础语义。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不依赖 Runtime、数据库、网络或具体服务商，不拥有运行权限或外部交易事实。市场规则在这里表达通用值，具体政策由插件提供。

直接依赖 [onlyalpha-json](../json/README.md)。复用严格读取、规范记录编码和字节计量。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

`OnlyStaticLimitRules::read_compiled_policy` 从同一市场编译正文提取限价规则、经济参数、编译时点和 UTC 日历属性。正文采用紧凑 UTF-8、包含整数 `compiled_policy_version: 2`，并通过原字节 SHA-256 校验。共用入口限制正文为 1 MiB，规则编译者可复用 `market_rules` 的版本和编解码预算常量。`normalize_economics` 对实际配置的同一投影做规范化比较。投影覆盖标的、产品身份、合约类型、账户模式、结算币、乘数、完整保证金曲线和 Funding schedule，保留原 schedule 语义版本。

[`market_rules::OnlyStaticLimitRules`](src/market_rules.rs) 从市场编译生产者的原正文及原策略指纹推导完整静态约束，保留公共与账户覆盖交集、编译时点和完整内容身份，针对实际价格、数量与经济时点验证。[`market_source::OnlyMarketSourceCut`](src/market_source.rs) 读取运行配置绑定摘要的冻结原始切片，校验有界原文、规范事实和唯一身份。`read_record` 由已经持有记录的调用方使用，仍须提供实际来源绑定的摘要。编译规则的 `read_compiled_policy` 从同一份原始正文提取限价规则、经济条款和日历属性。

numeric / value / base 提供精确数值和金融值；identifiers / enums / errors 定义身份与错误；time / ranges / calendar 处理时间和区间；instrument / catalog / venue / market 表达标的及行情；account / trading / market_rules / fee / execution 提供对应领域记录。公开路径见下方导出清单。

[`OnlyDecimal::to_bounded_plain_string`](src/numeric.rs) 按调用方给出的精度和小数位上限生成规范十进制文本，去掉无意义的小数尾零，将负零表示为 `0`。超界时返回 `None`。

[`only_sqrt`](src/numeric.rs) 对非负十进制数开平方，按 28 位有效数字和半偶规则舍入。正负零返回规范零，负数返回领域错误。[`only_divide_rounded`](src/numeric.rs) 为需要固定工作精度的计算限制除法结果为最多 28 位有效数字，包括有限小数商。`only_divide` 仍精确保留有限小数商。两种除法都拒绝零除数。

[`OnlyBar`](src/market.rs) 通过 `new` 和 `from_record` 校验价格、数量、时间和 Bar 语义。记录保留精确整数及十进制字符串。

[`OnlyOrderRequest` 与 `OnlyOrderSnapshot`](src/execution.rs) 区分基础币数量和市价买入的报价币本金上限。调用方从 `quantity` 或 `quote_budget` 取得原始委托单位，`fill_quantity_precision` 返回实际成交的基础币精度。按报价币预算委托时，基础币委托数量与剩余数量均为空，成交记录仍保留实际基础币数量、成交价格和累计报价币金额。预算币种属于标的政策约束，由准入层核对。基础币请求与快照沿用版本 1 和 4，报价币请求与快照分别使用版本 2 和 5。

[`OrderIntent`](src/strategy.rs) 在策略入口保留互斥的委托金额单位。`new` 接收基础币数量，`quote_market_buy` 接收带币种的正本金上限并固定为市价买入，`contract_limit` 接收合约张数、正限价及 [`OnlyExecutionIntent`](src/trading.rs) 的开平约束。分别用 `quantity`、`quote_budget` 和 `contract_quantity` 读取数量或预算，合约方向、开平和只减仓从 `execution_intent` 读取。实际精度、数量步长和仓位约束由绑定的准入规则核对。

[`ReadonlyPosition`](src/strategy.rs) 保留已应用仓位的绝对数量及多空方向。`with_side` 要求多仓和空仓的数量为正，零仓位使用 `Flat`。`new` 用于现金仓位，正数量表示多仓。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub mod enums;
pub mod errors;
pub mod base;
pub mod identifiers;
pub mod numeric;
pub mod value;
pub mod trading;
pub mod ranges;
pub mod time;
pub mod account;
pub mod market_rules;
pub mod fee;
pub mod calendar;
pub mod venue;
pub mod instrument;
pub mod catalog;
pub mod market;
pub mod execution;
```

## 状态与生命周期

领域值通过构造和记录读取进行校验，无数据库或进程生命周期。src/resources/tzdata/2026.3 内嵌固定 TZif 字节、许可和 dataset.json，时区解释不依赖宿主机数据；版本升级与身份变化按正式契约处理。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py
cargo doc -p onlyalpha-domain --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
