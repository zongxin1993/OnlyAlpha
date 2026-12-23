# ADR 0149: Market Integration Plugin Taxonomy

Status: Accepted

Date: 2026-11-04

## Decision

Organize `plugs/` around three independent responsibilities. Align each
project directory and its applicable Cargo package and Python distribution
names with the following patterns.

| Responsibility | Name |
| --- | --- |
| Market rules | `onlyalpha-market-<market-family>` |
| Broker access | `onlyalpha-broker-<provider>` |
| External data access | `onlyalpha-data-source-<provider>` |

Market rule libraries are organized by market family. Use one
`onlyalpha-market-crypto` package with spot and derivatives modules. Reuse
common rule implementations. Represent exchange and instrument differences
with parameters carrying source and version. Separate behavior only where
parameters cannot represent a demonstrated difference. Keep each Market
Product's semantic identity and exact executable artifact binding.

Keep Binance broker and data source integration in separate provider
packages. Broker integration owns private account and execution protocol
handling. Data source integration owns retrieval and decoding of public
market and reference data. Market rules interpret those inputs and apply
the applicable versioned policies. The data source category also covers
fundamentals, financial statements and macroeconomic data.

内置算子归 `crates/operators`。指标与其他因子共用声明式资产，研究标签使用 `TargetExpr`。具体约束见 [ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0154](0154-declarative-indicator-factors.md)。市场、券商和数据源的分类不改变运行时工件身份、依赖方向或恢复要求。
