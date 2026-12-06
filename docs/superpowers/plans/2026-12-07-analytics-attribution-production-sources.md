# Analytics F 真实数据分批接入

## 审批范围与现状

本次申请批准 F1。接入获授权留存的真实 Tushare 行业原件，通过可信归档重读和现有归因来源接口交付申万 2021 一级行业分类。范围先限沪深 A 股、单标的 Callback Backtest、两个已验证收盘切点。一份带完整来源凭证的真实行业归档是数据验收前提。缺少它时可以完成解析、重放和缺证分支的库级验证，真实源验收仍待证。F2 基准与总收益、F3 因子模型，以及需要新增的联网采集和 WIT 能力列出后续批次，各自随确定来源和专项入口审批。当前审批不包含真实联网调用、供应商开通或采购、服务启动、调度、数据库、产品 API 和 SIM/LIVE。

隔离工作树为 codex/analytics-foundation，基线 acfa078293522e5d0556e8b3a7038c20342733c6。GitHub 读取的远端 master 为 09a19b73e687096376fc805c758c8d99268dd533，与本地远端引用一致且已包含于当前分支。工程依据见[宪章](../../../PROJECT_CONSTITUTION.md)、[架构规范](../../repository-product-architecture.md)、[ADR 0155](../../adr/0155-unified-json-schema-and-wasm-plugin-host.md)、[ADR 0156](../../adr/0156-financial-performance-analytics.md) 和[上批接入](2026-12-06-analytics-attribution-data-integration.md)。

## 真实来源核对

