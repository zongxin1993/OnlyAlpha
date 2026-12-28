# Rust 回测事件执行与恢复契约

有限回测调用 `runtime.backtest_callback(request, policy)`，请求绑定冻结行情、因子、策略回调、经济政策和场所配置，返回 `CallbackBacktestTask`。调用 `run(consume)` 进入统一事件循环，处理完全部输入后调用 `finish`，核验通过后取得 `CompletedCallbackBacktest`。[有限回测实现](../crates/runtime/src/trading/backtest/callback.rs)

需要自行装配因子、策略和执行端口时，使用 [`OnlyAlphaRuntime::backtest_with_ports`](../crates/runtime/src/trading/backtest.rs)，返回通用 `TradingTask`。有限作业的内存完成与正式发布遵循 [ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md) 和[有限作业契约](job-execution-contract.md)。内存完成只产生待交接的候选。

## 输入与唯一信号

Research 与交易按同一冻结因子定义和精确参数逐点对齐。预热推进因子，不产生订单意图。Research 标签可使用未来数据，仅用于评估。回测策略只读取当时已知的因子和只读交易状态。

每个 Attempt 加载一次原 ClickHouse 精确切片，绑定来源、标的和 Bar 语义、原版本、Seal、segment、时间范围、时间轴、行数和规范化内容摘要。预热和样本分别计数。禁止只按时间范围读取最新值或从 Research 复制隐含的交易初始信号。

