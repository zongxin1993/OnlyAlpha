# 行情来源、采集与读取

## 数据源组件的装配边界

Binance 和 Tushare 分别通过类型化安装参数装入执行工件及独立核验工件。调用方提供已确认摘要、版本化声明、冻结路由、权限与预算。宿主在同一安装下核对实际请求、原件及结果。受控测试使用显式 TLS 信任根和预解析地址，HTTP Host、WebSocket 订阅和 TLS 名称仍属于原始路由。[Binance 装配](../plugs/onlyalpha-data-source-binance/src/component_installation.rs) · [Tushare 装配](../plugs/onlyalpha-data-source-tushare/src/wasm.rs)

本地 operator 的 `market-source query-history` 从标准输入接收 `integration_id`、`integration_revision_fingerprint`、`instrument_id`、`minutes`、`start_ms` 和 `end_ms`。时间窗按 UTC 毫秒表示，包含起点、不含终点。部署在 `ONLYALPHA_SOURCE_INSTALLATIONS/<type_id>/installation.json` 的 `descriptor.history` 记录原发布配置 `source_configuration`、在线 `world`、类型化 `deployment` 与 `capture`。其中 `capture` 列出标的、原插件 selector、分钟网格、冻结原件核验配置、按角色选择的 `files`，以及依序绑定角色、路由、主机、端口、路径、原编码查询、状态码、接收纳秒的 `pages`。执行及两个核验工件分别按 `descriptor.artifacts.history/lookup/reference` 校验；部署的 `history_readers` 按主体与标的授予查询权限。[安装核验与原始页回读](../src/integration/history.rs)

显式查询先在现有 Market Data owner 登记 Acquisition Intent 和 Attempt，再进入已核验的标的查询及 History 会话。查询结果返回原采集、Market Data Revision、Seal、规范 Bar 与事实 ID。独立进程用 `market-source observe-history` 提交含原 `request` 和 `acquisition_id` 的 JSON，重验持久 HTTP 页回执、原件、目录与物理行。对已经封存的行情修订，`market-source read` 走目录和实际存储读端。[采集与封存](../src/market_source/acquisition.rs) · [录制行情读取](../src/market_source/recorded.rs)

Tushare 的采集请求和读回绑定由调用方保管。日线回放核对原批次绑定，使用冻结标的规格、会话模板、原始日线和复权因子重推结果。独立证券及日历查询保存原页和请求，宿主按原确认重放。应用层负责发布、查询授权、数据库及图表。[日线归档](../plugs/onlyalpha-data-source-tushare/src/wasm/evidence.rs) · [查询归档](../plugs/onlyalpha-data-source-tushare/src/wasm/lookup_archive.rs) · [能力和消费者](plugin-capabilities.md)

## 来源与采集身份

[数据源命令](../src/cli/market_source.rs)通过正式应用入口登记、发布、停用和观察来源。发布的接入修订、来源授权与凭据和市场数据的经济身份分别核验。同一服务商的生产环境与测试环境不能共享数据覆盖、修订或封存证明。超时和重连参数不能改变市场事实的含义。

- **来源**绑定服务商、场所、环境和来源标识。行情范围另含市场、标的、数据种类、版本、Bar 定义与窗口。具体协议由[数据源插件](plugin-capabilities.md)实现。
- **采集**绑定确切的来源修订、请求范围、原始输入及执行工件。采集意图须先于外部获取持久化。中断或缺失结果时保留原尝试和关联，核查原操作。读取失败不得隐式触发新采集。
- **读取**按原修订、授权、数据目录、封存证明和实际数据核对。已存在同名标的或相同价量不能替代所选修订。行情记录由[准备流水线](market_data_pipeline.md)按明确可见时点交付。
- **研究与回测**使用冻结输入。币安历史验收只接受[工程指南](../AGENTS.md)规定的官方来源和直接留存原件。行情展示、临时试算、订阅缓存与正式采集各有独立生命周期，见[工作台设计](architecture/web-workbench.md)。

[录制行情选区](../src/market_source/recorded.rs)按同一冻结目录的序号分页核对修订和覆盖清单的分段引用。每个物理段分别检查总行数及传输字节，读完一段后复用读取额度。跨段按收盘时刻还原完整网格，以区间起点之后的第一次收盘为第一根。仅保留请求范围内的行情对象，仍对整个版本核实事实 ID 唯一、时点连续、来源和分段证明。选区外的缺口或重复同样拒绝交付。目录与选中行情仍需满足相应读取方的工作区预算。

