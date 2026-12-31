# 产品接口与命令行

人通过 Web 使用版本化 Product API，Agent 通过获准的 MCP 工具研究。命令行客户端通过正式 API 提交及查询回测，遵守同一身份、风控和持久化边界。

## 回测客户端

根二进制 `OnlyAlpha` 已提供 `--help`、`--version` 和 `backtest --help`。回测命令有三种参数组合。

- `OnlyAlpha backtest --request <文件> --submission-id <ID>`
- `OnlyAlpha backtest --run-id <ID>`
- `OnlyAlpha backtest --lookup-submission-id <ID>`

启动客户端前设置 `ONLYALPHA_API_URL` 为就绪事件返回地址对应的回环 HTTP 源，例如 `http://127.0.0.1:49152`，不含路径。通过受保护的进程环境设置 `ONLYALPHA_API_TOKEN` 为部署方单独分发的 Bearer 凭据。客户端不使用代理，不跟随重定向，不自动重发。ID 使用小写规范 UUID v4。

1. 通过 `POST /v1/backtests/preparations` 提交手工策略修订、已记录行情、发行清单和预留的 `command_id`。以同一完整意图调用 `/v1/backtests/preparations/advance`，用 `/v1/backtests/preparations/lookup` 只读查回。准备到达 `READY` 后仍须显式确认。
2. 确认文件是单个 UTF-8 JSON 对象，包含本次准备的 `market`、`preparation_command_id` 和 `preparation_fingerprint`。分钟回测还须带上对应的 `profile`。现货使用 `BINANCE_SPOT` 和 `BTC_SPOT_MINUTE_BACKTEST_V1`，永续使用 `BINANCE_USDM` 和 `BTC_USDM_MINUTE_BACKTEST_V1`。下一开盘现货可省略 `profile` 或填写 `BTC_SPOT_NEXT_OPEN_BACKTEST_V1`。显式 `null` 和额外字段均无效。`--submission-id` 使用准备时预留的创建命令 ID。收到回执后最多等待五分钟查询同一 Run 的正式统计。统计与确认的撮合模型不一致时返回 `MISMATCH`，不输出成功统计。以原提交 ID 和原确认内容再次确认只会命中同一 Run。要独立复跑，请从新的准备命令和新的预约提交 ID 开始。
3. 回执丢失时用原 `--lookup-submission-id` 查询。原命令锁被占用时返回 `UNRESOLVED`，可确证未受理时返回带观察时刻的 `NOT_ACCEPTED`。已受理时只读查询原 Run。有 Run ID 也可直接用 `--run-id`。这两条查询都不会提交、确认或取消任务。

仅在正式发布通过复核时返回 0 并向标准输出写入单行统计 JSON。未发布、超时、认证失败或结果不确定时返回 1，标准错误保留查询线索。参数或请求文件格式错误返回 2。取得 Run 身份后最多等待 300 秒。已受理的回测失败时报告 `FAILED`，等待发布超时报告 `TIMEOUT`，均保留原查询身份。用户放弃等待不会取消已提交的工作。客户端按 Run、修订、执行尝试、取消状态和发布引用核对快照。状态矛盾或统计窗口与执行模型不符时返回 `MISMATCH`，成功终态缺发布时返回 `MISSING_EVIDENCE`。

