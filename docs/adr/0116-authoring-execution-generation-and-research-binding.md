# ADR 0116: Authoring Execution Generation and Research Binding

> 研究执行的进程编排归 [Backend](0142-library-product-boundaries-and-independent-releases.md)。代际选择、工作认领与研究证据分别核验。

- Status: Accepted
- Date: 2026-09-04
- Related: ADR 0075, 0086, 0088, 0090, 0108, 0110, 0112, 0115

> 根据 ADR 0129，私有因子以数据库中的不可变修订和来源指纹绑定。
> 代码所在目录不能代替执行工件，提案来源也不能证明实际执行代际。
> 工作认领必须在同一事务中检查代际资格。

## Context

候选版本的来源与实际执行环境须分别证明。
研究输入绑定原始修订、精确实现及目录代际。
宿主须核对运行中的工件、能力和代际。
只持有候选描述文件不能取得工作执行权。

The missing fact is neither Calculation semantics nor another Research result. It is the immutable process-composition fact that
selects which exact executable Provider set may claim and execute a Run.

## Decision

OnlyAlpha defines an immutable **Authoring Execution Generation**. Its fingerprint derives from the exact source Snapshot,
candidate artifact/content, Candidate Provider identity/content, complete Catalog generation and the OnlyAlpha execution-contract
version. Operational paths, hostnames, PIDs, branch names and worker IDs are excluded.

The authorities remain separate:

| Fact | Authority |
|---|---|
| source revision/tree | immutable database revision and verified source fingerprint |
| candidate executable content | verified candidate artifact/Provider content |
| authoring execution generation | generation admission service |
| Run/Attempt/lease | existing Research Product/PostgreSQL authority |
| Research Result/Evidence | existing immutable Research stores |
| StrategyRevision | verified Strategy Freeze |
| Runtime Catalog activation | deployment/Catalog authority |

A Product Research Run carrying authoring provenance must bind one exact execution-generation fingerprint. A normal production
Research Worker may claim only Runs without an authoring generation. An authoring Worker may claim only Runs whose generation
fingerprint equals its verified process generation. Claim filtering occurs inside the existing transactional Attempt authority;
claiming first and rejecting later is forbidden because it would consume another generation's retry budget.

产品宿主负责执行代际和精确工件核验。内核仅消费明确的代际身份、选取条件与已核验的输入。Git、文件路径和运行环境不能代替业务身份。私有资产按 [ADR 0129](0129-private-l3-l4-database-native-architecture-freeze.md) 绑定数据库修订。

本地或部署环境均需核实原始代码、实际工件、提供方内容和精确目录代际。运行路径不参与语义身份。

The Worker validates its generation before presence registration or claim. It then establishes one immutable Calculation registry
for its process lifetime. Restart reconstructs the same generation from its immutable manifest and exact source/artifact; missing,
dirty, mismatched or corrupt input fails before claim. Active Runs are never rebound. A new generation is available only to new
Runs.

Admission may reuse Research Evidence only when the materialized/admitted candidate has the same semantic identities and executable
Provider content fingerprint as the researched generation. Any content drift requires a new generation, Run and Evidence. Release,
Catalog activation and Strategy promotion remain separate transitions.

Research-to-Runtime continuity means preserving the exact StrategyRevision, Calculation semantic identities, implementation
fingerprints and Catalog binding across a new immutable Runtime generation. It never means promoting a worktree, reusing the
authoring process as LIVE, mutating modules in place, or granting an Agent activation authority.

## Consequences

An Evidence reference now has a causal execution binding rather than only a matching provenance assertion. Normal and authoring
Workers can safely share the existing Run/Attempt tables because the transactional claim predicate prevents cross-generation
execution. The new component adds deployment and artifact-lifecycle work, but creates no second Calculation SPI, Research engine,
Run store or Evidence authority.

## Rejected alternatives

- Trusting client-supplied provenance without a Worker generation check.
- Claiming any Run and failing it after discovering a generation mismatch.
- Loading Git paths or arbitrary Python modules in Core or the HTTP server.
- `PYTHONPATH` mutation, `importlib.reload`, or active-process module replacement.
- Treating the authoring Worker, worktree, PR or artifact path as StrategyRevision or Runtime authority.
- Automatically promoting Research PASS to Catalog, SIM or LIVE activation.
