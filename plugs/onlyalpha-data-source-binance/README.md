# Binance 数据源

## 目的与职责

负责 Binance 公开行情协议、响应边界、标的转换、原始成交序列及历史/实时行情。Spot 和 USD-M 是独立的产品协议，不能相互替代。行情原始响应及外部观察不授予交易、风控、账户或规则 Authority。

## 边界与依赖

复用 `onlyalpha-domain` 的 canonical Bar、TradeTick、MarketReferenceTick、ReferencePriceFact 和 FundingRateFact；正式数据源执行与核验采用 Source WIT 和 `onlyalpha-wasm-host`。HTTP/WebSocket/TLS 使用当前已安装的 reqwest、tokio、tokio-tungstenite、rustls；证据摘要使用 SHA-256，金融数值经十进制转换，不经过浮点数。

所有真实连接由 Host 提供不可变的显式 TLS roots；不读取环境凭据，不发现代理，不跟随重定向，不自动重试。每次历史操作共享绝对 deadline，响应和分页总字节有限。Product 拥有凭据、授权、实际 WAL、不可变版本、采集输入和正式发布。

Spot 规则捕获由公开 REST 与离线归一化消费同一组响应。USD-M 归一化消费交易所及 Funding 两份公开响应和调用方提供的两份账户/杠杆响应。Crypto 市场插件消费独立的规则资源，历史资源保留原始内容、权威身份及覆盖区间。

币安回测采用 Binance 官方接口原件、官方归档或 OnlyAlpha 直连 Binance 留存的原始报文。受控回放显式传入模拟时钟与规则。正式历史回放由已核验的规则有效区间、仓位截点和当时可见性证据约束。

## 公开接口

[现货 K 线规范化](src/spot_normalize.rs) 按原始十进制值保留历史成交量和成交额所需的精度，避免按当前委托步长舍入历史汇总值。价格、下单数量和过滤规则仍独立校验。

[组件装配入口](src/component_installation.rs) 接收执行、Lookup 核验、Reference 核验三个组件的字节和各自预期 SHA-256，以及冻结的安装配置与资源预算。执行会话使用安装时批准的路由；Lookup 核验器从请求及原始响应重建结果，Reference 核验器从捕获原件重建资源。

[文件记录器](src/observation_store.rs) 按 capture、执行工件和冻结操作保存正式观察。调用方重新打开同一目录后可凭原回执读取已确认位置；逐笔恢复可用 `with_trade_baseline` 绑定原采集及回执。临时 Chart 操作无需文件记录器。

公共 REST 响应通过 `onlyalpha-json` 严格读取，保留精确数字与普通对象的真实类型。端点代码继续核对行情字段与匹配关系，原始响应由证据入口接收。

USD-M 杠杆档按协议逐字段接纳 JSON number 或既有十进制字符串，保留原 bytes SHA，不经浮点数。晚到 Funding 保留经济边界和实际可见时间；组装验证由 Runtime 读取预先冻结 source cut，并从原 Broker Journal 证明成交及边界完整前缀。

