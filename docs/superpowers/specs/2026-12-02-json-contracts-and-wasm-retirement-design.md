# JSON 契约统一与旧集成库清退设计

状态：目标方向已由负责人确认并要求按计划推进；依赖版本与宿主校验边界已确认。具体身份和 I/O 接口差异按子任务确认，不表示代码已实现或验收已通过。

正式对外 JSON 输入输出采用独立 JSON Schema 时，原件统一放在 `contracts/json/`。Rust 工程使用唯一的公共 JSON 读写入口。插件统一以 WASM 承载，由 `wasm-host` 装载和执行。本文不是第二份验收 Authority。规范顺序仍为 [Constitution](../../../PROJECT_CONSTITUTION.md)、正式架构与契约、已接受 ADR、任务约定。

## 1. 目标、范围与约束

- 删除 `crates/metadata-json` 的旧包和旧编码接口，以薄公共库 `crates/json`（`onlyalpha-json`）承接必要技术能力。新名称是本提案的设计选择。
- 逐项迁移有效消费者后删除 `crates/integration-contract`。不新增 `plugin-contract` 或通用认证服务。
- JSON 语法、结构、身份和业务合法性分开处理；插件声明、摘要及 schema 合法均不授予运行或交易权限。
- Rust 原始 JSON 读写统一经过公共库；业务模块仍拥有领域构造、状态、关联、权限和恢复约束。
- 不改变 L1 内置算子、L2 声明式因子及统一 Runtime 的交易语义，不恢复 Backend 或改动暂停中的 Frontend，不新增工程脚本。
- 源码开发、编译和测试在宿主机上原生执行，记录实际验证平台。只运行仓库已有的 `python3 scripts/unit_tests.py`。文档改动检查引用、规则和设计一致性。
- Constitution Impact：NO。[ADR 0155](../../adr/0155-unified-json-schema-and-wasm-plugin-host.md) 记录已确认的目标边界，替代 ADR 0152 的 L4 子进程承载；不得直接全局放开 WASI 或修改 Constitution。

## 2. 现状与选择依据

以 `97a04b0c0523ce749e2d5d3029405be1d1839a2b` 的源码为分析依据：

- `metadata-json` 的六个直接生产消费者是 Calculation、Integration Contract、Crypto 市场、Binance 数据源、Tushare 数据源和 Binance 券商，分布于 15 个源码文件。另有测试及 benchmark，不能视为业务调用。
- `object_fields` 提供重复键检查与原始值读取。`canonical_json` 将有限 binary64 浮点转为字符串；`python_json` 使用 Python 数字拼写；`integral_float_json` 无生产调用。
- JSON 不只存在于这六个消费者。Domain、交易组件、Runtime、研究报告及诊断也使用 JSON 记录；Clock、Operators 的直接 JSON 使用目前位于 benchmark，主算法无需 JSON 化。
- `integration-contract` 同时包含声明核验、原生函数注册和数据源执行端口。其 `Category` 与 WASM 的 `PluginKind` 是两套模型。
- 当前 `wasm-host` 只有扩展算子、市场规则、策略，拒绝所有组件导入；现有市场 WIT 不覆盖两个市场插件的完整公开功能。数据源和券商 WASM 迁移尚不能被认定完成。

对比的方案：

| 方案 | 取舍 |
|---|---|
| 各模块直接使用 Serde 与标准校验器 | 接入短，但不能落实工程唯一 JSON 入口和统一解析策略 |
| 薄公共 JSON 库，schema 在 contracts，业务约束在所属模块 | 本提案采用；复用成熟能力，无业务反向依赖 |
| 公共基类、逐 schema 实现类、全工程工厂 | 不采用；schema 本身是数据，不需要再造一层继承和动态业务注册 |

## 3. 目标归属和依赖

| 位置 | 拥有 | 不拥有 |
|---|---|---|
| `contracts/json/` | 版本化结构契约、复用定义和字段表示约束的说明 | 业务实现、当前权限、第二套状态机 |
| `crates/json` | 严格解析、标准 schema 校验、普通编码、资源限制、公共错误 | Provider 分支、业务模块依赖、默认业务身份算法 |
| `crates/wasm-host` | 工件、WIT、插件声明核验、沙箱、执行适配与生命周期 | 交易主循环、持久化驱动、具体市场和服务商实现 |
| 各业务库 | 领域类型、语义检查、事实及身份算法 | 任意原始 JSON 解析入口 |
| `plugs/` | 市场制度、服务商协议的 WASM 实现 | 绕过宿主权限或修改其他组件状态 |
| 装配方 | 实际工件和 schema 资源、I/O 驱动、凭据、持久化、权限与恢复托管 | 第二套内核语义 |

