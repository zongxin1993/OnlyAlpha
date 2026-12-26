# OnlyAlpha Engineering Reference Registry

## Purpose

This registry maps mature external projects to the narrow engineering questions for which they are useful references.

It is not a dependency list, product roadmap, endorsement ranking or Authority hierarchy. All entries are subordinate to `PROJECT_CONSTITUTION.md`, OnlyAlpha Architecture / Contracts / ADRs and current implementation truth.

Use this registry to answer:

```text
Which mature projects have already faced a problem similar to the one we are designing?
What should we inspect before freezing our own design?
Which external behavior must we explicitly avoid copying as Authority?
```

The registry is deliberately problem-oriented. A project is retained only when it contributes a concrete architecture lesson, failure family, test strategy, research-integrity method, provider/gateway lesson, or performance implementation pattern relevant to OnlyAlpha.

## Reference matrix

### NautilusTrader

Relevant domains:

- event-driven Trading Kernel;
- Backtest / Live semantic alignment;
- strong domain types;
- market-data adapters;
- order / execution state;
- Tick / Quote / Book handling;
- replay and runtime lifecycle.

Useful for:

- challenging Trading Kernel design;
- identifying reconnect, sequencing, order-state and replay failure families;
- differential reasoning about adapter boundaries.

Not Authority for:

- OnlyAlpha canonical domain identity;
- StrategyRevision;
- execution truth;
- promotion;
- OnlyAlpha persistence model.

### Barter-rs

Relevant domains:

- strongly typed multi-venue trading engine;
- separate Instrument / Data / Execution / Integration libraries;
- mock MarketStream / Execution substitution for backtest and paper trading;
- centralized engine state;
- audit streams and non-hot-path state replicas;
- externally controlled trading enable/disable while market/account observation continues.

Useful for:

- LIVE runtime separation between observation and execution permission;
- projection / monitoring design that does not become Trading Authority;
- testing shared trading semantics with real versus mock external adapters;
- comparing modular Rust hot-path designs after semantics are already stable.

Not Authority for:

- OnlyAlpha Trading Kernel state machine;
- LIVE permission semantics;
- OnlyAlpha execution facts;
- persistence / promotion Authority;
- a requirement to rewrite Core in Rust.

### WonderTrader

Relevant domains:

- strategy signal versus execution separation;
- theoretical strategy positions versus aggregated execution positions;
- multi-account execution;
- target-position aggregation;
- trading/risk clutch mechanisms;
- market-data service and real-time execution architecture;
- long-lived Chinese broker/provider integration history.

Useful for:

- challenging Portfolio / Execution boundaries;
- LIVE observation-versus-execution safety design;
- identifying reconnect, resubscription, partial-cancel and session-identity failures;
- future QMT/CTP/XTP gateway certification.

Not Authority for:

- OnlyAlpha StrategyRevision;
- Portfolio truth;
- Broker state machine;
- LIVE safety policy;
- provider-neutral Core semantics.

### VeighNa / vn.py

Relevant domains:

- gateway/plugin ecosystem across Chinese and overseas brokers;
- App versus Gateway separation;
- CTA / portfolio / algorithmic / options trading modules;
- QMT/XTP/CTP integration experience;
- `vnpy.alpha` factor-expression and ML research workflow;
- data and execution operational patterns.

Useful for:

- plugin / gateway boundary review;
- QMT and CTP provider design;
- Chinese-market order/risk edge cases;
- comparing Alpha-expression ergonomics without transferring Research Authority;
- mining long-lived issue history for reconnect and provider defects.

Not Authority for:

- OnlyAlpha canonical domain;
- Calculation identity;
- Research Evidence;
- StrategyRevision;
- LIVE execution truth.

### TqSdk

Relevant domains:

- market-data and trading gateways;
- Diff-style state synchronization;
- Tick/Kline replay and backtest;
- reconnect/resubscribe behavior;
- multi-account trading;
- long-running Chinese futures sessions;
- Agent/Codex skill packaging and compact machine-facing documentation.

Useful for:

- Data Plane synchronization design;
- reconnect readiness and stale-state failure research;
- future CTP/futures certification;
- Agent documentation ergonomics;
- differential tests for Tick/Kline semantics where contracts align.

