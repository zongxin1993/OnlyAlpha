# Backend 第五阶段实施计划

本阶段落实[一期计划第 5 步](2026-12-09-backend-phase-one.md#第-5-步正式整日闭环重启读回和-demo-清退)。宪章影响为 NO。沿用现有进程架构、授权、持久化和 Runtime，不增加外部服务或交易模式。

## 5.1 接通正式执行

1. 在 [Binance 插件](../../../plugs/onlyalpha-data-source-binance/)验证[已认证日档](../../../test-data/crypto-backtest/binance-2026-12-01/)和资金费原行。由安装过的读取器和独立验证器核实归档、标的、角色、日界与可见轴。通过原正式采集和封存路径取得来源修订。替换任一角色、毫秒或归档即拒绝。留存的 HTTP 时间只证明本次采集。
2. [研究](../../research-factor-input-preparation.md)与[策略冻结](../../manual-backtest-strategy-validation.md)使用同一已发布的 `$close` 修订、空参数、算子注册表和认证。分市场核对可见输入。两份策略分别冻结实际标的、工件、时间、数量、价格及规则。现金目标由 Runtime 在准入前换成方向限价，向回调交付真实挂单状态。永续显式开多、只减仓。缺少价格、因子、可用挂单视图或状态不明时不得增险。
3. 用追加迁移扩展 [0094](../../../database/postgres/migrations/0094_backtest_deployment_authority.sql) 的签发约束，保留原凭证和最小权限。按各自版本核对准备原件、资格、Run 规格与受理解析。逐一验证所有来源角色的清单、授权、修订与唯一封存。实际低权限连接须拒绝错市场、错角色、缺签发、部分授权和撤权。
4. [执行能力](../../adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#双市场分钟回测执行能力)逐项核对实际安装和探针。按[传输契约](../../architecture/product-transport-contracts.md)联查准备、确认和重放的主体、市场、profile、来源、命令及原作业。拒绝混装、缺签发、错映像或经重新计算摘要的跨市场替换。已有下一开盘现货仍按原授权运行。
5. [Worker](../../../src/worker/)依冻结契约调度已有回放与券商端口，复核请求、完整正文、退出、回收和实际预算。通过[有限作业发布](../../job-execution-contract.md)保留原始事实、经济结果、收盘曲线和因果关联。按[结果契约](../../backtest_result.md)独立核验同数量基准、全部资金费槽、实际账户与保证金。成交、账户与基准分开核对。
6. 依[原子发布规则](../../postgresql-job-publication.md)从独立读取器验证正式成员、获胜 Attempt 和终态。错主体、撤权、缺证、暂不可读、确定不匹配、提交未决、取消和执行失败各自可辨。禁止查询时调用策略或创建新 Run。

## 5.2 和 5.3 验收

- 两市场各执行一次独立研究。实际 HTTP 与 MCP 以相同身份和意图在各市场核对唯一 Run 和四成员正文。每市场 1,440 个值，一步标签有 1,439 个非空值，两段各 719 对。分段边界按[统计实现](../../../crates/research-statistics/src/time_series/binding.rs)排除跨界标签。
- CLI 提交、等待、按原身份查询和新身份复跑，核对[一期经济金样](2026-12-09-backend-phase-one.md#资金费与分钟模型配置)。最大回撤现货为 `-0.00016218`，永续为 `-0.00018600`。在途、已发布和失败或取消的任务，均以新进程和新 MCP 会话查回，核对作业与进程记录。保留 A/B 映像、取消及失联回归。
- 按 BACKTEST-RETIRE 验证[归档回放、周动量装配与现货基准](../../../plugs/onlyalpha-data-source-binance/tests/archive_replay.md)、[报价币预算和退冻](../../../crates/runtime/src/tests/spot_backtest_port.rs)及[单次资金费](../../../plugs/onlyalpha-data-source-binance/tests/support/backtest_funding_goldens.rs)。承接用例通过后再清退独立回测示例包，核对工作区目标、锁文件与有效引用。禁止提前移除旧示例或用专项代替产品验收。

## 回归依据

- [Temporal 启动冲突处理](https://github.com/temporalio/temporal/blob/v1.28.0/service/history/api/startworkflow/api.go#L269-L306)会按请求身份返回原 Run。[Argo Workflows #2320](https://github.com/argoproj/argo-workflows/issues/2320)区分重试与重新提交。本期按完整原意图和原命令重放确认，保留原尝试与发布。独立复跑另取准备和提交身份，核实新 Run 各自执行和发布。
- [Qlib 的多预测期切分](https://github.com/microsoft/qlib/blob/8a165037314818e6d6b93dc165841e5582063a74/qlib/workflow/task/gen.py#L307-L352)考虑标签所需的未来跨度，[Freqtrade 的前视检查](https://www.freqtrade.io/en/stable/lookahead-analysis/)比较整段和分段结果。整日逐点核对可见的收盘价与标签。中午跨段标签在全天有值，在段内统计时排除，末行无次日标签。
- [NautilusTrader #4203](https://github.com/nautechsystems/nautilus_trader/issues/4203)报告无序遍历改变同刻交付顺序，[修复 #4208](https://github.com/nautechsystems/nautilus_trader/pull/4208)稳定目录注册顺序。双市场复跑按经济事件顺序比较输入、决策、成交、资金费和账户曲线，保留业务时刻精度。各自核对运行身份派生的关联与摘要。
- [LEAN #2762](https://github.com/QuantConnect/Lean/issues/2762) 和 [NautilusTrader 的同刻排序](https://github.com/nautechsystems/nautilus_trader/blob/develop/docs/concepts/backtesting/apis-and-runs.md#equal-timestamp-replay-ordering) 提示需明确成交资格。验证下一合格交易柱、晚 1 ns、仅有参考价或时钟及跨日尾柱。
- [NautilusTrader 的资金费设计](https://github.com/nautechsystems/nautilus_trader/blob/develop/docs/concepts/backtesting/accounts-and-margin.md#funding) 和 [Freqtrade #7978](https://github.com/freqtrade/freqtrade/issues/7978) 提示费率事件和结算应区分。重播保留同一行 MARK 与原截点，缺槽、乱序、重复、整点替代和普通 MARK 替代均拒绝。
- [Freqtrade #13508](https://github.com/freqtrade/freqtrade/issues/13508) 和 [NautilusTrader #3046](https://github.com/nautechsystems/nautilus_trader/issues/3046) 提示旧结果误用和恢复时重复记账。改变工件、参数、行情或规则后不能沿原身份受理新意图。纯查询前后原发布、成交和资金流水均不增加。
- [Temporal Go SDK 的查询](https://pkg.go.dev/go.temporal.io/sdk@v1.35.0/workflow#SetQueryHandler)可由 Worker 重放历史后答复。[#5460](https://github.com/temporalio/temporal/issues/5460) 中，应用读取系统时钟导致已完成任务的时间随查询改变，改用工作流时钟后解决。OnlyAlpha 重启后只核验原发布，按原时点复核统计，不执行因子、策略或撮合。
- [Argo Workflows #16294](https://github.com/argoproj/argo-workflows/issues/16294) 记录了旧运行状态在终态写保护生效前触发重复创建 Pod 的案例。[修复 #16357](https://github.com/argoproj/argo-workflows/pull/16357) 在调度前丢弃已完成任务的旧版本。分别查回运行中、已发布和已取消的 Run，核对查询前后的 Attempt、Worker 派单与计算子进程启动记录，排除查询触发重跑。运行中与已取消均无成功统计，取消请求须另查终态。
- [Prefect #22259](https://github.com/PrefectHQ/prefect/issues/22259) 记录了并发调用顺序改变后重试误取另一子任务结果的问题，[修复 #22286](https://github.com/PrefectHQ/prefect/pull/22286) 消除了该场景的身份冲突。重启后交错查询同一市场、同一输入的两次独立发布，逐一核对原 Run、获胜 Attempt、发布指纹与成员正文。交换两次发布的指纹须拒绝，即使经济统计相同。
- [MCP 会话管理](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#session-management)和 [Python SDK #1004](https://github.com/modelcontextprotocol/python-sdk/issues/1004) 涉及有状态会话失效后的重新握手。本仓[本机 MCP](../../cli.md#本机-mcp) 不签发会话 ID，重启后用新客户端按 `2025-06-18` 重新握手，逐请求鉴权，按原业务身份只读查回。

## 验证入口

先执行改动所在库和入口的单例及关联回归。以下清单在同一冻结源码上按[现行测试规范](../../testing.md)和已授权隔离配对分组执行。实库联合组由 API 和 MCP 共用，执行一次。未接入以上业务断言时，入口成功仅证明既有用例。清退前按[市场工件复现说明](../../../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#复现市场工件)为 `python3 scripts/issue_tests.py --area archive-replay` 单独提供 `ONLYALPHA_WASM_CORE_DIR`，用 `python3 scripts/issue_tests.py --linux-check bench` 检查迁移后的基准目标。

```sh
git diff --check HEAD
cargo metadata --locked --no-deps --format-version 1
cargo build --locked -p onlyalpha --bin OnlyAlpha
python3 scripts/unit_tests.py
python3 scripts/unit_tests.py --completion-diagnostic
python3 scripts/plug_tests.py
python3 scripts/backend_tests.py
python3 scripts/api_tests.py
python3 scripts/mcp_tests.py
python3 scripts/issue_tests.py --area offline
python3 scripts/issue_tests.py --area cli --linux
python3 scripts/issue_tests.py --area backtest-input --linux
python3 scripts/issue_tests.py --preflight
python3 scripts/issue_tests.py --area storage-publication
python3 scripts/issue_tests.py --area storage-admission --linux
python3 scripts/issue_tests.py --area storage-takeover --linux
python3 scripts/mcp_tests.py --linux
```
