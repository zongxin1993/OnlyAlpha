# Backend 3.3 官方现货两窗复演的隔离构建修订

## 本次变更及限制

这是同一任务的第 2 次构建方案。[首次计划](2026-12-22-w33-spot-replay.md)及[首次清单](2026-12-22-w33-spot-replay.checks.json)保留，首次 Guard 运行 `b0e2a3f69df0097576fb7c9d05c42e88` 的第 4 项失败。Cargo 以 101 退出，hyper-util 0.1.21 报告 6 个 E0463。Cargo 记录和宿主文件清单均有对应的 http、hyper、futures_util、tracing、tokio、socket2 产物，原因尚未证实。构建时复用了部分既有产物。未生成可交付的 spot_day，两个窗口均执行 0 次。原始双流留在 `target/phase33-linux/spot-017f67c6-82qkquyl/`，按完整 ID 确认本批构建容器已回收。

此次须重新直接批准、独立预审后才能执行。只允许一次隔离构建。用原输出锁在 /out 下排他新建本批空目录作为 Cargo --target-dir，不读旧编译目标目录，不删除缓存。加入 --verbose 保留实际编译器参数，继续固定生产构建配置、原依赖、输入和所有断言。若失败则保留首个真实错误和已验范围，停止本方案，禁止自动重试。两窗实际运行上限仍各一次。原始计划、首次失败记录和新批次分开报告，不重置计时和尝试次数。

## 工作树与边界

本会话 `01a29b0e-3f81-76a3-ab4e-97344673325f` 执行，原生工作树为 `/Volumes/workspace/CodexWorkSpace/95a9/OnlyAlpha`。HEAD 与本地跟踪引用 origin/master 同为 `c1925c2f181036743bd6adf6e37cc6cc1dc8a656`。沿用当前树上已核实的调度及 Broker、Order、Risk、Strategy Ledger 等未提交改动。首次登记前 Guard 快照为 `19d54a566e3b3b0c8aad68f7f707e21891911d64646d6934dbb3d2dd5cd35b3f`。主库只读。只新增本轮本地计划材料和验证输出，不改生产代码、用例、输入、依赖、构建配置或门槛。Constitution Impact 为 NO。

本轮是负责人指定的两窗离线专项。依据[需求记录](2026-12-22-w33-spot-replay.grill.json)、[条款](2026-12-22-w33-spot-replay.acceptance.json)、[检查清单](2026-12-22-w33-spot-replay.rebuild.checks.json)、[工程指南](../../../AGENTS.md)、[回测契约](../../rust-backtest-replay.md)、[ADR 0159](../../adr/0159-linux-container-deployment-and-verification.md)、[Worker §25.3](2026-12-12-backend-stage-3-3-worker-gates.md)、[§26](2026-12-12-backend-stage-3-3-worker-selection.md) 和[独立核算说明](../../audits/spot_next_open_2026_12_01_linux_rules.md)。不重跑全库、接口、其他窗口或性能热跑，不进入数据库、Worker 接管、产品发布、提交或推送。此结果只核销相应无库经济证据。

## 顺序与判据

