# JSON 契约统一与旧集成库清退实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. 负责人已要求按计划推进；具体身份/I/O 契约差异仍先完成对应子任务确认。执行者不得把待取得证据写成已通过。

**Goal:** 建立基于标准 JSON Schema 的统一 Rust JSON 入口，清退旧元数据编码，并在全插件 WASM 消费者迁移后删除 integration-contract。

**Architecture:** contracts 持有结构契约；薄 onlyalpha-json 复用 Serde 和标准校验器；业务库拥有语义、事实和身份。wasm-host 统一装载与适配 WASM 插件，保留纯计算隔离与显式 I/O 能力边界。

**Tech Stack:** Rust 1.99.1、edition 2024、现有 Serde/serde_json、jsonschema =0.63.2（无默认 features，arbitrary-precision，宿主校验）、现有 Wasmtime/WIT；不新增脚本。

**Spec:** [JSON 契约统一与旧集成库清退设计](../specs/2026-12-02-json-contracts-and-wasm-retirement-design.md)。本文为分期实施计划；后期高风险 WIT/身份差异的具体设计交付是相应代码任务的硬前置条件。

## Global Constraints

- 不修改 Constitution；先批准替代 ADR 0152 对应承载规则的架构决定，再实施与现行规范不同的 I/O world。
- 开始每个实施阶段重新获取远端 master；在已有或获准的原生隔离 worktree 中工作，保留必需输入改动，不回写主检出。
- 开发、编译、测试在 Linux 原生运行。当前仅授权 `python3 scripts/unit_tests.py`；不跑功能测试、OpenAPI、Web 或跨平台复跑。
- Rust 库模块单测放 `src/tests/` 并保持业务挂载；原 `tests/` 不改分类，不为扩大单测覆盖把功能测试搬入源码。
- `crates/` 不依赖外层实现；后端/前端不实施；插件改造只在实际消费者迁移所需边界内进行。
- 固定现有工具链和依赖。引入 jsonschema 前必须完成精确版本、features、许可、传递依赖和精度评估确认。
- JSON Schema 使用 Draft 2020-12；引用仅在已装配内存目录解析。无默认补值、隐式强制转换和 latest 降级。
- 当前唯一契约：新旧实现不保留发行兼容别名/reader/fallback。删除以消费者迁移完成为条件，不能先删有效入口。
- 源码中的临时共存只为依赖顺序，不发布为可选择的两套运行后端；不通过数据重置掩盖新版本失败。
- 原始日志与独立审查报告留在任务上下文/获准系统，不在仓库新增验收 Authority。每项实现按证据和审查结束后本地提交，不推送。

## Review Focus

1. 转义后重复键、任意层嵌套及私有 Number/RawValue 标记不得被覆盖或改变类型（任务 2）。
2. 大整数边界、极端指数、schema integer 与原整数字面量约束不能经 binary64 混同（任务 1–3）。
3. 缺失 `$ref`、同 ID 异文及无效/不支持 format 不得偷偷获取资源或放宽检查（任务 2）。
4. 原始证据、语义正文和 fact identity 必须分别核对，编码切换不得产生同身份异文（任务 4）。
5. 授权后换实际交易请求、发送后 trap/卸载、失去凭据和证据读取失败必须保留拒绝或 UNKNOWN 的真实语义（任务 7–9）。

## 阶段与依赖

`任务 1 → 2 → 3 → 4 → 5` 为 JSON 清退路径；`任务 1 + 2 → 6 → 7 → 8 → 9` 为插件清退路径。任务 5 完成代表 Rust JSON 入口统一，不代表插件完成迁移；integration-contract 只在任务 9 删除。

## 任务 1：固定架构决定、依赖和差异范围

**Files:** 提案阶段仅修改 `docs/adr/` 中获分配编号的 ADR，以及本设计/计划；批准后更新 `AGENTS.md`、`docs/repository-product-architecture.md`、`docs/plugin-capabilities.md` 和 ADR 0152 的替代关系。不预先修改 Cargo。

**Interfaces:** 消费设计第 1–5、7、9 节；产出精确依赖方案和已确认的规范差异，供后续任务使用。

