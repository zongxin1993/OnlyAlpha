# ADR 0148: Manual strategy admission for experimental Backtest

- Status: Accepted
- Decision: owner explicitly approved the normal Backtest path without a Research report on 2026-11-02.
- Constitution Impact: NO
- Related: ADRs 0097, 0098, 0099, 0118, 0133, 0141, 0142.
- Owning contract: [Manual Backtest strategy validation](../manual-backtest-strategy-validation.md).

## Decision

An owner may select a published exact Factor Revision, define a Strategy and prepare an experimental BACKTEST without first creating a Research Run or Research Result. Research Candidate Freeze remains supported, but is no longer the exclusive source of a frozen Strategy. This refines only the Research-exclusive Backtest prerequisites in the related ADRs; it does not change Strategy semantic identity or introduce another Freeze, Qualification, Promotion or execution authority.

The existing Backtest preparation task first pins the exact authoring revisions, immutable Dataset and Runtime Generation. The existing numerical and native calculation owners validate the complete decision graph, exact RESEARCH/TRADING implementations, required P9 corpus and checkpoint restoration. Positive termination of every original numerical child precedes publication of real strategy execution-validation evidence. This technical verification creates no Research Run, Target, Statistics, confidence interval, profitability claim or simulated trading result.

The same Freeze publisher consumes an opaque verified validation proof and records a `MANUAL_BACKTEST` origin outside the unchanged Strategy fingerprint. The same Qualification evaluator consumes typed `STRATEGY_VALIDATION` evidence under `MANUAL_STRATEGY_TO_BACKTEST`; the same Promotion ledger grants only BACKTEST admission. A manual origin cannot claim a RESEARCH predecessor or obtain SIM/LIVE admission. Existing Research facts retain their exact meanings and are not translated into manual evidence.

Accepting preparation is not accepting a Backtest Run. The task may materialize inputs and validate executable semantics before trading admission. READY requires the original validation, Freeze, Qualification, Promotion, Dataset, model and Runtime proofs. A separate normal Web confirmation creates the original reserved Backtest Run. Cancellation or an uncertain outcome never permits a replacement identity or discards already published immutable facts.

## Evidence and reuse

Validation has one immutable artifact owner and an append-only publication-occurrence reference to the original preparation. The reference authenticates publication by the actual joined producer; an orphan file or a JSON assertion of successful termination is insufficient. Historical readers re-open the exact original authoring, Dataset, implementation, Runtime and physical witnesses. Preparation output JSON is progress metadata rather than a grant.

The canonical Qualification source inventory fully verifies manual evidence. A manual rejection is not a Research-result failure and does not invent a Research novelty facet. Reusing an existing BACKTEST admission requires its actual owning proofs and exact immutable Strategy; a repeated preparation does not invent a BACKTEST-to-BACKTEST promotion.

This slice reuses the Rust backend and Trading Kernel, existing calculation SDK, PostgreSQL/immutable stores, Ant Design and ECharts. It introduces no alternative Backtest engine, numerical engine, environment or external service. The initial product scope remains the approved single-instrument BTCUSDT one-minute profile. Research product improvements and SIM/LIVE are outside this delivery.

## Rust Backend 的手工策略准入

一期 3.3 的入口为认证宿主的 [Research operator](../../src/admission/operator.rs)。手工双均线回调沿用原作者修订、精确参数构建和已安装 ELF。准备时用独立验证进程在实际窗口核对向量计算、事件推进、因果前缀和恢复，关闭下单能力。验证成功且原进程已回收后，同一 PostgreSQL 事务保留验证原件、首份策略表示、手工冻结、资格授予和准备结果。首次授予必须按 `manual-backtest/1` 重评。复用时独立核验首次授予和本次冻结。

[迁移 0098](../../database/postgres/migrations/0098_manual_backtest_evidence.sql) 让已有事实的拥有者保存原件。资格决定与 Research 来源共用连续序号。重开手工验证、冻结和资格时须核对完整正文与原关联。运行确认单独消费原未来命令和预约身份。现货执行使用统一 Runtime、模拟券商和清单 V3 的两套组件，当前 Worker 仅交付内存候选。准备取消、原件重开及执行条件以[手工准备契约](../manual-backtest-strategy-validation.md)为准。