1. **W33-SPOT-INPUT**。批准和独立预审通过后，本会话按本修订清单执行一次 Guard check。前三项检查条款、差异和受保护路径。第四项用固定 Python 3.12 隔离调用现有 [Linux 构建与工件工具](../../../tests/support/_backend_checks.py)，不新增脚本文件。Mac ARM64 仅编排，使用输出锁和冻结只读源，核对源、Cargo.lock、固定镜像、工具链和 ELF。Linux ARM64 musl，Rust/Cargo 1.99.1，Edition 2024，最低 Rust 1.99.1，默认特性和原 bench 配置，3 个编译作业。无网络、无登录，构建与执行隔离。项目没有 cargo-evidence.json，直接保留 Cargo 原始 JSON。只执行一次 `cargo bench --locked --offline -p onlyalpha-backtest-example --bench spot_day --no-run --verbose --target-dir /out/<本批独占目录名> --message-format=json`。从完整成功消息唯一定位 bench、包清单和源路径，核实每次实际运行工件的身份和摘要。
2. **W33-SPOT-INPUT**。按日源清单、当前规则认证记录及[基准](../../../examples/backtest/benches/spot_day.rs)固定 Binance 2026-12-01 UTC BTCUSDT 1 分钟 ZIP、官方 checksum、CSV、exchangeInfo 和市场执行组件。五件只读逐个挂载，构建阶段不传入。检查真实路径、身份和摘要，在每步结束复核。保留组件规则指纹、归档成员、整日规范行情和独立表的内置校验。不得挂载父配置目录、签发信息或数据库凭据。
3. **W33-SPOT-136**。取当日首 136 根。使用 REPLAY_UTC、FROZEN_SIMULATION、MODEL_NEXT_OPEN，初始 10000 USDT、空仓、收盘双均线 2/3、目标 0.01 BTC、下一开盘买卖价系数 1.0002 和 0.9998、费率 0.001。按[独立逐根表](../../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)核实第 135 根收盘累计 48 笔、空仓且有买入意图，第 136 根开盘买入第 49 笔。以下两窗分别只运行一次，第一窗通过才启动第二窗。
4. **W33-SPOT-DAY**。相同程序重新启动，独立读取原件，从首根同一初态运行 1440 根。不得拼接前缀或重用可变状态。两窗各由 task.finish 内部复演，编码后释放主算结果，重新装配策略与政策，以全新 Runtime.verify_callback_completion 复核原字节、绑定、摘要、逐条事实、经济结果和曲线。只接受 OFFICIAL_GOLDEN。

| 根数 | 成交 | 无待处理意图的开盘 | 拒绝 | 费用 USDT | 期末现金 USDT | 期末权益 USDT | 期末 BTC |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 136 | 49 | 87 | 0 | 29.13255410 | 9366.72215902 | 9966.05765902 | 0.01 |
| 1440 | 523 | 917 | 0 | 316.77644797 | 9022.17268635 | 9619.13588635 | 0.01 |

5. **W33-SPOT-ECON**。用现有[逐根核对](../../../examples/backtest/benches/spot_day/mod.rs)、[事件](../../../examples/backtest/benches/spot_day/events.rs)和[资金时间线](../../../examples/backtest/benches/spot_day/account.rs)检查原行情与因果顺序、信号、委托、成交、费用、资金预留和释放、仓位、分配、策略账本、已实现与未实现盈亏、权益点、最高权益、回撤、收盘曲线与终态。要求 COMPLETED、MATCHED、空诊断、无末根取消。保留中间成交费用和权益点各偏大 10⁻⁸ USDT 的检出对照。金额精确比较。对照原表复算两窗成交数、最后一笔、费用和期末数值，按阶段列出实测用时。禁止用历史成绩、汇总数字或进程成功代替逐点校验。
6. **W33-SPOT-LIMIT、W33-SPOT-STOP**。本任务累计验证最多 1800 秒。第一次从启动前至核实回收约 260 秒，含诊断按 360 秒扣账。余下最多 1440 秒。修订清单第 1、2、3、5 项各限 10 秒，第 4 项限 1280 秒。该项从准备起给编译和两窗共享最多 1180 秒，余量用于停止、核实回收和留证。另留 120 秒给监督与收尾，由执行者从修订检查开始核对累计时间。只对本次凭完整容器 ID 定位的断网临时进程做超时收尾。预算不足、真实资源危急、失联、身份变化、缺原件、失败、超时或用户叫停时停止，保留原始错误及未决状态，不自动重跑、替换输入或延时。若需修复或扩大范围，报告具体缺口。
7. **审查与证据**。末项记录工作树。保留 Guard 原始命令、输出、退出码、构建缓存与来源、两窗运行身份、阶段计时和正文摘要，Cargo 和两次运行的双流另存于本批独占的 `target/phase33-linux/spot-017f67c6-*/`。计划批准后由 Guard 发起独立预审，全部检查通过后再由新独立审查者按原条款、当前源码和原始证据核销。任何未验证、未完成审查或存在阻塞的项目保持待核销。