依赖从业务库和宿主指向 `onlyalpha-json`，公共 JSON 库不反向依赖业务库。`wasm-host` 通过现有 Strategy、Broker、Domain 等公开端口适配，不要求基础业务库依赖 Wasmtime。`crates/` 不包含或运行 `plugs/` 的实现。

正式 schema 原件放在 `contracts/json/`，不复制手工维护的第二份。具体消费者可通过源码内显式 `include_str!` 嵌入所需正式契约，或由装配方传入固定资源；不扫描目录、不依赖运行时仓库路径、不增加 build.rs 或生成脚本。共享正式契约资源不能用于加载外层实现。

TypeScript、Python 遵循同一契约，但无需依赖 Rust crate；本项目未授权本次修改前端或增加跨语言运行环境。WIT 继续是 WASM 调用边界，JSON Schema 不替代 WIT。

## 4. Schema 规则

只为实际对外交换的 JSON 输入和输出定义 Schema。先确认契约归属、数据交换方式和消费者。内部执行使用相应类型，内部恢复由状态拥有者检查版本、完整性和领域关系。禁止在模块或 crate 间流转、状态机、内部检查点和身份编码上使用 JSON Schema。

采用 JSON Schema Draft 2020-12。`$schema` 表示规范方言；`$id` 表示具体结构契约，二者与发行版本、事实身份、策略版本相互独立。

建议目录按 `common/`、`factor/`、`strategy/`、`plugin/`、`market-data/`、`trading/`、`research/` 组织，只增加实际消费的文件，不创建空目录或假设用途的 schema。

- 示例 ID：`urn:onlyalpha:json:factor-asset:1`。同一 ID 不允许装配两份不同正文；选择精确 ID，不存在 latest 或自动降级。
- 默认使用标准关键字。字段关闭性按具体契约决定：拥有的闭合记录拒绝未知字段；保留扩展字段的外部记录不得被统一收紧。
- 通过 `$defs` 和 `$ref` 复用。只解析预先装配的资源及标准内置元 schema；HTTP、文件和其他运行时检索一律拒绝。
- schema 文档也须严格解析，并经元 schema 检查。缺资源、错误方言或不受支持的强制词汇在构建目录时失败，不等到业务输入阶段。
- `format` 显式启用已支持的标准格式检查；schema 使用未知或当前 feature 不提供的 format 时拒绝目录构建，避免悄悄忽略。
- `default`、`readOnly`、`writeOnly` 不产生补值、脱敏或权限效果。默认值及秘密字段的使用由所属边界负责。
- 标准 `integer` 接受 `1.0`；现有因子参数要求整数字面量，保留原始输入，继续由 Calculation 检查整数表示。不能改写标准 integer 语义来冒充标准实现。
- 金额、价格、数量等仍按 Domain 的精确十进制字符串契约；不得为满足通用 schema 转成 f64。
- OpenAPI、WIT 已拥有的协议不再独立手写一份矛盾定义。外部 API 的投影关系需在恢复相关工程前单独确定，不擅自升级或重生成现有 OpenAPI。

## 5. 校验器选型

负责人已确定使用标准校验器。首选 Rust `jsonschema`，`boon` 为对比候选；两者支持 Draft 2020-12，前者文档明确说明 WASM 支持。许可分别为 MIT、MIT OR Apache-2.0。

`jsonschema` 默认存在 HTTP/file 引用解析能力；接入时必须关闭默认 features，并以仅内存的资源目录拒绝未装配引用。公开的 WASM 支持不等于本项目实际组件目标已编译通过。

负责人已批准 `jsonschema = "=0.63.2"`（MIT，MSRV 1.85），关闭默认 features，仅启用 `arbitrary-precision`。固定发行包 SHA-256 为 `b0802aebc749a4ef12e76aee083622b100249be0dc6d2103d84bbb2f7936a1ae`，与 crates.io 稀疏索引一致；发行包的 VCS 提交为 `4e9ce220e6f0213bd05489663bbdc355037be6e6`。精确小数/大整数比较使用 jsonschema-value 的 BigInt/BigFraction/Decimal 路径，数值文本和指数仍必须受限；不能因为有 arbitrary-precision 就声称没有资源边界。