- [Spot 执行组件](component/src/guest.rs) 提供标的目录、24×7 UTC 日历、滚动报价、历史及实时 Bar、临时行情和 Probe。原生周期为 1、3、5、15、30、60、120 和 240 分钟。
- [公共 HTTP 运输](src/spot_rest.rs) 依安装配置选择固定端点，校验证书、媒体类型、压缩前后字节预算和绝对期限。手动授权的公开行情专项可用 ping 和 server_time 校准请求窗口。
- [逐笔窗口与后缀](component/src/trade_pages.rs) 从 aggTrade 的 f 定位原始成交号，按半开时间窗交付原始成交，或按闭区间 ID 精确补全后缀。缺号与错号中止采集。
- [Spot 规则捕获](component/src/guest.rs) 在同一预算内获取 exchangeInfo 和 executionRules，保留实际请求参数和两份原文。支持 GLOBAL 标准、GCP、API1–API4 及 Spot Testnet。
- [`spot_archive::SpotMinuteArchive`](src/spot_archive.rs) 离线接受已解压的 BTCUSDT Spot 1m CSV 和可信清单中的内容 SHA-256、首行开盘毫秒值、总行数。读取限制为 16 MiB 和 44,640 行。校验整个原文件的摘要、无表头 12 列结构及完整分钟网格。`open` 校验原始毫秒，`open_microseconds` 校验原始微秒，窗口参数均用 Unix 毫秒。`bars` 接受 BTCUSDT Spot 标的和分钟对齐的开盘时间半开区间，返回规范 `OnlyBar` 及可供回测装配使用的来源 ID、原文件快照摘要、窗口绑定和数据版本。
- [`spot_reference`](src/spot_reference.rs) 将 Binance 原生订单类型拆为 Domain 类型及执行指令（例如 LIMIT_MAKER 对应 LIMIT 与 PostOnly），并校验 Spot 支持的 GTC、IOC、FOK。
- [`spot_facts`](src/spot_facts.rs) 提供 REST/WS 原始成交与场所参考价的纯转换，保留 raw trade ID、maker/aggressor、价格/数量精度；参考值为 null 时保留 unavailable 事实。拒绝错误标的、负序列、无效时间、非布尔 maker flag 与非参考价格事件。
- [Spot 逐笔与参考价订阅](component/src/facts.rs) 在冻结的 WSS 路由按标的订阅，保留原始帧、实际到达时间与回执。参考价格为 null 时保留无报价事实。无效输入及持久化失败终止该操作。
- [`reference_capture`](src/reference_capture.rs) 严格读取 Spot 两份或 USD-M 四份原始响应，按 v3 身份域绑定端点、请求范围、原字节 SHA 和相应来源。Spot HTTP 请求和捕获使用同一紧凑 UTF-8 symbols 参数。USD-M 公开源与账户源各自验证，杠杆档的小数直接按精确十进制读取。
- [`reference_store`](src/reference_store.rs) 在调用方提供的私有根中分别原子发布 Spot 捕获及语义资源。原响应按字节保存，清单与语义文件使用紧凑 UTF-8。publish_spot 的返回值包含首份清单 SHA，调用方独立保存后用于重读和再发布。调用方也可从首次捕获预先计算并保存清单 SHA，用于首写中断后的重试。已有语义资源须提供可信摘要，缺失资源只按该摘要绑定的原内容恢复。
- [USD-M 历史组件](component/src/history.rs) 提供 Contract、MARK、INDEX 的 1m 历史和 Funding 原页查询。MARK 使用 `symbol`，INDEX 使用 `pair`。[`usdm_reference_history`](src/usdm_reference_history.rs) 将目录绑定下的原始页逐分钟校验并生成收盘参考价，游标推进到显式窗口末端后才能完成。另提供 exchangeInfo/fundingInfo 公共规则输入。
- [`usdm_contract_history::replay_bars`](src/usdm_contract_history.rs) 从冻结原件读取一段连续的 USD-M 1 分钟合约 K 线。调用方提供独立固定的捕获摘要和规范线性永续标的。入口核对原文 SHA-256、端点、价格类型、标的、数据版本及开盘时间窗口，逐行校验完整时间网格并返回闭合 BAR。覆盖不完整或与捕获绑定不符时拒绝返回数据。
- [`usdm_archive::UsdmMinuteArchive`](src/usdm_archive.rs) 读取 BTCUSDT USD-M 1m 归档。`open` 核对已解压的整日 CSV、表头、分钟顺序和价格形状。`open_official_day` 还核对官方日档地址、ZIP、校验文件和唯一 CSV 成员。日档须包含完整的 1,440 根，取窗不可跨日。`bars` 只从 Contract 归档生成闭合 Bar。`reference_rows` 只从 MARK 或 INDEX 归档生成回测切片，保留原始 CSV 行和摘要。归档参考价采用 `ARCHIVE_REFERENCE_SOURCE`，其 `ts_init` 按闭合时间加显式的模拟延迟计算。实际归档取得时间由宿主在原件证据中记录。`funding_sim_reference_rows` 为官方结算受控回放生成普通 MARK 和 INDEX，`mark_open` 读取 MARK 原行的开盘价以供独立对账。
- 原生离线回放可用 [`open_official_month`](src/usdm_archive.rs) 读取月档。宿主传入 UTC 月首毫秒、价种和独立清单固定的 `OfficialUsdmMonthPins`，包括月档地址、ZIP、校验文件及整月 CSV 的 SHA-256。逐行核对月份、分钟对齐、严格递增及价格形状。只返回连续完整的左闭右开窗口。缺行时可分别读取缺口两侧，调用方另行核验和接入对应官方日档。参考价原行证据始终绑定整月 CSV 摘要。月档入口不参与 WASM 日档安装或授权。
- [`usdm_funding_replay::OfficialFundingHistory`](src/usdm_funding_replay.rs) 读取币安 USD-M 资金费历史响应。`open` 核对预先固定的原页 SHA-256、标的、时点顺序及同一记录的费率与 MARK。`source_row` 接受整分钟经济时点和明确的模拟可见时间。`controlled_source_row` 接受 `FundingTiming`，按精确毫秒选原行，保留名义槽、仓位截点和纳秒观察时间，并把可见时间向上投影到可表达的微秒。两者派生同源结算 MARK 与资金费，绑定原页摘要和行位置。同一记录在不同观察时点生成不同事实身份。调用方负责核对请求和覆盖，历史可见性及结算资格须另有实际证据。
- [`usdm_facts`](src/usdm_facts.rs) 提供 USD-M contract Bar、MARK/INDEX 参考事实及同一资金费时点的 mark/rate 配对。`Context` 显式传入证券、数据集版本、来源序列及实际到达时间。配对事实共用来源摘要及证据 ID，按 Domain 的稳定顺序先 mark 后 rate。