现货下一开盘作业由[实际执行映像和原代次](../src/runtime_generation/native.rs)证明 `onlyalpha.backtest.spot-next-open-execution/2` 与 `ONLYALPHA_SPOT_EXECUTION_PROBE_V2` 的对应关系。准备验证与正式执行通过 [`ONLYALPHA_SPOT_PIPE_V2`](../src/worker/pipe/spot.rs) 区分用途。发布清单 V3 本身不授予执行权。现货与 USD-M 线性永续分钟作业按[各自的执行契约和探针](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#双市场分钟回测执行能力)单独核验。声明中混入退役能力、探针或组件时整组拒绝。当前契约下的预约仍须核对原 Generation、原映像和原授权。

## 经济与事件顺序

`NEXT_OPEN_LONG_ONLY_V1` 在 T 收盘保留信号，到 T+1 的真实 `bar_start`，用开盘价、冻结的买卖乘数、费用和当时账户状态准入。拒绝须保留原因，订单、派发、成交均为零。通过后由绑定的虚拟场所按同一开盘整笔成交，场所回报依次经 `stage → apply_venue → acknowledge` 入账。该 Bar 的收盘估值与策略决策发生在其后。

[`RunConfiguration::next_open_cash_backtest`](../crates/runtime/src/session.rs) 为这种整笔成交回测创建配置 5，限定 `BACKTEST`、单簇、单现金标的、单位乘数和策略本金等于账户初始现金。目标为只做多的总持仓数量。原 Run、输入、策略设置、场所和实际成交模型须与冻结的数量、费用和价格假设逐项相符。通用现金配置 2 和逐币现货配置 4 各自按原契约执行，检查点不能混用。

配置 5 的 `NO_CUMULATIVE_LIMIT` 允许历史订单、成交和已闭合周期继续增长。每次准入仍核对可用现金、策略资金、可卖仓位、预留、费用、交易规则和显式风控限制。未决订单和[待履约结算](settlement_model.md#有限现金回测的未履约责任)仍占用相应资源。技术预算不足、证据缺失或重放冲突必须停止计算，不能计入普通拒单或交付收益。

订单、资金、仓位及策略账本分别由所属组件维护。持仓按最后可见价估值。输入结束不虚构平仓、手续费或成交。缺证或未决状态不能标为完成，取消也不表示所有外部影响已撤销。

## 内存会话与完成

会话在内存中保留各组件的当前状态和完整原件。配置 5 用 [Account 检查点 6](../crates/account/README.md#状态与生命周期) 分段保存命令，每次估值引用当时的 Position 前缀，按序重建相应版本。已履约记录退出活动计量，仍可按原身份查回。逐根推进无需重读持久历史、恢复全部组件或比较整套检查点。内存段不作为进程重启的续跑凭据，不逐根写库或自动落入本地文件、SQLite。

有限任务完成要求实际耗尽输入、标记末根无后继开盘的信号、排空场所回报并验证经济应用及终态。`finish` 通过 [`verify_callback_backtest`](../crates/runtime/src/trading/backtest/callback.rs) 按冻结回调、因子及输入重建执行前缀、收盘权益、回撤、基准及闭合交易周期。跨进程交接时，宿主另用原请求、原政策和原完成字节调用 [`OnlyAlphaRuntime::verify_callback_completion`](../crates/runtime/src/trading/backtest/completion.rs)。主算和复核不得共享可变状态或验证结论。宿主还须证明实际子进程退出并已回收、Attempt 仍持有有效认领。客户端数据、空队列或摘要相同均不足以建立完成。

正式发布由 PostgreSQL 一次原子提交，全部成员和 Run／Attempt 终态同时可见。查询读取正式成员，不重跑整段回测。

## 中断、未知和取消

配置 5 的[完成原件](../crates/runtime/src/trading/backtest/completion.rs)包含账户检查点、基线、权益点、执行绑定、场所来源与协议记录、原 Run、曲线、经济结果和执行事实。累计条数、字节和节点只作计量。64 条和 1 MiB 决定分段，V2 单帧载荷最多 1 MiB 减 5 字节。保留冻结输入、单件、WASM 和一期单日边界。

父端从自己的冻结请求、映像和政策重新装配 Runtime，逐笔核对经济结果和来源。按独立复演得到的规范内容逐帧比较长度、顺序、字节和摘要，核对 EOF。完整候选可以原序读回，只有确认退出、回收和持权后才能交接。Worker 按[正式发布契约](postgresql-job-publication.md)保存四件原文及唯一赢家。提交结果未知时查证原 Run，独立读回只核对已保存的经济轨迹与因果关系，不执行策略。

现货执行端通过[私有管道](../src/worker/pipe/spot.rs)报告 `RESOURCE_LIMIT` 时，须保留原请求摘要、失败阶段、资源、计量单位、上限及可证明的最低需求。[资源分类](../src/worker/spot/failure.rs)中的 `ORDER_COMMAND` 计单条订单命令的紧凑 JSON 字节，上限 32 KiB。隔离诊断映像以 65,536 字节注入编码故障。默认映像没有这项限制。首次越界即可证明最低需求为上限加一字节，不能据此推算完整输出大小。

父端以原输入重新计算，逐项核对唯一拒绝帧、空成员、结束标志和 EOF。确认原进程已回收且退出码为 1 后，还须重查原持权 Attempt、期限、未取消和未发布条件，才能终结执行。分配失败、信号、超时、断流或复算矛盾均不能单独证明确定性超限。

先观察原发布和未决事务。已发布时复用原结果，确证未发布且新认领有效时，新 Attempt 才按既有重试策略从原 Run 与原冻结输入从头重算。不得新建 Run 规避幂等，也不得用最新工件或行情补缺。Attempt 和进程元信息不进入经济结果身份。

`CANCEL_REQUESTED` 只表示取消意图。终态 `CANCELLED` 只留控制状态和原因，不发布部分结果或生成假零收益。已完整发布的结果不因迟到取消撤销。失去租约或已被接管的旧 Worker 不可发布。完成与取消的竞争由现有领域规则和受控事务裁定。

## 验证和计量

完整回归覆盖 OPEN／BAR 顺序、拒单、成交、费用、风险、资金、仓位、结算、重复输入和身份冲突、排空与伪造完成、同一 Run 重算的经济结果一致性，以及取消和未决窗口。实际行情与工件不可用时明确拒绝。

[`spot_day` 基准](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#整日现货性能测量) 通过 `ONLYALPHA_BENCH_BARS` 选择当天前 136、360、720 或全部 1,440 根分钟线。各前缀从同一初态独立装配，保留相同策略、规则和费用假设。新实例完成正文复核后，再按[独立核算表](../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)逐根核对信号、订单、成交、费用、仓位与权益。黄金数据只提供预期，不能代替原行情、实际交易执行或独立复演。

`create_to_verified` 覆盖任务创建、事件循环、含内部复演的 `finish`、正文编码、重新装配和新实例复核。`total` 另含读件与首次装配。`post_verify` 单列复核后的对照与黄金断言。比较时固定构建、输入和交易负载，区分首次运行与热运行。每秒处理的 K 线数按实际 Bar 数和所列阶段耗时计算，分别注明预热及样本数，不能把 OPEN、BAR 两步算作两根 K 线。

编译、进程启动、纯信号、Worker 管道传输与回收、租约等待、PostgreSQL 发布和查询响应按实际测量范围另列。保留既有 Web 300／120 秒要求，不新增硬吞吐阈值。
