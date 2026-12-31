# onlyalpha-domain：规范领域值

## 目的与职责

提供金融数值、身份、时间、行情、标的、日历、账户及执行相关的规范值与记录表示，是其他库共用的基础语义。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不依赖 Runtime、数据库、网络或具体服务商，不拥有运行权限或外部交易事实。市场规则在这里表达通用值，具体政策由插件提供。

直接依赖 [onlyalpha-json](../json/README.md)。复用严格读取、规范记录编码和字节计量。分页正文使用 `flate2` 的纯 Rust 后端和 `base64`，摘要始终基于未压缩原文。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`EconomicPages`](src/execution_history/pages.rs) 按输入顺序封装 128 行一页的规范记录。`sealed_pages` 供写入方借用已封的完整页做增量计量，`finish_with_reference` 同时移交原件和按给定来源构造的目录。`economic_page_rows` 要求调用方给出预期总行数并消费到末行，逐页核对起点、行数、编码和原文摘要。`page_reference` 从已验证的行重建引用。[`decode_page_body`](src/execution_history/codec.rs) 按调用方给定的单页上限解码，长度不符、流不完整或附带尾随数据均报错。

[`economic_page_range`](src/execution_history/pages.rs) 按全局半开区间解码覆盖页，校验整页后只返回区间内的行。越界或反向区间报错，空区间不读页。区间外的页仍需独立核对。生成期间 `EconomicPages::get` 按从零开始的全局行号取回已封页或待封页中的独立原件，未写入的行报错。`verified_page_reference` 核验全部页面并按给定来源生成目录，全量来源身份由调用方另行验证。

[交易日历](src/calendar.rs)用市场的 [IANA 时区](src/resources/tzdata/README.md)、交易时段锚点、交易日偏移和有效日历确定交易日。跨午夜时段的交易日不能直接取 UTC 日期或本地自然日。日线按所属市场的交易时段划分，不默认在 UTC 零点切分。

[`ReceiptIndex::page_views`](src/execution_history.rs) 按键序返回每页的只读成员和派生值 `C`。未变化的页可共享派生值，写入和拆页会重新初始化变动页。`CommandJournal::checkpoint_fingerprint` 借用全部原始命令，按组件指定的版本、配置和状态计算完整四字段检查点的 SHA-256，不授予恢复权限。

[`execution_history::stream_digest`](src/execution_history.rs) 向调用方提供按顺序写入的字节流，成功后返回完整原文的 SHA-256 小写十六进制摘要。调用方负责字段顺序、分隔符与原件校验，写入回调返回错误时不交付摘要。

`execution_history::CommandJournal` 让组件按外部已核实的配置选择连续记录或分段历史。两种存储均按局部顺序遍历，写入失败时原记录保持可读。

[`execution_history::ReceiptIndex<K, V = String>`](src/execution_history.rs) 供 Account 和 Position 在重放原命令时重建回执摘要和完整成交关系的索引。`get` 按完整键精确查询，`iter` 按键有序遍历。`bind` 对同键同值保持幂等，遇到冲突返回 `HistoryError::InvalidRecord` 并保留原绑定。候选共享不可变绑定，写入只替换涉及的页。键和值均为字符串时，`record` 导出完整对象。页布局不进入检查点或身份计算。

[`TradeRelationMatch::verify`](src/execution_history.rs) 核对两份字符串键和完整 JSON 成交关系。只在两边仍为上次逐项匹配的同一对不可变页时复用比较结果。页边界不一致时按键序完整比较，缺项、多项或值不同均返回 `false`。此对象只随候选保留，不能作为恢复凭据。

[`execution_history::ExecutionHistory`](src/execution_history.rs) 保存有限执行中单个组件经核验的有序记录。`new` 绑定所属组件及含作用域的原配置，`try_push` 先检查序号、版本、编码和累计字节。`get` 与 `iter` 查回原件，`segments` 导出按原顺序连接的段供所有者重放核对。第 1 版在 64 条或 1 MiB 原件处切段，超出段目标的合法单件独占一段。`record_digest` 按原紧凑编码增量计算摘要，`record_object_digest` 按有序字段借用原值计算对象摘要，`stream_digest` 对写入的有序字节求摘要并原样传回写入错误，`digest_hex` 将已有摘要的每个字节展开成两位小写十六进制并保留前导零，`checkpoint_limits` 只接收实际已持有的原件长度。封存段只读共享，切段不释放业务责任。`HistoryError` 区分顺序或计量溢出、记录错误和分配失败。组件仍负责核对单件、外部因果、最终封套及恢复时的累计解码预算。