Funding 来源摘要由 `onlyalpha.binance.funding-source.v2`、一个 NUL 字节和完整服务商记录的紧凑 UTF-8 JSON 依次计算 SHA-256。对象键递归排序，数组顺序及扩展字段保留，数字使用精确编码。例如 `1e0` 和 `1e+0` 编码相同，`1`、`1.0`、`1e+0` 各有独立的编码。`provider_evidence_id` 是 `BINANCE-USDM-FUNDING-` 加上该小写十六进制摘要。`source_cut_row` 同时保留原文，并直接对收到的原始行字节计算 `raw_sha256`。

Funding mark 和 rate 的事实 ID 都将 `onlyalpha.binance.funding-fact.v2` 和一个 NUL 字节放在摘要输入开头。随后是以单字节 `0x1f` 分隔的事实类别、证券、类型、UTC 经济时间、十进制来源序列、数据集版本。UTC 时间使用 `+00:00` 后缀，非整秒带六位小数。mark 使用 `FUNDING_MARK`／`MARK`，rate 使用 `FUNDING_RATE`／`FUNDING`。输出为 `BINANCE-USDM-<事实类别>-<小写 SHA-256>`。`data_version` 来自调用方。冻结切片的读者核对预先绑定的切片摘要、事实正文和配对关系。

协议错误由 `spot_rest::Error` 返回；正式 Source 采用 `SourceError`。无效输入、未知连续性、响应不可用和证据写入失败分别保留错误语义，不降级为空成功。

USD-M 类型化配置提供历史行情和 Reference。公开运输使用 HTTPS 根地址。主机采用 ASCII DNS 字面名称或规范 IPv4。IDNA 编码由安装校验拒绝。驱动依据主机名和端口核对冻结路由。公开 Reference 请求获取 exchangeInfo 和 fundingInfo，两份账户原件由获准的调用方提供。正式应用的交易准入和发布由装配方负责。[Source 配置与运输](src/component_installation.rs)

MARK／INDEX 的原页回执绑定目录摘要、请求发起和接收时间、原始响应与规范事实。[`normalize_page`](src/usdm_reference_history.rs) 按毫秒半开区间 `cursor_ms..page_end_ms` 校验单页。`FileHistoryRecorder::open` 以 `(字节上限, 页数上限)` 接收存储预算。重开后先用原目录绑定装配 `FileHistoryRecorder`，再将调用方持有的原有序回执传给 `read_usdm_reference_history`。该入口复核完整窗口，返回逐行原文、规范事实和页的发起与接收时间。`VerifiedUsdmReferenceRow::source_cut_row` 将其转换为现有 `OnlyMarketSourceCut` 接受的原行记录。修订捕获有自己的冻结回执，收盘价变化产生新的事实 ID。一个数据版本标签可以对应多次捕获。[原页持久化](src/observation_store.rs)

## 状态与生命周期

Spot 正式 Bar 流在单一操作中串行读取行情、确认原件并交付 Bar。重连时读取含上一根闭合 Bar 的 REST 区间，检查重叠一致性并补齐缺口后进入 Ready。临时流使用调用方提供的完整 Bar 重新核对重叠，不写采集回执。逐笔流首次从 /api/v3/trades 取得基线时，明确发送冻结的 rest_page_size（1 至 1000）。超出该页长的响应无法确认基线。逐笔流将原始成交序列绑定到标的、采集、工件与路由；遇到超前帧时保留该帧，只允许精确补齐缺失 ID，再按序交付。

