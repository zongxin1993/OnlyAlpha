# ADR 0106 — Universal Spot/Futures Research and Backtest Sequencing

- Status: **ACCEPTED**
- Date: 2026-09-01
- Decision maker: repository owner
- 适用范围为通用现货与期货研究、回测的建设顺序，不授予实盘权限。

## Decision

After the existing Spot foundation, use this construction order:

```text
Existing Spot foundation
→ Universal Spot/Futures Research + Backtest semantic closure
→ Binance USD-M Research/Backtest conformance plugin
→ Cross-market conformance with a synthetic non-Binance Futures product
→ later Web / SIM / LIVE / QMT / CTP / Agent work
```

实施依赖见[建设路线图](../roadmap.md)。

## 适用边界

生产实盘的首个目标仍按 [ADR 0099](0099-binance-spot-first-golden-vertical-and-provider-sequencing.md) 执行。以下职责在不同市场保持一致。

```text
Strategy Revision
→ immutable strategy meaning

Market Product
→ compiled market/economic policy and composition identity

Trading Kernel
→ universal deterministic state transitions

Position / Margin / Account
→ their respective canonical mutable-state authorities

Broker
→ execution observations; never account or position authority

Dataset Snapshot
→ immutable Research/Backtest input identity

Provider Plugin
→ provider DTOs, protocol, reference normalization, and provider-field translation
```

There must remain one Backtest Runtime and one Trading Kernel. No Spot/Futures engine split and no provider-specific Core branch is authorized.

## Compatibility and migration constraints

- Existing `OnlyOffset` compatibility may remain only as an input/serialization compatibility surface normalized into one canonical execution intent.
- Semantic changes to public snapshots, persisted state, Dataset manifests, broker requests, compiled policy fingerprints, or execution support decisions require explicit schema/version increments and deterministic migration or fail-closed rejection.
- Existing Spot behavior must remain a regression contract.
- Provider-exact liquidation is not inferred or approximated; unsupported behavior fails closed.

## Consequences

### Benefits

- establishes universal derivative economics before provider-specific expansion;
- makes Binance USD-M a conformance implementation rather than Core architecture;
- provides a non-Binance Futures proof against provider leakage;
- keeps later SIM/LIVE work on the same canonical semantics already exercised by Backtest.

### Costs and risks

- touches high-risk public contracts, execution, accounting, persistence, and identity surfaces;
- requires explicit compatibility migrations and bounded Independent Review;
- delays the previously preferred QMT Market Data sequencing point without removing that target.

## Acceptance record

On 2026-09-01 the repository owner explicitly authorized continuation after reviewing the proposed sequencing gate. The accepted decision applies only to the precise partial supersession above. Historical decisions remain unchanged except for non-destructive cross-references.