`OnlyStaticLimitRules::read_compiled_policy` 从同一市场编译正文提取限价规则、经济参数、编译时点和 UTC 日历属性。正文采用紧凑 UTF-8、包含整数 `compiled_policy_version: 2`，并通过原字节 SHA-256 校验。共用入口限制正文为 1 MiB，规则编译者可复用 `market_rules` 的版本和编解码预算常量。`normalize_economics` 对实际配置的同一投影做规范化比较。投影覆盖标的、产品身份、合约类型、账户模式、结算币、乘数、完整保证金曲线和 Funding schedule，保留原 schedule 语义版本。

[`market_rules::OnlyStaticLimitRules`](src/market_rules.rs) 从市场编译生产者的原正文及原策略指纹推导完整静态约束，保留公共与账户覆盖交集、编译时点和完整内容身份，针对实际价格、数量与经济时点验证。[`market_source::OnlyMarketSourceCut`](src/market_source.rs) 读取运行配置绑定摘要的冻结原始切片，校验有界原文、规范事实和唯一身份。`read_record` 由已经持有记录的调用方使用，仍须提供实际来源绑定的摘要。`contains_same_row` 核对两条不同事实的完整内容及其在冻结切片中的原行归属。编译规则的 `read_compiled_policy` 从同一份原始正文提取限价规则、经济条款和日历属性。

[`OnlyMarketSourceCut::read_replay_record`](src/market_source.rs) 接收已解码的回测来源数组和独立固定的全量摘要。每 1,440 行检查 32 MiB 字节预算，按整份规范编码核对原始摘要，跨页核对事实身份和资金费配对。原始字节和单件读者继续使用 `read` 与 `read_record`。

[`OnlyMarketSourceCut::read_minute_pages`](src/market_source.rs) 用于已冻结的分钟模型。输入为 `EconomicPages`、展开后的全量摘要、资金费报告窗口及调用方的逐行作用域检查。按 MARK、INDEX、资金费原始配对顺序核对身份、时间、原文及跨页唯一性。单行检查不能证明全窗有效。普通参考价只留身份与正文摘要，`minute_reference_count` 返回已核实的两路普通行总数。读取时从原页按序取回正文并用 `contains` 核对。分钟切片的 `fact` 只返回常驻的资金费及同源结算 MARK，普通行不适用全量 `reference_observations`。其他切片沿用原有完整查询。

[`funding::FundingTiming`](src/funding.rs) 表达受控回放的名义结算槽、精确毫秒、仓位截点、原始纳秒观察时刻和规则版本。切片核对同一原行中的 MARK、费率及向未来投影的微秒时刻。`nominal_funding_slot` 核对冻结日程及版本，`FundingCutoff` 用完整原成交摘要判定截点同毫秒的先后。正式历史使用仍需要相应的交易所证据。

[`funding::FundingReplay`](src/funding.rs) 读取独立冻结的报告样本半开区间和连续的日程生效分段。日程覆盖报告区间，并可为已留存的相邻结算提供规则。空日程表示暂停。[`OnlyMarketSourceCut::funding_observations`](src/market_source.rs) 对截至指定纳秒可见的每个原对先证成名义槽，核对适用周期、UTC 锚点和语义版本。同一来源、标的及精确结算时点只可映射到一槽。通过后按报告区间筛选，按观察纳秒和冻结行序排列。经济等价比较保留精确时间、截点及顺序、规则与数据版本和经济值。

[`OnlyMarketSourceCut::reference_observations`](src/market_source.rs) 供 Runtime 和 Execution 从同一类型的已校验原切片读取普通 MARK、INDEX。调用方提供冻结的标的、来源和数据版本。显式修订按经济槽核对初版、连续修订号、原行摘要和严格递增的可见时间，返回原正文、规范事实及初版关联。未修订的旧 MARK 继续按原来源次序处理，已有资金费配对仍按各自的结算证据区分。

numeric / value / base 提供精确数值和金融值；identifiers / enums / errors 定义身份与错误；time / ranges / calendar 处理时间和区间；instrument / catalog / venue / market 表达标的及行情；account / trading / market_rules / fee / execution 提供对应领域记录。公开路径见下方导出清单。

[`OnlyDecimal::as_big_decimal`](src/numeric.rs) 为计算借用保留原系数和小数位的数值。该数值无法区分正负零，原件身份和交换文本仍使用 `OnlyDecimal`。`OnlyDecimal::to_bounded_plain_string` 按调用方给出的精度和小数位上限生成规范十进制文本，去掉无意义的小数尾零，将负零表示为 `0`。超界时返回 `None`。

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
pub mod funding;
pub mod execution;
pub mod execution_history;
pub mod market_source;
pub mod strategy;
```

## 状态与生命周期

领域值通过构造和记录读取进行校验，无数据库或进程生命周期。src/resources/tzdata/2026.3 内嵌固定 TZif 字节、许可和 dataset.json，时区解释不依赖宿主机数据；版本升级与身份变化按正式契约处理。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --package onlyalpha-domain
python3 scripts/func_tests.py --package onlyalpha-domain
cargo doc -p onlyalpha-domain --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