Not Authority for:

- OnlyAlpha runtime readiness;
- event identity;
- order replay semantics;
- Research/Backtest truth.

### QUANTAXIS

Relevant domains:

- QIFI-style unified account representation;
- QMT / CTP integration;
- Tick / L2 Order / Transaction data;
- ClickHouse market-data storage;
- Arrow / zero-copy / shared-memory transport;
- Python/Rust/C++ execution compatibility;
- factor expressions and distributed calculation.

Useful for:

- multi-language contract design after canonical semantics are frozen;
- QMT/CTP account and market-data comparison;
- future Arrow/shared-memory performance work;
- market-data schema and account-projection review.

Not Authority for:

- OnlyAlpha account identity;
- Market Data Revision;
- Trading Kernel implementation language;
- database integration boundaries.

### AKQuant

Relevant domains:

- Rust core with Python authoring surface;
- factor expression engine;
- walk-forward ML validation;
- complex orders such as OCO / bracket;
- streaming backtest output;
- golden tests for market/business semantics;
- performance-oriented calculation implementation.

Useful for:

- domain golden-test design for T+1, price limits, margin, options and order semantics;
- differential expression/calculation tests;
- later profiling-driven hot-path optimization;
- checking complex-order helper semantics against OnlyAlpha order-group contracts.

Not Authority for:

- OnlyAlpha Calculation truth;
- complex-order canonical identity;
- Strategy semantics;
- a requirement to use Rust.

### Qlib

Relevant domains:

- expression-oriented quantitative calculation;
- data / research / workflow separation;
- standardized research pipelines;
- factor and model research ergonomics.

Useful for:

- Calculation Graph / feature expression design;
- research workflow comparison;
- large-scale quantitative experimentation patterns.

Not Authority for:

- OnlyAlpha Research Evidence;
- Dataset identity;
- Qualification;
- Backtest or LIVE truth.

### KunQuant

Relevant domains:

- financial-expression graph optimization;
- code generation;
- common-subexpression elimination across factors;
- operator fusion and temporary-buffer reduction;
- SIMD / multithread execution;
- batch and streaming inputs;
- CPU/GPU backends.

Useful for:

- post-correctness physical optimization of large B3 candidate sets;
- preserving N logical Candidate identities while sharing physical calculation work;
- graph compiler / execution-plan research;
- profiling future Calculation hot paths.

Not Authority for:

- Candidate identity;
- Calculation semantics;
- Research Evidence;
- justification for premature JIT/GPU/compiler complexity.

### AlphaGen

Relevant domains:

- constrained symbolic alpha search;
- operator / feature search spaces;
- search/evaluator separation;
- factor-pool optimization.

Useful for:

- B3 symbolic factor search;
- search-space design;
- avoiding one-Python-file-per-formula designs;
- future factor-pool research.

Not Authority for:

- Candidate identity;
- Research metrics;
- Qualification outcomes;
- production factor admission.

### RD-Agent

Relevant domains:

- hypothesis → experiment → feedback research loops;
- specialized research roles;
- failure feedback;
- automated research iteration.

Useful for:

- Agent orchestration design;
- Experiment / Iteration lineage;
- structured research feedback loops.

Not Authority for:

- OnlyAlpha Experiment truth;
- Evidence;
- Qualification;
- LIVE progression.

### Vibe-Trading

Relevant domains:

- hypothesis-oriented research workflow;
- metadata-first Agent capability discovery;
- research registries;
- centralized data/factor guards;
- Agent context efficiency;
- research progress ergonomics.

Useful for:

- compact Agent-facing capability projections;
- B3 memory / novelty / progress design;
- centralized validation ideas.

Not Authority for:

- OnlyAlpha state machines;
- Evidence values;
- mutable factor/hypothesis status;
- LIVE control.

### AlphaEvo

Relevant domains:

- strategy mutation / retest loops;
- bounded mutation of a readable strategy representation;
- train/validation/test gap checks;
- walk-forward anti-overfit gates;
- full evolution-tree / trajectory records;
- explicit stop when generalization does not improve.

Useful for:

- B3 parameter-feedback and Agent-search ergonomics;
- controlled single-variable/small-scope mutation design;
- research-loop provenance and anti-overfit stop conditions;
- challenging a design in which an LLM rewrites an entire strategy every round.

Not Authority for:

- OnlyAlpha StrategyRevision;
- combined score/confidence/champion labels;
- Qualification PASS/FAIL;
- Agent promotion authority.

### AlphaSift

Relevant domains:

- deterministic screening plus optional LLM ranking;
- explicit data-source fallback chains;
- stale/fallback/source-quality metadata;
- saved-run T+N evaluation;
- read-only Agent/API surfaces;
- Agent-facing `SKILL.md` capability descriptions.

Useful for:

- external-data provenance and fallback semantics;
- Agent context / metadata design;
- ensuring stale cached data is not presented as current provider truth;
- later experiment-memory evaluation ergonomics.

Not Authority for:

- OnlyAlpha Dataset truth;
- freshness policy;
- LLM ranking truth;
- strategy/promotion decisions.

### QuantMind

Relevant domains:

- Qlib + RD-Agent + QMT product integration;
- factor mining and model training UX;
- Windows QMT Agent / WebSocket bridge architecture;
- Web/API/Engine/Trade/Stream product separation;
- production monitoring and preflight checks.

Useful for:

- competitor/product workflow comparison;
- Web productization;
- QMT gateway UX and operational design review;
- identifying where tightly integrated systems blur Research/Trading Authority so OnlyAlpha can avoid doing so.

Not Authority for:

- OnlyAlpha Research Engine;
- factor admission;
- QMT execution truth;
- service boundaries.

### Alphalens-family factor analysis

Relevant domains:

- IC / RankIC analysis;
- returns / quantile analysis;
- turnover and grouped analysis;
- factor diagnostics.

Useful for:

- Research Statistics coverage review;
- factor report completeness;
- validating analytical vocabulary.

Not Authority for:

- OnlyAlpha typed Statistics;
- Research Result membership;
- Qualification decisions.

### AlphaPurify

Relevant domains:

- factor preprocessing;
- winsorization / neutralization / standardization;
- IC / RankIC and quantile backtests;
- factor exposure / return attribution;
- factor correlation;
- cross-sectional weight/return traceability;
- high-throughput factor analysis.

Useful for:

- future Factor Preprocessing contracts;
- B3 Evidence vocabulary completeness;
- differential/oracle-style tests for neutralization and factor attribution;
- factor-pool / exposure analysis research.

Not Authority for:

- OnlyAlpha Research Statistics;
- preprocessing semantics unless explicitly adopted in a canonical contract;
- Qualification;
- backtest truth.

### Macrosynergy

Relevant domains:

- quantamental panel research;
- information-state-aware financial data conventions;
- out-of-sample signal/return research;
- panel normalization / z-score methods;
- signal, PnL and portfolio analysis separation.

Useful for:

- Research Integrity / temporal-availability design;
- future macro/fundamental/news data with `available_at` / vintage semantics;
- cross-sectional/panel research and OOS methodology review.

Not Authority for:

- OnlyAlpha Dataset temporal semantics;
- Point-in-Time truth;
- signal or PnL evidence.

### RQAlpha

Relevant domains:

- event-driven Chinese-market backtesting;
- modular account/risk/simulation/transaction-cost components;
- Point-in-Time financial data integration;
- A-share market rules and corporate actions;
- long-lived issue history containing data, persistence, adjustment and Instrument-model defects.

Useful for:

- historical failure research;
- A-share market-rule tests;
- corporate-action / adjustment immutability tests;
- transaction-cost-aware sizing tests;
- challenging provider-neutral Instrument and DataSource boundaries.

Not Authority for:

- OnlyAlpha Instrument model;
- adjusted historical data;
- portfolio persistence;
- trading cost semantics.

### QF-Lib

Relevant domains:

- event-driven strategy backtesting;
- tools to prevent look-ahead bias;
- flexible data-source selection;
- research summary/report generation.

Useful for:

- Research Integrity comparisons;
- look-ahead test design;
- report/projection separation ideas.

Not Authority for:

