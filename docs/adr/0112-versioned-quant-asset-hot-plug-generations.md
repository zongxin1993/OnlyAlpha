# ADR 0112: Versioned Quant Asset Hot-Plug Generations

- Status: Accepted
- Date: 2026-09-03
- Related: ADR 0069, 0076, 0098, 0108, 0110

## 决策

目录中的定义、精确版本和工件须分别核实。计算注册不能替代资产发布，目录发现不能替代作业准入。

Provider 以 `provider_id`、`provider_version` 和所属层级标识。目录按类型描述、后端种类、精确实现指纹、状态和检查点能力独立计算内容指纹。对随发行包交付的实现，另核对实际发行名、版本与工件，防止冒用其他构建的身份。

数据库中的因子快照绑定不可变修订、来源和实现，不虚构发行包身份。策略由 PostgreSQL 中的修订经 Freeze 绑定，不能作为目录中的资源包 Provider。具体边界见 [ADR 0129](0129-private-l3-l4-database-native-architecture-freeze.md) 和 [ADR 0132](0132-canonical-quant-asset-vocabulary-finalization.md)。

The complete sorted provider set produces one immutable `catalog_generation_fingerprint`. A refresh constructs and validates the complete
candidate generation before taking the manager lock, then atomically switches the pointer used by new work. Holders of an earlier snapshot
continue using that snapshot. Failed refresh leaves the active generation unchanged. Prior generations remain addressable by fingerprint
inside the manager lifecycle.

同一个 Provider 身份和版本不能对应不同内容。内容或实现变化必须使用新版本，计算语义变化还须更新相应语义版本。按精确身份或明确选择的目录代际解析，不允许 `latest` 别名或按版本字符串排序选取。
发行身份用于追溯，同一组注册实现仅重新打包时不改变内容身份。发行版本和工件记录见[发行规范](../release-versioning.md)。

加载新目录前核验完整的来源、能力、版本和实现绑定。只有全部通过后才能切换新工作的选择。已有 Run 和冻结策略继续引用原目录与工件。缺少原件时拒绝，不能选择当前目录代替。Agent 只通过正式 API 工作，无权安装代码、切换实盘执行或绕过准入。

## Rejected alternatives

- 通过原地替换已加载的实现或监听目录变化绕过代际验证。
- Reusing one provider/semantic version after content changes.
- A second Calculation graph or execution SPI for asset management.
- Rebinding active Runs or Strategy Revisions to the current catalog.
- Letting Agent package changes directly alter LIVE behavior.