- [ ] 记录负责人对 onlyalpha-json 名称、标准校验器、唯一 Rust JSON 入口及全插件 WASM 目标的确认；架构 ADR 保持 proposed，直到实际批准。
- [ ] 比较 jsonschema 和 boon 的确切发行源码、许可、MSRV、WASM 目标支持、关闭外部解析方式、数值精度和传递依赖。提交一个精确版本与 features，不能依赖 latest/master 的说明推定固定发行能力。
- [ ] 依赖准入确认后，才允许任务 2 添加精确 Cargo 依赖。若功能缺失，不自行换库、升级 Serde/工具链或允许网络获取。
- [ ] 将每类当前 JSON 边界登记到所属 schema/记录和代码入口：15 个直接消费者，以及任务 5 的其余库。登记保留在设计或原生任务上下文，不新建验收 registry。
- [ ] 明确标准 integer 接受 1.0 但因子不接受的差异、普通解析不再全局转换 binary64，以及 Funding/Reference 格式和身份的版本切换。未确认时只推进与之无关的基础工作。

**Check:** 对照实际 Manifest、公开入口和正式规范人工核对；没有依赖引入或产品测试结论。此任务的文档交付可单独审查并本地提交。

## 任务 2：实现薄公共 JSON 库和标准校验目录

**Files:** 新建 `crates/json/Cargo.toml`、`README.md`、`src/lib.rs`、`src/parse.rs`、`src/schema.rs`、`src/encode.rs`、`src/error.rs`、`src/tests/{parse,schema,encode}.rs`；修改根 `Cargo.toml` 和 `Cargo.lock`。只建真实需要的目录。

**Interfaces:** 实现设计第 6 节的 JsonLimits、Document、SchemaResource、SchemaCatalog、parse/encode/validate/parse_and_validate；新增显式 SchemaLimits 控制资源数和总字节。重导出 Value/Map/Number/json!，不依赖业务库。

- [ ] 先写 `rejects_decoded_duplicate_keys_at_every_depth`：含普通同名、`a` 与 `\u0061`、数组内对象；均为 DuplicateKey。
- [ ] 写 `marker_objects_remain_objects_and_numbers_remain_exact`：私有标记键仍是对象；9007199254740993 和 9007199254740992 可区分；数值不变成字符串。
- [ ] 写 `limits_are_unavailable_and_output_is_atomic`：对显式小限额检查字节、节点、深度、数值文本、指数、输出；超限为 ResourceLimit，无半份结果。输入边界值成功，增加一单位后失败。
- [ ] 写 `schema_registry_is_closed_and_versioned`：装配内 `$ref` 成功；HTTP/file/未知引用、同 ID 异文、无效元 schema、错误方言与 format 拒绝，不发生外部 I/O。
- [ ] 写 `standard_validation_does_not_mutate_the_instance`：integer 对 1 和 1.0 均成功；default 不补值；required/enum/范围/对象扩展规则按指定 schema 生效。
- [ ] 用已准入标准库实现目录，使用 Serde 的维护解析能力与小型 Visitor 补项目严格规则；不复制旧 3-policy codec。数值及正则复杂度必须有明确边界，不承诺硬 deadline。
- [ ] 实现确定的排序、紧凑 UTF-8 和有界输出；用独立手写输入/预期证明普通数字与金融字符串不混同。
- [ ] 在 Linux 运行唯一单测入口，记录原日志和退出码；先失败后修复的证据只来自该入口，不另设命令。通过后做独立审查、本地提交。

## 任务 3：落地 schema 并迁移普通解析

**Files:** 新建实际消费的 `contracts/json/factor/{asset,group,request}.schema.json`、`contracts/json/plugin/{manifest,configuration,probe}.schema.json`；修改 `crates/calculation/src/factor_expr/{asset,group}.rs`、`composition/{mod,parameters}.rs` 及受影响 Manifest/README；修改下表中网络读取入口。

| 边界 | 具体文件 |
|---|---|
| Binance 公共响应 | `plugs/onlyalpha-data-source-binance/src/spot_rest.rs` |
| Binance 私有响应 | `plugs/onlyalpha-broker-binance/src/private_http.rs` |
| Tushare 表格响应 | `plugs/onlyalpha-data-source-tushare/src/http.rs` |
| 数据源配置 | 两个数据源的 `src/lib.rs`；Tushare `src/source.rs` |