- OnlyAlpha temporal availability;
- Research Evidence;
- report metrics.

### RedTorch

Relevant domains:

- trading-management core and provider gateway separation;
- fault tolerance and long-running gateway operation;
- deliberate removal of unstable/nonessential one-stop features;
- master/slave gateway isolation;
- operational experience with bad provider timestamps and reconnect behavior.

Useful for:

- Core scope discipline;
- QMT/CTP gateway fault-domain design;
- provider-timestamp validation failure research;
- studying how a mature system reduces change surface after operational experience.

Not Authority for:

- OnlyAlpha node topology;
- provider timestamp truth;
- security/persistence implementation choices;
- a mandate to remove OnlyAlpha product capabilities.

### OpenCTP / CTPBee

Relevant domains:

- CTP-compatible provider surfaces across multiple simulated/real backends;
- extension of product/exchange enums while preserving protocol shape;
- small-core CTP trading/gateway integration;
- plugin/tool registration and backtest/live gateway usage.

Useful for:

- CTP provider compatibility research;
- testing how provider-specific enum extensions terminate at the plugin boundary;
- future CTP simulation/certification fixtures.

Not Authority for:

- OnlyAlpha canonical market enums;
- order state;
- Instrument identity.

### ZVT

Relevant domains:

- schema/domain-oriented record/query APIs;
- incremental data recording;
- REST API and standalone UI separation;
- QMT tick/data workflows;
- multi-market entity models.

Useful for:

- Web/API product ergonomics;
- data-recording workflow comparison;
- provider/data-source integration review.

Not Authority for:

- OnlyAlpha persistence model;
- public API contract;
- entity identity.

### vectorbt

Relevant domains:

- large candidate / parameter batch evaluation;
- vectorized execution;
- parameter broadcast and computational reuse.

Useful for:

- future physical execution optimization after B3 correctness is closed;
- identifying opportunities for shared subgraph / batch calculation.

Not Authority for:

- Candidate semantics;
- Research Evidence;
- Trading Kernel execution semantics.

### skfolio / Riskfolio-Lib

Relevant domains:

- portfolio construction;
- risk measures;
- turnover and transaction-cost constraints;
- walk-forward / purged validation patterns;
- factor-model-based portfolio research.

Useful for:

- future Portfolio Research and Risk validation.

Not Authority for:

- OnlyAlpha Portfolio state;
- live risk permission;
- execution state.

### Venue-native market-data specifications

Relevant domains:

- exchange-native Tick / Trade / Depth replay;
- historical feed reconstruction;
- provider sequence semantics.

Useful for:

- defining checks against official exchange archives and directly captured venue messages;
- replay / order-book reconstruction testing.

Not Authority for:

- OnlyAlpha Market Data Revision;
- canonical facts;
- Dataset Snapshot.

### exchange_calendars / pandas_market_calendars

Relevant domains:

- exchange sessions;
- holidays;
- trading-day boundaries.

Useful for:

- differential calendar certification when semantics are compatible.

Not Authority for:

- runtime Market Reference Snapshot;
- provider-specific trading permissions.

### Research-integrity references

This family includes projects and literature focused on:

- point-in-time data;
- look-ahead prevention;
- corporate-action/vintage handling;
- information-state-aware research data;
- null controls;
- multiple-testing governance;
- deflated performance statistics;
- falsification / pre-registration.

Current useful examples include `factor-qc`-style quality gates, look-ahead/PIT test projects, Macrosynergy, QF-Lib and null-control/falsification test references.

Useful for:

- Research Integrity closure;
- B3 search governance;
- leakage certification;
- negative-control tests;
- sealed-holdout governance.

Not Authority for:

- OnlyAlpha Dataset semantics;
- Statistics values;
- Qualification outcomes.

## Worker 执行与故障恢复

