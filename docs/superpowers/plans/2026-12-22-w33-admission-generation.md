# Backend 3.3 当前版本正式受理与双映像绑定验证

## 范围和依据

本批依据[需求记录](2026-12-22-w33-admission-generation.grill.json)及 Q1 的直接决定，任务 b3216537321fde738f3549394c4e5b88。授权仅含本批独立受理配对、树外临时工具、隔离库 admission-upgrade 以及配套空队列 V2 和独立安装 V1 的准备与预检。核对[验收条款](2026-12-22-w33-admission-generation.acceptance.json)和[命令清单](2026-12-22-w33-admission-generation.checks.json)。批准前严格条款工具受 PreToolUse 阻断，已按可观测条件手工核对，清单 1 必须实际通过。本人直接批准和独立计划预审通过后才能实施。

本会话 01a29b0e-3f81-76a3-ab4e-97344673325f 在原生工作树 /Volumes/workspace/CodexWorkSpace/95a9/OnlyAlpha 执行。HEAD 与只读查询的远端 master 同为 c1925c2f181036743bd6adf6e37cc6cc1dc8a656。绑定时 Guard 源码 c4129238669a33e9a69f13e30a9aa6261056ce225be0d63d25f2209d9730bcb8。保留本次规划前已有差异、未跟踪材料、历史失败和证据。主库只读，不暂存、提交、推送。

