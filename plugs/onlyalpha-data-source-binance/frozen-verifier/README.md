# binance 冻结行情核验组件

## 目的与职责

本包将官方 Spot 日档、exchangeInfo、HTTP K 线响应及 [USD-M 合约整日归档](../README.md#usd-m-合约日档)的核验入口编译为独立的 WASM Component。在独立实例中按相同请求直接读取原件，返回供宿主逐字段比对的来源、Bar 和规范事实 ID。

## 边界与依赖

原件由宿主按安装的配置授权，受分页、原件大小、内存和 fuel 限额约束。组件使用 [来源实现](../src/frozen.rs) 和 [WASM Guest SDK](../../../crates/wasm-guest/src/frozen.rs)，world 为零外部导入。

## 公开接口

[frozen-source-verifier-v1](../../../contracts/wasm/v3/frozen-source.wit) 导出 frozen-verification。组件报告实际身份和版本，创建实例时验证配置，以原件角色、SHA-256 和确切的时间窗建立请求。ABI 由[组件入口](src/lib.rs)导出。

另在独立目标目录启用 `--features references` 构建 `frozen-reference-verifier-v1`。按[参考行配置](../README.md#usd-m-冻结参考行)交付独立原行与事实，安装使用 [FrozenReferences](../../../crates/wasm-host/src/frozen_source/references.rs)。

## 状态与生命周期

每次调用建立独立的内存会话。分页携带原请求绑定与连续页号，在声明的最后一行结束。角色、页序、内容或窗口不符时返回错误。

## 使用与验证

使用固定 Rust 工具链执行 `cargo build --release --locked --target wasm32-unknown-unknown -p onlyalpha-data-source-binance-frozen-verifier --lib`，再用 `wasm-tools component new` 编码组件。配置中钉住实际组件 SHA-256。安装和完整原件验证走 [FrozenSource](../../../crates/wasm-host/src/frozen_source.rs)。
