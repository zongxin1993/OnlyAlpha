# 插件契约版本

宿主按照实际 WIT world 装配组件。市场、数据源与券商使用 `onlyalpha:provider@1.0.0` 包中的各自 world。装配方绑定工件 SHA-256、声明、精确配置、允许导入及宿主执行版本。宿主检查实际组件接口和批准摘要，接口、导入或绑定错误时拒绝安装。[宿主契约检查](../crates/wasm-host/src/provider_contract.rs)

Source 的 `metadata` 提供插件版本、能力和 Probe 声明。Probe 的默认目标可按场所选择，宿主从冻结配置和声明确定目标并核验实际请求和响应。插件发行版本、WIT 包版本和宿主执行契约版本分别记录。[Source WIT](../contracts/wasm/v3/source.wit) · [发行规则](release-versioning.md)
