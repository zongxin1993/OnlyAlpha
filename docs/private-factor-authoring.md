# 私有因子编辑、确认与发布

## 草稿与不可变版本

[因子确认服务](../src/factor_confirmation.rs)区分 Agent 的受限提案权限、人的确认、草稿保存和显式发布。系统保留提案来源、版本、命令、草稿和展示信息的精确绑定。确认前核实主体、授权、有效期、使用额度与所选内容。保存草稿或修改展示信息不能执行策略、发起研究或授予交易资格。

- 因子稳定身份与名称、用途分开。名称和用途按[展示身份](product-display-identity.md)维护。版本说明随对应版本保存，改名不重写已冻结内容。
- 编辑基于读取时的草稿或展示信息指纹。并发修改时保留本地输入，读取新版本并显式解决冲突，不自动覆盖。
- 同一主体、命令与意图只能产生一份正式结果。响应不确定时查询原命令和回执，不能用最新草稿推测先前发布是否成功。
- 发布创建不可变版本。构建与精确参数认证见[因子程序](factor-program.md)，研究使用的输入须满足[准备契约](research-factor-input-preparation.md)。筛选或搜索命中不能证明可执行。

### 按原提案人工复核

[私有因子操作](architecture/product-transport-contracts.md#私有因子操作)将所有者与提案服务分开认证。所有者授权后，服务按原会话读取编辑基线。登记时原样带回 `expected_proposal_fingerprint`、`expected_revision_fingerprint`、`expected_draft_fingerprint` 和 `expected_display_fingerprint`，没有对应记录的字段也要显式传 null。每份候选只含一个声明式资产及名称、用途、假设。原文按其资产名经正式编译器校验。

所有者按登记命令复核原文、摘要、规范表达式及原事件。对照 `bases` 和 `current_bases` 时，前者保留登记时所见的上一份提案，后者可能已指向本提案或更新提案。只有当前提案且草稿、展示与父版本仍符合原基线时才能确认。保留确认回执，在决定发布时另用新命令绑定该回执的全部字段。若原响应丢失，先查原命令。

### 在已发布因子上继续修订

[提案服务](../src/factor_confirmation/proposals.rs)按所有者、获授权的服务主体和原会话确定同一因子。每次提案提供新的事件证据。首次发布前，`StageFactorProposal.expected_revision_fingerprint` 为 `None`。已有发布时，填写读取时的版本指纹，并分别提交原提案、草稿和展示信息指纹。提案可以多次修改，上一份提案与上一份已发布版本各有独立身份。

登记和人工确认都复查读取基线。确认只保存草稿，发布仍需独立的人工命令。[发布服务](../src/factor_confirmation/authoring.rs)在同一事务内复查草稿及当前版本，将确认时的基线写为新版本的父指纹，然后推进当前指针。首版没有父版本。期间若已有其他发布，即使草稿内容相同，也要重新读取基线并确认。原命令的精确重放仍查回原回执。

读取历史版本时，系统沿该版本的父链逐项核对同一所有者、因子、原确认、发布命令、回执和声明原文。父版本缺失、重复或关联不符时拒绝交付。发布新版本不会改变旧版本的研究、策略绑定和已签发的认证。新版本须按其修订与精确参数另行核对 READY。

## 对话与页面

[对话式研究](conversational-factor-research.md)把因子确认与研究确认分开。页面应明确展示将保存的表达式、所需数据和参数。发布、构建、研究授权及报告分别显示状态。详情按确切版本读取，草稿不能混入已发布目录。缺失、无权、读取失败与确认无匹配分别提示。

具体操作、错误和原命令查询以[正式接口](architecture/product-transport-contracts.md)为准。规划中的[工作台](architecture/web-workbench.md)通过生成的客户端访问后端。

## Structured contract editing target

按 [ADR 0144](adr/0144-private-factor-forms-and-lossless-contract-editing.md)，所需数据、可调参数和计算结果分别提供普通编辑与高级 JSON 视图。这些视图的字段必须来自正式资产契约。只有能无损表示的部分才可使用表单编辑。

### 字段与默认值

| 分区 | 编辑约束 |
| --- | --- |
| 所需数据 | 显示声明的字段和类型，不能隐式绑定数据集、标的或来源。 |
| 可调参数 | 参数定义和运行时参数分开。只展示契约允许的类型、默认值与限制。 |
| 计算结果 | 每个因子仅一个标量表达式和输出端口。多信号由独立因子和组清单组合，不能在同一因子上增加输出行。 |

创建时的默认值不能用来改写读取到的内容。字段缺省、显式空值和有效的零值分别保留。

For a new default value, INTEGER uses an exact integer literal within the ordinary editor's safely representable range;
DECIMAL uses a finite exact decimal string (e.g. `"0.10"`, preserving its spelling); BOOLEAN uses true/false and STRING uses
literal text. Do not round, coerce or use binary floating point. Reading existing values retains their original JSON type,
including integer versus numeric string; a value beyond the form's lossless capabilities remains advanced. An explicit empty
STRING or BOOLEAN false is a value, not an absent default. Preserve null as distinct from absence even where ordinary
parameter validation cannot accept it.

只有正式契约支持时才显示“必填”和“默认值”设置。缺省规则按该契约解释。修改默认值会连带改变必填语义时，先向用户展示联动变更并取得确认。不得自行增加缺失字段。

### Validation and visible states

Ordinary field errors are local and actionable: 请输入输入名称 / 请输入参数名称 / 请输入结果名称, 输入名称重复 / 参数名称重复 /
结果名称重复, 请选择数据类型, 默认值与参数类型不符, 非必填参数需要有效默认值. Names must be nonblank and unique within their
own section; the ordinary parameter-name control also respects the existing no-whitespace rule. Names in different sections
may coincide. Key changes warn 请同步检查源码中的输入、参数或结果名称; source is not edited automatically. Type changes retain the
old pending value and request a valid replacement instead of clearing or coercing it. Numeric errors distinguish invalid
integer/decimal from a value that requires advanced editing for exact representation. Deleting a row is an explicit content
edit; changing UI row order must not synthesize an ordered array or rewrite other fields.

Advanced JSON errors identify the affected section and available line/column: malformed JSON, duplicate object key, non-object
root, disallowed number form, or an existing size/depth bound. Never parse duplicate keys by keeping only the last value, round
large integers, accept float/exponent literals through JavaScript conversion, or weaken existing backend guards. Preserve the
entire invalid text for correction. Advanced mode does not bypass existing client/wire numeric and submission bounds; a
retained value outside those bounds remains editable with an explicit error, not silently rounded or newly accepted.
Unknown or form-unrepresentable structure is an advanced-mode reason, not a new backend
rejection: advanced authoring continues to follow the current storage contract, even when execution mapping is unsupported.
Do not impose the narrower ordinary-form rules on all advanced content or present storage acceptance as executable validity.

Keep the existing loading/empty/read-denied/unavailable/conflict/UNKNOWN/accepted states. Ordinary incomplete fields and invalid
advanced JSON prevent submission of that content, while independent name/usage edits retain their existing path without
requiring the unsaved content to validate. All errors are visible near the field/section with keyboard/focus access; normal
forms work on the supported narrow viewport. Display 此处检查填写格式；保存或发布不代表源码已执行或计算结果已验证.

### Lossless form and advanced-mode round trips

1. Keep one pending contract per section, retaining original field presence, JSON value types, unknown structure and raw
   advanced text. Form state is a temporary editing projection, not another durable Authority or API contract.
2. Opening, closing, expanding defaults, focusing controls and switching modes perform no save or publish and apply no patch.
   Preserve omitted versus explicit false, absent versus null/default, `missing` versus `nullable`, exact strings, integer
   values and array order. A form must not reconstruct the whole object from its visible controls.
3. Before advanced-to-form switching, prove that projection and reconstruction preserve every value and field-presence
   distinction. Nested/custom/unknown/unrepresentable content stays advanced with a specific explanation and its full text.
   Do not strip fields, choose one conflicting spelling, flatten nested values or replace the section with a template.
4. Form edits patch only the explicitly edited field/row, retaining all untouched content. If an edit cannot preserve a
   dependent representation, show the exact coordinated change for confirmation or leave that section advanced. Cancelling
   keeps the pending content. Editing and reverting to the original value restores the original omission/representation,
   including any companion field inserted solely for that reverted edit.
5. Form-to-advanced switching shows the same pending content; switching back does not reinitialize defaults. Retain raw text
   unchanged across a no-edit round trip. JSON whitespace/object key layout does not define a new identity; the existing
   canonical algorithm still governs object ordering. Arrays, types, field presence and literal strings remain meaningful.
6. Backend continues to own canonical validation, fingerprints, publication and Command acceptance. For otherwise identical
   Draft inputs, no-op view/mode operations preserve canonical contract values and existing Draft/Revision/source/API identities.
   Deliberate contract edits remain content edits through the existing Save/Publish flow; name/usage edits remain separate.
   Do not add browser-computed official fingerprints, alternate endpoints, eager saves or automatic publication. Pending
   Command recovery and separate content/display concurrency bases remain unchanged.

### Acceptance boundary

Implementation must demonstrate the following through affected deterministic tests and the real Shipping UI, using the
existing formal API and Rust Authority. Tests may observe exact pins; user steps must not require users to enter them.

| Scenario | Required evidence |
|---|---|
| 普通编辑 | 使用有效的单输出示例，编辑输入和参数后保存、重开并显式发布。核对精确值与字段类型，拒绝多输出。确认没有自动开始研究、回测或切换代际。 |
| Independent modes | Keep any one of the three contracts complex in advanced JSON while editing each of the other two as forms. Preserve nested/unknown fields and prove that unsupported-for-form is not labelled invalid-for-storage. |
| No-op and revert | Open/reopen and switch modes repeatedly for empty objects, absent/explicit flags, both existing nullable spellings separately, implicit/explicit required, absent/null/false/empty defaults, exact integers/decimal strings and nested arrays. No hidden command occurs; a save in an otherwise identical context retains canonical content/identity. Edit then undo restores original values and field presence. |
| Required/default independence | Cover all explicit required/default-presence combinations and omitted required with/without default. Adding/removing default never silently changes required; combined patches are shown and cancellable. Required true still requires a supplied parameter; an optional invalid/missing default has an explanatory form error. |
| Failure preservation | Duplicate names/JSON keys, wrong types, malformed JSON, unsafe numeric representation and existing bounds show local errors without losing text/other sections. Content errors do not block independent display updates. Conflict/UNKNOWN retains exact original Command recovery and unsaved content; no blind retry. |
| Content and presentation identity | A real contract edit follows saved-Draft CAS and explicit content publication; old Revision content remains exact. Rename/usage alone and all mode-only operations do not publish or change content pins. No source rewrite, unknown-field loss, numerical coercion or extra schema/version ledger. |
| Usability | Follow the normal discoverable editor entry; labels/help, add/remove, per-section advanced controls and recovery are keyboard accessible and usable on desktop/narrow viewport. Run same-path dogfooding and state the observed interaction/time budget in task context, not a second repository status ledger. |

## 现行因子示例

公开声明式因子按来源和因子集收录。例如，[Qlib Alpha158](../examples/factor/qlib/alpha158/) 中的表达式由 Rust 编译为算子 DAG。预热期和除零产生的缺值按算子契约保留。Agent 提案的人工确认、草稿保存和显式发布见 [Backend 确认流程](../src/factor_confirmation.rs)。发布后的不可变修订按[因子构建契约](factor-program.md)编译和认证，作业准入与正式结果发布分别核验。
