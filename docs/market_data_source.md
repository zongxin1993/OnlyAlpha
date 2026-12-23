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

## Tushare 封存日线

每份 Tushare 日线组件的来源配置绑定 XSHG、XSHE 或 XBSE 中的一个交易所。来源目录的 `historical_day_semantic` 声明 `CALENDAR_PERIOD / DAY / 1 / SESSION_START / LAST` 和价格调整方式。配置所选交易所决定 Probe V2 的默认证券。新采集和 Probe 分别要求有效的人工命令准入、来源权限以及与原发布版本绑定的凭据 Slot 和代次。来源授予 `ClosedHistory`。证券查询分已上市股票和基金候选两类，ETF 原始日线要求调用方冻结的 ETF 规格。

日期范围使用 UTC 的左闭右开区间，横切交易日须改选完整交易日。前复权还须选择实际基准交易日。价格和成交额以元计，成交量按冻结标的单位。插件将上游的手和千元转换到目标单位。实际开闭日由完整 `trade_cal` 证明，会话和特殊交易日由适用的冻结版本模板提供。独立日历查询使用上海日期闭区间，输出绑定请求场所、模板及版本。XBSE 查询取上游 SSE 开闭日，采用冻结的 XBSE 会话。

按原请求和原始页核对日历、标的、日线及复权输入，使用实际工件和冻结交易时段重放。价格调整须绑定实际使用的因子和基准。后续收盘不能给先前未闭合的输入补证。缺少日历、原页、修订、精确单位或匹配的工件时，不能把结果标为可复现。具体实现与验证范围见 [Tushare 数据源](../plugs/onlyalpha-data-source-tushare/README.md)。