`boon 0.6.1` 的数字比较存在统一 `as_f64()` 路径，因此不采用。jsonschema 的 serde_json 版本要求为 `1`，与仓库 `=1.0.154` 相容；传递依赖实际版本由 Cargo.lock 固定。沿用现有 Serde 版本、Rust 1.99.1 和 edition 2024。选型不等于编译或行为验证，不能自行升级工具链、换库或开启外部检索。

固定版本的 wasm32 依赖声明包含 getrandom/wasm_js，不能直接放入零导入纯计算客体。负责人已确认：标准 schema 编译和校验在宿主执行；公共 JSON 库将校验器作为 native-only 的 `schema` feature，宿主默认启用，WASM 作者实现使用 `default-features = false`，仅复用严格解析/编码。guest 内部不声称已执行 schema 校验，正式输入输出由宿主按契约校验后交付。

参考：[jsonschema](https://docs.rs/jsonschema/latest/jsonschema/)、[boon](https://github.com/santhosh-tekuri/boon)、[Draft 2020-12](https://json-schema.org/draft/2020-12/json-schema-core)、[integer](https://json-schema.org/understanding-json-schema/reference/numeric)、[annotations](https://json-schema.org/understanding-json-schema/reference/annotations)。这些链接是选型依据，不是当前项目运行证据。

## 6. 公共接口与处理顺序

建议接口如下，第三方类型不成为必须由调用方依赖的错误接口：

```rust
pub struct JsonLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_object_members: usize,
    pub max_errors: usize,
    pub max_number_bytes: usize,
    pub max_abs_exponent: Option<usize>,
}
pub struct Document; // 私有、不可变；保留原文和解析值
pub struct SchemaCatalog; // 精确、不可变的 schema 集合与编译后校验器
pub struct SchemaResource<'a> { pub id: &'a str, pub json: &'a str }
pub struct SchemaLimits {
    pub document: JsonLimits,
    pub max_resources: usize,
    pub max_total_bytes: usize,
    pub max_regex_bytes: usize,
    pub max_regex_backtracks: usize,
}
pub fn parse(input: &[u8], limits: &JsonLimits) -> Result<Document, JsonError>;
pub fn encode(value: &Value, limits: &JsonLimits) -> Result<Vec<u8>, JsonError>;
// Document::value() -> &Value；Document::raw() -> &str；无 value_mut。
// SchemaCatalog::compile(resources: &[SchemaResource<'_>], limits: &SchemaLimits)
//   -> Result<SchemaCatalog, JsonError>
// SchemaCatalog::validate(&self, id: &str, value: &Value, limits: &JsonLimits)
//   -> Result<(), JsonError>
// SchemaCatalog::parse_and_validate(&self, id: &str, input: &[u8], limits: &JsonLimits)
//   -> Result<Document, JsonError>
```

公共库重导出需要的 `Value`、`Map`、`Number` 和 `json!`，让业务构造内存记录不必再直接声明 serde_json 依赖；不借此要求内部类型化调用重新经过文本编码。确有 Serde trait 集成需要时，经公共入口重导出或保留明确的编译依赖说明，不伪称文本搜索足以证明无绕过。

1. 先核对输入字节限制，再以 Serde 的维护解析能力和小型 Visitor 执行重复键检查。禁止使用普通 `Value` 解析把重复键覆盖后才检查。
2. 对所有嵌套对象检查解码后的键，保留数字与字符串类型。`$serde_json::private::Number` 等字符串仍是普通对象键，不能将对象误读成数字或 RawValue。
3. 保留精确整数，不经过 binary64 再造 JSON。原始数字词法从 Document::raw 读取；Value/Number 的维护表示不被声称为原始字节。结构校验使用能够正确处理这些值的固定实现；若选型无法证明精度，停止该接入，不改成 f64。
4. 对外接口需要 JSON Schema 校验时，由该边界指定预期 Schema。对已有 `Value` 的结构校验只覆盖当前值，原始文本的重复键由严格解析检查。
5. 结构检查通过后调用领域构造和业务核验。业务模块负责默认值、领域转换与权限。
6. encode 递归按 Unicode 标量顺序排序对象键，数组顺序不变，紧凑 UTF-8，无额外换行；使用 Serde 字符串与精确 Number 编码，不提供 Python float/ASCII/浮点转字符串策略。编码前核对树预算，使用有界输出，失败不返回半份 JSON。

资源限制均由边界显式传入，无隐藏全局宽松默认值。数字文本长度和指数绝对值在进入 schema 算术前受限，不先展开巨大指数。超过字节、节点、深度、数字或输出预算返回不可用／资源限制；不能证明业务输入非法。编译 schema 集合还限制资源数量与累计字节，使用显式的目录构造预算。固定 schema 的编译和校验开销也必须评估：本设计不承诺第三方同步校验可被硬 deadline 或 WASM fuel 取消。限制错误数量不等于限制整个校验计算量；外部任意 schema 不进入此目录。

公共错误至少区分 `Syntax`、`DuplicateKey`、`SchemaInvalid`、`SchemaMissing`、`SchemaViolation`、`ResourceLimit`、`Unavailable`，带有限长度的实例/schema pointer。错误默认不含输入值、秘密或整份文档；业务错误由原所属模块保留。达到错误展示上限仍返回失败，不把未收集完解释为通过。

目录准入遍历标准方言中的全部 schema 节点，包括未引用的 `$defs`，检查嵌套方言、强制词汇和 format。普通 `enum`、`const`、`default` 的数据不参与此检查。使用标准 URI 归一与解析核对资源 ID、锚点身份，拒绝冲突与内置元 schema 身份覆盖。直接 `$vocabulary` 的限制属于工程目录准入策略。`max_regex_bytes` 分别限制单个正则的编译大小与 DFA 缓存，`max_regex_backtracks` 限制单次匹配的回溯步骤；运行时耗尽返回 ResourceLimit。已有 Value 按紧凑编码长度核对输入字节预算，计数时不构造输出文档。

## 7. 旧消费者与身份迁移

| 当前文件／能力 | 目标 |
|---|---|
| `calculation/src/factor_expr/asset.rs`，间接 group/composition | 使用 Document 严格读取和因子 schema；保留参数、因果性和字段授权约束 |
| `integration-contract/src/lib.rs`、`authoring.rs` | 按迁移后实际对外交换的 JSON 声明和消费者确定 `contracts/json/` 中的 Schema；宿主内部记录使用类型和领域校验；插件专属关联核验迁往 wasm-host；函数指针注册清退 |
| Binance `lib.rs`、Tushare `lib.rs/source.rs` | 配置结构走公共入口；服务商合法组合仍由插件核验 |
| Binance `spot_rest.rs`、Broker `private_http.rs`、Tushare `http.rs` | 替换丢弃规范化输出的预检查，保留严格解析、类型真实性和业务字段精度；不复制整套旧编码器 |
| Binance `spot_source.rs`、Tushare Factory 的实现标签 | 原生标签随 WASM 工件身份替代，不把一个 JSON 标签摘要当成可执行字节摘要 |
| Tushare `daily.rs::cache_key` | 从类型化证券、日历和查询记录编码；两种路径独立核对预期；需要时明确更新缓存身份语义版本 |
| Crypto `reference.rs/market_policy.rs` | 先按闭合类型构造语义记录，再编码并计算所属摘要；编译正文和 Domain 原字节复核同步修改 |
| Binance `reference_capture.rs`，间接 `reference_store.rs` | symbols 与持久化文档分开；采用新 UTF-8 文档格式，配套更新 manifest、字节摘要和 reader，无 ASCII 兼容分支 |
| Binance `usdm_facts.rs::funding_boundary` | 明确新完整记录身份规则，两个配对事实共用同一来源证据，不能仅改一个 hash 调用 |

`integral_float_json` 无生产调用，直接删除。其余 Python 来源规则虽仍影响当前身份，也不以历史兼容理由永久保留。

本提案对新身份格式的选择是：拥有的语义记录使用已规范的整数和领域十进制字符串；提供方完整 JSON 保留真实数字类型并使用新 encode 规则。每种身份由所属模块显式绑定新的 normalizer/codec 语义版本。Funding 的新来源摘要采用 `SHA256("onlyalpha.binance.funding-source.v2\\0" 的实际 NUL 分隔字节 + encode(完整记录))`，证据 ID 与 mark/rate 的 source_record_hash 共同更新；事实 ID 的语义版本输入同时更新，禁止事实 ID 不变但正文换代。原始响应字节 SHA 仍独立保留，不能以重新编码结果冒充原件。此项是待负责人确认的行为差异，不是等价替换。

Reference／compiled policy 的新语义指纹与正文输出采用同一新编码；Domain 继续核对正文原字节，不能只改 producer。ASCII 转义、浮点字符串策略或 schema 表示变化导致不同身份时，更新所属版本、全部调用方及独立预期。不能用新实现输出生成 golden，也不能为已有正式工件覆盖相同身份。

Funding 完整提供方记录的来源身份以本节新 encode 的字节相等为等价条件，不承诺把数学相等的不同表示归一。固定 Serde 对 `1`、`1.0`、`1e0`、`1e+0`、`-0`、`0`、`-0.0` 和大整数的具体输出及等价分组必须列入身份子任务的独立对照表；旧 Python 将部分表示合并的规则不隐式沿用。事实身份采用领域语义及明确的 normalizer 版本，原始字节证据、来源记录表示和经济事实三者不混为一个身份。

既有开发数据只按 AGENTS §4.2 核实归属后成套重建；本次设计任务不操作数据。新代码不保留旧 reader、别名、fallback。所有身份变化的精确记录形状、版本字段和独立向量需在对应实施子任务中先形成可审查的契约差异，确认后再修改受影响行为。

## 8. 工程唯一 JSON 接口的迁移范围

在 Domain、Event、Calculation、Strategy、Market Data/Construction、Order、Risk、Position、Account、StrategyLedger、Fee、Margin、Settlement、Broker、Virtual Broker、Execution、Runtime、Research Statistics、Wasm Host、Observability 中核对现有 JSON 入口的实际调用链。按契约归属和消费者决定保留、类型化或清退。仅由测试调用且缺少正式用途的文本入口纳入清退评估。

正式对外的 JSON 契约需要结构校验时，按第 4 节选择确定版本的 Schema。内部执行及恢复采用所属模块的类型与校验，清理只为内部传值或校验而产生的序列化和反序列化。必须读写 JSON 字节的入口统一使用公共库。JSONL 按单行处理，保留已有字段、隐私、丢失与关闭语义。单测、功能测试与 benchmark 的用法单独登记。

统一入口的制度落地需核对直接 Cargo 依赖、重导出、原始读取和编解码位置，不新增脚本或擅自修改质量门禁。本任务不修改暂停的前端；跨语言一致性列为恢复工程时的独立工作。

## 9. WASM 清退的必需设计

若插件与宿主正式交换 JSON Manifest、配置或 Probe 数据，按该边界的实际字段确定 JSON 读写与结构校验。Manifest 中正式向对端暴露的声明可复用相应 Schema。WIT 类型按 WIT 契约传递，宿主内部配置、运行态和诊断由对应类型与领域规则校验。证券关联复用 Domain。统一 PluginKind，增加 DataSource/Broker；未实际装配的 AgentProvider 不预留。现有算子、策略的元数据按各自语义保留，不强塞为数据源配置。

旧 source 公开端口按以下责任迁移，不能只处理注册类型：

| 当前端口／记录 | 新公开归属或替代方式 |
|---|---|
| Budget、Clock、Trust | `wasm-host` 宿主能力配置/端口；不作为跨 WIT 的 Rust trait；通用错误不混入行情 Gap |
| MarketIdentity、HistoryRequest、HistoricalDayRequest/Observation/Result、Quote、IngressTiming | `wasm-host::source` 宿主侧请求/观察视图，内部复用 Domain 值；对应 WIT 传输类型显式转换 |
| Recorder | `wasm-host::source` 的宿主记录端口，实际 append/fsync 由装配方拥有，客体不能直接签发成功回执 |
| HistoricalDays、Resource、Stream、TemporaryStream | `wasm-host::source` 的 WASM 句柄/适配方法及 WIT 导出；保留历史、正式流、临时流和取消语义，无原生插件工厂 |
| Factory、create/create_with_credentials | 由 WasmPluginManager 的数据源装载/实例创建入口替代；凭据使用受控宿主句柄，不把明文借用列表传给 guest |
| SourceError、HistoryInputPolicy、StreamEvent | 宿主 source 领域表示及明确 WIT 错误/状态映射；保留 unavailable、gap、conflict、stopped 等含义 |
| OnlyConstructionCapability 重导出 | 直接复用 market-data-construction 公共类型，在 WIT 边界转换，不复制能力定义 |

此表给出公开职责归属；具体方法/句柄签名由计划任务 6 先设计并审查。原有静态调用消费者在该映射闭合前不删除。

装载核对装配方给出的冻结期望摘要、实际 WASM 字节、真实 WIT 签名与规范声明。禁止 I/O 的阶段覆盖 component start、实例化、初始化、metadata 和 validate-config。声明声称的能力不等于相应行为已认证；ReadyCertificate 继续只证明其原算子行为。

纯计算 world 保持零外部导入。I/O world 仅授予明确白名单的宿主端口，覆盖地址、请求类别、时钟输入、凭据作用域、响应预算和取消；不全局启用 WASI。具体网络和持久化驱动由装配方注入，市场/Provider 特有的业务逻辑仍在 WASM 插件。新增宿主错误映射保持 Unavailable 与 Invalid 的区别。

迁移数据源必须保持：原始响应、时间和请求关联；冻结日历与复权证据；正式与临时流的边界；Recorder 成功需真实持久化，客体不能伪造回执。流采用受控句柄、背压和取消，不在同步业务端口里偷偷 block_on 任意异步网络。若现有公开端口不能承载所需驱动，先提交该端口的具体差异设计，不复制 Runtime 主循环。

迁移券商必须复用原 RuntimeReader 当前资格及 Broker 已持久化派发观察，不能仅凭公开可构造的 ReadyIntent。签名/发送前，实际请求字节须由独立于执行客体、经核验的服务商请求核验端口解析为规范语义，宿主逐项比对原命令。缺少该证明时不签名、不发送；不能靠 URL/金额/句柄自证。服务商核验实现本身也以明确工件承载，不能将 Provider 分支搬进宿主。

已发送操作遇到 trap、超时或卸载时保持 UNKNOWN，禁止盲重发。pending 的原命令、派发、观察与恢复状态由现有 Broker/Runtime journal 持久化；取消、只读观察和对账权限与新单权限分开。卸载停止新操作并保存恢复关联；原拥有者能以同一冻结工件恢复观察，未决关系不随 Store 消失。

两个市场插件须逐项覆盖：A 股 ReferenceAuthority、PolicyCompiler、FeePack；Crypto Reference、规则编译、静态限价、费率目录和保证金政策。现有 validate-order WIT 不是全部覆盖证据。数据源、券商也先提交“现有公开功能 → WIT → 宿主适配 → 独立预期”映射，缺项时不能删除原消费者。

## 10. 验收与停止条件

| 要求 | 必需证据 |
|---|---|
| JSON 严格入口 | 普通/转义重复键、嵌套冲突、内部标记键、大整数、深度/节点/输出边界模块单测 |
| 标准 schema | 方言、元 schema、引用缺失、ID 冲突、format、default 不补值、标准 integer 与词法约束分离 |
| 身份切换 | 独立预期；producer/reader 一致；同身份异文拒绝；mark/rate 证据关联及原始字节身份分开 |
| WASM 接口 | 启动阶段 I/O 拒绝、实际签名匹配、预算失败隔离、缺能力拒绝、恢复与卸载场景 |
| 交易边界 | 伪造 ReadyIntent、真实请求换标的/账户/数量、发送后未知、失去凭据/证据可读性均不误报成功 |
| 清退 | 全部有效消费者、Cargo 接线、示例、README 和活动文档同步，旧包与兼容分支均不存在 |

沿用 `tests/` 的功能测试归属，不为进入单测入口移动或改分类。新增真实库内模块单测放 `src/tests/`。独立审查必须核对正式事实、输入状态和错误关联。

当前测试执行授权限于在宿主机原生运行 `python3 scripts/unit_tests.py`。缺少 `plugs/` 构建与功能、WIT 客体工件或产品链路证据时，全插件 WASM 迁移保持待验收。实际需要而尚未授权的证据应明确报告并等待对应范围授权。

出现 Constitution 冲突、依赖精度无法证明、业务身份差异未确认、I/O/恢复契约缺失、不可逆外部操作关联不足时停止受影响实施。相同问题三次尝试未解决时按 AGENTS 停止，不更名或更换执行者重置次数。无关旧问题不扩入本任务。

## 11. 分阶段交付

1. 完成架构决定、依赖准入、JSON 公共接口及 schema/身份差异确认。
2. 建立标准校验底座，迁移普通解析和首批因子/插件声明。
3. 迁移当前身份、持久化文档及其有效独立断言，删除 metadata-json。
4. 完成其他 Rust JSON 使用面的入口迁移，形成工程统一入口。
5. 定稿全插件 WIT、I/O、市场能力和恢复契约，迁移具体插件。
6. 在实际消费者与证据齐备后删除 integration-contract，完成独立审查与本地提交。

各阶段分别报告真实覆盖范围；前一阶段完成不代表后一阶段验收。执行顺序和任务文件见[实施计划](../plans/2026-12-02-json-contracts-and-wasm-retirement.md)。
