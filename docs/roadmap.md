# OnlyAlpha 建设地图

本文件只描述长期建设顺序、依赖和退出性质，不记录当前 milestone、increment、完成百分比、验证状态或下一任务授权。当前实现事实
必须由源码、测试和可执行行为判断。

## Runtime taxonomy

```text
RESEARCH  Historical + Vectorized/Batch + Research-oriented
BACKTEST  Historical + Event-driven + Virtual Broker + Full Trading Kernel
SIM       Realtime + Event-driven + Virtual Broker + Full Trading Kernel
LIVE      Realtime + Event-driven + Real Broker + Full Trading Kernel
```

Backtest、SIM、LIVE 共享一个 Trading Kernel 和同一交易语义。`PAPER` 与 standalone `SHADOW` 不属于正式 vocabulary。

## 永久建设依赖

```text
Canonical Domain / Identity / Authority
→ immutable Dataset and Strategy Revision evidence
→ universal Trading Kernel semantics
→ versioned Market Product / DataSource / Broker plugins
→ durable Runtime admission, execution, recovery and reconciliation
→ versioned Product API
→ Web / Agent consumers
```

每一层只能依赖其下层稳定 contract。Provider、venue、broker、regulation 或 protocol 的变化停留在 Plugin/Adapter/Gateway，不能
推动 Core 增加 provider branch。

## Spot / Futures Research 与 Backtest sequence

[ADR 0106](adr/0106-universal-spot-futures-research-backtest-sequencing.md) 决定以下顺序：

```text
Existing Spot foundation
→ universal Spot/Futures Research + Backtest semantic closure
→ Binance USD-M Research/Backtest conformance plugin
→ synthetic non-Binance Futures conformance
→ later Web / SIM / LIVE / QMT / CTP / Agent work
```

该 sequencing 不改变 Binance Spot 第一条 production/LIVE Golden Vertical，也不删除 QMT Market Data、QMT Broker、CTP 或 LIVE 的
长期目标。不得创建 Spot/Futures 两套 Engine 或 provider-specific Trading Kernel。

## Research / Strategy / Promotion

- **研究路径。** 冻结数据、因子定义、参数和研究标签，执行纯因子研究。从已核验的结果选取候选，按所属契约冻结策略并取得回测准入。
- **手工实验路径。** 按 [ADR 0148](adr/0148-manual-strategy-admission-for-experimental-backtest.md) 选择已发布的因子修订，定义策略并验证执行条件，经同一套定版、资格与准入机制准备回测。无需先生成研究报告。准备就绪后单独确认启动。手工验证证据只适用于对应的回测范围，不能代替研究证据或授予 SIM、LIVE 资格。