**Interfaces:** 原始输入使用任务 2 的 Document；Calculation 保留原始参数词法检查；配置公共结构与插件专有组合分别检查。此任务不改变指纹生产路径。

- [ ] 逐个现有读回契约提取 required、字段类型、范围和扩展字段规则，不从一份成功 fixture 推导全部 schema。因子现有 JSON 示例及参数化变体都在映射范围。
- [ ] 新增真正的 schema 消费模块单测：单信号、多成员、未知参数、12/12.0/1e1/字符串 12、重复键、非法前视与账户输入。结构成功但业务拒绝的例子必须保留。
- [ ] 修改读取入口和错误映射，删除无用的先规范化再丢弃输出步骤。保护外部数字对象类型和未知字段策略；不得把 Unavailable 一概映射 Invalid。
- [ ] 外部响应 schema 按具体对象/数组形状建立，允许现行已接受的扩展字段；无闭合契约的 provider body 保留严格 JSON 与业务解码，不能编造 required 字段放行。
- [ ] 原生声明注册在任务 6 完成前仍由现有有效调用方使用；不在此任务先删 integration-contract 或伪装其已 WASM 化。
- [ ] Linux 运行唯一单测入口；原功能测试只调整必要调用，不执行、不改分类。对插件文件只能报告源码检查，不能据此声称已编译。

## 任务 4：迁移身份与持久化编码，删除 metadata-json

**Files:** `plugs/onlyalpha-market-crypto/src/{reference,market_policy}.rs`；Binance 数据源 `src/{reference_capture,reference_store,usdm_facts,spot_source}.rs`；Tushare `src/{daily,source}.rs`；`crates/domain/src/market_rules.rs` 的受影响复核接口；六个消费者的 Cargo.toml/README；旧库及根 Cargo 接线。

**Interfaces:** 设计第 7 节的新编码与版本规则；原始响应摘要继续独立于重编码摘要。每种新身份有明确 owner 和 producer/reader，不设新的通用 fingerprint。

- [ ] 先补齐本任务契约差异表：每个 identity 的输入字段、顺序、精确表示、域分隔符、normalizer/codec 版本、返回格式和所有核验者。Funding 采用设计提出的 v2 来源域；负责人确认后才修改相关身份行为。
- [ ] Funding 的实际 NUL 域分隔字节与 payload bytes 定义为 `b"onlyalpha.binance.funding-source.v2\0" + encode(full_record)`；标记与费率事实配对，fact_id 的 normalizer 版本输入同时更新。新增独立摘要向量涵盖 1.0、1e-7、负零、Unicode、额外字段与错误来源配对；另明确 1/1.0/1e0/1e+0、-0/0/-0.0 及大整数的字节输出和来源身份等价分组，不沿用 Python 的归一结果，不用待测函数算预期。
- [ ] Reference 内容、compiled_policy_json、policy_fingerprint 与 Domain 原始正文 SHA 同步修改。原语义/原始输入/发布文档三个摘要分别证明，不互相替代。
- [ ] 持久化文档使用紧凑 UTF-8，新 writer/reader、manifest、字节摘要同步；删除仅服务 ASCII/Python 历史格式的分支和向量。有价值的错误归属、精度与恢复断言移植到新入口。
- [ ] 核对 Tushare cache_key 由类型化记录形成。改编码但身份未变必须有独立等价证据；不能证明则按已确认版本变化处理。
- [ ] 替换原生静态实现标签时，不把它当作实际 WASM bytes 的身份证明。若对应 Factory 仍有有效消费者，其标签规则保留在所属边界直至任务 8 迁移完成，不保留 metadata-json 包依赖。
- [ ] 迁移 Integration 描述符剩余摘要调用到其所属的、单一新记录规则；同步全部常量和 reader，不能用旧 fingerprint 别名兜底。未具备确认过的规则时停止删除任务。
- [ ] 删除旧库三个编码策略、公共 fingerprint、无调用 integral 接口及仅维护这些接口的文件，清理 Cargo.lock/README/benchmark 接线。有效独立数值与失败断言保留原分类并适配。
- [ ] 搜索旧包与旧接口，逐条确认无有效消费者。Linux 单测、独立事实/恢复审查通过后本地提交；未运行的插件功能验证单列缺证。

## 任务 5：完成其余 Rust JSON 使用面的统一入口