遵循[宪章](../../../PROJECT_CONSTITUTION.md) §4、§14、[工程指南](../../../AGENTS.md) §1.1、§3、§4、[架构](../../repository-product-architecture.md)、ADR 0117、0157、0158、0159、[测试规范](../../testing.md#配对隔离与完整验证)、[部署](../../deployment.md#本机角色与工件交接)、[发行规则](../../release-versioning.md#发版检查)、[§26](2026-12-12-backend-stage-3-3-worker-selection.md)和[§27](2026-12-12-backend-stage-3-3-worker.md#二十七实库接管按需回归)。Constitution Impact 为 NO。按高风险实库专项核实原授权、唯一事实、可重放性与拒绝路径。本批只验证当前版本，不改生产或测试源码、断言、阈值、配置规范、项目脚本、依赖和工具链。不启动 Worker 实库接管、独立安装测试、其他队列、真实发行或整体阶段验收。

## A33-BOUND、A33-SPACE 与 A33-ARTIFACT

1. 先保存初始 Git 差异、索引、工作树文件清单及摘要。在源码树外的新私有目录准备本批管理和监督工具。仅复用已核代码和非敏感方法，不导入历史登录、分配、准备文件或交接结果。保存工具源码、摘要、执行参数、计时和原始无密输出，凭据只在本批受保护配置和必要进程中投递。严禁全量加载 host.env、记录连接串，或向构建、发现、日志及业务进程暴露管理权限。
2. Mac ARM64 编排现有 Linux ARM64，原固定镜像、Rust 1.99.1、MSRV 1.99.1、edition 2024、Cargo.lock、默认特性，根包 onlyalpha 的 OnlyAlpha、storage 和 preflight。按仓库入口离线无凭据构建发现。无项目 cargo-evidence 或 nextest 清单。记录实际 rustc、Cargo 及 Clippy 可用性，缺组件单列。使用 [prepare_native_candidates](../../../tests/support/_backend_checks.py) 从本轮冻结只读快照构建一次默认候选。核对提交、源码、闭包、依赖图、aarch64-unknown-linux-musl A/B ELF 的不同哈希和描述、Generation、双探针、storage 和已认证 WASM。
3. 正式分配根 current/storage/formal 核查时为空。新批 w3395a9f19 只用原 onlyalpha-dev 的 PostgreSQL 与 ClickHouse。管理阶段按原顺序取得生命周期锁及空间互斥，核对所有者、路径、单链接和原对象。复核两库、挂载、网络、唯一回环 25433 和 28133、无凭据协议与服务端实连、已有会话、在用状态与未决操作。拒绝碰撞、在用分配或未知身份。不动 diagnostics、不改全局或网络设置、不重启、不清理旧批、不创建第二套服务。
4. 三用途分别建立独立的 _test 库、语义 UUID、ClickHouse 空间、文件根、最小权限登录、专用签发登记与反例。按现有迁移原字节准备账本、0098 独立新建与回滚到 0097 的实证及预检夹具。用原部署命令初始化。受理和独立安装保持全新手工政策 V1，只有空队列对照通过部署入口准备 V2。逐用途用 prepare_development_handoff 核实四份独占只读交接，安装并核验 A、B，激活 A 并独立查回原命令。逐组重核工件、部署身份和授权，不交叉复用签发材料。两个配套空间只作前置准备、预检和版本校验，保持无业务 Run、无 Attempt。核实三套完整、独立、空闲后才以排他方式公布 allocation。冲突或中断只查原操作，禁止覆盖重发。

## A33-INPUT 与首次启用

在本批授权内准备测试前置，先核实目标身份和真实预检后再经生产入口导入。按[准备与重开](../../../tests/support/storage/backtest_preparation.rs)、[规则反例](../../../tests/support/storage/source_negative_evidence.rs)和[双代清单](../../../tests/support/storage/backtest_release_generation.rs)实际所需，核对 2026-12-01 UTC BTCUSDT 的 Binance 官方 ZIP、校验、CSV 与规则原件。受理空间用真实签发、授权、登记、发布、导入、封存、观察命令核实查询、CSV、JSONL、Parquet、录制 R1 与 R2 的独立修订和原件。核对整日 1440 根、另两根历史查询的取得与封存、事实顺序和摘要、R1 可核分段、两份 A 代不同规则和一份 B 代同规则的 V3 清单、coverage 和 price_tick 反例、签发权限和专用回环故障端。保留真实拒绝及对照，禁止编造夹具或预写准备、资格、Novelty、Run 或受理结果。缺原件立即停在受影响步骤。

- **A33-UPGRADE** 仅用清单 8 显式运行 `scripts/release_tests.py --check admission-upgrade --linux`。按正式三组各 19 项预检及真实 check_versions 核实受理 V1、空队列 V2、安装 V1。只在受理空间依次运行 storage_manual_authority_preserves_ownership、storage_novelty_rechecks_manual_decision_history，复核权限反例、迁移原件、断线与提交丢回复、原政策、V2 重入及历史决定。拒绝缺证、重复启用或跨空间补装。两项单独计数，不抵扣受理。
- **A33-ADMIT** 仅在上述成功后用清单 9 运行 `scripts/issue_tests.py --area storage-admission --linux`。三组各自再过 19 项，首次业务写入前核实 V2、V2、V1。以清单 6 的独立全名表对照实际发现、顺序、逐项 --exact、阶段计时、退出码和 suite_end。按原队列串行运行 11 项基础、13 项后续和 1 项配对复核。保留内部并发和既有故障注入。核实因子确认与权限、原命令丢回执、官方数据封存、独立观察与断线、并发去重、身份与部分提交、原预约消费、手工重开、Novelty 切面及原决定。准备与复核按原顺序跨进程传递唯一只读上下文，核实签发、撤权、丢回复及恢复，失败保留现场。不得以诊断单例拼接完整结果。

## A33-MISMATCH 与 A33-RELEASE

按[具名入口](../../../tests/issue/test_storage_generation_binding.rs)和[真实实现](../../../tests/support/storage/runtime_generation.rs)分别核销下列两项。两项均在 25 项内，不追加接管或重复计数。

1. 第 20 项 storage_generation_binds_loaded_linux_artifact_and_exact_work。核验 A/B 同源、映像和闭包有别。A 原工作在 B 激活后仍归 A。B 在原决定签发前后受理均为 CONFLICT，两次独立观察均为 NOT_ACCEPTED。A 完成受理，B 查回和重放同一回执，新工作归 B。按原 CAS 恢复 A，过时恢复拒绝且不改已有回执。
2. 第 21 项 storage_generation_rejects_mismatched_or_released_binding。核实错误构建证明与换图、错主体和缺工作拒绝。错代查证返回 RUNTIME_WORK_GENERATION_BINDING_CONFLICT，错代释放返回 CONFLICT。真实取消准备后释放，核实 RuntimeWorkReleased 的身份、主体和类别，重复释放原样返回。A、B 均以 MISSING_EVIDENCE 拒绝再次受理，B 仍能查回原绑定和释放。仅在隔离副本改主体或类别并重算末事件摘要，均须 RESEARCH_RUNTIME_HISTORY_CORRUPT。独立核对原账本、回执、无越权新增及原选择恢复。

## A33-END、预算及复审

- 清单 1 至 7 检查条款、差异、保护范围、两个入口清单、离线隔离和拒绝对照、25+2 独立顺序和 HTTP/OpenAPI、MCP 分别退出 3、0 项未就绪。清单 8、9 由受信 Python 3.12 检查本批分配与单调截止，移除监督变量后原位执行正式命令，不改退出码。清单 10 记录工作树。只做本次专项，既有同版全库结果另列来源，不计本轮重跑，不以单测替代任何实库证据。
- 从第一项实际验证起用单一宿主单调时钟设 1800 秒绝对上限，包括编译、管理准备、预检、失败与复验、查证与收尾。上一轮诊断候选、单空间初始化及部分输入分别约 177、87、191 秒，本轮需三空间和新增夹具。旧平台长套件不能预测本轮完成时间。按实测余量调整派发，清单各项超时是单项保护，总限始终优先，不相加。原事务、操作、进程及租期时限均不改。监督进程持有生命周期锁运行 Guard check，原入口自行持有空间互斥。监督变量 W33_F19_DEADLINE_NS 为扣除至少 60 秒停验收尾后的绝对截止，外层在准备与执行中持续监督，按剩余时间提前停派。不因窗口变更、故障或重新进入重置时钟。只处理已证实属于本批的测试进程及容器，核对退出、回收、锁、连接、权限恢复和真实持久结果，保留原受理产生的待办，禁止清空或消费。
- 保存树外工具、无密准备日志、Guard 原始命令和输出、progress.jsonl、各批耗时、工件与输入摘要及前后核对。按批准清单和当前源码请求新的独立代码复审，核实所有条款、原件和差异。缺件、资源危急、余量不足、权限漂移、未决、失败、需改业务或源码均停相应操作。未确认提交只查原命令，不盲重试。首次启用已消费不得重跑同一升级。同一问题累计三次未解停止并报告。保留实际通过、失败、受阻及未运行项，未获独立通过不得核销，不据本批宣告整个 3.3 完结。