### 分段增量导入和跨修订读取

部署方为 `binance.spot.market_data` 和 `binance.usdm.contract.archive` 提供的 `installation.json` 最多 1 MiB，用于保留逐日配置和获准的历史安装摘要。其他来源仍为 64 KiB。清单超限时拒绝整份配置。每个历史日仍须命中对应授权，单份原件和组件的读取上限不变。

`market-source` 的标准输入沿用操作员入口的 1 MiB 帧上限，按原始字节计量，超出时拒绝整条命令。`market-source import` 与 `query-history` 可以提交 `segments` 数组。每项沿用单次请求字段，按 UTC 毫秒左闭右开，标的、周期和逻辑来源相同。归档各段分别带 `files`，查询各段分别绑定获准的官方请求和原始响应。整个时间轴在首次写入前检查。每段独立登记并提交，已封存的同一意图重开原修订并复核物理行。中途失败即停止，前面已经提交的段保留。结果未知时先查原采集，不能把整批当作已经回滚。

成功返回 `receipts` 和可供 `market-source read` 使用的 `source`。追加时可在 `segments` 同级传入已有的 `base`，值为上次返回的 `source`。首次和末次均复核前缀授权与封存目录，新段须从前缀终点开始。追加只返回新段回执和完整选择，读取及回测仍会复核每一段的完整原件。

单段使用 `RECORDED_REVISION`。跨修订使用 `RECORDED_RANGE`，顶层保留 `expected_type_id`、`source_id`、`environment`、`instrument_id`、`bar_semantic`、`start_ns` 和 `end_ns`。有序 `parts` 的每项包含 `integration_id`、`integration_revision_fingerprint`、`market_data_revision_fingerprint`、`start_ns`、`end_ns`。各段可以选取已封存窗口的子区间，必须精确衔接且覆盖总窗口。禁止缺口、重叠、重复修订、跨来源替换或重复事实。每段单独证明授权、原采集、修订、目录和实际数据。回放身份使用带 `ONLYALPHA_RECORDED_RANGE_V1` 域标识的有序选择摘要，不在行情目录新增合成修订。

永续成交柱、MARK、INDEX、资金费分别按完整 UTC 日授权和封存。部署方可在当前 `binance.usdm.contract.archive` 安装配置的 `recorded_usdm_installations` 数组中逐项列出历史 `publication.installation` 规范 JSON 的 SHA-256。未使用当前修订或安装配置的日子必须命中该清单。只读重开要求 Integration 仍启用、原发布可验证、四角色最新授权及封存有效、执行和核验工件与原声明完全相符。三份参考配置按原日选择，其余描述符必须一致。一次回放的三类参考序列须使用相同的 `data_version`，跨日也要一致。该清单不允许创建采集、封存新原件或扩大主体权限。

## Tushare 封存日线

每份 Tushare 日线组件的来源配置绑定 XSHG、XSHE 或 XBSE 中的一个交易所。来源目录的 `historical_day_semantic` 声明 `CALENDAR_PERIOD / DAY / 1 / SESSION_START / LAST` 和价格调整方式。配置所选交易所决定 Probe V2 的默认证券。新采集和 Probe 分别要求有效的人工命令准入、来源权限以及与原发布版本绑定的凭据 Slot 和代次。来源授予 `ClosedHistory`。证券查询分已上市股票和基金候选两类，ETF 原始日线要求调用方冻结的 ETF 规格。

日期范围使用 UTC 的左闭右开区间，横切交易日须改选完整交易日。前复权还须选择实际基准交易日。价格和成交额以元计，成交量按冻结标的单位。插件将上游的手和千元转换到目标单位。实际开闭日由完整 `trade_cal` 证明，会话和特殊交易日由适用的冻结版本模板提供。独立日历查询使用上海日期闭区间，输出绑定请求场所、模板及版本。XBSE 查询取上游 SSE 开闭日，采用冻结的 XBSE 会话。

按原请求和原始页核对日历、标的、日线及复权输入，使用实际工件和冻结交易时段重放。价格调整须绑定实际使用的因子和基准。后续收盘不能给先前未闭合的输入补证。缺少日历、原页、修订、精确单位或匹配的工件时，不能把结果标为可复现。具体实现与验证范围见 [Tushare 数据源](../plugs/onlyalpha-data-source-tushare/README.md)。
