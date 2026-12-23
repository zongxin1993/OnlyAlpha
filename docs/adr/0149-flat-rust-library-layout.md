# ADR 0149: Flat Rust library layout

- Status: Accepted
- Date: 2026-11-04
- Owning architecture: [Repository and product boundaries](../repository-product-architecture.md).

## Decision

Use one root Cargo workspace. Each reusable Rust library has a direct directory under `crates/`, named for its
responsibility. Cargo package names retain the `onlyalpha-` prefix. Kernel membership follows semantic ownership
and permitted dependencies. Rust sources in reusable crates and concrete Rust plugins use their package-local `src/` directories.

- `onlyalpha-runtime` owns the reusable durable Execution session, checkpointing and verified replay. It depends on
  `onlyalpha-execution`. Backtest remains an independent consumer of Runtime.
- `onlyalpha-market-data` owns pipeline composition and includes the state and delivery modules. Keep construction in
  `onlyalpha-market-data-construction` so Strategy and plugins can use it without importing the pipeline or Calculation.
- Preserve the other library responsibilities and independent dependency and source closure checks.

目录组织不改变计算语义、发行归属、产品准入与工件身份。