[统一 Runtime](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 保持策略修订在回测、模拟与实盘中的执行语义。组合、执行环境、权限和资金绑定各有独立身份。晋升另行核验所需证据与授权，不能从一次回测成功推定。Agent 可在授权范围内研究、回测、模拟和分析证据，永远不拥有实盘权限。

## Product control plane

人通过 Web 操作，命令行客户端复用正式 HTTP，Agent 通过显式登记的 MCP 工具使用同一应用层能力。查询只读，命令按原身份受理与查证。正式受理的长期工作脱离请求生命周期，由后端负责托管与恢复。连续行情与变化通知按需增加 WS，不新增写入通路。接口现状及导出边界见[产品传输契约](architecture/product-transport-contracts.md)。

## Web productization sequence

正式 Web 获准且相关能力具备后，遵循 [ADR 0135](adr/0135-chart-centric-product-driven-vertical-slice-development.md) 与[产品开发方式](web-product-development-mode.md)。以金融图表作为研究和交易证据的共同上下文，围绕用户目标组织页面。每次从可见操作、实际接口和缺失能力出发，交付一条可验证的完整流程。

| 阶段 | 用户可以完成的工作 | 依赖与边界 |
| --- | --- | --- |
| 首版研究与回测 | 选取确切数据、因子或策略，提交研究或确认回测，离开后找回任务，从正式报告定位历史图表、成交和证据 | 版本化 HTTP、按需轮询、正式结果和复盘。先完成一条获准的流程，其他入口随能力开放 |
| 连续行情 | 切换标的和周期，查看报价、历史与实时衔接，识别过期和缺口 | 按需接入 WS、自选列表和恢复。实时行情不阻塞首版历史复盘 |
| 模拟交易 | 观察账户、订单、成交和风险状态，核查未决操作 | 另行授权，模拟券商与账户对账能力就绪 |
| 实盘交易 | 人明确授权后执行获准操作，持续观察、对账与降险 | 独立核验实际执行能力、证据与人类授权。Agent 不得代为启用或变更实盘策略 |

画线、提醒、筛选、多图等功能按实际工作流安排。各阶段只描述依赖与建设方向，不作为任务授权或交付证明。具体技术和异常行为见[工作台设计](architecture/web-workbench.md)。

## Production execution sequence

每条真实市场纵切面依次证明：

```text
Market Product and reference authority
→ Historical and Realtime DataSource
→ durable market-data facts and immutable Dataset materialization
→ Broker/Gateway protocol and UNKNOWN-submit handling
→ Risk/Execution/Account/Position reconciliation
→ SIM continuity and recovery
→ LIVE fail-closed permission and human authorization
→ restart, fault, conformance and traceability closure
```

外部 venue 拥有 execution facts；OnlyAlpha 拥有 intent、policy、strategy identity、promotion、reconciliation 与本地 recoverable state。

## Infrastructure sequence

Infrastructure 建设围绕 node identity、versioned interfaces、compatibility、health、upgrade/rollback、persistence topology、observability、
failure domains 和 lifecycle。具体 Docker/Kubernetes/database 技术不成为产品 Identity 或 Trading Authority。跨节点通信使用明确协议，
Database 不是默认 integration API。

## Rust Kernel migration and current QMT adapter retirement

[ADR 0139](adr/0139-linux-first-rust-trading-kernel-migration.md) 记录了原 Linux-first Rust 迁移和 MiniQMT 适配器退役的决策。通用市场语义、参考数据和历史事实沿用各自契约。

The [Rust Kernel migration work program](rust-kernel-migration-work-program.md) decomposes the dependencies:

```text
Current MiniQMT retirement → stable Python semantic slices/vectors → Linux Rust modules
→ isolated equivalence comparison and Python worker boundaries
→ Backtest → SIM → human-authorized LIVE → maintained Python Kernel retirement
```

现行指标与其他因子使用声明式表达式，由 Rust 算子执行。插件采用版本化 WIT 与 WASM 宿主，现行开发和验证在宿主机执行。详见 [ADR 0154](adr/0154-declarative-indicator-factors.md)、[ADR 0155](adr/0155-unified-json-schema-and-wasm-plugin-host.md)及[工程指南](../AGENTS.md)。

## Repository/product organization and Python retirement

[ADR 0142](adr/0142-library-product-boundaries-and-independent-releases.md) 记录原发行模型。[仓库架构](repository-product-architecture.md)说明当前 Cargo workspace、基础库、插件和未来产品宿主边界。原目录迁移与 Python 清退顺序见[历史建设计划](repository-migration-work-program.md)。

Every eligible migrated capability includes obsolete Python implementation/consumer removal, preserving minimal algorithm
APIs, independent vectors and exact historical artifacts/readers. R8 remains the final aggregate Kernel retirement gate.
Repository reorganization is not proof of native capability, Python retirement, Product acceptance or LIVE readiness.

## Roadmap constraints

- Roadmap 不授权修改 Constitution、Architecture 或 public Contract。
- 当前能力、PASS、READY、COMPLETE、CERTIFIED 或 Next Task 不写入本文件。
- Research/Backtest 正式 evidence 必须绑定 immutable inputs。
- correctness proof 使用 deterministic barrier、event、fake clock 或 fault injection，不使用 sleep 证明正确性。
- Breaking public/persistence change 必须显式版本化、迁移或 fail closed。
- 当一个建设单元满足当前 Task Contract 和 Impact-Aware validation 后停止，不因 speculative risk 扩大范围。
