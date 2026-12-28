# Tushare 数据源

## 目的与职责

Tushare Source 为上海、深圳和北京交易所提供证券清单、交易日历及股票和 ETF 的交易日日线。股票使用 `daily`，ETF 使用 `fund_daily`。复权股票行情还读取 `adj_factor`。日线从交易日首个 Session 开始，至最后一个 Session 收盘。输出包括原件的持久化回执，产品正式行情的发布与覆盖确认由装配方负责。

宿主也可以离线重读已获授权留存的申万 2021 一级行业原件，供沪深 A 股的单标的 Callback Backtest 归因使用。

沪深300归因接入读取经独立确认的期初权重和逐券同期总收益。以沪深两市相邻的共同日终为单期区间，为现有静态篮子归因提供已冻结的构成与收益。

## 边界与依赖

宿主冻结工件摘要、场所、HTTPS 路由、账户凭证版本、资源和时间预算。服务商凭据仅交给绑定该路由的运输驱动。生产使用 `https://api.tushare.pro`，使用调用方指定的 TLS 信任根。响应含凭据回显、重定向、超时或超限时，驱动拒绝交付。服务商表格按严格 JSON 解码，校验状态、字段和行宽；金额与复权使用精确十进制和有理数运算。[宿主运输](src/wasm.rs) · [原件解码](src/protocol.rs) · [表格 Schema](../../contracts/json/plugin/tushare-table.schema.json)

Domain 负责币种、量价精度、时区、日期和 Session 模板。CN A 股市场插件拥有历史规则 Reference；映射历史 ST、停牌、前收盘与有效区间时，调用方须提供已关联的历史证据与版本。[历史字段映射](src/mapping.rs)

行业归属和生效规则由发布方提供。授权装配方负责核验并保留独立原回执、完整性和取得凭证，也负责绑定权威证券规格和市场日历。行业投影使用 Backtest Analysis 的公开只读接口，行业总收益、基准或现金收益仍由各自的正式来源提供。[行业归档](src/industry_archive.rs) · [归因读取器](src/industry_attribution.rs)

## 公开接口

- `wasm::install` 根据类型化 WIT 配置、执行组件、查询及日线核验器和各自批准的摘要，为 XSHG、XSHE 或 XBSE 装配会话。Probe 支持按场所选默认证券，分别报告认证、连通和历史数据结果。成功包络中违反表格 Schema 的响应在 native 运输拒绝，Probe 报告 `TUSHARE_REQUEST_FAILED`。[组件装配](src/wasm.rs)
- `HistoricalSecurities` 按范围请求证券。股票清单使用 `stock_basic(exchange, list_status=L)`。场内基金候选使用 `fund_basic(market=E)`，完整保留跨交易所的原始响应，按场所筛选 SH、SZ 或 BJ 行。基金候选可包含 ETF、LOF；ETF 日线的类别由调用方冻结的证券规格确定。[证券与日历查询](src/lookup_wire.rs)
- `HistoricalCalendar` 接受版本化模板和首尾均包含的日期区间。交易日来自 `trade_cal` 的逐日结果，Session、时区和特殊交易日规则来自模板。北交所使用 SSE 的开闭市日期，输出保留 XBSE 和调用方的 Session。日期缺失、重复行开闭冲突或特殊会话与开闭市不一致都会失败。[日历转换](src/calendar_wire.rs) · [交易日校验](src/daily.rs)
- `DailyArchive::load` 接受冻结会话、日线请求、批次身份 `(数据版本, 批次标识)`、调用方保存的原确认、运输驱动和时钟。请求明确指定标的、资产类型、CNY 币种、价格与数量精度、UTC 半开区间、Session 模板和复权语义。返回已核验的日线和原始证据绑定。[日线归档](src/wasm/evidence.rs) · [日线投影](src/day_wire.rs)
- `verify_industry_archive` 按绑定的捕获身份和不可变修订核对三份原件。它读取 `index_classify(SW2021, L1)` 及同一证券的 `index_member_all(is_new=Y)`、`index_member_all(is_new=N)`。调用方独立提供 `IndustryReceiptReader` 和原件读取端 `IndustryOriginalReader`。原回执须证明三个精确请求的完整覆盖和共同修订。返回已关联类别、生命周期、取得时间和回执身份的记录。[原件解析](src/industry.rs) · [归档接口](src/industry_archive.rs)
- `IndustryAttributionReader` 接受 Runtime 已验证的归因窗口、同一冻结日历、报告截止和授权装配方选择的行业归档。用 `pin()` 冻结来源，再把读取器和选择交给 `analyze_backtest_attribution`。可通过 `with_other_sources` 接入其他正式来源。截止沿用 Backtest Analysis 的契约，装配方须为与期末同纳秒的独立截止事件核验相位见证。[读取与投影](src/industry_attribution.rs)
- `Csi300Window::new` 按 Runtime 保留的市场输入身份核对两端完整 Bar、两市场冻结日历及报告截止。`BenchmarkWeightReader` 和 `AssetReturnArchiveReader` 接受该窗口及独立确认、原件读取端口。将各自的 `pin()` 与读取器注入 `analyze_backtest_attribution`。官方全收益点位由 Backtest Analysis 的独立 `compare_published_index` 入口对照。 [共同收盘校验](src/attribution_window.rs) · [权重归档](src/benchmark_weights.rs) · [逐券收益归档](src/asset_return_archive.rs) · [官方点位对照](../../crates/backtest-analysis/src/published_index.rs)

