# onlyalpha-json：严格 JSON 与标准结构校验

## 目的与职责

提供统一的原始 JSON 解析、普通编码与宿主侧 JSON Schema Draft 2020-12 校验。业务模块按自己的公开契约构造领域对象、核对身份、状态与权限；结构校验不授予操作资格。

## 边界与依赖

没有仓内业务依赖。使用固定版 Serde/serde_json 和 `jsonschema =0.65.0`（关闭默认 features，仅 arbitrary-precision）。`schema` 为宿主默认 feature；WASM 客体必须指定 `default-features = false`，仅复用解析、编码和 JSON 值，不在客体内编译标准校验器。

不提供 Python 数字拼写、浮点转字符串、秘密存储、网络检索或通用业务 fingerprint。金融十进制表示与每种身份的规范由所属模块负责。依赖和 feature 见 [Cargo.toml](Cargo.toml)。

## 公开接口

`record_fields` 按直接键数量限制拆读紧凑对象，校验外层规范编码和键顺序，返回借用的子项原文。调用方先限制总字节，再按子项各自的契约验证内容。外层拆读成功不能证明嵌套数据有效。`compact_matches` 将已校验值的紧凑编码逐段与给定字节比较，包含前缀和长度检查，不分配完整输出副本。

`parse_value` 复用严格解析，直接返回有界 JSON 值，适合调用方已保留原始响应的入口。`Document::raw_object_fields` 提供直接对象成员的 Serde 原始值借用，用于接入仍使用 `RawValue` 的已类型化接口。成员使用 Serde 禁止的原始值标记时，该借用返回 `Syntax`。普通文档可用 `Document::object_fields` 读取保留同名键的原始文本。只保留数字字面量的读取入口可以仅用数值文本字节限额约束指数，Schema 目录编译和实例校验须指定指数绝对值上限，以约束后续算术。

`parse_with_work_limit` 和 `parse_value_with_work_limit` 另设累计扫描预算，计入整份输入以及每个被访问节点的原字节数。长数组按原顺序逐个解码子项，保留完整返回值，避免同时保留所有元素的原文引用表。`raw_object_fields` 也可直接读取已有 `RawValue` 的对象成员，保留字面量并拒绝重复的直接键。整个输入的结构和重复键由严格解析入口校验。

入口为 [src/lib.rs](src/lib.rs)。`parse` 接收原始字节与 `JsonLimits`，返回不可变 `Document`。`raw()` 保留原文，`value()` 返回只读值，`object_fields()` 返回对象直接成员的原始字面量。重复键按解码后的名字比较，所有嵌套对象均检查。需要检查原始数字词法时，直接读取原文或成员字面量。

`encode` 接收 JSON 值和限制，递归排序对象键，保持数组顺序，输出紧凑 UTF-8。失败不返回部分文档；该表示不自动成为任何业务身份。

`check_encoding_limits` 检查同一套结构与输出限额，适合需要保留 Value 供后续组合的调用方。检查计算紧凑编码的实际字节数，无须保留输出缓冲。

`encode_without_root_member` 接收 JSON 对象，按相同规则编码并略过指定的顶层成员。各项编码限额只计算保留的内容，嵌套同名成员照常编码。

`compact_bytes`、`compact_text`、`compact_array` 和 `compact_without_root_member` 为已由所属模块校验的记录提供现有规范编码。身份摘要由调用方计算。`measure` 在显式字节预算内计量可序列化值，`compact_len` 计算已有记录的紧凑长度，两者均不保留输出缓冲。

`validate_record` 核对持久化记录的精确数字和容器深度，拒绝会在原记录读回规则中被重解释的标记对象。`encode_record` 在该校验和字节预算下生成编码。`write_record` 将同一 `Value` 按相同校验和字节预算直接写入 `std::io::Write`，成功时返回已写字节数。失败时可能已经写入部分内容，调用方须丢弃该前缀。`parse_record` 严格读取同类记录，原文比较和摘要由所属边界负责。一般 JSON 文档使用 `parse` 或 `parse_value`，其中对象成员保持普通数据语义。

[`parse_compact_record`](src/record.rs) 在给定字节上限内读取持久化原页，要求逐字节等于紧凑编码。含转义或 `$` 的原文沿用 `parse_record` 对保留键的检查。超限、重复键、非规范顺序、额外空白或其他不匹配均返回 `JsonError`。调用方仍负责核对页序、摘要和业务内容。

[`encode_record_at` 和 `encode_string_map_at`](src/encode.rs) 按片段在完整记录中的实际深度校验，根深度为 0，最多嵌套 127 层容器。前者接收 `Value`，后者逐项借用字符串键值对，要求键按原字符串严格升序且唯一。两者均拒绝保留标记作为对象首键，遵守 `JsonLimits` 的编码限制，返回与 `encode` 相同的紧凑字节和片段实际节点数。对象自身和每个值各计一个节点，键只计入成员数和编码字节。调用方负责累计所有片段与外层结构的用量，并核对整份记录的预算。

宿主 `SchemaCatalog::compile` 接收显式 `SchemaResource` 集合和 `SchemaLimits`，预编译固定目录。`validate` 只检查已有值的当前结构；`parse_and_validate` 先严格解析，再按调用方指定的精确 ID 校验。对象 schema 声明 Draft 2020-12；不自动下载缺失引用，不使用 latest，不填 default，不强制转换类型。已解析值的校验不能追溯此前被丢弃的重复键。

目录准入检查全部标准 schema 节点，包括未引用的 `$defs`，核对方言、强制词汇、format、归一后的 ID、锚点以及 `$ref` 和 `$dynamicRef` 的静态目标。目录保留内置元 schema 的 ID。`enum`、`const` 和 `default` 中的普通数据保持原义。资源数与总字节限制目录规模，`max_regex_bytes` 分别限制单个正则的编译大小和 DFA 缓存，`max_regex_backtracks` 限制单次匹配的回溯步骤。

`parse_and_validate` 按原始输入和数字字面量计算预算。严格解析、已有 Value 校验和编码均检查每个对象的成员数。直接校验已有 Value 时，输入字节预算按紧凑编码长度计算，包含对象键、转义和结构符号。

`JsonError` 区分语法、重复键、schema 错误/缺失/不符、资源限制与不可用。错误不输出原始输入值或秘密。资源限制由调用方显式提供，不能转成业务数据确定损坏。

## 状态与生命周期

Document 不可变；目录在成功构建后不可变并复用校验器，没有全局可变注册。schema 资源由正式 contracts 原件或宿主装配提供，库不读取运行目录。校验使用内存数据，但限制错误数量不等于硬执行时间保证；仅装配受控 schema，并在进入算术前限制数值文本和指数。

## 使用与验证

从公开入口选择 parse/encode 或宿主目录方法，显式提供边界限额；schema 通过后继续调用领域构造与业务检查。Rust 库模块单测在 [src/tests/strict_json.rs](src/tests/strict_json.rs)。

在仓库根目录分别运行本库单测和编码功能测试。

```sh
python3 scripts/unit_tests.py --package onlyalpha-json
python3 scripts/func_tests.py --package onlyalpha-json
```

该入口不证明 WASM 客体构建、所有插件功能或产品链路已通过。接口与 schema 的迁移边界见 [ADR 0155](../../docs/adr/0155-unified-json-schema-and-wasm-plugin-host.md)。