**Files:** 下列库的 Cargo.toml、README 及当前实际使用 `serde_json` 的 `src/**/*.rs`：Domain、Event、Calculation、Strategy、Market Data、Market Data Construction、Order、Risk、Position、Account、StrategyLedger、Fee、Margin、Settlement、Broker、Broker Virtual、Execution、Runtime、Research Statistics、Wasm Host、Observability；Clock/Operators 的 `benches/workload.rs`。schema 原件按实际记录新增于 contracts/json。

**Interfaces:** 使用任务 2 的公共构造/读写；语义输入仍走原 Manager/apply/from_record/restore。无新业务抽象，无逐 schema 类。

- [ ] 在实施前用 `rg -l 'serde_json' crates/*/src --glob '*.rs'` 固定本批精确文件集合，排除只有模块测试的结果；按库的小批次审查和提交，不一次横扫改写。
- [ ] 先迁原始 from_str/from_slice/from_reader/to_string/to_vec，再迁 Value/Map/json! 导入。每个正式输入记录映射到所属 schema；不在每次字段访问重验。
- [ ] 保持既有摘要的输入字节；若业务记录编码发生变化，回到任务 4 的差异确认，不将本任务作为“纯导入调整”通过。
- [ ] Event、恢复记录和 JSONL 各选真实模块自测证明输入/输出和错误语义。日志仍不成为正式交易证据，失去诊断输出不改变业务结果。
- [ ] 核对直接依赖和真实编解码位置，业务层不绕开公共入口。不为此新增检查脚本或擅自修改 quality-policy/CI；制度性门禁变更另行授权。
- [ ] 每批 Linux 单测和影响范围审查后本地提交，最后核对全局记录边界清单。前端和 Python 不修改，不能宣称跨语言验收。

## 任务 6：定稿全插件 WIT 与宿主核验契约

**Files:** `contracts/wasm/` 的新版本接口、`contracts/json/plugin/`；`docs/plugin-capabilities.md` 的目标映射；`crates/wasm-host/src/{contract,manager,sandbox}.rs` 及新 `manifest.rs`、`configuration.rs`、`probe.rs`；实际签名文件按当前源码组织。

**Interfaces:** 产出明确的 PluginKind、manifest/schema ID、world/import/export 全签名及冻结执行绑定；不延续双 Registration/Projection。

- [ ] 先完成逐功能设计表：现有五个 plugs 工程的每个公开能力，对应输入/输出、WIT world、宿主业务端口、状态/错误、独立用例。A 股 Reference/Compiler/FeePack、Crypto compile/fee/margin 等不能遗漏。
- [ ] 对数据源历史/实时/临时/Probe、Broker 连接/查询/派发/观察/恢复分别定稿签名。若现有同步端口需调整，提交精确差异并确认，禁止偷偷 block_on 或复制交易循环。
- [ ] 按设计第 9 节的 source 归属表逐项确定 Budget/Clock/Trust/Recorder/HistoricalDays/Resource/Stream/Factory 及所有请求响应的新公开接口，保留真实消费者需要的能力，不将它们无判断地全放进 manifest。
- [ ] 调整 ArtifactBinding/CallbackExecutionBinding 的具体映射：保留真实类型的配置与摘要、实际 world、宿主执行版本和预算；不把权限或秘密写成插件身份。
- [ ] metadata/validate-config 及整个实例化阶段不得获得 I/O。实际元数据、WIT 与 manifest 一致后才能产生执行句柄。
- [ ] 完成 schema 与签名模块自测设计并通过独立审查；该任务的具体签名设计确认后才实施宿主改动，不以本文代替完整的每个 Provider 接口。

## 任务 7：实现受限 I/O、交易请求核验与恢复接线

**Files:** `crates/wasm-host/src/io.rs`、`source_plugin.rs`、`broker_plugin.rs`、沙箱/管理器相关代码；对应标准 WIT；Broker/Runtime 只改经证明必需的公开接线，保留事实状态机。

**Interfaces:** 消费任务 6 明确签名；产出受控 I/O 句柄、请求/响应记录端口、服务商请求核验端口和生命周期协议。驱动由装配方注入；不在库中装配 reqwest/数据库业务拓扑。

