# 测试规范

[工程指南第 4 节](../AGENTS.md#4-测试与验收)定义两种测试：单元测试与功能测试。

## 单元测试

在仓库根目录执行唯一的单元测试脚本：

```bash
python3 scripts/unit_tests.py
```

脚本从 Cargo 工作区选取 `crates/` 和 `plugs/` 下的 Rust 库，只运行 Cargo `--lib` 测试目标。测试由库内 Rust 模块挂载，无需启动应用或数据库。Cargo 集成目标、文档测试及默认忽略的测试仍由各自的专项入口运行。
[持续 CI](../.github/workflows/quality.yml) 中唯一的测试作业运行这个脚本。
原 Gateway v1 协议及其验证入口已按 [ADR 0153](adr/0153-retire-gateway-v1.md)清退。现行插件契约以版本化 WIT 为准。
当前阶段在可用宿主机上原生运行上述库单元测试，记录实际验证平台。

## 功能测试与专项验证

Rust 库的 Cargo 集成目标属于功能测试，性能基准归所属库的 `benches/`。Backend 一期第 2 步仅恢复 Binance 数据插件的 `backtest-input-evidence` 集成目标。

一期 Backend 功能测试放在根 `test/`，按被测功能组织。当前可在 Mac 宿主运行 CLI 用例。

```bash
python3 scripts/func_test.py --area cli
```

该入口调用实际构建的 `OnlyAlpha`，检查帮助、版本、回测的三种调用方式，以及缺少必填项或参数冲突时的诊断和退出码。

回测输入验收独立执行，无需数据库。`python3 scripts/func_test.py --area backtest-input` 先经 `scripts/unit_tests.py --backtest-input` 运行 Runtime 的前缀、现货权益和资金费具名单测，再运行 Binance 数据插件的 `backtest-input-evidence`。Runtime 单测使用仓内受控样本。

将 `ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR` 指向 `2026-12-01 UTC` 币安 BTCUSDT 取证目录。在 `spot/`、`contract/`、`mark/`、`index/` 中分别准备 `official-zip.body`、`official-checksum.body`、`original.csv`，并保留两份响应的 `.capture.json` 与 `.headers`。在 `funding/` 准备 `www-funding-rate`、`funding-paged-1` 至 `funding-paged-3`、`funding-after-right` 和 `funding-exact-slot` 的 `.body` 与 `.json` 原件。验收离线核对固定摘要、来源角色及分钟槽，并用 Mac 宿主的 `/usr/bin/unzip` 核对每个 ZIP 的唯一成员与回放 CSV 字节一致。

整日正例通过 Runtime 的生产入口执行币安 BTCUSDT 现货和 USD-M 两市场，每类官方归档消费 1,440 个连续分钟槽。普通闭合数据在模型收盘时点可见，最后一根在次日零点交付并归入当天。按原始毫秒及同记录 MARK 核对资金费，报告匹配冻结模拟参数和独立数值预期。08:00 和 16:00 的原金样、同刻顺序、晚到修订和冷读恢复另用受控样本验证。缺必需用例、忽略、零执行、缺原件或断言失败均以非零退出。

真实历史规则的生效区间、实际截仓与同毫秒顺序、结算和四类行情首次可见性单独取证，并标注未证字段。分钟回测采用冻结的模拟口径，历史专项的缺证不阻塞这一验收。

`python3 scripts/func_test.py --preflight` 通过 Backend 存储入口只读核验隔离 PostgreSQL 和 ClickHouse。使用现有 `onlyalpha-dev` 的获准宿主连接，运行前从工程外安全注入以下配置。

| 环境变量 | 用途 |
| --- | --- |
| `ONLYALPHA_POSTGRES_DSN` | Node 的普通登录连接 |
| `ONLYALPHA_POSTGRES_BUILDER_DSN`、`ONLYALPHA_POSTGRES_READER_DSN` | 独立构建与结果读取的普通登录连接 |
| `ONLYALPHA_POSTGRES_TEST_DATABASE`、`ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID` | 独立固定的期望测试库名和语义命名空间。库名必须以 `_test` 结尾 |
| `ONLYALPHA_CLICKHOUSE_URL`、`ONLYALPHA_CLICKHOUSE_TEST_DATABASE` | 实际连接地址及独立固定的隔离数据库名 |
| `ONLYALPHA_CLICKHOUSE_USER`、`ONLYALPHA_CLICKHOUSE_PASSWORD` | 获准的行情只读登录 |
| `ONLYALPHA_CLICKHOUSE_ROLES`、`ONLYALPHA_CLICKHOUSE_STORAGE_POLICY` | 预期启用角色及存储策略。角色名以逗号分隔，空字符串用于无启用角色 |
| `ONLYALPHA_CLICKHOUSE_POLICY_READER_USER`、`ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD` | 独立的预检身份，仅直接授予本测试库 `SHOW ROW POLICIES ON <测试库>.*` |

两库的 `onlyalpha_schema_migration` 账本须对应仓内迁移原文件，由获准的环境准备身份初始化。PostgreSQL 的 [0093 迁移](../database/postgres/migrations/0093_research_source_record_permissions.sql) 收回历史写入函数的 PUBLIC 执行权，保留 Node 控制组的授权。缺少配置、实际权限或身份不符、账本缺失以及不可达均以非零退出。当前 PostgreSQL 预检连接支持显式配置的本机回环明文或 Unix socket，ClickHouse 支持 HTTPS 和本机回环 HTTP。

预检功能测试还需同一套服务内的独立反例夹具。`ONLYALPHA_PREFLIGHT_PG_UNDERPRIVILEGED_DSN` 和 `ONLYALPHA_PREFLIGHT_PG_OVERPRIVILEGED_DSN` 指向基准测试库的欠权、过权登录。以下环境变量指向保留相同语义标识、各自只引入一处差异的 PostgreSQL 隔离库。

| 环境变量 | 隔离差异 |
| --- | --- |
| `ONLYALPHA_PREFLIGHT_PG_BAD_LEDGER_DATABASE` | 一条迁移摘要不符 |
| `ONLYALPHA_PREFLIGHT_PG_DISABLED_HISTORY_DATABASE` | `research_run_source_history_update` 停用 |
| `ONLYALPHA_PREFLIGHT_PG_DISABLED_FACTOR_ENQUEUE_DATABASE` | `private_factor_revision` 的 `factor_enqueue_default_build` 停用 |
| `ONLYALPHA_PREFLIGHT_PG_UNPRIVILEGED_FACTOR_ENQUEUE_DATABASE` | `factor_enqueue_default_build` 的函数所有者缺少入队权限 |
| `ONLYALPHA_PREFLIGHT_PG_DEFERRABLE_FACTOR_REQUEST_DATABASE` | `factor_build_request` 的主键允许延迟检查 |
| `ONLYALPHA_PREFLIGHT_PG_UNPROTECTED_HISTORY_DATABASE` | `research_source_history_immutable_trigger` 停用 |
| `ONLYALPHA_PREFLIGHT_PG_MISSING_HISTORY_FRONTIER_DATABASE` | `research_source_history_frontier` 缺少初始游标行 |
| `ONLYALPHA_PREFLIGHT_PG_HISTORY_WITHOUT_KEY_DATABASE` | `research_source_history` 缺少事件序号主键 |
| `ONLYALPHA_PREFLIGHT_PG_CLOSED_CUT_WITHOUT_KEY_DATABASE` | `research_source_closed_cut` 缺少封闭切点指纹主键 |

`ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_DATABASE` 指向含行情行策略的独立命名空间，配套运行身份和策略目录审计身份分别由 `ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_USER`、`ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_PASSWORD` 和 `ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_USER`、`ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_PASSWORD` 指定。测试使用这些预置夹具，经 Backend 公开入口只读验证。

正例使用本轮配对命名空间。复用既有 PostgreSQL 负例库时，使用 `ONLYALPHA_PREFLIGHT_PG_FIXTURE_STORE_ID` 和 `ONLYALPHA_PREFLIGHT_PG_FIXTURE_NODE_DSN`、`ONLYALPHA_PREFLIGHT_PG_FIXTURE_BUILDER_DSN`、`ONLYALPHA_PREFLIGHT_PG_FIXTURE_READER_DSN` 提供原语义库 UUID 及该组夹具的连接。权限和结构负例先通过目标身份核对，再触发各自断言。

`python3 scripts/func_test.py` 先运行预检，再运行已登记的正式 Backend 功能用例。存储、HTTP 和 MCP 的后续功能目标随阶段接入。独立 Web 验证继续暂停。

原命令观察入口 `onlyalpha::admission::AdmissionService::observe` 接收可信宿主交付的认证主体、原命令 UUID 和作业类型。入口核对该主体的原准备记录、Admission、Receipt 和正文摘要，取得全局原命令锁后，在同一独立连接的新语句快照核对原 Run、授权、Novelty 和冻结登记。锁忙返回 `Unresolved`。原关系完整时返回原回执，证明不存在时返回带观察时间的 `NotAccepted`。

用 `python3 scripts/func_test.py --area storage-admission` 在现有 `onlyalpha-dev` 串行运行 3.2 具名用例。因子用例通过正式接口登记提案、人工确认、发布、认证并读取 READY，从独立连接查回回执丢失的确认命令。Linux 用例以实际 ELF 的 `OnlyAlpha research operator` 通过专用继承管道调用正式应用。Mac 入口使用 `ONLYALPHA_STORAGE_LINUX_TEST_CONTAINER` 提供短时验证容器的完整身份，核对已固定镜像、只读源码和工件挂载、当前源码摘要以及两份 Linux ELF 与测试程序的实际摘要后运行具名用例。完整 `--area storage` 还要求接管、发布和冷读。

3.2 的数据源部署配置由 `ONLYALPHA_SOURCE_INSTALLATIONS` 指定。Binance 数据源的冻结配置钉住官方日档 ZIP、checksum、归档成员及验收用 exchangeInfo。样本为 2026-12-01 UTC 的 BTCUSDT 现货 1 分钟数据，exchangeInfo 原件 SHA-256 为 `17c1af454f64fa886870ea0c9b4faf276c98f10385084d13062c442cd1248afc`。本地文件插件另有独立的安装目录、文件清单和配置修订。两路取数均通过正式 API 接收请求，由插件校验格式并返回标准 Bar。Backend 通过原 Intent、Attempt、WAL、ClickHouse 及 PostgreSQL 目录封存。宿主使用配对的 `ONLYALPHA_SEMANTIC_STORE_ROOT`、`ONLYALPHA_OPERATOR_SUBJECT_ID` 及获准的 ClickHouse 导入身份。查询入口与文件入口见 `OnlyAlpha market-source --help`。

录制行情通过 Backend 的来源目录选择具体修订，按原 Segment 及物理证明从 ClickHouse 实读。独立观察在供应商或原导入文件离线时仍可查原准备。Linux 的 `storage_admission_observes_exact_backtest_v2_preparation` 场景使用 `ONLYALPHA_BACKTEST_PREPARATION_FIXTURE` 指定的只读样本，包含经正式部署签发的 A/B 发布清单和已封存的来源选择。场景经正式入口创建策略和准备、重开原命令并校验样本，R1 的物理故障仅作用于其精确 Segment。整日取 1,440 根闭合 Bar，按收盘时点可见。3.2 的验收记录原预约与规则校验，3.3 验证实际启动与统计。

`storage_dataset_v2_seals_and_recovers_official_input` 通过正式 Backend 市场归档导入、Dataset 封存和独立查回入口，核对 2026-12-01 的 1,440 个闭合分钟槽，以及 12 行固定窗口、原修订绑定、首末收盘价和 9 个可用标签。`storage_dataset_v2_rejects_inexact_source_or_content` 对错误归档摘要、标的、窗口、缺失修订和不匹配的物化标识调用同一 Backend 入口，并复查原 Dataset。

负例另经只读回环转发在指定 ClickHouse 原分区响应中删去一行，验证正式读取拒绝不完整的 Segment。在单独临时目录复制原 Dataset 文件后，验证完整副本可查回，再翻转复制的 Parquet 分区中的一个字节，验证独立查回拒绝损坏分区。测试结束后经正式 API 复核原 Dataset 正文。

后续恢复产品验证时，以正式 UI 或版本化 API 进入真实应用，使用受控数据与隔离的测试命名空间。验证 PostgreSQL 时保留 `_test` 身份检查、低权限角色、配对状态、恢复与清理的归属约束。Rust 内存会话的测试不能证明数据库事务已经提交。

### 固定测试数据

Golden Evidence 治理（永久规则）：Golden Snapshot、已认证 Canonical Projection
或期望历史 Fingerprint 的任何变更，都必须附带显式书面 justification，并落成 `docs/audits/` 下的
独立 re-certification 记录（例如 `docs/audits/recovery_baseline_recertification.md`），说明旧/新
身份、语义原因、迁移理由、受影响工件与可复现的证明方式。仅为让 CI 变绿而重生成 golden 证据是被
禁止的（FORBIDDEN）；CI green 本身永远不能认证一次 baseline 变更。重生成脚本只允许作为只读复现
证明使用，其输出不得在未附 re-certification 记录的情况下提交；任何 lane 或 CI 工作流都不得自动
调用重生成脚本。

MiniQMT 冻结数据位于 [test-data/miniqmt/cn_a_share_v1](../test-data/miniqmt/cn_a_share_v1/)。第一版只承诺未复权历史日 Bar，缺少历史 ST、停牌和有效参考数据。原采集、离线 Reader 和 OnlyEngine 接线已退役。不得重采集覆盖既有冻结文件、改变原 provider 身份或删除已存在的 Evidence。

真实订单仍受独立人工授权边界约束。

以下保留具体组件的覆盖要求及原产品验收场景。当前 Rust 文件和入口按各库维护，原产品场景等待恢复正式验证环境。

## Product-style backtest acceptance

成品式 Demo 还必须覆盖配置加载、正式 Runtime API、Calendar-aware synthetic source、指标精确值、Warmup、Context 权限、
VirtualBroker/ExecutionProcessor 成交、T+1、固定 Seed 噪声、结果导出和至少 100 次完整确定性重放。指纹比较必须覆盖 MarketData
Audit、Clock、指标序列、策略信号、Order/Trade ID、Execution Audit、稳定 Event 序列及最终 Snapshot。

Strategy Ledger 必测固定资金、连续 Cash Reservation、买卖成交、Fee、Allocation 收益归因、多 Cluster/Runtime Scope、不可变
Snapshot、双视图、Risk Fail Closed、幂等、无损序列化、Replay、HWM/Drawdown 与固定时钟确定性。

Risk 测试必须使用固定 Clock 和精确 Decimal 输入，覆盖 Rule 顺序、Mandatory Profile、防绕过、Scope、Fail Closed、
Reservation 即时可见与幂等释放、OrderService 零副作用拒绝、Runtime/Cluster 隔离、Snapshot 不可变和重放确定性。
Demo 必须使用明确命名的 Placeholder 或 Virtual Broker，禁止连接真实 SDK；统一主场景禁止伪造成交。

## 组件与系统行为覆盖

按职责覆盖值对象、配置、生命周期、Registry、Loader、Event Bus、Cache、Repository、风控、Clock、撮合、因子和统计。
Rust 库的内部不变量用模块自测验证；经公开接口可观察的行为用功能测试验证。

系统功能覆盖：

- Engine 启停；
- 多 Runtime；
- 多 Cluster；
- 静态和动态加载；
- 订单到成交到持仓；
- Cache 落盘恢复；
- SIM streaming、continuity 与 durable recovery；
- Backtest；
- Web Service 调用。

## 4. 回归测试

使用 MyQuant 固定策略和固定数据。

比较：

- 信号；
- 订单；
- 成交；
- 持仓；
- 费用；
- 滑点；
- 收益；
- 回撤。

## 5. 资产模型测试

覆盖：

- 精度；
- Tick；
- Step；
- Currency；
- Money；
- A 股手数；
- 港股手数；
- 美股碎股；
- 期货乘数；
- 线性合约；
- 反向合约；
- 期权；
- Instrument 版本。

## 6. 确定性

测试应使用：

- 固定时钟；
- 固定随机种子；
- 固定数据；
- 固定配置；
- 明确舍入。

## 7. 时间模型测试

[Domain 时间测试](../crates/domain/tests/time_domain.rs)和[日历测试](../crates/domain/tests/calendar_domain.rs)是现行库功能测试。时间模型的覆盖要求包括 naive 拒绝、UTC 同瞬间、纳秒单位、IANA 时区、Venue 引用、
A 股午休、中国期货跨午夜夜盘、美股冬夏 DST、不存在/重复本地时间、提前收盘、Bar
`[start,end)`、历史 Calendar、Event/Domain 序列化、UTC/MARKET/USER_LOCAL 显示、
旧数据和不同进程 `TZ` 的确定性。恢复时区矩阵专项时覆盖 `UTC`、`Asia/Shanghai` 和
`America/New_York`；测试本身不得依赖机器本地时区。

## 8. Clock 测试

[Clock 功能测试](../crates/clock/tests/)按虚拟时钟、调度器、恢复和原生时钟组织。覆盖要求包括 Unix 纳秒精度、单调推进、Timer deadline/sequence 顺序、确定性重放、周期与取消、回调异常和关闭。测试不得使用长 sleep。

## 9. Event 与 MarketData Pipeline 测试

[Event](../crates/event/tests/) 与 [Market Data](../crates/market-data/tests/) 各自维护 Rust 库功能测试。覆盖要求包括强类型/纳秒 Event、Scope、FIFO、订阅、满载及关闭、Calendar 聚合、午休 Session 锚定、缺失与不完整窗口、Snapshot 不可变与仅闭合行情。持续 SIM 的真实服务链路、连续性和持久化恢复需要各自的验证证据。
多周期业务测试不得以 EventBus priority 或订阅注册顺序作为准备步骤。

## 10. RuntimeContext 测试

[Runtime 现行验证说明](../crates/runtime/README.md#使用与验证)列出库入口。原产品用例还要求核对 Runtime/Cluster 状态机、Context 禁止能力、Subscription 生命周期、Clock 所有权、
1m→3m 默认与显式主周期、同时间 Timer 先于 Bar、Cluster 失败隔离、多 Runtime 隔离、状态 DTO 和 100 次
确定性重放。测试必须确认停止/失败 Cluster 不再接收 Bar，Timer 与 Subscription 自动释放。

## 11. Order 测试

[Order 功能测试](../crates/order/tests/lifecycle.rs)按现行 Rust 接口组织。订单语义的覆盖要求包括 Request 校验、受控状态机、全部终态、部分成交均价、Overfill、request/trade/external
sequence 幂等、迟到 Accepted/Fill、Manager 索引、open order、Runtime 隔离、Cluster Scope、Context 禁止
能力、Placeholder、事件变更后发布、序列化和 100 次确定性重放。测试不得通过 EventBus handler 驱动
状态，不得由 Placeholder 生成 Accepted、Cancelled 或 Fill。

## 12. Position 测试

[Position 功能测试](../crates/position/tests/lifecycle.rs)按现行 Rust 接口组织。仓位语义的覆盖要求包括 NETTING Long-only 开增减平、每轮新 PositionId、Average Cost、Linear PnL、账户/Cluster 独立
成本、T+1 Bucket、Restriction、Reservation 全阶段和券商冻结去重、Unallocated、不变量、Broker Difference/Severity/
阻断、不可变 Snapshot、序列化、重复与迟到 Trade、Runtime 隔离、Event 顺序及 100 次确定性重放。券商对账测试必须
断言本地总量没有被静默覆盖。
## Account / Virtual Broker 门禁

除组件单测外，统一环境必须覆盖账户初始化、完整买入、部分成交、Broker 确认撤单、T+1、多 Cluster 共享账户、Broker/Local
冲突以及重复/乱序回报。正常成交不得手工构造 Fill。完整 projection 包含 Local Account 与 Broker Account/Order Snapshot，
同一输入至少重放 100 次并比较全部结果。

## Execution Processor 门禁

必须覆盖 Runtime/Gateway/Account Scope、显式分派、Accepted/Rejected/Cancelled、部分/完全成交、部分成交后撤单、四类
Reservation、重复 Update、重复 Trade、迟到 Accepted、乱序 Trade、中途失败、字段级 Reconciliation、固定 Mutation Step、
Audit/Snapshot 序列化、Runtime 隔离和 100 次完整重放。中途失败断言不得出现 Order/Position/Ledger/Account 完整成功事实。
所有正常成交必须由 Virtual Broker 产生并通过 Queue；Fault/Test Adapter 也只能注入标准 Broker Update。

PR4.4.2 Long Close 验收还必须覆盖共享 Exact Cost Reducer、非整数/高精度 Decimal、`1000 → 700 → 300 → 0`、
`1000 → 750 → 500 → 250 → 0`、不同 Fill Price/Fee、正负零 realized PnL、订单累计费用、`PENDING_CANCEL` 下成交、
Partial Fill 后 Cancel/Reject/Expire、Fill/Terminal duplicate 与 conflict、Overfill/Reservation 不足，以及最终累计成本严格
归零。正式 OnlyEngine + Virtual Broker 必须分别覆盖 ONE_PER_BAR 跨 Bar和 ALL_DUE 同 Bar Close Fill Plan；Recovery 必须
覆盖 execute-before-publish、Commit 前后、mid-Projection、Outbox、Fill 1/2 checkpoint 与 A→B→C，并与无故障业务投影、
Broker checkpoint 和 result fingerprint 比较。Terminal Fact 不得进入 Trade Result。

## Market Data Source 门禁

必须覆盖 Source Capability、Envelope 序列化、UTC 半开范围、InMemory/CSV/Parquet、下推过滤、Queue 背压、Processor Scope、
重复/乱序、Session-aware Gap、Lookahead、稳定多流归并、Clock 唯一推进、Snapshot Quality、Runtime 隔离、完整交易闭环和至少
100 次 Replay。正常历史场景不得直接调用 Pipeline，实时场景不得绕过 MarketData Queue。
