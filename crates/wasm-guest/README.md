# OnlyAlpha WASM 客体绑定

## 目的与职责

提供 Rust WASM 组件读写正式 WIT 值和实现导出接口所需的绑定。

## 边界与依赖

使用固定版本的 `wit-bindgen` 从 [Provider WIT 包](../../contracts/wasm/v3/) 生成 Canonical ABI。市场及服务商实现由各插件维护。

## 公开接口

[`market`、`source` 和 `broker`](src/lib.rs) 分别提供市场、数据源和券商执行 world 的值类型、客体 trait 和导出宏。`source_lookup`、`source_reference`、`source_daily` 和 `broker_verifier` 对应四个独立核验 world。[`market_fees`](src/market_fees.rs) 在 WIT 与费用库之间转换费用主题、合约、费表和目录。各模块仅在 `wasm32` 目标可用。

## 状态与生命周期

客体实现拥有资源中的业务状态。绑定负责 Canonical ABI 的值和句柄传递，宿主负责装载和资源预算。

## 使用与验证

插件和核验工件分别选择对应 world，实现生成的 trait 并各自导出组件。宿主通过 [装载入口](../wasm-host/src/manager.rs) 核对实际组件及其 WIT 类型。

`market_history` 对应市场规则的零导入历史 Bar world。插件从配置和快照创建实例内规则资源，按请求窗口与全局行号校验有界的规范 Bar 页。见 [市场规则 WIT](../../contracts/wasm/v3/market.wit)。

`frozen::FrozenReader` 实现配置解释、打开有限原件及逐页规范化。`export_frozen_component!` 和 `export_frozen_verifier!` 分别导出零导入 world，客体会话核对冻结对象、请求绑定、行限额和结束状态，使用领域 Bar、严格 JSON 和 SHA-256。[冻结行情客体接口](src/frozen.rs)

[`FrozenPages`](src/frozen.rs) 供现有成交柱和参考行共用会话与连续页校验。参考行实现声明确切总数，受原请求轴及每页 8 行约束。以 `export_frozen_reference!` 与 `export_frozen_reference_verifier!` 导出各自的零导入 [WIT](../../contracts/wasm/v3/frozen-source.wit)，返回原文、事实及适用的结算时点。