以下来源用于选择[回归场景](../testing.md#worker-验收场景)。已合入的修复、故障报告和设计提案分别标明，外部项目的权限、取数和重试策略不能直接用作本工程的验收标准。

| 工程与一手证据 | 能确认的行为 | 适用的 Worker 回归 |
| --- | --- | --- |
| Jesse [重复运行修复](https://github.com/jesse-ai/jesse/commit/8f80be79e9d7b067610565bb79f9fd56d12bf9f7)及[回归测试](https://github.com/jesse-ai/jesse/blob/8f80be79e9d7b067610565bb79f9fd56d12bf9f7/tests/test_research_runners.py#L750-L793) | 多个作业同时结束时，回传文件占住负责续租的线程。仍在计算的任务过期后被重复派发。修复拆出收尾工作，并保留失权进程占用的资源直到退出。 | 把候选整理、校验和管道等待移出续租路径。对仍在运行、已失权但未回收、已回收但尚在核验的任务分别记账。T4、T6 |
| Jesse [租约与进度拆分](https://github.com/jesse-ai/jesse/commit/0fe374b5aabdb3b517a10435260349908442eaef) | 宿主改名或容器重建后，原先按机器名判断归属会漏掉旧任务。修复分开记录心跳和进度。 | 每次启动取得新的 Worker 身份。慢进度只作诊断，数据库租约和当前 Attempt 裁决执行资格。沿用本项目租约策略。T3、T4 |
| Microsoft Qlib [并行训练 PR #435](https://github.com/microsoft/qlib/pull/435)、[条件认领](https://github.com/microsoft/qlib/blob/8a165037314818e6d6b93dc165841e5582063a74/qlib/workflow/task/manage.py#L265-L310)及[提交和归还](https://github.com/microsoft/qlib/blob/8a165037314818e6d6b93dc165841e5582063a74/qlib/workflow/task/manage.py#L354-L382) | 查找与置为运行中合并操作，异常会归还任务。所查版本的结果写入和归还仅按任务 ID 匹配。 | 借鉴条件认领。由源码推导反例，旧进程的异常清理也可能覆盖新持有者，需要给失败、取消及清理分支同等的所有权校验。这是设计检验，未认定 Qlib 发生该事故。T2、T3 |
| QuantConnect LEAN [#10091](https://github.com/QuantConnect/Lean/issues/10091) → [已合并 #10095](https://github.com/QuantConnect/Lean/pull/10095) | 单并发槽里第二项启动返回空 ID 或抛错，后续待处理项可能被丢弃。修复后继续处理队列。 | 单个 Run 启动失败只影响本次尝试。待处理、启动未决、运行中和收尾中分别核对。只借用调度案例，自动寻优不进入范围。T5 |
| LEAN [#9821](https://github.com/QuantConnect/Lean/issues/9821) → [已合并 #9835](https://github.com/QuantConnect/Lean/pull/9835) | arm64 环境直接回测可运行，调度器另启的程序却是 x86-64，最终只看到空结果。修复改变实际启动入口。 | 在真实父子进程链验证原 Generation、目标架构和实际映像。独立运行二进制成功只证明该入口。T5 |
| LEAN [#9927](https://github.com/QuantConnect/Lean/issues/9927)、[#10283](https://github.com/QuantConnect/Lean/issues/10283) 与 vn.py [#2586](https://github.com/vnpy/vnpy/issues/2586) | 分别报告进程被终止后缺日志、结果已发出但清理期间异常退出、异常后旧线程标记阻塞下一次回测。三项均按故障报告处理，不据此断定共同根因。 | 监督者分开记录子进程退出、结果完整性、回收证明和数据库发布。未回收不释放名额，已回收不残留忙标记。T5、T6、T9 |
| NautilusTrader [#5552](https://github.com/nautechsystems/nautilus_trader/issues/5552)、[首批零处理行修复](https://github.com/nautechsystems/nautilus_trader/commit/7778706814db54e991380c021c4514517cff6600)及[同键补批测试](https://github.com/nautechsystems/nautilus_trader/blob/1ed1c445e0c75cc85cc12417c9b9f77d20c257df/crates/data/src/replay/iterator.rs#L620-L760) | 前者报告某个订单簿事件在后批出现时，分批回放与一次回放结果不同。另一个独立修复用运行身份判断是否完成初始化。测试还校验了同键优先级和批次倒序。 | 研究验证首批只有预热行。回测验证收盘与下一开盘同刻、末根跨日交付。按原事件轴逐点比较，本期不新增订单簿能力。T7、T8 |
| NautilusTrader [跨进程恢复 RFC #5849](https://github.com/nautechsystems/nautilus_trader/issues/5849) | 提案列出需同时保全的策略、定时器、模拟交易所、订单、账户和数据游标。它没有证明跨进程恢复已经可用。 | [ADR 0151](../adr/0151-postgresql-business-publication-and-memory-work.md) 已确定有限作业从头重算。把上述状态作为重算核对项，避免实现半套检查点。T3、T8 |
| Freqtrade [#13508 维护者回复](https://github.com/freqtrade/freqtrade/issues/13508#issuecomment-5441819610)、[缓存说明](https://www.freqtrade.io/en/stable/backtesting/)和[前视检查](https://www.freqtrade.io/en/stable/lookahead-analysis/) | 入口文件不变时，导入模块变化可能沿用旧缓存。该 issue 按不计划修改关闭。文档另提示补齐行情后仍可能命中旧结果，并采用切片重跑检查前视。 | 保持入口名和标的不变，单独改变工件、参数、行情修订或规则。验证旧 Run 永远按原绑定重开。追加后缀检验因子和交易前缀，另设确实能触发决策的样本。T1、T8 |
| Qlib [多预测期切分](https://github.com/microsoft/qlib/blob/8a165037314818e6d6b93dc165841e5582063a74/qlib/workflow/task/gen.py#L307-L352)及 arch [两类区块抽样](https://github.com/bashtage/arch/blob/81d53389966a161aecbd20082a061a70fd1b220a/arch/bootstrap/base.py#L2339-L2466) | Qlib 把标签依赖的未来跨度显式计入切分。arch 将随机块长的平稳自助法与固定块长的移动区块法分开实现。 | 按每个研究区间排除跨界标签。复用现有统计库的精度和诊断能力，逐项核对 ADR 0147 的算法，禁止替换方法、默认种子或默许越界。T7 |

## MCP 传输与客户端恢复

适用领域为 Agent 工具、调用授权和失联恢复。用于选取协议与故障用例。业务授权、命令身份和正式发布以[产品传输契约](../architecture/product-transport-contracts.md)为准。

| 来源 | 设计与已知问题 | 工程约束与验证 |
| --- | --- | --- |
| [Codex 0.177.4 协议选择](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/rmcp-client/src/protocol_mode.rs#L26-L43)、[握手版传输](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)和[新版版本机制](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning) | 默认客户端仍使用握手。新版逐请求能力发现改变了初始化方式。 | 锁定握手版本，核对实际协商、授权后工具清单和调用结果。拒绝混用逐请求版本和握手版。 |
| rmcp [#733](https://github.com/modelcontextprotocol/rust-sdk/issues/733)、[恢复修复 #743](https://github.com/modelcontextprotocol/rust-sdk/pull/743)、[断开传播 #967](https://github.com/modelcontextprotocol/rust-sdk/pull/967) | 失效会话可能触发重新初始化与重发。断流可中止 SDK 等待。 | 使用无会话的单次 JSON 答复。业务拒绝用工具错误表达。核对断开前后原命令回执、同一尝试和固定发布。 |
| [重复单值头 #1668](https://github.com/modelcontextprotocol/rust-sdk/pull/1668)、RustSec [Host 校验](https://rustsec.org/advisories/RUSTSEC-2026-0189.html)、[未知工具缓存](https://rustsec.org/advisories/RUSTSEC-2026-0461.html)和[客户端响应上限](https://rustsec.org/advisories/RUSTSEC-2026-0462.html) | 回环服务仍需验证来源。输入和输出都可能导致资源耗尽。 | 使用锁定的官方 SDK，按真实地址校验 Host。回归重复头、未知工具、超限与嵌套重复键。报告复用宿主预算，客户端保留有界读取。 |

## How to extend this registry

Add a reference only when at least one concrete domain question is identified.

Each new entry should state:

```text
Relevant domains
Useful for
Not Authority for
```

Do not add projects merely because they are popular or adjacent to quantitative finance.

When a reference produces a durable failure lesson, summarize the lesson in `docs/engineering/failure_patterns/` rather than growing this registry into an issue archive.