`Recorder` 或库级 owning callback 必须完成真实持久化后返回成功；写入失败不外露数据。易失状态不是 WAL、持久游标或跨进程恢复证明。Product 的持久恢复、交易生命周期、权限及正式发布不由插件代管。

## 使用与验证

离线回测可使用 2024 年 1 月官方 BTCUSDT Spot 1m 归档。从[仓内冻结原件](../../test-data/crypto-backtest/replay/spot/)读取 ZIP 和校验文件，核对 ZIP 摘要与唯一 CSV 成员。解压后以清单的 `content_sha256`、`minimum_timestamp_ms` 和 `record_count` 调用 `SpotMinuteArchive::open`。以毫秒传入 `bars` 的窗口边界，窗口范围应包含策略所需的预热记录。[官方 ZIP](https://data.binance.vision/data/spot/monthly/klines/BTCUSDT/1m/BTCUSDT-1m-2024-01.zip)、[归档清单](../../test-data/binance/public_archive_certification/source-manifest.json)

[现货月档回放](tests/support/archive_spot.rs)核对官方归档、单标的 exchangeInfo 原始响应和 Crypto 组件摘要，按冻结的采集时标将规则交给市场组件。用 `python3 scripts/issue_tests.py --area archive-replay` 验证月档、永续日档、受控 TLS 原页及周动量作者文件装配。原件与工件准备见[归档回放与现货基准](tests/archive_replay.md)。

币安官方原件驱动的资金费受控回放与整日离线分钟模型通过 `python3 scripts/issue_tests.py --area backtest-input --linux` 验证。交易所历史规则和行情首次可见性另行取证。归档准备方式及失败条件见[测试规范](../../docs/testing.md#功能测试与专项验证)。

[USD-M 组装测试](tests/usdm_assembled_runtime.rs) 使用原生 Crypto 规则、Virtual Broker 场所调度与内存 Runtime 会话。测试的开发依赖包括 onlyalpha-broker、onlyalpha-broker-virtual、onlyalpha-runtime。Virtual Broker 按自身报价资金容量决定接单与排程；资金 100000 时原订单条件成立，资金 20 时场所会因 120 名义拒单。Runtime 独立验证初始保证金 12，依据真实终态释放原预留。永续权益与 Funding 由 Runtime 会话按真实经济输入解算。

本插件的[单元测试和离线功能测试](../../docs/plugin_testing.md)使用 `python3 scripts/plug_tests.py --package onlyalpha-data-source-binance`。获准执行组件专项时，以 `ONLYALPHA_WASM_CORE_DIR` 指定本次构建的 core Wasm 目录，运行 `python3 scripts/plug_tests.py --package onlyalpha-data-source-binance --test wasm_artifacts`。独立期望值位于 [`tests/canonical_facts.rs`](tests/canonical_facts.rs)，USD-M 分页、拒绝及原件读回见[受控 TLS 专项](tests/support/wasm_history.rs)，Bar 断线恢复、逐笔补齐及原始帧故障分别见 [Bar 专项](tests/support/wasm_bars.rs)、[逐笔专项](tests/support/wasm_trade_gap.rs) 和[逐帧证据专项](tests/support/wasm_spot_facts.rs)。测试使用受控输入，不能替代真实 Binance/Testnet 专项或正式应用权限验收。

协议参考：[Spot Market](https://developers.binance.com/en/docs/catalog/core-trading-spot-trading/api/rest-api/market)、[USD-M Market Data](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/market-data)。市场规则、账户模式和费用的解释归 Crypto/Broker 对应边界。

GLOBAL Spot 安装可以另选 [冻结执行组件](frozen-component/README.md)和[独立核验组件](frozen-verifier/README.md)，分别实现 `frozen-source-v1` 与 `frozen-source-verifier-v1`。两个独立组件按受保护配置中的 `day_start_ms`、`member_sha256` 和 `objects`（archive、checksum、exchange_info 三个物理 SHA-256）重开官方日档，按分钟窗口返回原归档身份、时间、规范 Bar 与事实 ID。`environment` 为 GLOBAL，`schema_version` 为 1，`timeout_ns` 为正整数。执行、核验分别由 frozen-component、frozen-verifier 包构建。[归档输入](src/frozen.rs) · [WIT](../../contracts/wasm/v3/frozen-source.wit)

### USD-M 合约日档

显式标的的现货日档使用 `schema_version=5`，在上述日档字段上增加 `instrument_id` 和 `time_unit`（`MILLISECOND` 或 `MICROSECOND`）。原始 HTTP 页使用 `schema_version=6`，配置包括 `instrument_id`、`environment`、`timeout_ns` 和 `objects` 下的 `exchange_info`、`klines` 摘要。标的须为 Binance USDT 现货，例如 `ETHUSDT.BINANCE`。安装、请求、交易对、归档校验文件及唯一 CSV 成员名须一致。原始交易规则完整时，执行与核验组件共同输出 `simulation`，供分钟模型冻结。规则缺失时行情可以独立读取，回测不能借用安装探针的样例规则。

同一对组件可独立安装为 GLOBAL 的 `binance.usdm.contract.archive`。配置固定 `schema_version=3`、`environment=GLOBAL`、正整数 `timeout_ns`、UTC 零点 `day_start_ms`、[官方合约归档](src/usdm_archive.rs)的 `zip_uri`、`member_sha256` 及 `objects` 中的 `archive`、`checksum`、`instrument` 三份原件摘要。标的原件是受权的线性永续模型，采集请求限定为 BTCUSDT-PERP.BINANCE 的一个完整 UTC 日。独立核验器复核 1,440 根成交柱，毫秒闭区间结束时间转为下一分钟边界。MARK、INDEX 和资金费各有独立角色，均不得用作成交柱。受保护安装须独立绑定角色和原件摘要，不能凭相同文件名授权。[整日双组件测试](tests/wasm_artifacts.rs)

### USD-M 冻结参考行

为上述两个组件包单独启用 `--features references`，在独立目标目录生成零导入的参考行执行和核验工件。组件专项将这两个 core 文件放在 `ONLYALPHA_WASM_CORE_DIR` 下的 `references/`，默认成交柱工件仍在原目录。[实装双组件测试](tests/support/wasm_frozen_references.rs)

[`frozen_reference::Reader`](src/frozen_reference.rs) 按 `schema_version=4` 的独立配置读取同一标的整日原件。共同字段为 `environment=GLOBAL`、正整数 `timeout_ns`、`day_start_ms`、`kind`、`data_version` 和原件 SHA-256 表 `objects`。MARK、INDEX 各绑定对应官方 `zip_uri`、`member_sha256` 及 archive、checksum、instrument 三件摘要。`Reader::Archive` 通过 `Box<OnlyInstrument>` 持有已核验的标的。按闭合时刻交付原 CSV 行、摘要及可见事实。授权方须独立核实价种与三个摘要的对应关系。

FUNDING 另绑定 `rule_version` 和按零点、8 点、16 点顺序显式给出的 `exact_ms`。原件为 instrument、www-funding-rate、funding-paged-1 至 3、funding-after-right、funding-exact-slot 和 receipts。后者按六个响应角色分别存放未经改写的 `receipt`、`headers` UTF-8 字符串。验证原查询、回执、两侧相邻结算在各自槽位首分钟内的真实毫秒时间、连续分页、从右邻实际时间加 1 毫秒起查的空尾段和最后一槽精确查询后，按受控时钟仅交付日内三行，每行从同一原始响应对象生成结算 MARK 与资金费。归档采集时间不参与模拟时钟。

### Spot 在线与归档装配

受保护安装可通过 `descriptor.history` 绑定同一修订的在线 History 和官方日档。装配方用 `global_spot_history_deployment` 生成类型化的声明、配置、调用预算、精确路由与 profile。安装分别记录在线执行、lookup 核验和 reference 核验工件的摘要。History 通过在线组件先查询标的，再查询指定分钟窗口。重放原件保留原编码查询、主机、路径、响应状态、接收时间和响应正文。HTTP 原件核验使用 `schema_version=2`、`GLOBAL`、正的 `timeout_ns` 以及 `objects.exchange_info`、`objects.klines` 两个摘要，核对 `BINANCE_SPOT_REST_KLINES_MS@1` 毫秒时间网格与逐根事实身份。日档继续使用原微秒版本。该配置支持一页已捕获的 BTCUSDT 分钟响应。[配置与路由](src/component_installation/public_history.rs) · [原件核验](src/frozen.rs)