- [ ] 明确 capability 的签发、使用、撤销、重启失效及只读/取消恢复权限；实际 Ready/派发关系来自原 Broker/Runtime，不接受用户自报或单纯 ReadyIntent::new。
- [ ] 在签名/发送前取得独立 provider 请求核验结果，与原命令完整比较。先设计清楚该核验组件的信任与工件来源；不能把同一不可信 guest 的自报当证明，缺实现禁止交易 I/O。
- [ ] 模块单测覆盖实际字节换标的/方向/数量/账户/client ID、错误作用域、不可读取资格、不匹配工件。拒绝时没有签名/发送效果。
- [ ] 实现队列等待、网络、输出和取消预算；纯计算 world 仍拒任何外部导入。用明确端口事件证明取消，无 sleep 或真实网络测试。
- [ ] journal 拥有已派发 pending。发送后 trap/超时保持 UNKNOWN；卸载停新单但保留取消、观察和对账接续，恢复必须重新核对同一冻结工件与原操作。
- [ ] 缺证、损坏、取消、已确认与未知结果各有模块自测；所有恢复逻辑仍通过原有 owner。Linux 唯一单测与独立审查后本地提交。

## 任务 8：迁移具体 WASM 插件和实际调用方

**Files:** 五个 `plugs/onlyalpha-{market-cn-ashare,market-crypto,data-source-binance,data-source-tushare,broker-binance}` 工程的实际实现、Cargo 接线、README、现有有效测试与示例；wasm-host 对应适配。不得移动 Provider 逻辑到 crates/。

**Interfaces:** 只实现任务 6 的确定 WIT 与任务 7 的宿主能力。Rust 作者实现可复用 onlyalpha-json；其他语言遵循同一契约，不要求依赖 Rust 库。

- [ ] 依次迁市场纯计算、数据源历史、数据源流、券商查询，最后迁券商交易与恢复；每项使用已有独立数据/断言，范围闭合再删除原生入口。
- [ ] 更新确切 WASM 工件绑定和构建来源；原生配置标签不能冒充工件。编译目标、客体构建命令和原始工件证据必须在实际环境获准后执行。
- [ ] 保留行情/复权/证券单位、Source grant、费用/保证金和原订单 UNKNOWN 语义，不用统一承载为理由改经济行为。
- [ ] 当前单测入口不覆盖 plugs 客体构建及功能测试。遇到这些必需证据时报告具体范围并取得授权，禁止新增脚本、改测试分类或运行其他入口绕过。
- [ ] 缺工件/完整能力/恢复证据时，此阶段验收未完成，原有效实现不得提前删除；也不得发布长期可选择的 native fallback。

## 任务 9：删除 integration-contract 并收尾

**Files:** 删除 `crates/integration-contract/`；根 Cargo.toml/Cargo.lock；全部实际消费者 Cargo.toml/导入；`docs/repository-product-architecture.md`、`docs/plugin-capabilities.md`、受影响 ADR 的替代说明；相关 README 和公开示例。

**Interfaces:** 只使用已验证的 wasm-host/WIT 接口，不保留旧包重导出或原生函数工厂。

- [ ] 核对任务 6 的逐能力映射全部闭合，任务 8 的实际工件与有效调用方已迁移；缺一项不执行目录删除。
- [ ] 删除 Descriptor/Category/Registration/Factory 等旧接线、无人装配 AgentProvider 和无调用辅助函数；保留领域错误的正确归属和有效失败断言。
- [ ] 检查跨目录源码、外层实现依赖、工件硬编码及历史 fallback；检查全部公开示例与 README 五章，纯文档链接人工核对。
- [ ] 在 Linux 运行 `python3 scripts/unit_tests.py` 并保留原日志/退出码。只声明其实际验证范围；全插件证据不足时不得宣布总目标完成。
- [ ] 请求实现者之外的独立审查，修复并复验适用发现；本地提交。只有负责人明确要求推送时才推送并重新读取远端核实。

## 执行授权与证据边界

实施授权来自负责人当前任务及后续明确答复，本文不是执行证据。负责人已批准 Linux 原生执行及固定 jsonschema 版本/宿主校验边界；具体身份/WIT 设计任务仍需先完成并审查，其代码阶段等待对应设计决定。不得把 checkbox 或文档状态当作编译、测试、工件验证或完整迁移通过。
