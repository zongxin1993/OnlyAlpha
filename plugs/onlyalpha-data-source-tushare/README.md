# Tushare 数据源

## 目的与职责

Tushare Source 为上海、深圳和北京交易所提供证券清单、交易日历及股票和 ETF 的交易日日线。股票使用 `daily`，ETF 使用 `fund_daily`。复权股票行情还读取 `adj_factor`。日线从交易日首个 Session 开始，至最后一个 Session 收盘。输出包括原件的持久化回执，产品正式行情的发布与覆盖确认由装配方负责。

## 边界与依赖

宿主冻结工件摘要、场所、HTTPS 路由、账户凭证版本、资源和时间预算。服务商凭据仅交给绑定该路由的运输驱动。生产使用 `https://api.tushare.pro`，使用调用方指定的 TLS 信任根。响应含凭据回显、重定向、超时或超限时，驱动拒绝交付。服务商表格按严格 JSON 解码，校验状态、字段和行宽；金额与复权使用精确十进制和有理数运算。[宿主运输](src/wasm.rs) · [原件解码](src/protocol.rs) · [表格 Schema](../../contracts/json/plugin/tushare-table.schema.json)

Domain 负责币种、量价精度、时区、日期和 Session 模板。CN A 股市场插件拥有历史规则 Reference；映射历史 ST、停牌、前收盘与有效区间时，调用方须提供已关联的历史证据与版本。[历史字段映射](src/mapping.rs)

## 公开接口

- `daily_authoring` 提供配置声明。`wasm::install` 接受执行组件、证券与日历查询核验器、日线核验器及各自批准摘要，为 XSHG、XSHE 或 XBSE 装配会话。Probe 支持按场所选默认证券，分别报告认证、连通和历史数据检查结果。[配置声明](src/lib.rs) · [组件装配](src/wasm.rs)
- `HistoricalSecurities` 按范围请求证券。股票清单使用 `stock_basic(exchange, list_status=L)`。场内基金候选使用 `fund_basic(market=E)`，完整保留跨交易所的原始响应，按场所筛选 SH、SZ 或 BJ 行。基金候选可包含 ETF、LOF；ETF 日线的类别由调用方冻结的证券规格确定。[证券与日历查询](src/lookup_wire.rs)
- `HistoricalCalendar` 接受版本化模板和首尾均包含的日期区间。交易日来自 `trade_cal` 的逐日结果，Session、时区和特殊交易日规则来自模板。北交所使用 SSE 的开闭市日期，输出保留 XBSE 和调用方的 Session。日期缺失、重复行开闭冲突或特殊会话与开闭市不一致都会失败。[日历转换](src/calendar_wire.rs) · [交易日校验](src/daily.rs)
- `DailyArchive::load` 接受冻结会话、日线请求、数据版本、批次标识及调用方保存的原确认。请求明确指定标的、资产类型、CNY 币种、价格与数量精度、UTC 半开区间、Session 模板和复权语义。返回已核验的日线和原始证据绑定。[日线归档](src/wasm/evidence.rs) · [日线投影](src/day_wire.rs)

## 状态与生命周期

证券和日历查询由独立组件按冻结端点与请求核对原响应，正式观察端口保存并读回后，宿主交付结果和回执。重新打开归档时，须提供原查询和原回执。[查询观察归档](src/wasm/lookup_archive.rs)

日线采用三种读取策略。优先缓存有原确认时先重放，缺失时采集。仅缓存要求原确认，未命中直接失败。强制刷新重新采集，原批次文件不可覆盖，保存新采集需要新的批次标识。原件损坏、身份错配或重放失败直接返回错误。整批采集共享请求数、字节数及绝对截止时间；执行组件和独立核验器对同批原件重放一致后，归档才原子发布。应用需持久保存原确认才能跨重启复用。

股票前复权要求显式的交易日锚和当天的确切因子，后复权直接使用当日因子。ETF 仅支持原始价格。复权价格按两位小数半偶舍入；价格和数量还须满足请求声明的精度。成交量由手乘 100 转为份或股，成交额由千元乘 1000 转为元。相同重复行去重，冲突行拒绝，结果按日期排序。开市区间的空响应不能作为完整行情交付。

## 使用与验证

使用固定 Rust 工具链以 `wasm32-unknown-unknown` 构建三个客体，再用固定版本的组件编码器生成安装工件。[执行组件](component/Cargo.toml) · [查询核验器](lookup-verifier/Cargo.toml) · [日线核验器](daily-verifier/Cargo.toml)

工件专项通过本机受控 HTTPS 检查 Probe、原件核验、取消、超时、归档重开与错绑定。显式真实 Tushare 测试使用相同组件入口，只有获得专项授权并提供专用 token 和信任根后才能运行。[组件专项](tests/wasm_artifacts.rs) · [配置声明测试](tests/authoring.rs)

服务商协议与单位见 [HTTP 协议](https://tushare.pro/document/1?doc_id=130)、[日线单位](https://tushare.pro/document/2?doc_id=27)、[交易日历](https://tushare.pro/document/2?doc_id=26)及[动态复权](https://tushare.pro/document/2?doc_id=146)。
