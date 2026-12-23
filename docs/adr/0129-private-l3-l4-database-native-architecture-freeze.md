# ADR 0129: Private L3/L4 Database-Native Architecture Freeze

- Status: Accepted
- Date: 2026-09-17
- Related: ADR 0110, 0112, 0115, 0116, 0117, 0118, 0120–0128
- Constitution Impact: NO

## 决策

私有因子与策略的草稿和不可变修订由 PostgreSQL 持久化。源码仓库和发行包可提供导入、导出与来源证据。研究、资格、准入、目录、执行代际与策略冻结仍分别核验。

### Authority change

| Fact | Authority after ADR 0129 | Not an Authority |
|---|---|---|
| Private L3/L4 Asset, Draft and Revision authoring content | PostgreSQL-backed Private Asset Authority | Git repository, package, Web cache, Agent memory |
| L3 source identity | immutable Revision source fingerprint | filename, path, branch, package version |
| L3 API meaning | exact versioned L3 API Contract and fingerprint | adapter implementation or current installed code |
| L3/L4 scientific result | existing Research/Evidence authorities | Asset, Draft, Revision, Registry or Search Projection |
| Qualification | existing Qualification authority | Agent confidence or mutable asset status |
| admitted capability set | Factor Registry / Provider Snapshot and existing Catalog Generation authorities | Search Projection, current/latest lookup |
| executable bytes and process composition | existing Distribution/Runtime Generation authorities | database source text, Git checkout, active Catalog pointer |
| L4 runtime strategy identity | existing Strategy Freeze / StrategyRevision authority | L4 Draft, Revision, path, package or display name |

### 因子与策略内容

按 [ADR 0150](0150-product-layout-and-programmable-quant-assets.md)、[ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0154](0154-declarative-indicator-factors.md)，因子以单一标量表达式编写，多个信号用组清单组合。策略以 Python 或 Rust 编写回调，通过已核验的 WASM 工件或受信任的 Rust 原生入口承载。

下文的 L3 与 L4 表示因子与策略资产的语义层级。资产分类不授予执行能力，不能用来选择 WASM 的宿主权限。

### L3 Asset, Draft and Revision

The conceptual objects are:

- `PrivateL3Asset` answers **what Factor is this?** It owns stable asset identity and semantic-version intent, not mutable source or
  Research outcome.
- `PrivateL3Draft` is a mutable authoring workspace for Web/Agent and human editing. It is not immutable scientific truth, admitted
  runtime content, a Factor Registry entry or a Strategy identity.
- `PrivateL3Revision` is immutable exact content. Any semantic source/definition/API-binding change creates a new Revision. Failed
  validation, Research or qualification does not delete the Revision or rewrite its history.

Draft-to-Revision publication is an immutable content transition. Revision creation does not imply validation, Qualification, Admission,
Catalog availability or Runtime availability.

### L3 identity separation

The following identities are distinct and must never be substituted for one another:

```text
Factor ID
Asset Semantic Version
Authoring Revision
Source Fingerprint
Implementation Fingerprint
L3 API Contract Version
L3 API Contract Fingerprint
L3 API Adapter Implementation Fingerprint
Catalog Generation
Runtime Generation
```

In particular:

```text
Revision != Semantic Version
API Version != Semantic Version
Source Fingerprint != Implementation Fingerprint
L3 API Contract Fingerprint != L3 API Adapter Implementation Fingerprint
Catalog Generation != Runtime Generation
```

An L3 Revision binds one exact API Contract version and fingerprint. Runtime work additionally binds the exact source fingerprint, API
contract identity, adapter implementation fingerprint and Runtime Generation. A bug fix that restores the declared API semantics may
retain the API version while changing the adapter implementation fingerprint; a logical API change requires a new API version.

### 验证、冻结与执行

因子定义绑定输入、参数、输出、精确接口和已认证算子。草稿只供编辑。版本发布、规则校验、参数认证、可执行代际、研究证据和资格分别核验。验证失败必须保留所选修订与具体失败原因，不修改已冻结版本。

策略草稿与不可变版本由 PostgreSQL 管理。策略冻结时核实精确因子修订、参数、回调接口、实际工件、数据范围以及权限。只有经正式验证与冻结的策略修订可提交给 Runtime。Agent 或浏览器提供的声明不能替代工件与准入证明。具体见[策略契约](../strategy.md)。

### Factor Registry and Search Projection

The future **Private L3 Factor Registry** is an authoritative query boundary for:

```text
What admitted Factors/capabilities do we have?
```

It may expose exact asset, Revision, semantic-version, API, capability and admission references. It does not own Research outcomes,
dynamic metrics, Qualification PASS/FAIL, Experiment Memory or Runtime activation. It is not implemented here.

A separate rebuildable **Factor Search Projection** is optimized for summary-first discovery. It may project category, description,
rationale, tags, input/output roles, parameter descriptors, operator/capability descriptors and exact admission/qualification
references. It may be rebuilt or discarded and is never Factor Authority. A missing or incomplete projection cannot certify absence,
equality, novelty or qualification.

The permanent knowledge separation is:

```text
Factor Registry   → what assets/capabilities exist
Experiment Memory → what was tried (ADR 0127 projection)
Research Evidence → what scientifically happened
Qualification     → what formal policy decision was made
```

Similarity is advisory. Similarity is not equality, and a Search Projection is not a scientific or runtime authority.

### AI reuse-first retrieval and generation

Agent discovery is bounded by the formal Product API. Agents MUST NOT directly query PostgreSQL, private JSON stores, source paths or
internal objects as an authority path. Future versioned Product operations may provide exact summary, metadata and source reads,
as well as Draft/Revision lifecycle commands, but route names are deferred.

The retrieval order is fixed:

```text
REUSE
↓
COMPOSE
↓
PARAMETERIZE
↓
GENERATE_NEW_L3
```

Conceptual decisions are `REUSE_EXISTING`, `COMPOSE_EXISTING`, `PARAMETER_SEARCH` and `GENERATE_NEW_L3`. Generation requires positive
capability-gap evidence such as no existing Factor, no suitable symbolic composition and no suitable parameterized variant. The
planner does not generate code merely because a model can generate code.

Normal discovery is summary first, metadata second and source last. Source retrieval is exact and permission-checked; it is not a
bulk source dump or an execution path.

### L3 generation, validation, Evidence and Admission

The intended L3 lifecycle is:

```text
Hypothesis
→ exact Registry/Memory/Evidence retrieval
→ reuse / compose / parameter checks
→ capability-gap evidence
→ Factor Definition
→ generate one declarative factor expression
→ PrivateL3Draft
→ immutable PrivateL3Revision
→ static/API/determinism validation
→ Research
→ Evidence
→ Qualification
→ Admission
→ Factor Registry / Provider Snapshot
→ Catalog Generation
→ exact Runtime Generation binding
```

L3 Definition precedes source generation and owns identity intent, category, economic rationale, inputs, outputs, parameters, required
API version and semantic description. The source implements that Definition; it does not redefine the metadata. Failed revisions remain
discoverable as exact failure knowledge through their owning Search/Experiment/Evidence/Qualification authorities where applicable.

No generated output jumps directly from Draft or Revision to Runtime. `Revision != Admission`, `Admission != Qualification`, and
`Qualification != Promotion`.

### Historical Replay and Migration

Historical Research, Evidence, Qualification, Catalog and Runtime references remain bound to exact immutable identities. A runtime must
resolve the exact Private L3 Revision/source fingerprint, API Contract version/fingerprint, adapter implementation fingerprint and
Runtime Generation; it must never select a latest or semantically nearest Revision.

An L3 API V1-to-V2 migration creates new immutable Revisions and never mutates historical source. It may retain the Factor semantic
version only when exact semantic equivalence is proven and the owning identity contract permits that change; a mathematical or
canonical input/output meaning change requires a new semantic version. A source or adapter bug fix that restores the declared API
meaning may change implementation identity while retaining API V1.

L4 Definition changes create a new immutable L4 Revision and go through a new Strategy Freeze when they change strategy semantics.
Existing StrategyRevisions, Evidence, Catalog Generations and Runtime Generations retain their exact historical references. Missing,
corrupt or ambiguous historical source/API/adapter/runtime closure fails closed; no fall-forward or silent migration is allowed.

### PostgreSQL, security and deployment scope

PostgreSQL is the intended Private L3/L4 authoring and Revision Authority. This ADR does not freeze DDL, table names, migrations,
indexes, FTS/JSONB/vector design, tenancy model or physical storage layout.

The following security boundary is permanent:

```text
DB read permission != code execution permission
```

读取数据库不授予执行任意内容的权限。因子经声明式编译及因果校验，策略按工件身份、隔离边界和资源预算执行。平台扩展和外部市场插件按各自契约装配。权限、运行代际和准入见 [ADR 0116](0116-authoring-execution-generation-and-research-binding.md)、[ADR 0117](0117-immutable-distribution-runtime-generation-and-new-work-activation.md) 和 [ADR 0155](0155-unified-json-schema-and-wasm-plugin-host.md)。

## Explicit invariant list

```text
Private L3 Authoring Authority != Git Repository
Private L3 Revision != Factor Semantic Version
Private L3 Source != Runtime Authority
Private L3 API Contract != L3 API Adapter Implementation
Same L3 API Version = Same Logical Contract Forever
Search Projection != Factor Authority
Factor Registry != Experiment Memory
Experiment Memory != Research Evidence
Similarity != Equality
Draft != Revision
Revision != Admission
Admission != Qualification
Catalog Generation != Runtime Generation
Current Runtime Compatibility != Historical Replay Compatibility
Latest != Authority
```

## Required proof direction for future implementation

Future implementation tasks must derive their Authority state space and proof matrix from this ADR plus the owning ADRs before freezing
schemas or code. They must distinguish applicability, completeness and exact equality; treat missing proof as incomplete rather than
non-match; and cover Draft/Revision, validation failure, Admission, Qualification, exact source/API/adapter/runtime binding, recovery,
historical replay and no-fall-forward mutations. No implementation task may claim this ADR's architecture is implemented merely because
the ADR is accepted.