## 状态与生命周期

证券和日历查询由独立组件按冻结端点与请求核对原响应，正式观察端口保存并读回后，宿主交付结果和回执。重新打开归档时，须提供原查询和原回执。[查询观察归档](src/wasm/lookup_archive.rs)

日线采用三种读取策略。优先缓存有原确认时先重放，缺失时采集。仅缓存要求原确认，未命中直接失败。强制刷新重新采集，原批次文件不可覆盖，保存新采集需要新的批次标识。原件损坏、身份错配或重放失败直接返回错误。整批采集共享请求数、字节数及绝对截止时间；执行组件和独立核验器对同批原件重放一致后，归档才原子发布。应用需持久保存原确认才能跨重启复用。

股票前复权要求显式的交易日锚和当天的确切因子，后复权直接使用当日因子。ETF 仅支持原始价格。复权价格按两位小数半偶舍入；价格和数量还须满足请求声明的精度。成交量由手乘 100 转为份或股，成交额由千元乘 1000 转为元。相同重复行去重，冲突行拒绝，结果按日期排序。开市区间的空响应不能作为完整行情交付。

行业读取在每次重放时重新校验所固定的原件。证券归属取成员有效区间与该分类版本有效区间的交集，期初须同时证明该版本及成员已发布。取齐时点由独立原回执证明，晚到或缺少取得时点的记录在期初归因中保留遗漏原因。同一纳秒需要关联对应 Runtime 切点的相位见证。日期按独立保留的发布方规则解释，冻结日历须覆盖归档中的生效与失效日期。缺页、超出提供方可证明的响应范围或缺少覆盖凭证时返回缺证。错证券、错请求、错修订及原件摘要错配拒绝读取。[Tushare 分类](https://tushare.pro/document/2?doc_id=181) · [Tushare 成分](https://tushare.pro/document/2?doc_id=335)

沪深300权重需要独立证明期初的发布、估值、生效、完整取得及 300 个唯一成分的正式精度和零现金口径。收益使用冻结的 RAW 两端收盘和有证的完整公司事项，首期计算已证无公司行动和普通税前现金分红再投资。记录已知不支持的逐券事项及原因，保留其他已证事实，原版本缺证时返回对应状态。重放固定修订及截止时重新核对原件、回执与内容摘要。 [权重来源](https://tushare.pro/document/2?doc_id=96) · [分红送股](https://tushare.pro/document/2?doc_id=103)

## 使用与验证

使用固定 Rust 工具链以 `wasm32-unknown-unknown` 构建三个客体，再用固定版本的组件编码器生成安装工件。[执行组件](component/Cargo.toml) · [查询核验器](lookup-verifier/Cargo.toml) · [日线核验器](daily-verifier/Cargo.toml)

工件专项通过本机受控 HTTPS 检查 Probe、表格拒绝、原件核验、取消、超时、归档重开与错绑定。显式真实 Tushare 测试使用相同组件入口，只有获得专项授权并提供专用 token 和信任根后才能运行。[组件专项](tests/wasm_artifacts.rs)

### F1 验证限制

通过[插件测试入口](../../docs/plugin_testing.md)运行 `python3 scripts/plug_tests.py --package onlyalpha-data-source-tushare --lib`。其中 F1 单测使用合成 Tushare 响应、独立模拟回执和受控回测验证归因行为。用例覆盖原件解析、确定性重放、期初缺证处理和公开归因入口。数值用例单独注入合成总收益并按期初权重手算行业贡献。[公开回测归因入口用例](src/tests/industry_attribution_tests.rs)

本批真实数据验收待证。申万 2021 版公开文档可核对体系发行和行业代码，AKShare 提供当前下载的历史分类数据，公开 Equal_Industry 文件列出了归属区间。本次未找到同时具备可留存授权、逐条发布与生效证明及当时实际取得的独立同批回执的固定数据。正式验收需要获授权保留的原件及上述凭证，并沿同一回测归因入口重放。[申万 2021 版说明](https://wxweb.swsresearch.com/swsreport/2021_08/328340.pdf#page=1) · [AKShare 历史分类读取](https://github.com/akfamily/akshare/blob/main/akshare/stock/research/stock_industry_sw.py) · [Equal_Industry 公开目录](https://huggingface.co/buckets/q1232990/Quant_DataLake-bucket?direction=desc)

### F2 验证限制

仓库单测使用合成的 300 券权重、RAW 行情、公司事项和官方点位及独立模拟回执，经真实 Callback 回放和分析库公开入口验证构成守恒、普通分红、已知缺证、跨切点相位及重读。两个收益按各自的来源和口径核对。真实验收仍需经授权留存的期初完整权重、逐券原始行情与事项、官方日终点位及独立发布和取得凭证。公开名单、点位回查和发行人公告可对照字段与算术。 [合成公开入口用例](src/tests/csi300_attribution.rs)

服务商协议与单位见 [HTTP 协议](https://tushare.pro/document/1?doc_id=130)、[日线单位](https://tushare.pro/document/2?doc_id=27)、[交易日历](https://tushare.pro/document/2?doc_id=26)及[动态复权](https://tushare.pro/document/2?doc_id=146)。