| 来源 | 公开口径与仓内现状 | 当前证据结论 |
| --- | --- | --- |
| Tushare 行业 | index_classify 的 src、层级、行业和父级代码用于固定申万版本和层级。is_pub 表示对应指数是否发布。index_member_all 提供 L1/L2/L3、证券、in_date、out_date 和 is_new，默认只取最新，文档单次最多 2,000 行，未列可证明取完的分页协议。先按确切证券和范围核实最新及历史覆盖、交易日生效相位、版本有效期和行业主键，交叉核对申万原公告或版本发布档。 | 成员日期只给生效日期候选。体系版本发布不证明每条证券归属的发布时刻，当前回查不证明过去已取得。日期边界用当时生效的市场日历和发布方规则解释。没有规则或同刻相位就缺证。 [分类表](https://tushare.pro/document/2?doc_id=181) · [成分表](https://tushare.pro/document/2?doc_id=335) · [申万分类标准](https://wxweb.swsresearch.com/swsreport/2021_08/328340.pdf#page=1) |
| Tushare 指数成分权重 | index_weight 返回 index_code、con_code、trade_date 和 weight。文档称月度、以月末最后交易日为标签，所列 2018 年 9 月范围样例却为 20180903。中证指数编制方案还说明成分价格、调整股本和临时调整会影响权重。 | 月度观测样本不足以断言任意 t0 权重。须用实际交付及指数发布方的权重口径和调整规则核对指数身份、有效相位、现金、权重单位/精度、完整名单及取得时间。没有对应 t0 向量时保留缺证，禁止前值填充和用名单、价格指数、ETF 权重或标量收益替代。 [成分权重](https://tushare.pro/document/2?doc_id=96) · [沪深300 官方编制方案](https://oss-ch.csindex.com.cn/static/html/csindex/public/uploads/indices/detail/files/zh_CN/000300_Index_Methodology_cn.pdf#page=4) |
| Tushare 真实取得与归档 | 现行宿主传输在完整读到原响应后记录 received_at_ns。证券/日历读取支持原件、工件和原回执重放，日线支持有完整性确认的批次重放。当前白名单和 WIT 无行业及指数权重操作。日线归档的 RFC3339 时间会压到微秒，行情 Bar 的 ts_init 取收盘时间。 | 现有归档证明自己的请求和取得范围，不能从既有日线或历史证券查询推出行业或基准的取得证据。旧记录仅有微秒时，时间桶完全落在允许范围内才可直接比较，否则要独立相位证明。 [传输](../../../plugs/onlyalpha-data-source-tushare/src/wasm.rs#L197) · [宿主日线时间](../../../crates/wasm-host/src/source_plugin.rs#L665) · [查询重放](../../../crates/wasm-host/src/source_historical_lookup.rs#L165) · [批次重放](../../../crates/wasm-host/src/source_daily_replay.rs#L222) · [插件 WIT](../../../contracts/wasm/v3/source.wit#L393) |
| 因子模型及收益 | 仓内可重读因子表达式和研究结果，正式归因仅有模型、暴露和收益消费类型，AttributionSourceReader 的现有实现是单测夹具。米筐 RQData 风险因子接口成对提供暴露和收益，区分 model、market、industry_mapping、收益方法和估计股票域。其 use_early_result 临时暴露明确会覆盖且不保留旧版。MSCI China Local Equity Factor Model 可作同类候选。 | 首先向已授权的模型源取同源三件套，候选为米筐 A 股正式版本，样本须确证模型和每份数据发行修订、暴露基准时点、归因区间、单位及交付时点。产品列表和按日期查到的数据不足以证明这条链。Tushare factor_value、FactorExpr、研究标签和 IC 可保留原用途。若外部源不能提供成套 PIT 证据，另行设计研究端模型生产和发布。 [仓内模型接口](../../../crates/backtest-analysis/src/sources.rs#L619) · [计算输入](../../../crates/calculation/src/factor_expr/mod.rs#L1) · [米筐暴露与因子收益](https://www.ricequant.com/doc/rqdata/python/risk-factors-mod.html) · [MSCI 模型](https://www.msci.com/downloads/web/msci-com/data-and-analytics/factor-investing/equity-factor-models/China%20Equity%20Factor%20Model-cfs-en.pdf) |

## 所有权、切点与冻结

1. 发布方拥有行业、指数或因子事实。插件校验供应商字段及版本、映射证券和经济日期，宿主/获授权交付归档证明观察、完整性与原件来源。Execution、Runtime、Position、Account 和 Strategy Ledger 继续核对各自经济事实。现有 Backtest Analysis 独立绑定运行、账户、币种和精确切点，只读调用 Analytics。新增的供应商行为留在 Tushare 插件/宿主边界，基础库不依赖插件、服务目录、凭据或供应商字段。Universe 的成员完整性只用于名单，不能当作权重或行业时间证据。[来源读取器边界](../../../crates/backtest-analysis/src/sources.rs#L151) · [Universe 成员证据](../../../crates/universe/src/history.rs#L30)
2. 两端使用 Runtime 已验证的收盘事件，冻结原 Bar、市场日历/会话、时区、纳秒、事件相位和 Execution 前缀。期初行业、权重及模型暴露须在 t0 已生效、已发布且已完整取得。发布方日期仅在官方规则能界定包含关系或经证明的整段时间处于切点允许范围时使用。任何同纳秒的异源事件只接受可信所属来源核过的相位关系。无相位时保留 UnprovedPhase，不比较本地序号。期间标的/现金/实现因子收益覆盖精确双端，在 t1 或之后可知且在冻结报告截止前已完整取得。盘后才取得的暴露只有在其发布方证明适用的后续切点使用，不能自动移到次日或用于当日收盘。第一份日频样本只选实际日终相位相符的一段收盘到下一交易日收盘；当前断言要求每根 Callback Bar 位于同一交易时段，跨午休的 Tushare 整日 Bar 不能直接当作 Callback 回放输入。可用现有可信盘中回放最后一根收盘证明日终切点，缺对应运行链另行验收。[Runtime 切点](../../../crates/runtime/src/trading/backtest/attribution.rs#L13) · [会话校验](../../../crates/runtime/src/trading/backtest/callback.rs#L286) · [切点证据类型](../../../crates/backtest-analysis/src/sources.rs#L292)
3. 保存与运行无关的发布方/源版本、查询端点、精确参数和字段、原件字节及各页摘要、原回执、归档绑定、证券映射表和校验器版本。真实取得以原受信任宿主观察或可按原交付回执验证的取得凭证为准。完整批次的取得时点不得早于最后一个必需原件，须另有原批次的完整确认，并证明各页属于同一修订。发布时间独立核验，文件 mtime、业务日期、晚到下载及自算 SHA 均不能回填。记录原始捕获身份、供应商修订和投影版本，派生绑定 run / period / cutoff 的 SourcePin。更正、规范化版本变化或新截止形成新投影，原修订和报告仍可重读。原读不可用时保留缺证，不回退最新。归档部分落盘或无原确认的批次不得成为可选版本。
4. 用现有 Missing、Unreadable、MissingAcquisition、UnprovedPhase、InapplicableAtOpening、OutsideCutoff 与错误类别报告状态。发布和取得有证但超出窗口，分别标为期初不适用或超报告截止。确认错源、错身份、错摘要、重复或明确不一致拒绝相应范围。缺少完整覆盖不能升级为确定空集、行业「其他」或现金收益零。缺基准时仅降级相对结果，缺因子收益仍保留已证暴露。原账户净收益和费用保持独立。

## 批次和验收

| 批次 | 交付与范围 | 验收 |
| --- | --- | --- |
| **F1 行业原件与只读接入。本次申请** | 在 Tushare 插件增加定向 industry 原件校验和归档读取，沿现有原件/原确认/独立复验模式，输入为宿主已经授权留存的交付。采用现有表格解析与确定性十进制/日期能力，冻结原正文、日期规则、发布与取得凭证、范围和版本。返回宿主可投影到现行 IndustryFact 的类型和带来源绑定的读取能力。消费入口由授权装配方注入，插件侧的只读适配可依赖公开分析库，核心 crate 不反向依赖。缺现成真实归档时，留待有正当授权的有限采集或交付取证；若要新增 L4 实时查询，使用显式类型化新能力、独立校验器及有界宿主原件留存，另行审批版本和专项验证。 | 用独立手算样本核查精确 t0 的体系/行业代码与实际取得时间；通过公开归因入口读出行业来源和直接贡献（同期总收益若已独立取证）。用可许可留存的一份真实原件和独立原回执确认。同一源冷读旧版本，重排记录结果不变；测试有效日前/当天/剔除边界、旧版本/错层级、后知更正、晚回填、同纳秒相位缺证、歧义、截断/缺尾页、错请求、重封假原件、原件不可读。 |
| **F2 基准构成及同期总收益。待真实来源定型** | 选择一个发布方和基准版本，先核验一份完整实际交付，沪深300仅作核查候选。冻结指数正式标识、期初精确合计、完整成员、变动、现金及源权重单位。上游权重有舍入误差时只接受发布方证明的约定或原始精确量；舍入残差不作现金。若只拿到月度快照，须能证明它正好是切点权重且当时已取得，或者另立明确标识且经审批的静态基准。同期收益沿用 Analytics F 简单总收益口径，取得含分派、拆分和其他适用权益调整的可核实证据，现金回报单独证明。现行 RAW/复权因子和 Tushare 分红表本身不足以证明完整总收益。 | 按确切样本核对全部成员、单位换算、现金和合计，手算组合/基准/行业主动贡献。验证月内漂移、重平衡、停牌/缺行情、分派未覆盖、基准缺成员、权重截断/歧义和缺现金收益。相对视图缺证仍保留绝对侧；行业回报缺证只阻止依赖它的分项。 [分红字段](https://tushare.pro/document/2?doc_id=103) · [总收益口径](../../../crates/analytics/src/attribution.rs#L164) |
| **F3 同源模型三件套。待授权样本** | 先选一个市场、一个冻结模型版本和一种收益方法。候选米筐 cn / v2 / sws_2021，使用正式暴露，具体股票域、收益方法、计量币种和单位由发布方对样本确认。冻结同一模型定义、因子 ID 和暴露单位、证券映射、因子暴露与收益各自修订及所有原件摘要。只接发布方能明确提供的一期窗口，不用日标签推导任意分钟期间或未获批准的跨期链结。内部生产路线如需采用，由研究端正式产出和冻结，不进入本批。 | 有授权完整样本后，人工复算一条已证加权暴露和因子贡献。以独立数值例核对正/负和显式零，验证单位换算、错模型/版本/市场/币种、期初后知、早于 t1 的实现收益、同日晚取得、同日修订覆盖旧报告、缺个别暴露或实现收益以及实际取证截止。只有合法持有的同源三件套通过离线重放和公开入口，才确认真实模型源接入。 |

## 验证环境与停止条件

仓库现行唯一运行的测试为 macOS arm64 上 Rust 1.99.1 的 python3 scripts/unit_tests.py，库单测覆盖有界解析、精确来源绑定、代表性手算、原版重放和可构造错误变体。用例如 Qlib 的 PIT 修订测试作测试设计参考，期初可用性以本计划和现行契约为准。真实原件的来源与版本核对另行留存经授权取证结果，受控夹具或公开文档不能代替这项证据。未经许可的供应商数据不提交 Git。先独立审批准计划，再在相同源码和原始单测证据上做独立代码审查。审查围绕改动、实际消费链和所在事实归属的时间、完整性、可复现与只读约束，最多三轮。缺真实原件、发布/取得/相位凭证，或发现必须修改外部契约，停止相应正式来源验收并记录缺项。通过后按仓库要求本地提交。宪章影响为保持单一事实归属和冻结重放可复现，不修改宪章。 [PIT 测试参考](https://github.com/microsoft/qlib/blob/54355232463878d2eebb91fe0ee5fa7fa1f5976c/tests/test_pit.py#L274-L300) · [独立审查方法](../../engineering/formal_proof_audit_method.md)