离线开发可通过[Binance 归档回放专项](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#离线回放专项)验证 [Runtime 库接口](../crates/runtime/README.md)和市场组件。产品服务和接口状态见[产品传输契约](architecture/product-transport-contracts.md)，开发和验证入口见[工程指南](../AGENTS.md)。

## 本机 HTTP 与契约导出

`OnlyAlpha serve --http` 在与管道模式相同的存储、控制写权和已授权 Runtime Generation 下启动。两种入口互斥。HTTP 模式只使用部署方的以下设置进行认证。须读取并持续消费部署管道中的就绪与运行事件。发送停机信号后宿主停止接受新任务并排空在途工作。

- `ONLYALPHA_HTTP_LISTEN` 是规范回环 IP 和端口，默认 `127.0.0.1:0`。宿主直接绑定一次，从 `serve_ready.http_address` 取得实际地址。不得向其他网络转发该明文服务。
- `ONLYALPHA_HTTP_GRANTS` 是 1 至 32 项、不超过 64 KiB 的 JSON 数组。每项包含 `subject`、`access` 和唯一的 `token_sha256`。使用独立高熵随机令牌，建议 32 个随机字节的无填充 Base64URL，服务端只配置原令牌文本的 SHA-256 小写十六进制摘要。禁止提交令牌或运行配置。
- `observe` 允许只读查证，`operate` 额外允许研究、组合与回测的获准写操作。两类凭据均不能管理私有因子。每项可给出 `research_sources` 数组，逐个列出允许的研究行情修订指纹，缺省为空。同一主体的多份凭据分别核对。取消研究 Run 时也按原受理记录核对该凭据的行情修订范围。原业务仍须核对资源归属、策略和各市场全部适用来源角色的授权。轮换和撤销部署凭据需替换配置并重启宿主。
- 私有因子使用两种独立凭据，均不得配置非空 `research_sources`。`factor_owner` 只用于本人 HTTP 授权、撤销、复核、确认、发布与原命令查询，禁止启用 MCP。`factor_proposer` 的 `subject` 填被授权的服务名，`token_sha256` 填整枚专用令牌的摘要。原令牌格式、步骤及只读查回见[私有因子操作](architecture/product-transport-contracts.md#私有因子操作)。

`OnlyAlpha openapi` 不需数据库或凭据，向标准输出导出 [HTTP v1 契约](../contracts/http/openapi.json)。按 [ADR 0103](adr/0103-public-api-contract-governance.md) 在文件外计算指纹。

### 查询授权目录

HTTP 使用下表的 POST 路径。启用 MCP 后，`observe` 和 `operate` 均可调用同名操作，参数与 HTTP 请求体一致。目录不接受调用者指定主体。

| HTTP v1 | MCP 工具 | 可以查到的内容 |
| --- | --- | --- |
| `/v1/catalog/market-data` | `list_market_data` | 按用途选择已授权的封存行情。研究返回修订与原范围，回测返回市场和单段来源 |
| `/v1/catalog/factors` | `list_factors` | 本人发布的因子 ID、资产名、修订指纹、源码摘要和原确认、发布命令 ID |
| `/v1/catalog/strategies` | `list_strategies` | 本人发布的策略 ID、修订指纹、入口名和按别名绑定的因子版本 |
| `/v1/catalog/blends` | `list_research_blends` | 本人每个可见组合的最新版本、权重、成员研究与配置指纹 |
| `/v1/catalog/runtime` | `discover_runtime` | 当前激活代际及指定回测模型对应的已签发清单指纹 |

运行环境查询不分页。研究发送 `{"purpose":"RESEARCH"}`，回测例如 `{"purpose":"BACKTEST","market":"BINANCE_USDM","profile":"BTC_USDM_MINUTE_BACKTEST_V1"}`。保留返回的代际指纹，回测同时保留清单指纹。发现操作不签发清单，不激活环境，也不提交作业。

查询研究行情时发送 `{"purpose":"RESEARCH","limit":16,"cursor":null}`，查询回测行情时将用途改为 `BACKTEST`。因子、策略和组合只传 `{"limit":16,"cursor":null}`。每页 1 至 32 项，组合按组合 ID 升序，其余按修订指纹升序返回。保留其他参数，把返回的 `next_cursor` 原样填入下一次请求的 `cursor`，直到返回 null。翻页遇到 `CONFLICT` 时丢弃前页并从头查询。

研究请求将每段的 `source_revision_fingerprint` 和 `source_scope` 组成一个对象，按开盘时间升序放入 `sources` 数组。单段也传数组。回测请求可复用 `market` 和 `source`，需另选执行模型。按[行情选择规则](market_data_source.md)核对相邻边界。可见版本和当前执行条件分别校验，详见[目录授权](architecture/product-transport-contracts.md#目录授权)。

### 分页查看封存行情

从行情目录选一段，通过 `POST /v1/market-data/bars` 或 MCP `read_market_bars` 查看 K 线。下面是研究用途的首屏请求，示例指纹需换成目录中的 `source_revision_fingerprint`。回测使用 `BACKTEST` 和 `source.market_data_revision_fingerprint`。

```json
{"purpose":"RESEARCH","revision_fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","limit":128,"cursor":null}
```

每页 1 至 128 根，按开盘时间升序。返回原修订、标的、从零开始的偏移量、总根数和 `items`。每根保留 `fact_id`、UTC 开闭边界 `open_ns`、`close_ns` 及开高低收和成交量。时间用纳秒整数字符串，价格和数量用精确十进制字符串。保持用途、修订和页长不变，用 `next_cursor` 继续，直到返回 null。查询只读已封存数据。授权失效时重新核对来源，缺证时不发起补采。

### 预检因子参数

从因子目录选定版本后，向 `POST /v1/factors/inspect` 或 MCP 的 `inspect_factor` 传入该项的 `factor_id`、`factor_revision_fingerprint` 及 `parameters`。例如 SMA 的 5 周期覆盖值为 `{"period":{"integer":"5"}}`，使用全部默认值则传 `{}`。按返回的参数声明、有效值、图指纹和预热行数核对研究意图。首版的 `parent_revision_fingerprint` 为 null。`certification_supported` 表示当前构建器是否有覆盖该绑定的认证用例。为 false 时应联系构建方核对支持范围。为 true 时仍要用 `validate_factor` 查证该版本和参数是否已有 READY 证书。研究准备时仍需提供原确认与发布命令 ID、相同的参数覆盖以及完整的[行情和抽样计划](research-factor-input-preparation.md#连续多段研究)。

### 申请构建与查回证书

由部署方给因子所属主体单独配置 `access=factor_build` 凭据，`research_sources` 留空。启用 MCP 时这份凭据只能调用 `factor_build_status` 和 `request_factor_build`。普通读写、所有者和提案服务凭据均不能代为申请构建。

1. 从本人因子目录和参数预检结果取得修订、原确认命令及原发布命令。用构建凭据向 `POST /v1/factors/builds/lookup` 或 MCP `factor_build_status` 发送以下结构。示例中的 UUID 和指纹需替换为同一份发布的实际值。

```json
{
  "factor": {
    "factor_confirmation_command_id": "cba193dd-caf1-4132-b358-fe19a36c659a",
    "factor_publication_command_id": "27571d59-290f-41c1-ad0f-f9944b553e21",
    "parameters": {"period": {"integer": "5"}}
  },
  "factor_revision_fingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "builder_artifact_fingerprint": null
}
```

2. 首次查询用 null 发现当前构建工件。已有 READY 时复用证书。需要构建时，将返回的 `builder_artifact_fingerprint` 原样填回正文，显式调用 `POST /v1/factors/builds` 或 MCP `request_factor_build`。每份参数覆盖单独申请。
3. 失联后用保留工件指纹的完整原请求查回。不要自动重发，也不要改用 null 查另一套环境。状态解释和失败处理见[构建申请](architecture/product-transport-contracts.md#因子构建申请)。准备研究仍按原发布和相同参数独立核对 READY。

### 查看研究分层与多因子相关性

1. 通过 `research_run` 查到本人已完成的研究，保留 `run_id` 和 `publication_fingerprint`。将这两个字段直接传给 `POST /v1/research/analysis` 或 MCP `research_analysis`。先读开发段确定的四个边界，再核对样本外各档有效收益样本数、最高与最低档的收益差，以及相邻分钟的自相关和跨档比例。
2. 对比时将 2 至 8 个不同 Run 的上述引用依次放进 `runs` 数组，传给 `POST /v1/research/correlations` 或 MCP `research_correlations`。例如比较 SMA5 与 SMA20，先核对参数指纹和各自预热行数，再查看每对的 `input_differences`。输入一致时分段读取共同时间、有效配对数及相关系数。计算口径见[单标的研究分析](research.md#单标的研究分析)。

### 查找研究历史和比较结果

调用 `POST /v1/research/history` 或 MCP `research_history`。例如查找本人已完成的研究，发送以下请求。

```json
{"factor_id":null,"factor_revision_fingerprint":null,"instrument_id":null,"state":"COMPLETED","start_ns":null,"end_ns":null,"limit":16,"cursor":null}
```

用返回的 `next_cursor` 续页，保留其余字段。遇到 `CONFLICT` 时从第一页重新查询。每一项的 `run` 包含状态和原发布指纹。未发布的 Run 只能继续查证，不能参与以下对照。

- 查看多周期收益时，选取相同因子修订、参数和行情的不同预测周期，例如 1、5、15 分钟。每个引用只保留 `run_id` 和 `publication_fingerprint`，将这些引用放进 `runs` 数组，传给 `POST /v1/research/decay` 或 MCP `research_decay`。按返回的周期顺序核对每段有效样本、五档收益及与最短周期的差值。
- 比较版本或参数时，将两个引用分别放进 `left` 和 `right`，传给 `POST /v1/research/compare` 或 MCP `compare_research`。先看有效参数与定义差异，再查看 `comparable` 和 `input_differences`。只有输入条件一致时才提供右侧减左侧的统计差值。详见[多周期与版本对照](research.md#多周期与版本对照)。

### 从组合研究衔接回测

1. 选择同标的、行情修订和预测周期的 2 至 8 份发布。将每份引用补上别名和权重后放入 `components`，调用 `POST /v1/research/blend` 或 MCP `research_blend`。例如以下示例模拟两个发布引用，实际使用时替换为本人研究的 Run 和指纹。

```json
{"components":[
  {"alias":"fast","weight":"0.5","run_id":"9e48a870-531a-464f-a96c-63e55950077c","publication_fingerprint":"1111111111111111111111111111111111111111111111111111111111111111"},
  {"alias":"slow","weight":"-0.5","run_id":"0bf221ad-470e-4c40-b121-1cfe96335e1c","publication_fingerprint":"2222222222222222222222222222222222222222222222222222222222222222"}
]}
```

2. 按样本段对照 `combination` 和每项的 `analysis`。使用通用权重策略时，调用 [save_research_blend](architecture/product-transport-contracts.md#保存与查询组合版本) 保存原请求成员和返回的配置指纹。首版另给唯一命令 UUID、组合 ID 和空父指纹。回执未知时用原 UUID 调 `observe_research_blend`。改权重先重新分析，再用新命令引用当前父版。按组合 ID 查历史并选定修订，用[策略作者凭据](architecture/product-transport-contracts.md#分钟策略编写与发布)生成策略草稿。部署管道的绑定方式见[分钟权重组合](manual-backtest-strategy-validation.md#分钟权重组合)。
3. 保留原请求的 `components`，加上返回的 `configuration_fingerprint` 和本人策略的 `strategy_id`、`strategy_revision_fingerprint`，传给 `POST /v1/strategies/compare-blend` 或 MCP `compare_strategy_blend`。
4. 查看[差异与逐项核对结果](architecture/product-transport-contracts.md#组合查询与衔接)。匹配后将 `handoff` 中的两个策略字段用于手工回测准备，另选有权限的行情、资金和执行模型，按原流程确认。回测发布后使用 `handoff.research` 作为 `backtest_research` 的 `research`，核对实际行情、信号和成交。

### 从组合生成分钟策略

使用单独的 `strategy_author` 凭据。先用 `describe_strategy` 查询入口所需参数，再将下列示例中的组合修订指纹换成本人保存的实际值，向 `POST /v1/strategies/preview` 或 MCP `preview_strategy` 传入计划。

```json
{
  "target": {"entry_point":"weighted_spot_strategy","market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE"},
  "strategy_parameters": {
    "target_quantity":{"decimal":"0.003"},
    "buy_limit":{"decimal":"59900"},
    "sell_limit":{"decimal":"59600"}
  },
  "factors": {},
  "blend": {"blend_id":"private.blend.trend","revision_fingerprint":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
}
```

核对预热和成员。把原计划放入 `plan`，附上返回的 `preview_fingerprint`、`strategy_id`、唯一 `command_id` 和[两项保存基线](architecture/product-transport-contracts.md#分钟策略编写与发布)，调用 `save_strategy_draft`。核对草稿后用新命令调用 `publish_strategy_revision`。保存或发布响应丢失时，分别用 `observe_strategy_draft` 和 `observe_strategy_revision` 查回。

发起研究或回测前，可用普通读取凭据把准备请求原样交给 [preflight_research 或 preflight_backtest](architecture/product-transport-contracts.md#研究与回测输入预检)。预检不占用命令 ID。

### 从研究核对策略

1. 从策略目录选定一条修订，向 `POST /v1/strategies/inspect` 或 MCP `inspect_strategy` 传入 `strategy_id` 和 `strategy_revision_fingerprint`。按 `factors` 中的别名查看有效参数。例如同一 SMA 修订可以分别绑定 5 周期的 `fast` 和 20 周期的 `slow`。
2. 保留这两个策略字段，增加 `research` 数组。每项填写 `alias`、本人研究的 `run_id` 和该 Run 已发布结果的 `publication_fingerprint`。定时策略只填 `close`，双均线同时填 `fast` 与 `slow`。调用 `POST /v1/strategies/compare-research` 或 MCP `compare_strategy_research`，查看[逐项核对结果](architecture/product-transport-contracts.md#策略详情与研究对照)。
3. 决定手工回测时，将选定的策略 ID 和修订指纹填入原回测准备请求，单独选择获准的市场、行情、执行模型和资金。对照不会发起回测或授予资格。需要改稿时按[保存和查回私有策略](strategy.md#保存和查回私有策略)核对基线。

### 查阅和对比回测

1. 通过原提交回执定位 Run，或用 `POST /v1/backtests/history`、MCP `backtest_history` 按条件查看本人历史。例如查询近期排队且现已完成的现货回测，首屏请求可用 `{"strategy_id":null,"strategy_revision_fingerprint":null,"market":"BINANCE_SPOT","state":"COMPLETED","start_ns":null,"end_ns":null,"limit":16,"cursor":null}`。按排队时间从新到旧返回，时间筛选针对行情样本。历史变动导致游标冲突时重新取首页。
2. 将历史项 `run` 中的 `run_id` 和 `publication_fingerprint` 传给 `POST /v1/backtests/details` 或 MCP `backtest_details`，核对策略修订、逐别名因子参数、市场、窗口和资金。尚无发布指纹时继续查原 Run。
3. 在这两个字段旁增加 `"limit": 64, "cursor": null`，用 `backtest_trades` 查看逐笔成交、`backtest_positions` 查看每笔成交前后的仓位、`backtest_analysis` 查看闭仓和余仓、`backtest_curve` 查看收盘权益。用 `backtest_daily` 先看全窗 `summary`，再查各 UTC 日的盈亏、收益率和相对持有基准的超额收益。分别保存各自的 `next_cursor`，下一页原样传给 `cursor`，直到返回 null。发布引用和页长保持不变。
4. 核对研究与实际策略时，保留回测发布引用和分页字段，另传上文按别名选定的 `research` 数组，调用 `backtest_research`。先检查 `comparisons` 中各项身份和样本是否一致，再查看每根柱的因子值、决策和能追溯到原订单的成交。研究清单和顺序在翻页时保持不变。
5. 将两份发布引用分别放入 `left`、`right`，用 `compare_backtests` 核对策略版本和参数变化。要并排查曲线，用 `backtest_comparison`，传入包含 2 至 8 个不同 Run 发布引用的 `runs` 数组和分页字段。翻页保持数组顺序。先看 `same_inputs` 和各列相对第一列的输入差异，再核对每个策略各自的完整窗口风险。具体路径与字段见[回测只读查询](architecture/product-transport-contracts.md#回测详情成交资金曲线与版本对比)。

## 本机 MCP

在 `OnlyAlpha serve --http` 的授权数组中，仅为允许使用 MCP 的项增加 `"mcp": true`。缺省关闭。所有项均关闭时不挂载 `/mcp`。凭据继续拥有原有 HTTP 权限，普通凭据的 MCP 工具清单仅限[授权目录](#查询授权目录)和下表。单独启用 MCP 的 `factor_proposer` 凭据仅提供 `read_factor_bases`、`stage_factor_proposal` 和 `observe_factor_proposal`。建议为 Agent 独立签发最小权限凭据，切勿把操作令牌交给只读客户端。

使用就绪事件中的实际回环地址，按 [Streamable HTTP 2025-06-18](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports) 连接。Codex 可在本机配置中指定以下内容，示例端口须替换。通过进程环境设置令牌，勿写入配置文件。

```toml
[mcp_servers.onlyalpha]
url = "http://127.0.0.1:49152/mcp"
bearer_token_env_var = "ONLYALPHA_MCP_TOKEN"
```

每个 POST 都要携带唯一的 Bearer 凭据，使用 JSON 正文并接受 JSON 和事件流。完成 `initialize` 握手后发送 `MCP-Protocol-Version: 2025-06-18`。宿主仅返回单次 JSON 答复或空通知确认，不签发会话 ID，不提供 GET 事件流。单个请求连同 JSON-RPC 外层最多 1 MiB。客户端以 `tools/list` 的实际结果为准。

| 权限 | 研究工具 | Binance 现货与线性永续回测工具 |
| --- | --- | --- |
| `observe` | `inspect_factor`、`validate_factor`、`research_preparation`、`observe_novelty`、`research_receipt`、`research_run`、`research_member`、`research_analysis`、`research_correlations`、`research_blend`、`observe_research_blend`、`inspect_research_blend`、`research_blend_history`、`research_decay`、`research_history`、`compare_research` | `inspect_strategy`、`compare_strategy_research`、`compare_strategy_blend`、`read_preparation`、`backtest_receipt`、`backtest_run`、`statistics`、`backtest_history`、`backtest_details`、`backtest_trades`、`backtest_positions`、`backtest_daily`、`backtest_research`、`backtest_analysis`、`backtest_curve`、`compare_backtests`、`backtest_comparison` |
| `operate` 另有 | `save_research_blend`、`prepare_research`、`issue_novelty`、`admit_research` | `prepare_backtest`、`advance_backtest`、`admit_backtest` |

工具参数使用 [v1](../contracts/http/openapi.json) 请求体或同名路径参数组成的对象，所有查询都保留主体和来源校验。工具返回一项文本内容，按 JSON 解码为同一公开结果。单条响应上限与 rmcp 3.17.0 客户端默认值一致，为 16 MiB。为 ID 和协议字段留出 1 MiB 加 4 KiB 后，按文本二次转义的大小核算。超限返回 `BUDGET_EXCEEDED`，可按同一发布指纹经 HTTP 读取原件。工具失败时 `isError` 为真，内容含稳定错误码。携带旧会话 ID 的请求在分派前返回 404。宿主重启后按新就绪地址重建客户端，重新握手并逐请求鉴权。答复丢失或 `OUTCOME_UNKNOWN` 时重新认证，用原 `command_id` 调用对应的 `*_receipt`，未决时继续只读查询。已发布的结果按原 `run_id` 和 `fingerprint` 查回。断开、重建客户端和 RPC 取消均不取消已受理的 Run。业务取消使用获准的 HTTP 操作。

## 常驻宿主与批处理

`OnlyAlpha serve` 是部署方使用的常驻入口，不接收命令行参数。部署方先准备获准的 Runtime Generation、匹配的实际映像、语义库根目录和[数据库配置](deployment.md)。通过进程环境提供已验证的 `ONLYALPHA_OPERATOR_SUBJECT_ID`，独占标准输入和标准输出两条管道。授权值只从受信进程环境读取，不能从请求正文或数据库配置文件指定。

- `ONLYALPHA_SERVE_ACCESS` 省略或设为 `observe` 时，管道只允许观察。设为 `operate` 时还可提交已获授权的研究、回测和取消命令。其他值导致启动失败。两者均须核实每个资源的授权。该配置约束调用方，宿主仍监督整个获准队列。单批 Worker 和常驻宿主都按各自映像的[执行能力](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#双市场分钟回测执行能力)认领研究、现货下一开盘回测，以及现货和 USD-M 线性永续分钟回测。管道写权限不能替代市场、来源和执行能力的授权。
- 就绪前核对存储、映像和控制会话。收到 `serve_ready` 后即可发送请求。`idle` 表示本轮队列扫描已空，只是宿主状态。关闭输入或收到停机通知后停止接收和新认领，回收已在执行的工作。单批接管仍用 `OnlyAlpha worker`，队列耗尽即退出。
- 单次尝试的失败已确认落库时，`serve` 继续服务。计算进程启动失败或异常退出且尚未达到三次尝试上限时，宿主重新扫描队列，按原 Run 认领新尝试。无需重发创建命令。单批 `worker` 仍以退出码 1 报告本批尝试失败。
- 启动参数无效返回 2。配置、执行权、监督或答复交付失败返回 1。交付不明时用原业务身份查证。禁止因丢失答复自动再次提交或取消任务。

### 部署管道

每行一个 JSON 对象，请求只含 `request_id`、`op`、`body`，换行前最多 1 MiB。请求标识只作本次通信关联，使用 1 到 64 个英文字母、数字、下划线或短横线，在途不得重复。答复按标识关联，顺序可变，包含 `result` 或 `error`。操作输入遵守[应用入口](../src/admission/application.rs)和[原受理契约](../src/admission/operator.rs)。不接收部署、原件签发、来源管理或任务代执行请求。

| 用途 | 操作与身份 |
|---|---|
| 研究 | `prepare_research`、`issue_research_novelty`、`admit_research` 使用同一冻结意图。按准备命令 ID 调用 `observe_research_preparation`，按原请求调用 `observe_research_novelty` |
| 回测 | `prepare_backtest`、`advance_backtest_preparation`、`admit_backtest` 和 `cancel_backtest_preparation` 分开。按原准备调用 `observe_backtest_preparation` 或 `read_backtest_preparation`，手工确认不得自动化 |
| 查证与取消 | `observe_run` 使用 `kind` 和原创建命令 `command_id`。相应的 `cancel_research` 或 `cancel_backtest` 只接受原 `command_id`。取消意图须继续查证到终态 |
| 状态与正文 | `read_run` 使用 `kind` 和 `run_id`，按修订及当前 Attempt 共同识别变化。`read_member` 还必须指定 `publication_fingerprint` 和 `key`，成功返回原描述符与正文字符串。两种任务的成员见[发布契约](postgresql-job-publication.md) |

常驻入口同时处理最多 8 个普通应用请求，另为[回测准备取消](manual-backtest-strategy-validation.md)保留 1 个请求位置。准备取消与其他普通写请求共用一个写调度位置。已受理 Run 的取消由监督循环处理。研究输入最多同时准备两份，正式报告仅一份在途，额度覆盖编码和交付。容量不足时不截断结果。浏览器接入按[第四阶段计划](superpowers/plans/2026-12-25-backend-stage-4-service.md)另行实施。
