# ADR 0155：统一 JSON 契约入口与 WASM 插件宿主

- 状态：已接受（目标边界）；具体身份与 I/O 接口按实施子任务另行确认
- 日期：2026-12-02
- 决策人：仓库负责人
- Constitution Impact: NO

## 背景

现有 metadata-json 将严格解析、三种 Python 来源的数字编码和元数据身份混在同一库；integration-contract 同时维护声明校验、原生函数注册与行情端口。WASM 宿主已有独立的工件、WIT 和生命周期模型。继续维护双重装配入口会增加契约与权限边界的不一致。

## 决定

JSON Schema 仅用于正式对外 JSON 接口的输入和输出，适用性由契约归属和实际消费者决定。采用 JSON Schema Draft 2020-12 的独立结构契约统一维护于 `contracts/json/`。已有 OpenAPI 或 WIT 契约继续由各自的接口规范维护。

工程内部的函数调用、模块与 crate 间流转、状态机、内部检查点和身份编码使用相应类型与所属模块的校验，禁止套用 JSON Schema。内部落盘与恢复仍需校验版本、完整性和领域关系。若文件本身是正式对外交换格式，其 JSON 输入和输出按该接口契约处理。

薄公共库 `onlyalpha-json` 提供 Rust 工程唯一的原始 JSON 解析与编码入口，并提供独立的标准 Schema 校验能力。库内部复用 Serde 与 `jsonschema = "=0.63.2"`，后者关闭默认 features，仅启用 arbitrary-precision。公共库不依赖业务实现。领域约束、当前状态、权限、身份和恢复由各所属模块拥有。

标准校验器在宿主执行。WASM 作者实现只使用公共库的严格解析和编码，不携带 schema 校验器；关闭其 schema feature。schema 资源精确装配，禁止网络和文件自动检索，重复键、类型真实性及资源限制在解析边界保证。默认值补齐、秘密使用和操作授权不由 JSON Schema 注解产生。

市场、数据源、券商与现有扩展算子、策略统一以 WASM 插件承载，由 wasm-host 装载、核验和执行。纯计算 world 保持零外部导入；外部 I/O world 通过显式受限宿主能力连接实际驱动，不全局授予非确定 WASI。交易事实、风险、派发和 journal 恢复仍沿用同一 Runtime 和原事实拥有者。

实际网络交易在签名或发送前，核对当前正式派发关系及完整请求语义；合法句柄、元数据或公开可构造 ReadyIntent 不能代替该证明。请求协议的服务商差异留在插件边界，通用宿主不实现 Provider 分支。已发送操作未知时保留原身份继续观察/对账，不盲重发，卸载不删除未决 journal 或切断安全路径。

`metadata-json` 在全部有效消费者迁移后删除；`integration-contract` 在全部有效原生消费者转到完整 WIT/宿主适配后删除。不新增插件契约总工厂或第二个认证服务，不保留长期 native fallback、旧 reader 或别名。原来的 Python 编码不能直接视为无用兼容：其仍参与现行 Funding、Reference 和规则正文身份，必须先确认版本、原始证据和 producer/reader 的具体差异，再同步迁移。

现行插件声明、配置和 Probe 采用统一的 [WIT 契约](../../contracts/wasm/v3/source.wit)。装配方通过 [宿主端口](../../crates/wasm-host/src/io.rs) 提供有界 TLS 信任输入。服务商实际交换的 JSON 由所属插件核验，Tushare 外部表格保留独立 [Schema](../../contracts/json/plugin/tushare-table.schema.json)。

## 替代关系与实施边界

本决定替代 ADR 0152 §2.5、阶段 4 以及 ADR 0153 中 L4 必须采用独立子进程/IPC 的承载安排；保留 L1 静态算子、L2 声明式因子、统一 Runtime、纯计算确定性及事实边界。对 I/O world 的白名单能力规则替代全插件一律零导入的表述，不放宽纯计算 world。

接受目标架构不代表数据源/券商 WASM 已实现。具体 WIT、市场能力映射、I/O 准入、身份变化和恢复协议先按[设计](../superpowers/specs/2026-12-02-json-contracts-and-wasm-retirement-design.md)及[计划](../superpowers/plans/2026-12-02-json-contracts-and-wasm-retirement.md)定稿并审查，缺失时不删除有效消费者。前后端不因此恢复开发，现阶段测试入口不扩大。

本 ADR 不覆盖已发行工件，不改变 Constitution，不以库单测代替实际 WASM 工件和完整插件链路证据。
