# 产品接口与命令行

人通过 Web 使用版本化 Product API，Agent 通过获准的 MCP 工具研究。命令行客户端通过正式 API 提交及查询回测，遵守同一身份、风控和持久化边界。

## 回测客户端

根二进制 `OnlyAlpha` 已提供 `--help`、`--version` 和 `backtest --help`。回测命令有三种参数组合。

- `OnlyAlpha backtest --request <文件> --submission-id <ID>`
- `OnlyAlpha backtest --run-id <ID>`
- `OnlyAlpha backtest --lookup-submission-id <ID>`

目前可验证参数与退出行为。正式服务接入前，合法调用报告服务尚未接入，并返回退出码 1。参数错误返回退出码 2。

当前仓库保留 Rust [Runtime 库接口](../crates/runtime/README.md)与用于离线开发的 [BTCUSDT 回测示例](../examples/backtest/README.md)。产品服务和接口状态见[产品传输契约](architecture/product-transport-contracts.md)，开发和验证入口见[工程指南](../AGENTS.md)。

## 常驻宿主与批处理

`OnlyAlpha serve` 是部署方使用的常驻入口，不接收命令行参数。部署方先准备获准的 Runtime Generation、匹配的实际映像、语义库根目录和[数据库配置](deployment.md)。通过进程环境提供已验证的 `ONLYALPHA_OPERATOR_SUBJECT_ID`，独占标准输入和标准输出两条管道。授权值只从受信进程环境读取，不能从请求正文或数据库配置文件指定。

- `ONLYALPHA_SERVE_ACCESS` 省略或设为 `observe` 时，管道只允许观察。设为 `operate` 时还可提交获准的研究、现货回测和取消命令。其他值导致启动失败。两者均须核实每个资源的授权。该配置约束调用方，宿主仍监督整个获准队列。
- 就绪前核对存储、映像和控制会话。收到 `serve_ready` 后即可发送请求。`idle` 表示本轮队列扫描已空，只是宿主状态。关闭输入或收到停机通知后停止接收和新认领，回收已在执行的工作。单批接管仍用 `OnlyAlpha worker`，队列耗尽即退出。
- 单次尝试的失败已确认落库时，`serve` 继续服务。计算进程启动失败或异常退出且尚未达到三次尝试上限时，宿主重新扫描队列，按原 Run 认领新尝试。无需重发创建命令。单批 `worker` 仍以退出码 1 报告本批尝试失败。
- 启动参数无效返回 2。配置、执行权、监督或答复交付失败返回 1。交付不明时用原业务身份查证。禁止因丢失答复自动再次提交或取消任务。

### 部署管道

每行一个 JSON 对象，请求只含 `request_id`、`op`、`body`，换行前最多 1 MiB。请求标识只作本次通信关联，使用 1 到 64 个英文字母、数字、下划线或短横线，在途不得重复。答复按标识关联，顺序可变，包含 `result` 或 `error`。操作输入遵守[应用入口](../src/admission/application.rs)和[原受理契约](../src/admission/operator.rs)。不接收部署、原件签发、来源管理或任务代执行请求。

| 用途 | 操作与身份 |
|---|---|
| 研究 | `prepare_research`、`issue_research_novelty`、`admit_research` 使用同一冻结意图。按准备命令 ID 调用 `observe_research_preparation`，按原请求调用 `observe_research_novelty` |
| 现货回测 | `prepare_backtest`、`advance_backtest_preparation`、`admit_backtest` 和 `cancel_backtest_preparation` 分开。按原准备调用 `observe_backtest_preparation` 或 `read_backtest_preparation`，手工确认不得自动化 |
| 查证与取消 | `observe_run` 使用 `kind` 和原创建命令 `command_id`。相应的 `cancel_research` 或 `cancel_backtest` 只接受原 `command_id`。取消意图须继续查证到终态 |
| 状态与正文 | `read_run` 使用 `kind` 和 `run_id`，按修订及当前 Attempt 共同识别变化。`read_member` 还必须指定 `publication_fingerprint` 和 `key`，成功返回原描述符与正文字符串。两种任务的成员见[发布契约](postgresql-job-publication.md) |

常驻入口同时处理最多 8 个普通应用请求，另为[回测准备取消](manual-backtest-strategy-validation.md)保留 1 个请求位置。准备取消与其他普通写请求共用一个写调度位置。已受理 Run 的取消由监督循环处理。研究输入最多同时准备两份，正式报告仅一份在途，额度覆盖编码和交付。容量不足时不截断结果。网络服务及浏览器接入按[第四阶段计划](superpowers/plans/2026-12-25-backend-stage-4-service.md)另行实施。
