# ADR 0115: Private Quant Asset Identity, Version, Admission and Release Contract

- Status: Accepted
- Date: 2026-09-03 (amended 2026-09-04)
- Related: ADR 0097, 0098, 0110, 0112, 0113, 0114

> 私有资产以 [ADR 0129](0129-private-l3-l4-database-native-architecture-freeze.md) 规定的数据库草稿与不可变版本为准。Git 和发行包可记录来源，不能单独授予准入、晋级或执行权限。

## Decision

The lifecycle has distinct, non-substitutable authorities:

| Identity | Authority | Meaning |
|---|---|---|
| Git commit SHA | Git | optional source provenance |
| Experiment identity | private authoring workflow | one isolated mutable candidate context |
| Asset semantic version | Calculation or L4 authoring contract | one immutable mathematical or strategy-authoring meaning |
| Implementation fingerprint | Calculation implementation contract | exact executable implementation |
| Provider version | quant-asset provider | exact admitted provider content generation |
| Distribution version | package/release system | immutable distribution provenance |
| Catalog generation fingerprint | quant-asset catalog | exact validated provider set available to new work |
| StrategyRevision fingerprint | verified Strategy Freeze | sole exact runtime Strategy identity |

Git HEAD, a branch, filename, module path, source path, package version, provider, catalog, or any `latest` alias cannot substitute
for another layer. Research outcomes remain authoritative OnlyAlpha Evidence. A private repository cannot mint StrategyRevision or
acquire LIVE authority.

Production private asset IDs use `private.factor.<name>` for L3 and `private.strategy.<name>` for L4. Asset semantic versions are
positive integer strings. The same asset ID and semantic version denotes the same canonical semantic payload forever. A formula,
parameter meaning, input/output meaning, missing/warmup policy, execution-shape meaning, hypothesis interpretation, referenced
Calculation identity, Strategy parameter, eligibility/selection, entry/exit, or canonical input-contract change requires a new
asset semantic version. A performance refactor, packaging change, checkpoint repair, or bug fix that restores already-declared
semantics may retain that version, but changes exact implementation and provenance identity.

The preferred provider identities are `private.onlyalpha.alpha` and `private.onlyalpha.strategies`. Provider versions are
monotonically increasing positive integer strings, not SemVer. Any admitted content or implementation change requires a provider
version change; semantic change additionally requires an asset semantic-version change. The same provider ID and version may never
identify different content. Deterministic admission gates reject unchanged versions with changed content as
`PROVIDER_VERSION_REQUIRED`, unchanged asset ID/version with changed semantic payload as `SEMANTIC_VERSION_REQUIRED`, and a provider
version change over identical content as `UNNECESSARY_PROVIDER_VERSION_CHANGE` unless a separately accepted exceptional policy
exists.

发行身份、内容身份和业务语义版本分别核对。相同内容重新打包不改变数学语义。实验可以编辑，复现实验时必须绑定明确的输入、定义、参数和工件。只有经正式发布和准入的版本才可供作业消费。运行时绑定精确的类型和语义版本，不以文件路径、说明文字或动态研究结果决定资产身份。

Engineering admission proves contract, determinism, identity, provenance, package/discovery correctness and applicable
RESEARCH/TRADING/checkpoint equivalence. It is distinct from future evidence-backed Alpha qualification. Source repositories may
retain hypotheses and static explanation but do not store current IC, Sharpe, backtest status, qualification snapshots or a second
Factor/Strategy status database as operational truth.

发行和准入证据保留确切工件摘要、提供方身份、版本、内容指纹、已准入资产清单及实际验证的运行环境。已绑定的工件不得覆盖。切换或回退只影响新工作，已有工作保持原代际与修订。缺少对应工件时拒绝执行，不能以新版本补位。

Deprecation is authoring guidance and does not mutate identity. Retirement omits an asset from a new Provider generation while its
historical artifacts remain exact and addressable. No successor alias or `latest` resolution is introduced.

## Rejected alternatives

- Git HEAD, branch, path, module, filename or latest package as semantic or runtime authority.
- SemVer semantics for asset/provider meaning or equality between distribution and provider versions.
- Releasing every mutable Agent experiment as a formal Provider generation.
- Private Calculation/Strategy execution SPIs, a Factor/Strategy graph, Feature Store or status database.
- In-place module reload or rebinding active work during hot plug/rollback.
- Committing dynamic Research outcomes as private source truth.
- Falling forward to the nearest/newest implementation when exact historical artifacts are missing.
