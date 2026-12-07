# Analytics F3 因子归因离线来源接入

## 审批范围和基线

沿用 `codex/analytics-foundation` 隔离工作树，实际目录为 `/Volumes/workspace/.codex/worktreee/analytics-planning/OnlyAlpha`。F2 本地提交为 `3bc0d23fcad1f11b585580f2664170824b0cfa8c`。GitHub 上的 `master` 已核实为 `09a19b73e687096376fc805c758c8d99268dd533`，已包含在当前分支中。

本次申请批准 F3.1 和 F3.2，交付可注入现有归因入口的 Rust 离线读验和合成回放。首期是沪深 A 股、人民币现金现货、单标的单策略簇、一段相邻共同日终之间的回报，只接同一模型版本和收益方法。F3.3 真实源验收在获授权的完整归档、发布和取得凭证可用后办理。联网采集、供应商采购、授权配置、外部数据格式适配、模型估计与生产、跨期归因或产品接线另行确定范围。

## 来源核对

| 来源 | 已核实的能力和限制 |
| --- | --- |
| OnlyAlpha 研究产物 | `ResearchSeries` 提供冻结的因子信号、目标标签和有效状态，`ResearchPanel` 提供行情、股票域与时点可见性，Research Statistics 提供 IC、Rank IC 和覆盖。当前未找到同时发布模型定义、模型单位的证券暴露和同窗实现因子收益的仓内入口。`Backtest Analysis` 已有三类输入的消费类型与单测夹具。 [研究产物](../../../crates/runtime/src/research.rs#L127) · [研究统计](../../../crates/research-statistics/src/lib.rs#L35) · [三类来源](../../../crates/backtest-analysis/src/assembly.rs#L257) |
| 米筐 RQData | `get_factor_exposure` 按证券、日期返回暴露；`get_factor_return` 按日期返回收益，模型、市场、行业体系、估计股票域和收益方法会影响口径。真实候选是 `cn / v2 / sws_2021` 的常规暴露和一套由发布方确证的方法与估计域。`use_early_result` 临时暴露被常规结果覆盖，文档明确不保留其历史版本。接口日期、`v2` 标签和当前回查结果无法证明指定估值相位、发布修订及历史实际取得。本轮只读公开文档，未取得有授权的交付。 [米筐风险因子接口](https://www.ricequant.com/doc/rqdata/python/risk-factors-mod) · [米筐授权说明](https://rqopen.ricequant.com/doc/rqdata/cli/manual) |
| MSCI Barra | 官方 China Local Equity Factor Model 资料确认长期和交易模型的区分及 A 股归因用途，产品可通过平台或文件交付。公开资料可核对模型结构，本轮未取得逐券暴露、同窗实现收益与原始交付回执。 [模型资料](https://www.msci.com/documents/1296102/32387218/MSCI%2BChina%2BFactor%2BModel-cfs-en.pdf) · [官方交付说明](https://www.msci.com/data-and-analytics/factor-investing/equity-factor-models) |
| Erasmus A 股学术样本 | DataverseNL V1.0 列出 CC BY 4.0 的说明和月度收益表，覆盖 2000–2019，列出表格 SHA1。原始分发记录为 2022 年，馆藏版本发布于 2025 年。可用于考察公开收益序列、文件许可及版本字段。目录所列交付缺同模型证券暴露、原始日终区间和在历史切点实际取得凭证。完成了馆藏元数据核对，未读取表内数值。 [DataverseNL V1.0](https://dataverse.nl/dataset.xhtml?persistentId=doi:10.34894/8WW5GC) |
| JKP Global Factor Data | 公开特征多空组合收益采用 USD 超额收益。股层月度特征需通过 WRDS，项目数据许可另有非商业条件。可以参考收益序列定义和修订披露，不能作为首期 CNY 模型的同源逐券暴露及实现因子收益。 [数据说明与许可](https://jkpfactors.com/data) · [发行说明](https://jkpfactors.com/release-notes) |
| Qlib | CSI300 风险示例输出统计模型暴露、因子协方差和特质风险，可用于对照模型输出的职责。PIT 文档和测试展示经济期间与披露日期独立，以及披露前后查到不同版本的用例。示例交付缺配套实现因子收益及历史实际取得回执。F3 转用受控本地原件测试发布前后与修订，沿用 OnlyAlpha 的切点、取得证据和拒绝规则。 [风险模型示例](https://github.com/microsoft/qlib/blob/main/examples/portfolio/prepare_riskdata.py) · [PIT 文档](https://qlib.readthedocs.io/en/latest/advanced/PIT.html) · [PIT 测试](https://github.com/microsoft/qlib/blob/main/tests/test_pit.py) |

目前查到的公开材料缺同一冻结模型版本、同一归因区间、逐券期初暴露和实际取得凭证构成的完整交付。首期自动化用合成原件及独立模拟回执；真实数据验收逐项留待授权样本。

## 接入设计

1. **运行与切点。** 从正常 Callback 取得已验证运行及精确的 `t0`、`t1`。复用 `VerifiedDailyComparisonWindow` 核对原 Bar 与双市场相邻共同日终，发布方回执另行确认数据适用的市场日历、相位和期间。证券使用含市场的规范标识，发布方代码映射由授权装配方核对。回报只在原始起止端点都与所选期间匹配后投影；单个日期、相同天数、请求上下文和晚到修订都不能给原始记录补证。 [回测公开入口](../../../crates/backtest-analysis/src/assembly.rs#L21) · [共同日终校验](../../../crates/backtest-analysis/src/daily_comparison_window.rs)
2. **同一模型定义与三份独立交付。** 冻结发布方、模型标识与实际模型版本、市场、币种、因子 ID 和暴露单位、行业体系、收益方法及估计域。商业版本标签背后语义变化须绑定明确的新模型版本；三类原件各保留发行或更正修订和实际取得回执。授权装配方分别注入原件读取和独立确认读取，核对不可变原件引用、范围、版本、原件字节摘要及经独立确认的类型化内容摘要。由供应商边界给出原件字段及类型间的可信映射。用户选择的 pin 只用于定位旧工件。报告绑定运行、组合、两端切点、截止和三份 pin；重读按固定修订重新验原件，新版发行另建 pin。 [现有 SourcePin 与读取边界](../../../crates/backtest-analysis/src/sources.rs#L89)
3. **模型和暴露期初可用性。** 模型定义与逐券暴露须分别有生效区间、发布及完整取得证据，并在 `t0` 满足相位条件。日期粒度不足时只接受可信边界能推出顺序的证据。同刻使用经核对的相位关系。首期在 `FactorModelFact` 补 `OpeningTiming`，进入自身内容散列并复用 `OpeningTiming::keys` 报模型级状态。仅适配该事实的现有调用方与夹具。逐券暴露保留现行 `OpeningTiming`；缺一格暴露影响依赖这一格的视图，明确提供且证实的零值参与计算。 [现有期初规则](../../../crates/backtest-analysis/src/sources.rs#L500) · [模型与暴露类型](../../../crates/backtest-analysis/src/sources.rs#L641)
4. **实现因子收益和计算。** 读验层先核对原始收益区间、正式口径与每单位暴露的收益单位，再投影现行 `FactorReturnFact`。只按已确认的单位将百分点或基点转换成十进制简单收益；遇到对数、年化、异币种或不明单位保留拒绝或缺证。发布与取得须在 `t1` 相应相位或之后，完整取得不得晚于冻结报告截止。现有 Analytics 按期初总权益计算加权暴露 `Σ(w_i × beta_i)`，单因子贡献为加权暴露乘以实现因子收益，现金无因子暴露。相对侧要求独立已证的基准构成与同模型暴露。“模型残差”沿用现行静态组合收益减完整因子贡献，依赖的收益或贡献有缺证时保持不可用。 [实现值与截止校验](../../../crates/backtest-analysis/src/sources.rs#L443) · [现有因子计算](../../../crates/analytics/src/attribution/factor.rs#L179)
5. **缺证与错配。** 独立确认缺失返回 `Missing`，确认已留存的指定旧原件无法读回返回 `Unreadable`，确定错源、错修订、错摘要、错期间或错配映射按已有错配语义拒绝。模型或暴露已证不适用于期初用 `InapplicableAtOpening`，缺实际取得用 `MissingAcquisition`，已选同刻缺相位用 `UnprovedPhase`，收益晚于截止用 `OutsideCutoff`。已独立证明的错配和晚到不能被另一份材料的缺失掩盖。模型不可用时保留其它归因视图；收益欠证时保留已证加权暴露，绝对与相对视图按其证据分别计算。 [来源诊断](../../../crates/backtest-analysis/src/evidence.rs#L29)

## 分批实施和验收

| 任务 | 修改与验收 |
| --- | --- |
| **F3.1 离线读验与模型适用性** | 在 `crates/backtest-analysis` 实现供应商无关的 Rust 只读归档绑定，复用 `VerifiedDailyComparisonWindow`、`AttributionSourceReader`、现有来源摘要和时序校验。限定一套模型定义及一个运行期间，三类独立原件按规范证券与因子键、覆盖范围及既有限额验证。用类型化读回接口承接装配方投影和独立回执，首期交付合成原件读取。回归覆盖模型/暴露期初已生效且齐证、已过期、晚取得、同刻无相位、可核验同刻、收益早发及晚过截止。测试明确冲突优先、无回执、已确认原件不可读、错市场/币种/边界/模型版本/收益方法、错摘要、重复键、截断交付、显式零及重排后的等价投影。 |
| **F3.2 公共入口回放与文档** | 复用受控 Callback 并经过 `analyze_backtest_attribution`。期初持仓 600、已证现金 400，三个因子暴露 `2`、`-0.5`、`0`，收益 `3%`、`4%`、`2%`，加权暴露 `1.2`、`-0.3`、`0`，贡献 `3.6`、`-1.2`、`0` 个百分点。相对侧用独立合成两证券基准，各半，另一券的暴露为 `0`、`1.5`、`0`，基准贡献 `3`、`2`、`0` 个百分点，主动 `0.6`、`-3.2`、`0`。缺收益仍保留暴露，缺基准券某因子暴露仅使相关基准及主动指标不可用，明确区分显式零和缺行。新增修订后对旧 pin 冷读复算，移除旧已确认原件显示不可读，更换报告截止或修订须选新 pin。README 同步新增公开入口与合成验收限制。 |
| **F3.3 真实来源条件验收** | 授权样本齐备后，选一段符合首期范围的两市日终。独立核对模型实际版本、期初暴露适用和获取相位、同窗实现因子收益和单位，手算一项已证加权暴露及其贡献，按原版本重复读取并通过同一公开入口。需要验收相对结果时，再提供该窗口完整基准构成及所需暴露。任何一件的原许可、发行、取得、覆盖或关联凭证不足，相应真实验收保持待证。真实来源文件按授权留存。 |

宪章影响限于为只读归因补充可复算的来源和期初可用性证明。模型发布方拥有模型事实，Runtime 证明运行切点，Execution、Position、Account 和 Strategy Ledger 保持各自事实归属，Analytics 消费经验证的输入。仓内 Rust 类型负责内部校验，供应商差异由授权装配方处理。

审批后先做独立计划审查，再在已绑定工作树实施 F3.1 和 F3.2。验证平台沿用 macOS arm64、Rust 1.99.1，唯一测试入口为 `python3 scripts/unit_tests.py`，新用例放入库的 `src/tests/`。基于同一源码和原始日志做独立代码审查。守卫无缺项后本地提交。真实凭证欠缺时记录具体限制；若正式接入需要新外部契约、联网权限或模型生产，停止受影响部分并另行审批。本轮调研未运行测试。
