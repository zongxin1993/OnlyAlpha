# 测试规范

[工程指南第 4 节](../AGENTS.md#4-测试与验收)定义两种测试：单元测试与功能测试。

## 日常开发

按[工程指南第 4 节](../AGENTS.md#4-测试与验收)，开发、修复、章节验收和常规全量回归默认排除 issue、release 专项。两套用例均保留，只有负责人明确指定本次专项或具体用例后，才按指定范围准备环境、执行和处理专项问题。未选择的专项不阻塞开发，不计为通过。下文所有专项命令均受此约束。

Linux A/B 双映像部署核验及业务联验归入[发版检查](release-versioning.md#发版检查)。开发期可在宿主原生 Runtime 上核验回测、分块交接、发布组装和序列化结果冷读。验收记录分别标明是否实际执行了数据库提交、独立进程读取及正式 Worker 运行，未执行的部分保留为待验。

### 本机提交检查

使用仓库固定的 Rust 工具链和 Python 3.12。普通单工作树克隆在根目录执行以下命令，首次准备需要联网。已安装对应工具且依赖已缓存时，直接从配置核验开始。

```sh
uv tool install --python 3.12 pre-commit==4.7.0
cargo fetch --locked
pre-commit validate-config
pre-commit install --install-hooks
pre-commit run --all-files
```

同一克隆下的 Git 工作树默认共享钩子。若其他分支仍使用旧的自动改写配置，先检查现有钩子及 `core.hooksPath`。在没有自定义钩子、没有 `core.worktree` 的普通非裸主工作树，可用下面的方式替换上方的 `pre-commit install --install-hooks`，仅为当前工作树启用。

```sh
pre-commit install-hooks
pre-commit init-templatedir --no-allow-missing-config .git/pre-commit-local
git config --local extensions.worktreeConfig true
git config --worktree core.hooksPath .git/pre-commit-local/hooks
git hook run pre-commit
```

[`pre-commit` 配置](../.pre-commit-config.yaml)只检查，不自动改写文件。提交时按暂存内容运行，`--all-files` 会扩大按文件执行的检查范围。以下两类检查始终执行，包括只删除文件的提交。

- `git diff --cached` 比较暂存区与当前提交，拒绝宪章、固定指纹、配置中列出的认证原件和来源清单的增删、改名或修改。[公开回环 TLS 测试私钥](../test-data/private-protocol-tls/README.md)由独立钩子禁止一切改动，仅该路径不重复做私钥内容扫描。空白检查使用 `git diff --cached --check`，检查新增行的行尾空白和多余的文件末尾空行，不要求每份原件有末尾换行。全量扫描也不会改变这些检查的暂存区范围。仍须按[宪章核验](governance/README.md#提交前核验)对照开发基线，并遵守[固定测试数据](#固定测试数据)的再认证要求。
- `cargo fmt --all --check` 检查工作区格式，`cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 检查默认特性下的全部目标。更新锁文件后先准备依赖。格式差异可用 `cargo fmt --all` 修正，核对改动后重新暂存。按需开启的专项特性和业务测试仍按下文分别执行。

调整[工作区依赖声明](../Cargo.toml)时，先在相同路径和工具链下记录 `cargo metadata --locked --offline --format-version 1` 与 `cargo tree --workspace --locked --offline --target all -e features` 的输出。仅迁移声明时，核对锁文件、解析图和各包的版本、特性、可选性、目标条件及依赖类别均不变。实际升级时逐项审查变动，按受影响的目标复编并核验工件。市场组件的构建与摘要核对见[归档回放](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md)。

### 日常测试范围

`cargo test --locked --workspace` 默认只运行不需要额外工件、行情原件或实库配置的测试。它不会执行根包的 `storage`、`preflight` 混合目标。这两个目标还包含常规功能用例，日常请通过 `python3 scripts/func_tests.py --package onlyalpha` 验证。该入口与实库专项均显式启用 `backend-test`，按各自的用例清单执行，测试特性不授予数据库权限。

插件工件测试使用 `wasm-test`，币安整日输入验收使用 `day-evidence-test`，归档回放使用 `archive-replay-test`。各入口仅为选中的目标启用对应特性。明确选择专项后，缺少必要输入、测试未挂载或用例未执行都须报错。真实外部服务仍需独立授权。不要用 `--all-features` 替代各专项的准备和验证。

主要功能开发期，本地验证随业务影响扩大。先选最小可复现场景，再覆盖本次修改涉及的正常行为、关键边界和错误处理。修复缺陷时保留能复现原问题的最小回归。受影响范围明确、相关验证通过并满足适用的[独立审查要求](../AGENTS.md#43-高风险验证和独立审查)后，可以完成日常任务。

- 修改库、插件或 Backend 内部实现，优先指定包和目标，必要时用 `--case` 定位单例。完成后运行相关单测和公开边界功能测试。新增用例须确认实际挂载、发现并执行。
- 修改公开契约、共享类型或跨模块行为，同时检查直接调用方和受影响的示例。范围不清时扩大到相关包或完整离线回归。变更算子要核对双内核逐点等价，变更因子要核对预热与无前视，变更撮合、入账要核对成交时点、唯一性、费用、资金和仓位。用独立预期验证，不能从被测结果自动更新答案。
- 修改 Worker 调度、取消或进程管理，先验证受影响的常规用例。只有明确指定 issue 专项后才选择对应的调度、控制或生命周期组。涉及真实接管、外部服务等受控条件时，按授权取证。缺少必要条件时明确未验收的部分，可继续处理独立工作。
- 纯文档修改检查引用、规则和示例命令的一致性。仅当文档同时参与构建或作为测试输入时，补验其消费者。

`scripts/*_tests.py` 只负责参数、调度和退出状态，不在入口编写用例。`crates/` 各库和根包 `onlyalpha` 按测试类型选择入口。单元测试由 `unit_tests.py` 调度，常规功能测试由 `func_tests.py` 调度。`plugs/` 各插件主包通过 `plug_tests.py` 单独运行，分开统计两类测试。正式 HTTP、MCP、故障回归和发行验证分别由 `api_tests.py`、`mcp_tests.py`、`issue_tests.py`、`release_tests.py` 调度。根目录 `tests/` 下的用例文件按 `test_<项目>_<子功能>.py` 或 `test_<项目>_<子功能>.rs` 命名，只覆盖一个子功能，可包含该子功能的多个正常、边界和异常用例。例如 `tests/api/test_backtest_ashare.py` 只验证 A 股回测。共享夹具、辅助代码和 Cargo 挂载放在 `tests/support/`，不在其中定义独立业务用例。

仓库测试入口统一命名为小写 `<职责>_tests.py`。按行为与调用边界归类，执行耗时不改变归属。下表列出常规入口和需明确指令的专项入口。首次构建或锁文件更新后，可先用 `cargo fetch --locked` 准备依赖。测试构建和发现使用本机缓存。示例中的 `python3` 使用 Python 3.11 或更新版本，开发版本见 [Python 版本文件](../.python-version)。

| 命令 | 检查内容 | 运行时机 |
| --- | --- | --- |
| `python3 scripts/unit_tests.py` | [各库](#库测试)的单元测试和[根包](#backend-常规测试)的库、二进制单元测试 | 修改模块内部逻辑时按包或目标选择 |
| `python3 scripts/func_tests.py` | [各库](#库测试)的集成测试和 Rust 文档测试，以及[根包常规功能测试](#backend-常规测试) | 修改公开接口或 Backend 接线时按包或目标选择 |
| `python3 scripts/plug_tests.py` | 各插件主包的[单元测试和离线功能测试](plugin_testing.md) | 按受影响的插件和目标选择，工件按需 |
| `python3 scripts/issue_tests.py --area offline` | 测试选择、工件、隔离和故障处理的离线回归 | 明确指定 issue 离线回归时 |
| `python3 scripts/issue_tests.py --area cache` | 缓存、运行状态、任务预算和分块传输的具名回归 | 明确指定 issue 缓存回归时 |
| `python3 scripts/unit_tests.py --completion-diagnostic` | Runtime 完成记录的诊断分支 | 相关编码和限额变化时 |
| `python3 scripts/api_tests.py` | 正式 HTTP 路由、请求、状态码、权限、响应体与实际导出的 OpenAPI | 入口或就绪状态变化时，接入后按接口影响选择 |
| `python3 scripts/mcp_tests.py` | 正式 MCP 握手、发现、授权、工具调用、拒绝与答复失联 | 变更 MCP 或共用路由、凭据、参数、调度时 |
| `python3 scripts/issue_tests.py --list` | 只列出已知问题、故障恢复、必要对照和诊断选择 | 按问题显式选用 |
| `python3 scripts/release_tests.py --list` | 只列出升级、迁移和 Linux 双映像检查 | 发版前按[发行规则](release-versioning.md#发版检查)逐项指定 |

`python3 scripts/api_tests.py` 启动真实回环监听，验证原始 HTTP、认证、OpenAPI 原件和正式 CLI。[客户端功能测试](../tests/api/test_http_transport.rs)用实际二进制向受控回环服务确认一次，分别验证业务失败和完整的 300 秒发布等待超时。两例都只查询原 Run，退出 1，标准输出为空，标准错误包含对应状态、提交 ID 和 Run ID。超时用例保留最后一条在途查询，默认入口需至少五分钟。获准的 release 专项用 `python3 scripts/release_tests.py --check runtime-ab-business --linux` 在已授权的空受理队列上执行双映像联合组。实库用例使用与受验源码配对的已签发二进制，客户端不继承数据库授权。

[联合用例](../tests/api/test_http_publication.rs)依次核验两套映像。恢复 A 后独立核对原有历史和本批新增的 12 个 Run，其中 9 个成功发布、3 个取消。每个 Run 只有一次 Attempt。取消的 Run 均不得有发布或结果成员。

1. A 映像先发布现货、永续两份整日研究和一份下一开盘现货回测，保留丢失回执及原身份查回验证。每个市场另由真实 CLI 确认分钟回测并等待正式统计。原身份重放只命中原 Run，更换准备和提交身份后各独立复跑一次。逐点核对[因子绑定与可见行情](../tests/support/storage/research_binding.rs)、[成交、账户和资金费](../tests/support/storage/minute_economics.rs)。至此共 7 个成功 Run。
2. 原宿主退出后，新宿主以只读凭据经 HTTP 和新 MCP 会话查回两份研究的原回执、状态及四成员正文。交错查询两市场共四份分钟回测，核对原 Run、获胜 Attempt、发布指纹、统计和成员摘要。交换同市场两次发布的指纹须返回 `MISMATCH`。CLI 用原提交 ID 或 Run ID 查回，均须输出同一份统计。
3. A 映像另发一笔[分钟现货回测](../tests/support/storage/restart.rs)。在已派发且原 Attempt 为 `ACTIVE` 时中断宿主，确认计算子进程已回收、控制会话已释放。新宿主在原租约内只读查回 `RUNNING`。再经 HTTP 请求业务取消并观察 `CANCEL_REQUESTED`，关闭该宿主。按 PostgreSQL 时钟确认租约到期后，再启动宿主收尾。原 Attempt 归属原 Worker，状态为 `EXPIRED`，原因为 `LEASE_EXPIRED`，Run 终态为 `CANCELLED`。另启新宿主只读查回终态。
4. 切换至 B，按其发行清单发布一份研究和一份下一开盘现货回测。另分别等待研究和回测的计算进程接收原输入，核实唯一尝试仍在执行，用 HTTP 取消并查回原回执。这两笔的 Run 和 Attempt 均须为 `CANCELLED`。

中断场景的运行中和已取消两种状态均经 CLI、HTTP 与新 MCP 会话查回。查询统计时，HTTP 和 MCP 返回 `MISSING_EVIDENCE`，CLI 退出 1，标准输出为空，标准错误保留状态和查询身份。各只读窗口前后核对原作业、尝试、单写会话及[计算子进程记录](../tests/support/storage/research_operator.rs)，证明查询未触发策略重跑。业务取消和租约到期收尾各自独立取证。

MCP 默认使用实际回环监听器和 rmcp 客户端。用原始 POST 验证重复键、版本、来源和大小限制。丢弃调度答复验证原命令查询线索。

发版检查 `runtime-ab-business` 使用[独立配对](#配对隔离与完整验证)联合场景，每批只执行一次。A/B 映像都要验证同主体跨入口受理、丢答复只读找回、重新认证、固定发布和跨主体拒绝。B 在途任务还要区分 RPC 取消、断开和显式业务取消。必须使用真实服务、客户端和 CLI 二进制，缺配置、漏测、忽略或失败均阻塞。

回测使用已准备的行情、策略与规则，检查信号时点、下一开盘、成交唯一性、费用、资金、仓位、权益及收尾。Research 检查预热、样本划分、逐点值、样本外边界、统计和报告归属。内部节点在所属库核对，协议场景只断言调用者可见的输入、过程、结果和错误。读取行情单独核对标的、范围、精度与数据。插件加载、WASM 能力和交易规则由组件验证，回测无需每轮搭建行情接入、安装插件或准备实库。

### 集成与阶段验收

**常规离线回归。** 分别运行 `python3 scripts/unit_tests.py` 和 `python3 scripts/func_tests.py`，再验证 Runtime 完成诊断、插件默认范围。两个默认入口已覆盖 Backend 的单元测试和常规功能测试。离线回归不执行实库、签发、接管、发行等专项，也不代表正式接口通过。

**持续集成。** [工作流](../.github/workflows/quality.yml)对推送到 `master` 的代码和面向 `master` 的 PR 异步执行常规离线回归。核对整次推送或 PR 合并结果，只有变更全部属于普通、不可执行的文档文件时才跳过上述回归。范围包括 `docs/` 中的 Markdown、各级 `README.md`、各库的 `BENCHMARK.md` 和根目录的 `AGENTS.md`、`CONTEXT.md`。代码与文档混改、无法确定差异或手动触发时执行常规范围。单元测试作业运行 `scripts/unit_tests.py`，离线矩阵的 `func` 作业独立运行 `scripts/func_tests.py`，Backend 用例随对应任务运行。HTTP/OpenAPI 与 MCP 分别执行非空的实际接口用例。CI 启动默认单元测试、功能测试、插件、HTTP、MCP 和已选的 issue 离线回归入口时只继承标准输入、输出和错误流，保留入口原有的输入检查。

**持续集成。** [工作流](../.github/workflows/quality.yml)对推送到 `master` 的代码和面向 `master` 的 PR 执行 Rust 静态检查和常规离线回归。仅当整次推送或 PR 合并结果只改动普通、不可执行的文档文件时，才跳过这些检查和回归。范围包括 `docs/` 中的 Markdown、各级 `README.md`、各库的 `BENCHMARK.md` 和根目录的 `AGENTS.md`、`CONTEXT.md`。代码与文档混改、无法确定差异或手动触发时执行完整范围。

必需作业 `unit-tests` 准备锁定依赖后，先按[本地提交检查](../.pre-commit-config.yaml)的命令运行 Rustfmt 和 Clippy。Rustfmt 检查整个工作区，Clippy 检查工作区默认特性下的全部目标。格式差异或 Clippy 警告会使该作业失败并阻止合并。两项通过后再运行 `scripts/unit_tests.py` 和 Runtime 完成诊断。

离线矩阵的 `func` 作业独立运行 `scripts/func_tests.py`，Backend 用例随对应任务运行。HTTP/OpenAPI 与 MCP 分别执行非空的实际接口用例。CI 启动默认单元测试、功能测试、插件、HTTP、MCP 和离线回归入口时只继承标准输入、输出和错误流，保留入口原有的输入检查。

**CI 专项选择。** 普通 PR、推送和未勾选专项的手动工作流均跳过 issue 和 release。只有在 GitHub Actions 手动运行 `Layered Quality` 并勾选 `run_issue_offline` 时，才额外运行 `python3 scripts/issue_tests.py --area offline`。该选择不触发其他 issue 组或发行验证。

**集中验证。** 重要模块集成或章节结束时执行常规离线回归和相关跨模块场景。主要功能成型后，在阶段验收中集中验证整日回放、持久化、真实接口、故障恢复和资源边界，专项仍按本节的明确指令执行。发行前按发行规则核对所需证据。外部服务、Web 整体和跨平台复跑仍需明确授权，专项要求以相应契约和阶段清单为准。

本地与 CI 分别说明验证范围、结果和未覆盖的相关风险。CI 运行期间可以继续独立开发，发现回归及时处理。缺少必需证据、失败或未执行均不得计为通过。质量门禁变更及其他高风险改动须在提交前取得直接相关的验证和独立审查，遵守[收尾与仓库维护](../AGENTS.md#6-收尾与仓库维护)。

### GitHub 安全检查

[安全工作流](../.github/workflows/security.yml)独立于业务回归的文档分流。面向 `master` 的 PR、推送到 `master`、每周定时任务和手动运行均执行 CodeQL 与 zizmor。CodeQL 分别分析 Rust、Python、GitHub Actions 和 C/C++（含测试辅助代码）。zizmor 按[仓库规则](../zizmor.yml)检查工作流，无法解析已收集的输入时作业失败。两者均向 GitHub Code scanning 提交结果。按提交号、工具和语言核对分析记录，缺少结果时不能将零告警视为已覆盖。

Dependency Review 只在 PR 上检查依赖差异，覆盖运行时、开发和未分类依赖。新增依赖命中检查的阻断条件时作业失败，依赖图不可用或权限不足时不能计为通过。主线推送、定时和手动运行没有 PR 差异，该作业按设计跳过。

GitHub 的依赖图和 Dependabot 告警需要在仓库设置中启用。[定期版本更新](../.github/dependabot.yml)每周检查 Cargo 工作区和 GitHub Actions，常规更新分别最多保留两个和一个待处理 PR。为降低刚发布版本带来的风险，常规更新只考虑发布已满 7 天的版本。安全更新不受该冷却期限制。审查更新时保留 Actions 的完整提交 SHA，按[依赖门禁](rust-kernel-development.md#安全补丁与依赖门禁)核对清单、锁文件、许可和受影响工件。报告安全问题请参阅[安全策略](../SECURITY.md)。

### 第三方工具的证据范围

静态审查、安全扫描和第三方测试工具只为明确的问题提供辅助证据，产品行为和验收依据仍由正式契约及对应测试确定。按[工程指南](../AGENTS.md#31-复用简化和选型)核对现有能力、许可、安全和维护成本。新增工具须说明现有检查的具体缺口。专项记录工具版本与适用范围，在问题归属处修复，禁止为通过检查扩大豁免。临时报告留在任务上下文。

### Web 工作台验证边界

独立 Web 验证仍暂停。以下分工用于后续获准的[用户流程](web-product-development-mode.md)，不增设当前测试入口或测试类别。

- [前端工程命令](architecture/web-workbench.md#开发命令与构建顺序)检查冻结安装、契约生成差异、静态构建和类型。干净检出时先生成所需客户端、运行 Vite，再检查类型。以上结果不能证明接口可用或业务操作成功。
- 正式 HTTP/OpenAPI 与 MCP 分别经各自入口核验。启用 WS 后按影响核对真实帧、授权、断线与基线恢复。浏览器重连、后端重启、Worker 实库接管和正式发布各自取证，未运行的专项不得计为通过。
- Web 功能测试从正式界面进入，经实际服务核对用户可见结果。例如手工准备就绪后不自动启动，用户确认后能在重开页面时查回原任务，取消与受理竞争时不误报。不得以直接请求、数据库操作、模拟响应或注入状态替代应由用户完成的步骤。没有正式入口时说明缺口。

### 局部调试与问题回归

缓存专项通过 [用例登记](../tests/issue/selection.py) 复用各库和 Backend 的 Rust 测试。可用 `--group execution`、`--group market`、`--group research` 或 `--group resources` 选择一组，也可用 `--case` 指定完整用例名。`--list` 单独列出上游链接、实际断言和未覆盖场景。链接只供追溯，执行时不访问上游，也不读取文档作为预期值。专项不重复加入主线 CI。恢复测试只证明实际经过的检查点或重放路径，额度测试不替代进程内存实测。

`issue_tests.py` 和 `release_tests.py` 无参均拒绝执行。两者复用[内部执行模块](../tests/support/_backend_checks.py)。引用[上游案例](engineering/reference_registry.md#worker-执行与故障恢复)时说明触发条件、旧行为、正确预期、回归名称和依赖。仅把适用于本工程的风险转为可复现用例。例如 [LEAN #10091](https://github.com/QuantConnect/Lean/issues/10091) 报告启动失败后剩余作业丢失，使用 `storage-takeover` 的 `process-faults` 组核对原队列和后续作业。

先说明保护的事实、故障边界和正反例。将适用的上游 issue 转为最小回归。跨段、跨帧和计量溢出优先用真实小件、独立字节预期和受控计量起值验证。性能目标、样本大小与累计历史不决定交易准入。保留授权、协议安全、完整独立复演和恢复要求。

固定黄金输入与独立核算的答案，不从被测结果自动刷新预期。组内共享不可变前置，复用构建、发现与仍有效的预检。登录、认领、租约、队列和恢复结果不得跨批缓存。共享可变状态按用例隔离或串行。正式验收已完整覆盖的同条件检查只核一次，相关状态变化后重新取证。分开记录准备、构建、执行、复演和收尾，长周期性能、压力和环境专项按目的另跑。

在工作树根目录按问题选择局部验证。已有有效结果须对应同一源码、工件、参数、平台和输入。普通编译错误修复后直接复验。保留失败输出和退出码，不循环重试。涉及未决副作用时先查原操作，同一问题三次未解决遵守[工程指南](../AGENTS.md#3-任务范围与实现)。

```bash
python3 scripts/unit_tests.py --package onlyalpha-json
python3 scripts/unit_tests.py --package onlyalpha-json --lib --case strict_json_tests::rejects_decoded_duplicate_keys_at_every_depth
python3 scripts/plug_tests.py --package onlyalpha-data-source-local --lib
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --test spot_simulation
python3 scripts/func_tests.py --package onlyalpha --test cli
python3 scripts/issue_tests.py --area worker-local --group control
```

后两条用于无凭据快测。日常编译、检查、库测试和这些本地入口无需 Docker、数据库、外层监督、全局双锁或系统压力采样。编译并行度沿用 Cargo 和开发者配置。遇到进程失控、真实 OOM、系统危急、明显卡顿、磁盘不足或用户叫停，停止受影响操作。全机 Swap 短时变化不触发中断。正式验收、资源专项与性能测量仍按原约束执行，不允许从受控入口回退到快测。适用边界见 [ADR 0159](adr/0159-linux-container-deployment-and-verification.md#影响与取舍)。

生命周期、末帧、探针和局部预检需要最小环境，入口自行设置单测试线程。禁止额外凭据、注入变量或继承描述符。末帧与探针还需显式提供[只读组件](#worker-无库快测)。

```bash
env -i HOME="$HOME" USER="$USER" PATH="$PATH" TMPDIR="$TMPDIR" python3 scripts/issue_tests.py --area worker-local --group lifecycle
env -i HOME="$HOME" USER="$USER" PATH="$PATH" TMPDIR="$TMPDIR" python3 scripts/func_tests.py --package onlyalpha --test preflight
```

Backend 快测逐目标构建，列出完整用例和忽略列表各一次。构建前后和整组收尾核对源码内容，每次发现和执行前后核对构建参数、环境、测试程序和对应 Backend 实物。末次核对失败使本批失效。只复用 Cargo 构建缓存，同一调用内复用已核实的目标和发现列表。各组使用独立初态，不复用业务结果。同一 Cargo 输出目录的 Backend 快测共用 `debug/OnlyAlpha`，入口仅在该目录内串行构建和验证，退出即释放。不同输出目录可并行。直接运行的 Cargo 命令不参与排队，若替换了工件，本批快测失败。

## Backend 常规测试

只验证 Backend 时，用 `--package onlyalpha` 指定根包。下列两条命令分别运行全部根包单测和常规功能测试。两个入口都核对根包的 Cargo 目标、源码和工件，不接收数据库、业务凭据、账户或部署输入。常规功能测试自行隔离预检环境。

```bash
python3 scripts/unit_tests.py --package onlyalpha
python3 scripts/func_tests.py --package onlyalpha
```

| 入口 | 指定根包后可选的目标 | 执行范围 |
| --- | --- | --- |
| [unit_tests.py](../scripts/unit_tests.py) | `--lib` 或 `--bin OnlyAlpha` | 分别运行根库和可执行程序中挂载的全部单元测试 |
| [func_tests.py](../scripts/func_tests.py) | `--test cli` | 当前构建可用的 CLI 用例，包括参数冲突、权限拒绝及进程管道 |
| `func_tests.py` | `--test preflight` | 在最小环境中精确运行连接前的两个配置反例 |
| `func_tests.py` | `--test storage` | 执行能力、调度时限、首次认领及续租顺序，无需数据库 |

根包使用 `--case <完整用例名>` 时必须同时指定目标。例如 `python3 scripts/func_tests.py --package onlyalpha --test cli --case version_reports_the_workspace_release`。每个目标分别读取完整清单和忽略清单，空单测目标、未登记目标、漏跑、重复或忽略常规用例均失败。根包关闭了集成测试自动发现。新增功能用例要挂载到 [Cargo 目标](../Cargo.toml) 并登记调度范围，新增模块单测须从相应源码入口可达。

Storage 目标包含常规、实库、故障与发行用例。完整目标的发现清单须与所有登记分组的并集相等，条件编译的子集也不得出现未知用例。只有指定的签发辅助用例可标记忽略，由所属专项精确调度。常规选择不能经单例参数进入专项。首次认领的常规测试与独立调度专项共用测试源码，分别核对各自的实际目标。常规结果不抵扣部署、真实接管和正式 CLI 验收。

`python3 scripts/issue_tests.py --area offline` 运行[离线回归](../tests/issue/offline.py)。新增 Python 回归须登记到对应组，需专门监督的用例保持独立。未归类的用例文件、重复登记或任一组失败均阻塞该入口。

## 库测试

在仓库根目录运行以下两条命令，可覆盖全部基础库和 Backend 的常规测试。两者都支持单独使用 `--list` 查看范围。

```bash
python3 scripts/unit_tests.py
python3 scripts/func_tests.py
```

两个入口从 Cargo 工作区元数据发现 `crates/` 下的 Rust 库，按测试类型选择目标。`unit_tests.py` 运行各库 `--lib` 中的内联单测和 `src/tests/` 挂载的单测。`func_tests.py` 分别运行各库 `tests/` 下由 Cargo 识别的集成目标和公开接口的 Rust 文档测试。共享辅助模块和夹具随目标加载。库测试无需启动应用、连接数据库或访问外部服务。根包范围见 [Backend 常规测试](#backend-常规测试)。插件、示例和基准单独验证。

Rust 文档测试在宿主机运行，单列统计。它们验证公开接口的使用边界，包括应被编译器拒绝的 `compile_fail` 反例。仅验证文档时用 `python3 scripts/func_tests.py --doc`，可加 `--package <完整库包名>`。明确选择文档测试却没有用例、发现忽略项、逐例结果与汇总不符或命令失败均返回非零。

`--linux` 必须放在最后，不能与 `--package`、`--doc` 或 `--completion-diagnostic` 同用。`python3 scripts/unit_tests.py --linux` 运行 `crates/` 各库单测，`python3 scripts/func_tests.py --linux` 运行 `crates/` 各库集成测试。根包和库文档测试仍通过宿主机入口验证。

`python3 scripts/unit_tests.py --completion-diagnostic` 只为 Runtime 单测启用对应诊断特性，精确核对完成记录编码长度和上限分支。该结果不代替默认特性的库测试。

以 [Account](../crates/account/README.md) 为例，下面的命令依次选择本库单元测试、本库功能测试、估值集成目标和其中一个用例。

```bash
python3 scripts/unit_tests.py --package onlyalpha-account
python3 scripts/func_tests.py --package onlyalpha-account
python3 scripts/func_tests.py --package onlyalpha-account --test valuation
python3 scripts/func_tests.py --package onlyalpha-account --test valuation --case same_scope_unfunded_position_history_cannot_create_account_equity
```

`--package` 使用完整 Cargo 包名，只运行所选入口下该包的测试。单元测试可加 `--lib` 指定库目标，功能测试可加 `--test <目标名>` 指定一个集成目标。`--case <完整用例名>` 在当前入口选中的单包范围内精确匹配，集成用例重名时须用 `--test` 指定目标。选定集成目标或单例后不再运行文档测试。没有集成目标的库仍可验证文档用例。指定的目标或用例不存在、选中忽略项、没有可执行用例或必需项缺失时，命令以非零状态退出。按包选择不能与交易黄金组、完成诊断、回测输入专项或受控全库模式混用。

CI 调度和各项结果的适用范围见[集成与阶段验收](#集成与阶段验收)。
原 Gateway v1 协议及其验证入口已按 [ADR 0153](adr/0153-retire-gateway-v1.md)清退。现行插件契约以版本化 WIT 为准。
日常快测按影响选择库与具名黄金项。正式验证按[部署与验证决策](adr/0159-linux-container-deployment-and-verification.md)选择对应入口，保留依赖方向检查和 Cargo 的库目标。

按包名和目标区分不同库的同名测试，逐个核对所属包、源码路径、目标类型、工件身份、完整清单和忽略清单。全库模式下任一目标为空、用例被忽略、漏跑、重复、汇总与逐例记录不符或退出异常均失败。每个目标只输出一份测试汇总。用例需要启动子测试进程时，自行捕获并验证子进程的输出与退出状态。全部成功后，各入口报告所选类型的用例数。

全库、按包和交易黄金组构建关闭调试信息，对第三方依赖做一级优化，保留调试断言和溢出检查。`--backtest-input` 局部快测沿用 Cargo 默认测试配置。按 Cargo 元数据找出插件的 `cdylib` 目标，与[组件登记表](../tests/support/libraries.py)逐项核对包名、目录和目标。新增未登记组件、遗漏或错绑均失败。组件不参与库测试构建与执行。

正式全库和多库交易黄金组沿用同一批次的输出锁，按原 Cargo 特性分组构建，每个库目标只构建一次。全部库完成发现后，优先派发选中的 Runtime，其他库按包名补位，最多两个库测试进程并行。每进程使用一次 `--test-threads=1`，同一库的多个目标和目标内用例均串行执行，4,000 笔连续交易仍在同一会话完成。各库使用自己的包目录、只读工件和独立临时目录，仅向需要的库挂载只读输入。交易黄金组和回测输入专项仍只运行选定的单元测试，数据库队列不参与该调度。

受控执行前打印本批独占日志目录 `target/phase33-linux/units-*/`。单测用包名、功能测试用 `<包名>.<目标名>` 作为文件名前缀，分别写入 `.stdout` 与 `.stderr`，中断时保留已写出的原始字节。入口按目标汇总两路输出、发现数、选择数、单调时钟起止、耗时、线程参数及退出码。并行区间会重叠，整批耗时看入口总用时。发现失败后停止补位，收齐并报告其余在途结果后再释放输出锁。定向黄金组只证明所选范围。

### 资源专项的保护措施

本节及下文的资源就绪、停派与编译树要求仅适用于资源、性能和故障注入专项。按 [ADR 0159](adr/0159-linux-container-deployment-and-verification.md)，普通编译、Worker 及数据库功能验证均不以专项、全机 Swap、外层监督或全局双锁为前置。只对共享输出或测试空间互斥。

持有开发验证锁与生命周期锁的外层进程通过 [内部执行模块](../tests/support/_backend_checks.py)的 `supervised_local` 监督独立的本机命令。该函数只管理无业务写入的进程组。监控每秒读取一次系统压力、已用 Swap 和实际换入换出页数，启动前至少观察 5 秒，派发与退出各补一次。进程组绑定前禁止执行。原始输出和资源时间线分别保存在源码外。监控异常、失联、压力危急或未知、命令组未回收均停止验证。

5 秒窗口内 Swap 净增达到 64 MiB、换入换出合计达到平均 32 MiB/s，或相邻样本、同一秒定时区间内累计换页达到 128 MiB 时停止。补样不清零累计量。压力为 2 且上述条件均正常时允许功能验证。独立编译在正常时最多两个作业，警告下新命令只开一个。性能对比从开始采样至收尾须持续为 1。功能验证固定一个编译作业，入口把 `RUST_TEST_THREADS=1` 转为一次显式的 `--test-threads=1`，用例内部竞争和并发仍按原设计执行。未受控预检默认四线程。

独立命令因资源或监督异常而中断时，组长与组内编译进程共用原有 10 秒收尾时间。组长退出后只查询原进程组是否消失，不再发中断信号。日志分别保留首次停止原因和收尾结论。即使收尾已确认，本次验证仍失败，不自动恢复。正常执行结束时若有残留仍立即失败。

容器资源专项保留同一宿主双锁和停验线。先核实容器及虚拟机内存上限、数据库占用与磁盘余量，单 Cargo 作业、单测试线程。容器内监控当前值、峰值、内存事件和退出。控制通道和真实执行分别核对。监控失联、资源不足或超时即停，禁止自动重启，确认原对象的退出、回收和连接后再判定结果。

### 无凭据检查

[验证 Compose](../deploy/docker-compose.verify.yml) 仅承载回测依赖解析、看护引导与就绪、停派通道和短时编译进程树。[功能入口](../scripts/issue_tests.py)按用途单独展开。展开前后核对本批冻结文件的权限和摘要，逐项核对展开后的命令、镜像、断网、挂载与权限，再核验实际容器、资源读数和退出状态。元数据和首次认领调度由构建入口分别验证。

依赖解析和停派通道各限 384 MiB，引导与就绪、短时编译树各限 640 MiB。内存上限与内存加交换上限相同，PID 上限为 32（含线程），每个临时文件系统 16 MiB。引导和短编译树另挂载临时可执行输出目录。停派样本的证据盘余量须大于 768 MiB，引导、就绪和短编译树须大于 1,280 MiB。只使用单编译作业、单测试线程，不接触配对、登录和数据库内容。峰值触顶、受监控的内存事件非零或采样缺失均立即停验，正常退出也不接纳产物。

资源监控与故障注入专项当前仅做离线核对。就绪、38 项停派和 7 项短编译各需独立的单次实测授权。计划批准、历史授权、离线对照和其他批次结果均不能代替。预检即计次，不能串联、补跑、重启或自动调额。短任务预算不适用于正式构建、Worker、整日回测或故障接管。

- 元数据检查使用固定的 Cargo 命令。工作区归属、依赖方向、组件和冻结源码核对通过后，标准输出保留 JSON 原文，诊断写入标准错误。
- `python3.12 scripts/issue_tests.py --area spot-dependencies --linux` 要求宿主 Python 3.11 以上的 `tomllib`。按锁文件核对本地包、索引和归档，只读挂载本次筛选的缓存，不带入 Cargo 登录或配置。在已核验的目标工具链上用 `cargo tree --locked --offline` 解析 `onlyalpha-data-source-binance` 的依赖，逐项查验来源和版本，并比对完整输出摘要。工具链或依赖变化后须复核原文差异，见[现货基准依赖图复核](audits/spot_day_dependency_graph.md)。依赖解析不证明编译、WASM 工具齐备或回测通过。
- `python3 scripts/issue_tests.py --linux-check bench` 检查 `onlyalpha-data-source-binance` 的 `spot_day` 基准目标。实际回放和计量另按[整日现货性能测量](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#整日现货性能测量)执行。
- `claim-schedule` 只用标准库和实际调度模块构建[调度专项](../tests/support/storage/claim_schedule.rs)，按全名核对发现清单，串行执行两例。检查首次认领后两个槽的续租顺序、普通控制位置和超期停派。独立调度结果不能抵扣真实认领或退出验收。

#### Worker 专项登记

仅 `memory-readiness` 和 `compile-tree` 使用本节登记。普通 Worker 功能测试不读取登记。两项实测均须由负责人另行明确授权，使用各自的固定命令，不支持单例、附加参数或环境开关。启动即计次，预检失败、竞争、中断或结果未知时保留现场，不删除登记、不补跑。

- 受信外层先核实本批授权原文、既有对象、挂载、进程组与未决状态。无法排除占用、关联或残留时停止。外层负责消息真实性和授权顺序，入口只核对登记的一致性，不能自行签发或追认。任何已用授权号、批号都不得跨用途复用或互换。
- 登记目录在源码外，属主为当前有效 UID，目录权限 `0700`，普通文件权限 `0600`，禁止链接。外层独占创建 `manual.request`，上限 16 KiB，使用 Python `json.dumps(..., sort_keys=True, ensure_ascii=False, allow_nan=False)` 的 UTF-8 字节加单个换行。禁止写入凭据。
- [登记核验](../tests/support/_backend_checks.py)的 `readiness_binding(source, purpose)` 按 `onlyalpha.worker-probe/2` 核对用途、完整命令、工作树根、冻结源码摘要、镜像、工具链、看护及编译工具摘要和 Compose 摘要。短编译另核对七个有序场景和编译命令。源码冻结仍覆盖整个验证输入。文档不充当执行清单或授权凭证，登记不得附加 `plan`、`checks` 等字段。
- 两项都要提供独立的 `authorization` 和 `batch`（互异的 UUIDv4 小写 32 位十六进制）、`prior`（原验证容器完整 ID）、`pids`（原进程及进程组号）及 `databases`（固定两库身份、健康和启动记录原字节的 SHA-256）。两份清单均非空、去重、升序。
- 在仓库根目录以严格无凭据环境发起。入口先独占创建 `consumed`，核对登记后在 `consumed/<batch>` 独占保留原请求副本，再取得双锁。外层不重复持锁，独立留存命令、时间、两路原文和退出码。记录未执行点和未决收尾。
- [登记回归](../tests/issue/test_worker_memory_readiness.py)和[编译树原件对照](../tests/issue/test_worker_compile_tree.py)通过[离线场景调度](#cargo-长编译的离线核算)运行。在无计划文件的临时目录中核对两种合法登记，并拒绝旧格式、错绑、重复消费、已用标识和外层原件替换。不会读取或创建实际登记。

#### 无凭据资源专项

- `python3 scripts/issue_tests.py --area worker-local --group memory-readiness --linux` 使用 `/private/tmp/oa33-memory-readiness-<有效 UID>`，只核对内存就绪。不得连带启动停派或编译专项。
  - 先做至少 5 秒的宿主采样。按单作业功能核验和原资源保护执行，60 秒含收尾。只使用原 `bootstrap` 配置的一台临时断网容器，内存及内存加交换均为 640 MiB。双库检查限创建前和原对象退出后各一对，正常共 4 次统计 GET 和 4 次引擎身份 GET，每对严格小于 2 秒。容器内只读两组内存原文，中间只核对一次源文件和工具摘要。不得编译、接库、执行样本或领取工作。两次读数须来自同一容器，VM 总量与引擎一致。保留原件、起止、间隔、分项及可见回收计数。只允许一次 `start` 和随后同一对象的 `closed`。原回显、退出、独立仲裁与观察、双锁、来源、宿主末次采样全通过才判就绪。
  - VM 可用量不高于 640 MiB、连续两点不高于 1,280 MiB 或原保护条件触发时立即停派，仅做必要收尾。首点告警后第二点高于 1,280 MiB 可恢复。仅末点告警按“告警，暂不就绪”非零退出，不补第三点。退出 0 只表示本次完整链路和余量通过。保留临时对象待核实无引用并结案后定向释放。原专项仍须新授权、从头采样并独立计时及裁决。
- `python3 scripts/issue_tests.py --area worker-local --group compile-tree --linux` 只用于短时编译进程树验证。负责人对本批实测另行明确授权后才可按原序发起一次。禁止与就绪检查、38 项停验或长编译串联。
  - 先另获旧对象只读安全核对许可，在双锁下按完整 ID 查清残留、引用与双库身份。核对通过后还须收到本批七例单次实测指令。外层按消息先后核实原文，排除引用、转述、仅批准计划及已耗指令。两批未决对象和七例末对象、原登记、挂载及已消费请求均原位保留。原失败连续计次，禁止用换目录、换源码或改文档恢复授权。
  - 原件目录为 `/private/tmp/oa33-tree-run-<有效 UID>-<固定标识>`，请求目录为 `/private/tmp/oa33-compile-tree-<有效 UID>-<固定标识>`。`TREE_DIRECTORY_ID` 仅固定原目录位置，不能证明实测获准。请求另含 `session`（本次授权会话的规范 UUID）和 `authorization_text`（本次单次实测授权原文，最多 2,048 字节）。
  - 双锁下复核现场后，外层独占保留 `context.json`、`inventory.json`、`states.json`、`databases.json`、`source.json`、`precheck.json` 和 `registration.json`。从独立核准的原消息、会话、实际批次、原件和专项输入建立预期。`source.binding` 保存完整专项输入，`registration.binding_sha256` 对其规范字节（含末尾换行）取 SHA-256。先登记该摘要、请求及预检摘要，再独占写入请求。禁止从待验请求反填预期。消费、双锁交接、启动和派发前核对原件、身份、场景、预算和顺序。任一不符即停止。
  - 在严格无凭据环境由入口持双锁。一次引导后依次执行正常收尾、排队撤销、迟到、重放、前端先退、前端超时和控制断流。最多 8 个容器、5 次编译。每容器含准备和收尾 60 秒，内部看护 55 秒，每次编译及观察命令各限 12 秒。保留至少 5 秒预采样和每秒宿主监控。独立观察从命令开始至原句柄确认退出共用 12 秒，握手、身份核对、链接屏障和收尾计入原期限，启动与等待上限分别为 5 秒和 8 秒，遇更短期限取剩余时间。引导 4 对、样本各 2 对，共 18 对双库检查。
  - 看护与独立观察者各自清点 PID、进程组和描述符，按每条管道的全部持有者核对四条输出和一条符号输入。11 个必需端点之外只接受同一 rustc 独占、不可继承的一对匿名管道读写端。记录完整 Linux 标志与 inode，排除标准流、观察者、init 和其他通道的额外引用。宿主在原夹查中逐条核对 fdinfo、命令、原程序和启动身份。早报前后、释放前和消失检查必须对应原树。只读链接与元数据，不打开管道。
  - 两侧从活体阶段起一直持有各自的进程目录句柄。过渡期锁存已见的消失，同号重现、改挂、身份冲突或意外读错立即停验。终点在原句柄查询前后都要求数字 PID 目录明确返回 ENOENT，原文件描述符仍来自同一个 File，其链接在原 proc 挂载且为符号链接。只有原链接下的 `stat` 可返回 ENOENT（2）或 ESRCH（3）。链接自身的 inode 可变。原目录被换、目录仍在、缺链接、残留管道或清点不一致均拒绝。
  - 看护在释放、原 wait、双路空 EOF 和清点后记录 `gXY <rustc> <ld>`。独立观察者在原标记关闭后记录 `clear <看护身份> <标记> XY`。X、Y 分别为各自对 rustc 和 ld 实读的错误号，两侧可不同。零创建只用 `-` 替代 XY，禁止 g 行。看护再用 `sZ <观察者>` 记录对观察者的实读。失败按来源、阶段、角色和错误号分列，不用后续清理覆盖首因。
  - 两路输出首字节即通知停派，分别保留前 4,096 字节并继续排空至 EOF，各自的标准 Base64 最多 5,464 字节。其余字段合计上限 5,456 字节。只有编译树的内存事件改用带填充的标准 Base64，每条原文至多 512 字节，编码至多 684 字节，整行计入其余字段。严格解码并逐字节回编码，沿用原内存判据。四条有效采样合计至多 3,046 字节，在场记录至多 767 字节，正常、零创建、在途拒绝三种路径的元数据上界分别为 4,060、1,676、4,081 字节。按四条最大异常采样、并发首因和收尾错误、控制及监督超期合计，保守上界为 4,951 字节。日志写入不得阻塞撤销与排空。
  - 只有正常例能读工件。先核实独立观察原句柄正常退出、两路原文到 sZ 及 clear 的阶段、身份、wait 和双 EOF，再隔离读回。退出时复核原前缀、原 D、R 及独立容器终态。两路记录各限 16 KiB。接收前、每次返回及最终返回均检查原件身份与字节。终点接收的两份声明各带两路 ASCII 原文和换行，接收进程逐项复核长度、摘要、角色、顺序和实际分支。含转义及其余字段的整包保守上界为 15,132 字节，限额仍为 32 KiB。拒绝重复键、旧格式、错绑、额外行、异常诊断及非空编译输出。
  - [看护](../tests/support/storage/control/stop_watch.rs)与只读观察者各自识别原进程、组和符号管道，宿主复核后才可触发在途故障。原 rustc 的 wait、两路 EOF、独立清点和原退出分别取证。首例另核对在场早报与四项接收反例，封存唯一诊断 ELF，禁止运行、分发或用作引导件。预定拒绝须逐例结案。末例保留原对象和退出 125，单凭退出码不能认定通过。实际异常优先停批，未决时保留原 ID、首因和未执行项，禁止重连、接管或重建。
- `python3 scripts/issue_tests.py --area worker-local --group stop-channel --linux` 只接受这组固定参数。先核对实时双锁与采样、离线控制帧和保护条件，再用固定 rustc 单次编译[标准库看护](../tests/support/storage/control/stop_watch.rs)。引导只读挂载冻结树内的单个源文件。编译后核对原进程表、唯一 ELF 与读回，再把本批产物只读交给独立样本容器。上次失败的引导件不得重用。

  持锁端按原操作逐次仲裁，容器内看护只能启动同一程序的无业务管道样本。控制输入输出与原样本分离。前一个心跳未确认时不预发新帧，等待不改变原 2 秒截止时间。失联、错误响应或超期锁停，原父进程关闭输入、排空输出并等待原子进程，另核原容器的退出与回收。按原件分别核对预期拒绝、正常收尾和未决状态。小样本不能抵扣完整停验、进程树、长编译或 Worker 接管。

  本组自行按固定顺序取得开发验证锁与生命周期锁，不在外面嵌套持锁命令。每例单独启动仲裁者，只有它和父端保留同号锁描述符。独立观察者用原进程退出通知核对仲裁者、客户端、前端与旁观者。仲裁者退出后父端仅保留互斥和取证能力。保留原 26 例，追加读写阻塞、九项收尾拒绝和末例仲裁退出。正常对照与预期拒绝分别核对。`still_live` 在首个心跳时只注入一次提前回收声明。须先核实接收端拒绝早报，再核对同一子进程关闭输入、双路 EOF、原句柄退出及进程消失，最终回收原件须完整通过。两阶段缺一项就停止。末例必须保留原容器、现场和非零退出，不能仅凭退出 125 判定通过。

#### 受监督的三组检查点

每对按固定顺序核对端点及引擎身份、双库身份、PostgreSQL 统计、ClickHouse 统计、双库身份、端点及引擎身份，再判定并留证。保留 CLI 上下文、版本和定向 inspect。每次身份读取改用固定的 `GET /v1.56/info`，每次统计仅按原库完整 ID 请求单次数据。四次请求各用一条短连接，前后核实已绑定的本地 Unix 套接字。禁用代理、重定向、缓存和失败重试。宿主不向容器或观察端传递套接字。整对必须严格小于 2 秒，并服从更短的阶段截止。

| 单独获准的完整批次 | 检查点对数 | 统计 GET | 身份 GET | 检查点内 info CLI |
| --- | ---: | ---: | ---: | ---: |
| 内存就绪 | 2 | 4 | 4 | 0 |
| 引导及 38 项停派 | 80 | 160 | 160 | 0 |
| 引导及 7 项短编译 | 18 | 36 | 36 | 0 |

身份只记录固定请求与计时、长度、结果及合规的 `ID`、`OSType`、`CgroupVersion`、`MemTotal`。不保存身份响应全文、头部或解析异常原文。两库统计请求和响应保留原件，精确字节余量和 CLI 舍入口径必须同时通过，另核 VM 实读。中断时按原件区分尝试、有效响应、已完成检查和未执行项，不补采。

#### 低余量与派发

以下持续时间判断适用于停派与短编译两批及其引导。独立就绪沿用上面的两点裁决。元数据、依赖解析和首次认领调度仍按各自原规则检查。

- VM 可用字节 A 高于任务上限 L 且不超过 2L 时告警。在途操作继续受监督，只允许原顺序中的观察、只读核验、心跳和收尾。仅同一对象、同一额度的有效 A > 2L 可在锁停前清警。不得加采或等待回升。
- 宿主以包含 `MemAvailable` 的同一读取命令起止包围采样。以当前开始减首次低读结束计算跨度下界，以当前结束减前次开始计算相邻间隔上界。区间有序、互不重叠且相邻上界不超过 2 秒时，下界达到 1 秒即按持续低余量锁停。连续告警涉及看护帧、不同对象或额度、间隔超过 2 秒时，标明持续性未证并保守停派。不能用诊断到达时间推断持续时间。
- 在下一对象准备、创建、启动、编译工具调用、派发、P/A/C 放行与工件接纳前复查。告警仍在即停止派发。末次采样告警未解除时整批未通过，即使原退出为 0 或预期的 125 也保留原状态，继续核查原句柄，缺证列为未决。
- A ≤ L、峰值触顶、计数回退、任一内存事件非零、磁盘不足、超时、身份、监督、锁或日志异常均立即停验。分别记录事件，单独 max 或退出 137 不能证明 OOM。宿主压力和三条 Swap 停点保持不变。锁停后不得恢复许可、发起新探测或接纳工件。

停派时先核对 `host/stderr` 的原始采样、触发项和计时，再查 `host/memory.jsonl` 中的启动端退出和进程组状态。在途仲裁中断时，`aborted_supervisor` 只记录已核实的场景、原进程号和退出码。独立观察异常另查 `observer.log`。中断记录不能替代 `supervisor.exit` 或独立终态证明，缺证时整批仍未通过。

按原记录分列磁盘余量、冻结副本、日志、工件字节和只读挂载，未知的临时空间峰值不得推算。父端持锁重读原时间线，把退出采样计入监控区间并集。38 项保留前 56 对、后 24 对和全部 80 对，分列身份核对、统计、同步阻塞和整批墙钟。只有同用途、同序、环境及缓存冷热可比时才比较均值和最近秩 P95。缺证或不可比时标明“提效未证实”，不以减少 CLI 次数推断回测提速。

受控入口缺少对应能力时，必须在构建、发现和传入凭据前拒绝。`python3 scripts/unit_tests.py --backtest-input` 仅快测 Runtime 具名单测，完整回测输入验收还需验证官方原件。

#### 普通构建与专项检查

`python3 scripts/issue_tests.py --linux-check build` 执行普通锁定构建。按实际目标和输入判断，编译器故障注入、首次测量和签发均不影响这项检查。

#### Cargo 长编译的离线核算

长编译的资源预算、定向中断、独立观察和回收判定仅核对静态输入与合成事件。[离线场景调度](../tests/issue/offline.py) 核对实际构建命令及用途、Worker 输入、工件、场景和回执，拒绝混用目标或把小目标专用的第七例用于完整根包。小目标没有命令行入口。

通过离线回归核对两种用途的输入、预算、请求竞争、回收和观察记录。

```console
python3 scripts/issue_tests.py --area offline
```

离线核对不产生实测授权、现场观察或工具来源证明。正式验证另核对实际使用的解释器、工具和输入。

两种用途分别绑定批次、例号、命令、只读输入、解释器、工具、冷目标和依赖缓存状态。独立期望与实收清单分别构造，逐件核对工具和看护库、构建脚本及输出、对象身份和写区隔离。按 [Cargo.lock](../Cargo.lock) 核对 rustix 1.1.6 的依赖边。算例选用 [linux_raw 后端](https://github.com/bytecodealliance/rustix/blob/v1.1.6/Cargo.toml)，保留 bitflags 和 linux-raw-sys，排除另一路后端的可选依赖和 Windows 目标依赖。锁文件校验和只证明归档声明，无法核准实际库和工具。

合成清单共 14 件，含 10 件引导输入。只读依赖区按 16 个文件和目录名额试算，另验证只有 10 个名额时拒绝。小目标和完整目标分别假设宿主设备剩余 4 和 8 GiB，日志预算分别为 800 和 4,100 MiB。以上均为内存算例，不改实机限额，不产生工件、登记、签发或执行许可。

| 用途和候选 | 假设时窗与余量 | 双库对数 | 控制请求与原帧 | 固定部分与含封装算例（字节） |
| --- | --- | ---: | --- | --- |
| `cargo build --locked -p onlyalpha-fee --example reference`，`debug/examples/reference` | 600 秒，余 51 秒 | 128 | 1,206 次，2,413 帧 | 285,560,458 与 761,660,682 |
| `cargo build --locked -p onlyalpha --bin OnlyAlpha`，`debug/OnlyAlpha` | 3,600 秒，余 231 秒 | 728 | 7,206 次，14,413 帧 | 1,624,203,658 与 4,185,884,682 |

以上数字用于核对算式和边界。未定额时只列缺口。首测逐项核对独立来源、单位、批次和硬限，按输入规模、同类工具开销、并存增量与排空保留试算。常规预算须另有同条件、九个阶段完整、无触限和提前停止的原件。受限结果只能说明下界。以下以完整目标说明两者共用的判定。

| 核算项 | 上界或通过条件 |
| --- | --- |
| 时间 | 预检、冻结、引导、准备、编译、读取、核验、排空、退出共享 3,600 秒。每步先扣未来工作和退出保留，再与原动作截止取较早者。首个停点起中断共用 10 秒，撤销传递、末核、存证和返回另留。达到截止即拒绝。按同端区间划分同步阻塞，跨阶段的双库检查只分摊一次。 |
| 内存 | 内存与含交换上限同为 L。常规 L 须高于同条件完整峰值、并存增量和排空余量之和。双库工作集加 L 须分别通过精确字节和 CLI 投影检查。VM 实读 A 须满足 A > 2L 才可派发和接纳。另以 V 表示 VM 总量，W 表示两库工作集之和，D 表示 CLI 投影余量。L 的整数上界取 `(A−1)//2`、`V−W−1` 和 `ceil(D)−1` 的最小值。投影按十进制精确计算，仍须通过原双判。以历史 A = 3,750,359,040 字节举例，仅此一项约束给出的整数 MiB 最大值为 1,788，不能用作分配建议。 |
| PID 和写区 | 32 个任务含线程、观察和排空，每个 tmpfs 仍为 16 MiB 且占内存。只读源码、只读依赖、独占工作区、目标、临时文件、日志、回读和 VM 后备分别限额。按实际设备合并剩余字节和文件数，扣除原下限及保留量后均须有余量。按批核对挂载身份、分配块、目录和元数据，排除原数据库卷及旧写区。 |
| 控制 | 每 0.5 秒至多一个 T，全窗最多 7,200 个 T，加 H、P、A、C、B、R 共 7,206 次。含初始 I 的双向原帧最多 14,413 × 114 = 1,643,082 字节。最后一个 T 收 E 后只允许一次 R。短会话仍限 128 次且拒绝 E。 |
| 双库 | 引导 4 对，长命令边界 4 对，另按派发后每 5 秒保守预留 720 对，合计至多 728 对。与确认退出重合时先计周期点。每对严格小于 2 秒，串行同步阻塞合计小于 1,456 秒，报告另列采样时间并集。 |
| 请求及原件 | 统计和身份请求各至多 1,456 次。按固定请求长度预留 1,456 × (194 + 90) = 413,504 字节。统计响应按 1,456 × (1 MiB + 64 KiB) = 1,622,147,072 字节预留。身份响应按同一单次上限在内存解析，只留固定请求标识和合规投影，禁止留原文或响应头。 |
| 其他开销 | 上述控制、请求和统计原件合计预留 1,624,203,658 字节。另加 728 倍每对投影与封装上界、14,413 倍每帧附加上界，以及采样、仲裁、额外拒绝记录等上界。两路原文、构建脚本输出、产物和回读副本分别核算。不得把这项存储预算当作内存峰值或实测成本。 |

按原仲裁顺序复算撤销。P 发出即在途，未消费须有完整的零创建证据。创建已发则保留原返回。绑定 B 前、已知退出、失权或开始回收后均禁止请求。B 后仅允许看护持原 pidfd 向原 Cargo 请求一次 SIGINT，拒绝向组或后代投递。占用后证实未进入调用记零次，边界缺失记未知，已进入记一次并保留原返回。任何一种都不能重发。同刻退出、迟报早退、返回错误或缺证时保留冲突与首停原因，后到的零退出不能覆盖。

两种用途都用 `verify_cargo_trace` 核对正常心跳、零请求、零退出、读回和末核。`verify_cargo_fault` 另核 P 未消费，以及 B 后前端先退、原持有者仍在且有一次原请求的对照。后者要求 rustc 在场。撤销后原 wait 为 0 时保留原值，不计为预定的信号退出。每例都从独立清单取得预期，已绑定时两端各须有 B 的补样。故障须核对原挑战、停因、调用、独立退出通知和原 wait，外层必须失败，禁止读取或接纳候选。

原 pidfd 就绪、原父唯一一次 wait 和两路 EOF 分别取证。逐项核对原父回收、线程退出、后代先退净、写端关闭和原目录消失。只见 `observed`、父先退留活后代、收养后消失或僵尸均不能结案。两路读数相同仍须与独立保护的源端原文相符，拒绝两路共同漏报、仅丢最后一条或观察通道迟建。

源端、看护和观察者分别核对原文。每个预绑定分区都要核对起始计数与偏移、尝试增量、成功数、零丢失、末序和逐条字节。合并必须有独立全序，不得靠两端时刻排序。观察者退出由独立末段读端核对退出两侧的相邻采样和最终时刻。合成记录用 `repr` 对照内存字节，不定义持久格式。Docker 事件缺少内部派生关系，两次清点会漏掉短命后代，单路自报不能证明零丢失，wait 入口也不能证明原父成功回收。

宿主和 VM 分别从本端起点核实启动实例、纳秒区间、原截止和序号。跨端只按同批唯一挑战核对应答。正常路径中 Cargo 和观察者的退出各须早于一条 VM 心跳请求，宿主在同一轮交互结束后才可确认对应退出。两端记录缺少可证明先后的心跳时拒绝接纳。分别报告宿主墙钟、两端采样时间并集和分阶段同步阻塞。看护与观察者须核对原进程事件、原目录和当前数字路径，再与独立留存的源端计数、末序号、丢失数和原始字节范围相符。只有原目录 stat 允许 2 或 3，且当前路径必须确定消失。正常路径的原 wait、两路 EOF、无残留、候选读取前双库点、独立读回和观察退出均须有证。独立采样持续至容器末点，E、R 后仍核对撤销、真实退出、退出后双库点和宿主接纳前补样。

原 2、80、18 对分别对应就绪、38 项停派和七项短编译。长编译不能借用原实测结果。首次测量还缺核准的 Python 3.11 以上解析路径与工具摘要、各目标依赖闭包和展开清单、独占写区及其硬限、同机资源读数、单次测量限额、分阶段时限和输出保留量。故障或受限样本只能提供观察下界。

长编译专项的两种用途均须分别取得以下实机证据。合成对照不能抵扣。

1. `核准的 Python 3.11 以上工具及原件基线`：缺实机解析器路径与摘要、工具链、sysroot、链接器及其原始摘要。
2. `按目标核实的闭包、归档与展开清单`：缺目标实际特性、索引、归档、展开项和只读对象证明。
3. `同机实读和各用途独立内存限额`：缺当前主机实读、各用途独立内存与含交换上限、并存余量和排空余量。
4. `PID、临时峰值和排空保留`：缺线程、在途后代、独立读取、队列和排空所需任务数及临时空间峰值。
5. `独占写区及文件硬限`：缺设备与后备增长核算、文件和目录硬限，以及不与旧现场或两库卷重叠的证明。
6. `输出、发送及阶段时限依据`：缺输出、控制与证据缓存、传输、落盘容量和各阶段时长的独立依据。
7. `原组中断无保证，单进程 pidfd 的引导、权限与回收待证`：缺首次 Cargo 之前的可信引导、原句柄独占、中断权限、失权窗口、映像连续性和安全回收证明，第七例仍受阻。
8. `独立无损观察与末点交接`：缺独立生产方、权限隔离、连续无损区间、容器末点和交接成本证明。

`issue_tests.py --area offline` 中的长编译正例和反例使用内存合成记录，只证明给定记录会按这些判定接受或拒绝，不能证明真实 Linux 内核、容器、进程、数据库、系统信号或独立观察具备相应能力。本轮离线核对不提供真实长编译、实机容器、数据库验收、独立观察或实机 7A、7B 原件证据，也不代替当前源码的 Guard 检查和独立代码审查。上述事项仍须分别取证。

**fee 小目标第七例须同时满足 7A 和 7B。** `issue_tests.py --area offline` 只对照合成记录。完整根包不得使用第七例，第三、四例的真实编译与链接在场条件和第九例在整树回收与双路 EOF 后、E 前的切点均保留。

- **7A 在回收前撤销。** 须先证明 B 已完成且编译后代在场。原进程退出后，零标志 pidfd 首次可读且无挂断或错误。看护在同次仲裁中封闭请求并锁停，通知排空和宿主后才取得唯一原 wait，退出码必须为 0。两端只比对真实前缀。B 后允许零个或多个完整心跳 T。分别验证以下两种完整对照，两者均须判为预期故障命中。
  - **零个未答 T。** 不得出现额外的送达记录或归档字节，即使这些记录与退出通知一致也要拒绝。
  - **一个在途未答 T。** 逐项核对原请求、送达、两端停点和应答。普通应答必须能证明在发送端锁停前已写完。若到达时接收端已撤销，该应答只归档，不计为有效应答，不能用于判定命中或确定停点。

  两种对照都禁止补帧、越过待答请求或停后签发。多个未答、残帧、伪造或错配的 T、E、R、原通知漂移、来源空洞、身份或时序不明均拒绝。宿主从最后共同挑战的应答写毕起算，VM 从本端首停起算，均取 10 秒和原截止的较早者。核对后代由原父回收、链接器写端关闭、两路 EOF、观察交接和外层原码。发信请求和产物接纳均为零，外层受控失败才算命中。

- **7B 在副本中核对隔离。** 保留同一份 7A 原件，分别构造父先退时 rustc 仍活、链接器仍写、子已退未收和子被 init 收养后消失。只改后代收尾并重算序号、计数和字节范围。逐例核首次拒绝位置和隔离决定，另核后续写入或收养的具体对象。只改看护或观察者一路必须命中证据冲突。任何实际父先退留后代或缺证都要原位隔离未决，整批停止，禁止补发、后继或接纳。

本次撤去主动制造真实孤儿的要求，不覆盖内核实际收养行为。7A 仍缺实机证据，7B 仍缺从实机原件派生的对照。尚无核准的独立生产方及覆盖创建前至容器末点的只读来源。小目标九例停在首例之前，完整目标停在登记前。实机接线、小目标故障验证和完整测量分别另审。

### 交易黄金单测

局部修复先选对应的交易库。例如验证订单预算与恢复，或核对全部交易组，可运行以下命令。

```bash
python3 scripts/unit_tests.py --trading-golden order
python3 scripts/unit_tests.py --trading-golden runtime
python3 scripts/unit_tests.py --trading-golden runtime-long
python3 scripts/unit_tests.py --trading-golden all
```

每次指定一个完整组名，可选 `order`、`position`、`settlement`、`account`、`risk`、`execution`、`runtime`、`runtime-long` 或 `all`。`settlement` 同时检查结算和费用，`execution` 包含执行、交易历史分段、策略账本、券商协议和模拟券商。`runtime-long` 包含 500 和 513 个闭合周期的回调与同会话 1,000、2,000、4,000 笔内核交易。历史增长、跨段恢复或长负载改动须运行相关长例。日常 `runtime` 不重复这两项。`all` 含长组，按 Cargo 包和测试全名合并去重。[库测试调度模块](../tests/support/libraries.py)中的 `TRADING_GOLDEN` 列出实际范围。重复参数、空值、缩写、未知组名和与 `--backtest-input` 混用均会失败。

单元测试入口先核对工作区、包路径和依赖方向，每个选中的测试目标只构建一次。交易黄金组和回测输入专项仅选择需要的 `--lib` 目标。全库和 `all` 将 `runtime` 快组的两个包单独放在同一次 Cargo 调用中，避免其他根包合并依赖特性后改变待核对的 Runtime 测试程序。各次构建单独核对 Cargo 消息，再核对全批的包与目标组合唯一、工件路径互不重复。单包和快组不扩大选择。每个交易库按完整必需集合核对 `--list` 与 `--list --ignored`，再用 `--exact` 执行本次选中的用例。无参数时运行所有库及根包的单元测试，各交易库只跑一次完整集合。逐项结果、过滤数、汇总与退出码必须一致。必需用例缺失、重名、被忽略、少跑或多跑，输出截断或测试目标变化，均以非零退出。比较耗时时分别记录构建缓存命中情况、准备、发现、执行、核对及入口总用时。

受控库测试的准备时间包括冻结源码、校验并展开依赖。元数据、目标构建、工件摘要、发现、执行、核对和收尾分别计时。执行时间包含启动目标进程和读取完整结果，单个测试程序自己的用时以 libtest 汇总为准。整批入口总用时不能计作准备或回测用时。

每个用例重新建立可变状态，只能使用库内类型、受控事件和独立参考数据。`runtime` 组包括下一开盘主算和独立复演，以及 WASM 宿主对规则快照、原始精度和错误类型的核验。准入规则使用未舍入的价量乘积，入账才按币种精度核算。库内结果只证明相应组件行为。真实 WASM 探针、官方整日回放和 Linux Worker 故障接管分别通过下述功能入口验证。

核对交易黄金用例的跨进程隔离时，保留同一冻结源码上 `--trading-golden runtime` 和无参数全库两次独立进程的原始输出。先核对 `onlyalpha-runtime` 测试目标的 SHA-256 相同、隔离用例均成功，再核对每份日志各有一行 `controlled_isolation`。A 和 B 的摘要应彼此不同，且各自跨进程一致。目标不同或缺少任一记录时，保留缺证，不能由同进程重复执行推断跨进程一致。

## 功能测试与专项验证

Rust 库的 Cargo 集成目标属于功能测试，由 [func_tests.py](../scripts/func_tests.py) 调度，选择方式见[库测试](#库测试)。性能基准归所属库的 `benches/`。各插件自身的测试按[插件验证](plugin_testing.md)运行。Backend 一期第 2 步的回测输入综合验收只调用 Binance 数据插件的 `backtest-input-evidence` 集成目标。

一期 Backend 功能测试放在根 `tests/`。按 [ADR 0159](adr/0159-linux-container-deployment-and-verification.md) 选择目标。依据用例需要的数据库、进程和工件能力选择目标。下文带 `--linux` 的命令使用现有 Linux 适配器。支持直接在本机执行的场景见各节。局部快测只核对显式选择的可移植用例，不抵扣正式工件、身份和进程监督检查。运行成品无需工具链或 Docker。若入口、工件或角色缺失，停在该步骤，不回退或计作通过。

```bash
python3 scripts/issue_tests.py --area cli --linux
```

该入口调用实际构建的 `OnlyAlpha`，检查帮助、版本、回测的三种调用方式，以及缺少必填项或参数冲突时的诊断和退出码。正式验收另验未核准签发时三个变更命令拒绝、两个观察命令仍要求普通身份，以及[工具清单](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#本机构建与实际加载证明)与 ELF 的格式、边界、实际加载和独立摘要绑定。合成清单不产生任何实机授权。

`python3 scripts/issue_tests.py --area archive-replay` 独立执行[归档回放专项](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#离线回放专项)。仅通过 `ONLYALPHA_WASM_CORE_DIR` 提供已认证的市场执行 core。入口核对仓内归档与校验文件，临时展开 CSV，运行现货月档、USD-M 官方日档、受控 TLS 原页回放和周动量策略作者文件装配四例。缺件、缺例、忽略或结果不一致均失败。受控 TLS 采集另验。归档专项不能代替目标日输入验收或正式 Backend 闭环。

回测输入验收独立执行，无需数据库。`python3 scripts/issue_tests.py --area backtest-input --linux` 先经 `scripts/unit_tests.py --backtest-input` 运行 Runtime 的前缀、现货权益和资金费具名单测，再运行 Binance 数据插件的 `backtest-input-evidence`。Runtime 单测使用仓内受控样本。

默认读取[工程内 2026-12-01 UTC 币安 BTCUSDT 样本](../test-data/crypto-backtest/binance-2026-12-01/)。可用 `ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR` 指定另一份已认证的完整副本，显式指定的目录无效时直接失败。在 `spot/`、`contract/`、`mark/`、`index/` 中分别准备 `official-zip.body`、`official-checksum.body`、`original.csv`，并保留两份响应的 `.capture.json` 与 `.headers`。在 `funding/` 准备 `www-funding-rate`、`funding-paged-1` 至 `funding-paged-3`、`funding-after-right` 和 `funding-exact-slot` 的 `.body`、`.headers` 与 `.json` 原件。四组各七件，六份资金费响应各三件，合计 46 件。[日档清单](../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json)固定 ZIP、校验文件、CSV 和回执摘要。[资金费用例](../plugs/onlyalpha-data-source-binance/tests/backtest_input_evidence.rs)固定每页请求和回执摘要，逐项核对 TLS 校验结果、响应头和正文。这是回测输入综合验收的要求。Worker 调度的官方序列测试仅挂载已核对的现货 CSV，存储业务组通过原数据源安装与正式采集链取得输入，不接收整套取证目录。由宿主用标准库独立核对 ZIP 成员和 CSV。Linux 测试程序直接校验唯一成员、长度、CRC 与原件摘要，现货不带扩展，三类 USD-M 归档再核对 Unix 时间和属主扩展。每次重新采集须独立复核来源、响应头、正文和回执。HTTP 回执变化不授权变更行情、资金费或经济预期。

整日正例通过 Runtime 的生产入口执行币安 BTCUSDT 现货和 USD-M 两市场，每类官方归档消费 1,440 个连续分钟槽。普通闭合数据在模型收盘时点可见，最后一根在次日零点交付并归入当天。按原始毫秒及同记录 MARK 核对资金费，报告匹配冻结模拟参数和独立数值预期。08:00 和 16:00 的原金样、同刻顺序、晚到修订和冷读恢复另用受控样本验证。缺必需用例、忽略、零执行、缺原件或断言失败均以非零退出。

真实历史规则的生效区间、实际截仓与同毫秒顺序、结算和四类行情首次可见性单独取证，并标注未证字段。分钟回测采用冻结的模拟口径，历史专项的缺证不阻塞这一验收。

### 本机无凭据预检

`python3 scripts/func_tests.py --package onlyalpha --test preflight` 不接收登录、配对或业务输入。入口锁定构建一个预检目标，核对完整的具名清单及忽略列表，默认单线程精确执行缺少 PostgreSQL 配置和拒绝非测试库两个反例。内层必须在连接前返回预期错误，外层按实际发现与执行结果报告未执行项。完整预检失败时不会自动改跑局部检查。

这两个用例还检查 [PostgreSQL 与 ClickHouse 不可达时的命令装配](../tests/support/preflight/unreachable.rs)。用模拟回环地址和合成标记逐项核对字段、角色、参数和端口。访问故障侧配置、错端、漏项、额外输入或标记残留均失败。局部装配不监听端口、不执行合成命令。两次配置错误检查仍调用真实子进程，核对退出码 101 和精确错误。局部结果不证明系统隔离、真实连接或驱动超时。

无库验证离线运行，限定本例只读输入，不接开发库或配对。

### 本机隔离库配置和发布观察

[通用配置模板](../.env.example)展示可设置的数据库字段。测试入口按[部署说明](deployment.md#本机角色与工件交接)读取环境变量和私有 `.env`。本节两条命令未指定 `ONLYALPHA_ENV_FILE` 时可使用仓库根目录的 `.env`。只提供环境变量时无需创建文件。两种来源按字段合并，环境变量优先，空值不回退。测试只投递下表 13 项，管理和签发登录不得进入通用配置。涉及摄取、反例或签发的专项使用独立授权。

测试要求 PostgreSQL 与 ClickHouse 的库名都以 `_test` 结尾。请在已授权的隔离环境中同时指定库名、对应 DSN、语义库标识和登录。普通业务库配置会在连接前被拒绝。不要把业务库改名后用作测试库。

- `python3 scripts/issue_tests.py --preflight --case configured_isolated_databases_pass_backend_preflight` 在本机核实两库回环端点、迁移、命名空间和角色。此命令只执行一个正例。
- `python3 scripts/issue_tests.py --area storage-publication` 先执行同一正例，再只向发布观察用例交付上述 PostgreSQL 的五项配置。用独立读者和控制连接核对研究、回测的缺证与锁忙，验证越权、孤立正文、孤立清单以及无原尝试时的收尾均不能成功。所有写探针均在回滚事务内执行。此项不能证明真实 Worker 成功发布、提交回执丢失后的收敛或已发布结果的冷读。

### 完整数据库预检

两个不可达反例分别绑定 `127.0.0.1:0`，持有系统分配的非零端口直至各自的子进程退出，排除 25433 和 28133。子进程从空环境装配，故障侧只使用固定占位配置，另一侧保留原登录和并发核验。临时监听不响应、不读取认证正文。受控环境下由独立观察者核实本例子进程确实连入、无额外连接、驱动按原时限失败及监听关闭。必须同时核对预期连接错误和故障来源。沙箱拒绝、立即拒连和配置错误不能替代不可达证据。任一侧失败可能提前结束另一侧核验，两库均成功须另看完整预检中的正例。

独立开发库预检只在获准的[本机环境](deployment.md#本机角色与工件交接)使用既有的两库回环端点，执行完整的具名预检清单。配置目录权限为 `0700`，原件权限为 `0400`。先核对服务、监听范围和测试程序，再读取本批配置。局部结果不抵扣正式验收。

`python3 scripts/issue_tests.py --preflight` 在本机读取受保护的 `~/.config/onlyalpha/dev-33/current/preflight.env`，使用下表全部字段和下文反例夹具。指定 `--linux` 时通过对应目标适配器执行。两种方式均通过 Backend 存储入口只读核验隔离 PostgreSQL 和 ClickHouse，不从根目录 `.env` 补齐缺失配置。独立预检及业务组各自在投递凭据前核实本用途的启动绑定。只有独立预检角色链核准时可单独运行 19 项，不能沿用其结果放行其他组。在独立输出目录或互斥保护下，CLI、预检和 存储目标各按当前源码和构建配置执行一次锁定构建，从 Cargo 消息核对唯一目标，再直接用同一文件发现用例、检查忽略列表并执行。目标路径、设备号、文件号、变更时间、摘要、构建参数或源码变化即停止。预检必须恰好发现 19 项，任何漏项、额外项或忽略均失败。仅发现或运行无凭据反例不能证明数据库通过预检。

Guard、构建与发现进程不接收任何库登录。只允许已独立核准的受限预检角色在发现完成后取得当批以下配置与本节列出的拒绝夹具。预检不需要摄取用户、摄取密码、迁移或签发配置。每个反例以空环境启动，只传下表中本例所需配置，按原测试覆盖个别字段。故意缺配置的用例仍使用空环境，受控单线程通过显式参数保持。若[角色隔离](deployment.md#本机角色与工件交接)尚未核准，预检在数据库登录前返回非零，业务组在读取配对前停止。不得把多组登录导入父进程后启动验证。

| 环境变量 | 用途 |
| --- | --- |
| `ONLYALPHA_POSTGRES_DSN` | Node 的普通登录连接 |
| `ONLYALPHA_POSTGRES_BUILDER_DSN`、`ONLYALPHA_POSTGRES_READER_DSN` | 独立构建与结果读取的普通登录连接 |
| `ONLYALPHA_POSTGRES_DATABASE`、`ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID` | 独立固定的期望测试库名和语义命名空间。库名必须以 `_test` 结尾 |
| `ONLYALPHA_CLICKHOUSE_URL`、`ONLYALPHA_CLICKHOUSE_DATABASE` | 实际连接地址及独立固定的隔离数据库名 |
| `ONLYALPHA_CLICKHOUSE_USER`、`ONLYALPHA_CLICKHOUSE_PASSWORD` | 获准的行情只读登录 |
| `ONLYALPHA_CLICKHOUSE_ROLES`、`ONLYALPHA_CLICKHOUSE_STORAGE_POLICY` | 预期启用角色及存储策略。角色名以逗号分隔，空字符串用于无启用角色 |
| `ONLYALPHA_CLICKHOUSE_POLICY_READER_USER`、`ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD` | 独立的预检身份，仅直接授予本测试库 `SHOW ROW POLICIES ON <测试库>.*` |

两库的 `onlyalpha_schema_migration` 账本须对应仓内迁移原文件，由获准的环境准备身份初始化。PostgreSQL 的 [0093 迁移](../database/postgres/migrations/0093_research_source_record_permissions.sql) 收回历史写入函数的 PUBLIC 执行权，保留 Node 控制组的授权。缺少配置、实际权限或身份不符、账本缺失以及不可达均以非零退出。当前 PostgreSQL 预检连接支持显式配置的本机回环明文或 Unix socket，ClickHouse 支持 HTTPS 和本机回环 HTTP。

[开发 Compose](../deploy/docker-compose.dev.yml) 只提供两个数据库服务。宿主回环发布为 `127.0.0.1:25433` 的 PostgreSQL 和 `127.0.0.1:28133` 的 ClickHouse。按[本机角色与工件交接](deployment.md#本机角色与工件交接)核实目标进程实际回环和已授权的隔离测试空间，核对项目、固定镜像、服务、卷及有效端口。须同时验证宿主可达、非本机未公开、真实登录作用域和拒绝路径。仅有端口声明或服务健康不足以证明可用。

两库保留内部网络 `onlyalpha-dev-database`，同时接入只允许这两库使用的 IPv4 桥 `onlyalpha-dev-host`。普通桥可能提供出站路由，回环发布仅限制入站。Linux 容器默认断网，不接入该桥，不转发原网流量。验证前后检查两网成员、网络及卷身份、实际映射和监听地址。若直连失败，停止数据库验证，保留现场。禁止改用临时转发、通配监听、第二套数据库或在普通验证中重置数据。不得用数据库容器承载应用、编译或测试。

仅由管理端在仓库根目录静默核对原私有覆盖配置。不要把初始化凭据导入应用或构建环境，不输出完整合并配置。

```bash
docker compose -p onlyalpha-dev --env-file "$HOME/.config/onlyalpha/dev-33/control/compose.env" \
  -f deploy/docker-compose.dev.yml -f "$HOME/.config/onlyalpha/dev-33/host.compose.yml" config --quiet
```

在线接入专用桥保留原容器的 Compose 配置摘要。后续 `compose up` 可能替换容器，普通验证不得执行。实际切换前须另行确认影响、恢复步骤及未决作业归属，保留原配置、原卷和其他端点。

预检功能测试还需同一套服务内的独立反例夹具。`ONLYALPHA_PREFLIGHT_PG_UNDERPRIVILEGED_DSN` 和 `ONLYALPHA_PREFLIGHT_PG_OVERPRIVILEGED_DSN` 指向基准测试库的欠权、过权登录。以下环境变量指向保留相同语义标识、各自只引入一处差异的 PostgreSQL 隔离库。

| 环境变量 | 隔离差异 |
| --- | --- |
| `ONLYALPHA_PREFLIGHT_PG_BAD_LEDGER_DATABASE` | 一条迁移摘要不符 |
| `ONLYALPHA_PREFLIGHT_PG_DISABLED_HISTORY_DATABASE` | `research_run_source_history_update` 停用 |
| `ONLYALPHA_PREFLIGHT_PG_DISABLED_FACTOR_ENQUEUE_DATABASE` | `private_factor_revision` 的 `factor_enqueue_default_build` 停用 |
| `ONLYALPHA_PREFLIGHT_PG_UNPRIVILEGED_FACTOR_ENQUEUE_DATABASE` | `factor_enqueue_default_build` 的函数所有者缺少入队权限 |
| `ONLYALPHA_PREFLIGHT_PG_DEFERRABLE_FACTOR_REQUEST_DATABASE` | `factor_build_request` 的主键允许延迟检查 |
| `ONLYALPHA_PREFLIGHT_PG_UNPROTECTED_HISTORY_DATABASE` | `research_source_history_immutable_trigger` 停用 |
| `ONLYALPHA_PREFLIGHT_PG_MISSING_HISTORY_FRONTIER_DATABASE` | `research_source_history_frontier` 缺少初始游标行 |
| `ONLYALPHA_PREFLIGHT_PG_HISTORY_WITHOUT_KEY_DATABASE` | `research_source_history` 缺少事件序号主键 |
| `ONLYALPHA_PREFLIGHT_PG_CLOSED_CUT_WITHOUT_KEY_DATABASE` | `research_source_closed_cut` 缺少封闭切点指纹主键 |

`ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_DATABASE` 指向含行情行策略的独立命名空间，配套运行身份和策略目录审计身份分别由 `ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_USER`、`ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_PASSWORD` 和 `ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_USER`、`ONLYALPHA_PREFLIGHT_CH_ROW_POLICY_AUDIT_PASSWORD` 指定。测试使用这些预置夹具，经 Backend 公开入口只读验证。

每个 PostgreSQL 反例库单独提供三项连接配置。将表中对应变量的 `_DATABASE` 后缀分别替换为 `_NODE_DSN`、`_BUILDER_DSN`、`_READER_DSN`。各登录只获准连接本库，DSN 显式指定库名，回环地址、端口和语义库 UUID 与受理组一致。欠权、过权用例只替换受理库的 Node 登录。缺配置、错库或重复登录时先拒绝夹具，再由实际 Backend 对有效夹具核对原错误类别。

发版检查的 `storage_manual_authority_preserves_ownership` 在 Linux 只读比较受理库和同一服务、同一语义库 UUID 的两个独立 `_test` 库。用 `ONLYALPHA_PREFLIGHT_PG_MANUAL_FRESH_DATABASE` 指定从空库完成当前全部迁移（包括 [0099 结果计划约束](../database/postgres/migrations/0099_job_result_plan.sql)）且无业务记录的库，用 `ONLYALPHA_PREFLIGHT_PG_MANUAL_ROLLBACK_DATABASE` 指定 0098 事务回滚到 0097 的库。各自以 `_NODE_DSN` 替换 `_DATABASE` 提供专属登录。用例比较完整账本和对象定义。在两个完成迁移的库内用只读事务解析研究与回测两条认领语句，按实际驱动参数执行 `EXPLAIN`，核对参数与租约列类型。该检查不执行插入，真实认领和续租仍由 Worker 验证。另核对环境日志，确认在 0098 全部 DDL 和账本插入后、提交前触发重复键错误，独立重连后只保留 97 项迁移及原权限。再通过本轮正式受理核对验证前的命令、回执、唯一预约和提前确认拒绝，READY 后独立查证完整原件。

故障与必要对照由 `python3 scripts/issue_tests.py --list` 列出。指定实库回归时仅核对该选择所需的配对并执行预检。独立 Web 验证继续暂停。

原命令观察入口 `onlyalpha::admission::AdmissionService::observe` 接收可信宿主交付的认证主体、原命令 UUID 和作业类型。入口核对该主体的原准备记录、Admission、Receipt 和正文摘要，取得全局原命令锁后，在同一独立连接的新语句快照核对原 Run、授权、Novelty 和冻结登记。锁忙返回 `Unresolved`。原关系完整时返回原回执，证明不存在时返回带观察时间的 `NotAccepted`。

用 `python3 scripts/issue_tests.py --area storage-admission --linux` 在现有 `onlyalpha-dev` 上串行运行 Linux 受理用例。因子用例通过正式接口登记提案、人工确认、发布、认证并读取 READY，从独立连接查回回执丢失的确认命令。以真实 Linux 映像的 `OnlyAlpha research operator` 通过专用继承管道调用正式应用。逐组核对只读源码、双映像、工具基线、测试程序和工件摘要。常规受理不含接管、原子发布或冷读。现货五路发布使用下文的独立单例。

#### Worker 验收场景

Worker 实库接管是按需执行的 issue 功能测试。未选择时不要求接管执行回执，不阻塞 3.3，也不计为通过。显式选择后，按所选范围核对用例、业务断言、时限和原始证据。缺证、失败或未决均保留原判定，不能改记为未选择。[3.4 原子发布与独立读回](superpowers/plans/2026-12-10-backend-stage-3-storage.md#34-原子发布与独立读回)按实库证据验收。执行与恢复分工见[3.3 认领、执行与恢复](superpowers/plans/2026-12-10-backend-stage-3-storage.md#33-认领执行与恢复)、[执行权](adr/0090-research-execution-attempt-lease-fencing-and-recovery.md)和[控制会话](adr/0158-worker-heartbeat-and-control-session.md)。下表列出核对目标，场景是否已实现须按实际入口和证据判断。

| 编号 | 设置与动作 | 必须观察到的结果 |
| --- | --- | --- |
| T1 预约与版本 | 分别用插件、本地三格式、已录制 R1 准备同一规范样本。并发确认原请求，变更主体、未来命令、窗口、参数、规则、版本及授权。发布 R2 后单独使 R1 不可读。 | 仅正确的原预约创建对应 Run，重复确认读回同一回执。错配无新增工作绑定、Run 或派发。R1 无法读取时保留原准备回执，独立授权的 R2 对照组仍可运行。相同内容可对照，来源身份各自保留。 |
| T2 竞争和提交未知 | 同一合法宿主的两个执行端竞争一项作业，另启第二写宿主。分别在认领 COMMIT 未转发、事务持锁、服务器已提交但成功响应丢失处中断。 | 正常竞争只有一次有效派发，第二宿主被拒绝。第一种等原事务回滚并核实无认领。第二种持锁期间保持未决。第三种读回已提交的原 ACTIVE，但不能据此补发许可。未确认提交的调用端一律无派发。锁忙不耗用重试次数。 |
| T3 真实退出与迟到 | Research、Backtest 各做无故障参照。分别在认领提交后尚未启动、计算中、完整候选交接前终止原宿主或子进程。另让旧执行端失权后继续存活并返回。将新工作指针从 G1 切至 G2 后重试原作业。 | 宿主退出先确认原会话失效，新宿主先取得原锁。仅确认未发布且有资格时递增 Attempt。对照原 Command、Run、Generation、参数、轴、科学或经济内容。G2 不能认领 G1 的工作。旧执行者的续租、归还、取消收尾、失败和提交均无法改变新 Attempt。 |
| T4 慢任务与时钟 | A 在核验或结果传输时被有界屏障阻塞，B 仍在计算。共用事务逻辑验证到期前等待、到期后取得锁，真实 Worker 验证截止保护、锁超时、进度停滞、宿主丢锁及接管。 | A 收尾期间 B 有真实续租回执、原 ACTIVE 不变且无重复启动。锁后已过期不能复活。只发生锁超时的用例报告不确定。进度不续租，失去写锁后不能用旧会话继续写。 |
| T5 启动与容量 | 单槽依次提交 A、B、C，B 确定未启动，另测启动后未完成握手、映像不符、日志管道受压。 | B 的错误能定位到启动或握手。确认资源已回收后 C 仍能执行。未知启动状态不得重复启动或提前释放容量。保留阶段、进程身份、退出状态或信号、诊断截断标记，不能仅凭退出信号断言内存耗尽。 |
| T6 候选与回收 | 分别制造退出码为零但缺结果、完整末帧后异常退出、错 Attempt、重复帧、超预算、改正文后重算校验和、等待回收未决。 | 不完整或不可信结果均不发候选，不写成功终态。等待未决时持有原句柄、容量和工作关联。正常对照实际回收后仅释放一次，后续作业可用。区分协议层反例与真实进程故障证据。 |
| T7 统计边界 | 12 行短窗、完整长窗、常量、并列秩、内部缺值、缺失时点及种子或比较族变更。首批只读两行预热数据。另仅改变样本外首行，重算开发段。 | 预热不重复初始化也不计入样本。单段 9 对与两段各 4 对分开验证，跨界配对排除。开发段点估计及有效配对不受跨界标签影响。区间不足有明确状态，零方差无相关系数。固定随机流和独立重采样向量核对长窗。原计划与改变后的计划不能互换，不因 Attempt 改变随机流。 |
| T8 交易重算 | 对同一冻结输入改变读取分批位置，在均线尚未齐备、同刻闭合与下一开盘、末根 Bar 或事件排空处中断。另创建显式改变后缀的对照输入。 | 比较全部可见因子、意图、拒绝、订单、成交、费用、持仓、权益和回撤。相同输入逐点一致，改变未来数据不影响截点前已可见决策。次日零点交付的末根属于当日，不能消费次日柱。 |
| T9 取消、排空与耗尽 | 在排队、认领前后、计算中、已产候选及已完整发布时分别取消。测取消后失联、停机时在途认领、连续可重试失败至上限、确定性拒绝。 | 取消恢复无新 Attempt，未发布的取消或失败无部分结果。已发布胜者不被覆盖。停机停止新认领并排空，未达终结条件不伪造 FAILED。三次预算耗尽后无第四次尝试。正式发布的竞争另按发布契约复验。 |

**独立数值对照。** T7 的纯统计向量可取 `x=[1,1,2,3]`、`y=[1,2,3,4]`，平均秩为 `[1.5,1.5,3,4]` 与 `[1,2,3,4]`。Pearson 为 `7/√55`，Spearman 为 `9/√90`。这组数据只核对点估计和并列秩。区间另按[抽样契约](research-time-series-statistics.md#sole-first-release-uncertainty-method)校验完整对、块长、重排秩、区间索引和退化样本。

T8 只改变读取分批，按[回测输入契约](../crates/runtime/src/trading/backtest/inputs.rs)组装连续原窗口。不得插入窗外预热行。后缀对照只比较截点前已可见的因子和决策，使用未来收盘价的标签按 T7 核对。

[六根模拟柱](../src/worker/spot/simulation.rs)使用模拟 UTC 分钟时钟、空仓、足额资金和允许该数量的模拟规则。收盘价依次为 `[100,100,103,100,100,100]`，快慢均线周期为 2 和 3。第三根闭合时均线为 101.5 和 101，目标 0.01 BTC。第四根目标不变，已达标时不加仓。第五根闭合时均线为 100 和 101，目标归零。两次意图最早在第四和第六根开盘撮合。该手算只核对决策与时序，正式整日验收仍核对 Binance 官方原件。

`python3 scripts/issue_tests.py --area storage-takeover --linux` 先在 Linux 验证 [ADR 0158](adr/0158-worker-heartbeat-and-control-session.md) 的调度时限、映像能力和研究长窗。用当组获准的固定只读挂载中币安现货官方原件的前 202 根分钟线，保留两行预热，开发段和样本外段各有 99 对。两段的 Pearson、Spearman 共同构成四项比较族。固定预期块长 5、族置信水平 95%，分别以 400 次与 4,096 次抽样检查尾部精度不足和可用区间。

在 Linux 内按用途只读挂载以默认交易特性构建的现货组件。由[现货探针](../src/worker/spot/probe.rs)校验该文件的长度和 SHA-256，使用独立模拟时钟与规则重放六根柱，核对第 4、6 根的买卖、现金与手续费，拒绝修改正文或重新封装的错误绑定。安装映像用已核实只读工件目录中的 `spot-probe.wasm`，与部署清单原件分开。受控向量只能证明计算行为，缺少真实原预约和执行权不能创建正式回测。

#### Worker 无库快测

明确指定 Worker 故障回归后使用 `python3 scripts/issue_tests.py --area worker-local`，显式选择 `--group control`、`--group lifecycle`、`--group terminal`、`--group probe` 或其中一个用例的完整名称（`--case`）。生命周期和末帧组沿用[本机故障专项](#本机故障专项)的单测试线程、进程与阶段核验。末帧和现货探针组使用经 `ONLYALPHA_BACKTEST_MARKET_WASM` 指定的只读 `spot-probe.wasm`。快测不连接数据库，不计入正式验收，也不能证明租约接管或结果发布。

控制组以原接管逻辑核对研究和回测的尝试顺序、时刻、围栏值及失败原因。锁内已有取消意图时，已回收的进程按取消收尾，只有确认提交后才报告取消。双槽对照用同一 Run 和相同冻结输入，分别由两个 Worker 身份发起无凭据短窗计算。父端逐次独立复算，要求结果成员相同，两次请求的响应不得互换。中间的启动失败只验证槽位复用，不产生业务 Attempt。

[在线取消](../src/worker/control/cancellation.rs)排空时按原请求标识答复。尚未开始的请求返回 `UNAVAILABLE`。已经交给写会话、在取得答复前被控制时限中断的请求返回 `OUTCOME_UNKNOWN`，须按原命令查证，禁止重发。已取得答复的请求只答复一次。无库控制组覆盖这三种状态，提交事实仍须由实库查证。

[控制帧检查](../tests/support/storage/worker/diagnostics.rs)逐帧限时，含换行最多 2,048 字节。原队列观察与交互控制分别保留 64 KiB、512 KiB 总上限。读取达到上限不能认作 EOF。逐次认领核对就绪帧中的 Worker 和 Generation，再核对启动、派发、回收和收尾的身份与先后顺序。普通映像最多同时在管两个 Attempt，带槽号的诊断映像还要核对原槽收尾后才复用。监督未决时允许回收迟到的原进程及另一有效槽续租，禁止继续认领或向未决槽派发。`candidate_verified` 仅代表候选通过复核，成功发布还须收到同一认领的 `published` 和合法的 `publication_fingerprint`。收到 `publication_unknown` 时必须非零退出，不能签发发布指纹。Worker 成功退出时不得遗留未收尾的认领。中断时保留未决状态，按原操作另行查证。

控制组还直接核对末帧复核结果与退出状态的组合、V2 请求分项与求和溢出、完成正文跨帧、错序、改写和伪造长度。这里只验证判定逻辑。真实进程的原帧、EOF、独立复算和现货经济结果仍由末帧组与探针组分别验证。

两个单作业认领故障从启动到 EOF 只能看到一次 `worker_ready`，进程应以 1 退出。输出关闭后仍须在 30 秒内通过原句柄确认退出，期间转发任务继续运行。[转发端](../tests/support/storage/attempt/wire.rs)按独立固定的摘要核对[生产认领语句](../src/storage/postgres/attempt/claim_sql.rs)，在同一连接逐项核对参数、执行、单行插入和提交。无库反例用空输出和仍在等待输入的子进程验证提前 EOF，配对验收须再核实原写会话撤销和真实 Worker 进程。提交前断开时原作业保持排队，服务端提交后丢回执时原作业仅新增一次匹配的 ACTIVE。研究和现货均须核实错身份失权及锁后的到期边界。

原租约仍有效、映像代次不符、三次丢回执后耗尽尝试或原取消恢复时，单作业无交互对照只接受同一 Worker 和预期代次的 `worker_ready`、`idle` 两帧。耗尽时还须从数据库逐条核实三次认领和三次过期。每个接管用例正常结束前确认写会话已退出、显式释放观察锁并等待观察连接任务结束。下一例仍独立核实服务端状态。

本机 `python3 scripts/func_tests.py --package onlyalpha --test cli` 还会直接调用 `OnlyAlpha worker`，核对未绑定的二进制在打开业务连接前拒绝执行。该用例不验证带授权的认领。

#### Worker 目标环境验证

[CLI 看护用例](../tests/issue/test_cli_parent_watch.rs)在子进程握手成功后保持管道输入端打开，分别核对正常运行和暂停时失去父进程看护的退出原因与回收结果。[凭据隔离用例](../tests/issue/test_cli_pipe_credentials.rs)检查异常请求和多余继承句柄被拒绝。正式准入还须核实独立基线、原父子实物和权限。

Linux 子进程握手前核实父进程、空环境、工作目录、输入输出管道和指向 `/dev/null` 的标准错误，拒绝多余描述符。核对父死信号注册前后父进程一致，保持输入端打开验证父死，不以请求 EOF 代替。额外高编号句柄、错误目录、早退、错误帧和回收未决必须单独验证。

五个生命周期场景与两个末帧场景必须逐条绑定测试进程和用例全名。同一子进程在启动、回收和汇合时的槽号与 PID 必须一致，时间不能倒退。生命周期用例按各自的同步顺序核对槽 1 的正常对照与槽 0 的故障或复用操作。即使两条记录各自的 PID 和时序合法，互换两个槽的回收与汇合记录也必须拒绝。末帧用例只使用槽 0。Linux 使用原测试进程的 PID。由外层提供容器时，私有用例直接作为该 PID 空间的 1 号进程，禁止代入宿主 Docker 客户端 PID。停验专项的私有套接字和独立控制要求仅用于该专项。

双槽复用验收要求执行槽先用真实 OnlyAlpha 子进程完成短窗计算，以错误工作目录 `/dev/null` 触发启动失败，再用原槽完成新短窗。两份结果均由父端重新计算并核对请求摘要、完整末帧和 EOF。Linux 当前的管道回显只能检查槽位和生命周期，无法证明同一映像的父子进程完成了计算。准备验证用途保留独立管道对照。该检查不写业务记录，正式接管仍须独立核对原 Run、Attempt 和权限。

`python3 scripts/issue_tests.py --area worker-local --linux` 默认选择控制三项、官方序列一项和现货探针一项。生命周期五项和末帧两项须显式选择。各组独立检查实际所需的输入，控制组和生命周期组无需行情或 WASM。首次认领调度两项由 `--group claim-schedule` 选择独立目标，该专项不借用 `storage` 的执行结果。

用例 `attempt::lease_expiry_requires_the_same_attempt_and_database_deadline` 可用 `--case` 单选，无需数据库。它验证租约到期判定必须绑定原尝试与数据库期限，不加入默认组。接管测试按 PostgreSQL 返回的剩余时间复查，原尝试必须保持不变，剩余时间须严格递减且不超过 120 秒。宿主单调时钟走满 120 秒时，若数据库仍报告正余量，继续按余量等待。整轮观察上限为 120 秒加一次 30 秒查询预算，所有查询共用同一截止时间。生产租期仍为 120 秒。

同一批次只构建一次 `storage`，核对完整与忽略两份列表，要求所有已登记的必需用例存在且未忽略。按全名串行执行，发现和每例前后核对冻结输入、测试程序与实际 OnlyAlpha 的路径、身份和摘要。工件变化或无法读取即停。构建、发现和执行分别计时。复用构建缓存时，只有路径、权限和内容摘要与上批相同的源码文件才沿用原修改时间。每批仍需重新核验 Cargo 工件和原件。无库结果不能证明真实接管。

受控测试构建使用 `profile.test.debug=0` 和 `profile.test.package."*".opt-level=1`，去除调试信息并优化第三方依赖。保留工程调试断言、溢出检查、真实 WASM 执行、独立复演和原时限。此配置不用于发行、插件编译或 `spot_day` 基准。使用外层构建环境时，每批仍按 `Cargo.lock` 验证索引和归档，冻结的展开副本沿用本批锁文件的修改时间，避免解包引起重复编译。锁文件内容变化或回改时刷新时间，不修改原 Cargo 缓存。

| 选择 | 所需输入 | 覆盖 |
| --- | --- | --- |
| `--group control` | 无 | 映像能力匹配、调度位置和心跳期限、过期与迟到停写 |
| `--group series` | `/inputs/day/spot/original.csv` | 官方现货前 202 根及统计尾部精度 |
| `--group probe` | `/artifacts/spot-probe.wasm` | 六根模拟现货、经济正文和绑定篡改、错帧拒绝 |
| `--group lifecycle` | 无 | [本机故障专项](#本机故障专项)前五项，两种用途逐项核对原子进程和双槽 |
| `--group terminal` | `/artifacts/spot-probe.wasm` | 两项末帧，分别核对研究与现货的成功、拒绝、退出和 EOF |

表中路径是运行环境内的交付位置。使用隔离运行环境时，外层从[工程内的官方日包](../test-data/crypto-backtest/binance-2026-12-01/spot/)读取 `original.csv`，从工程根目录的 `target/spot/spot-probe.wasm` 读取[现场构建的执行组件](audits/spot_next_open_2026_12_01_linux_rules.md#组件复现)，核对固定摘要后只读映射。离线候选也从该构建位置取执行件。配对部署仍使用独立的只读交付目录，按同一组摘要核对执行件、验柱件和 `exchangeInfo.json`。禁止把工程目录或登录原件映射给业务进程。

后两组仅显式选择，亦可逐个指定对应的完整 `--case`。按单测试线程运行，使用共享构建输出时互斥。不得混选或传入其他变量、额外继承描述符。每条阶段记录绑定本次原生进程与全名。创建、回收、汇合逐项核对子进程与槽位。原进程已退出而管道另有写端、或复核尚未结束时，仍不得释放槽位。缺项、重复、错序、非零退出和任何业务回执均失败。无库通过后仍须在配对环境核验队列零增量。

也可用 `--case worker::expired_slots_and_late_receipts_stop_the_writer` 这样的[完整名称](../tests/support/_backend_checks.py)单跑一项。每项仅收到所需输入，无选择器时需要两种原件。整日实际计算耗时另用[现货性能目标](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#整日现货性能测量)测量。

`python3 scripts/issue_tests.py --area worker-local --group memory-stop` 在最小环境下独立运行 `control::memory_stop_prevents_restart`，拒绝普通单例选择。监督进程核对原进程、批次、场景、工件、一次性派发许可、原句柄回收和逐例结果。正常对照和错绑、许可撤销、前端提前退出、断管、失联、暂停、迟退、重放、重连、迟到许可和日志失败均须符合预期。不能核验对端身份或观察原进程退出时明确拒绝。该项不触发真实内存压力，不能证明实库事务排空或接管。

#### 原子发布与独立读回

[受理](../tests/support/storage/research_novelty.rs)和[单批 Worker](../tests/issue/test_attempt_research_cancel.rs)分别在隔离副本上验证研究输入超预算、缺证、损坏、身份冲突和锁忙。前者保留原准备且不创建 Run，后者保留排队状态和原冻结绑定，不得认领、发布或写入失败终态。目录同步结果未知由[真实目录替换反例](../src/research_dataset/store.rs)核对原物化身份，再由受理和 Worker 的内部反例分别核对拒绝交付与拒绝入队。该项单独记录，不计入实库故障注入。

[研究科学身份](../src/publication/tests.rs)用两组独立核算的合法收盘价重算样本外 Pearson 和 Spearman，核对两者从 −1 变为 +1。保留第二组的其余内容并代入旧点估计，单独核对摘要差异，区分统计值变化与输入变化。

用 `python3 scripts/issue_tests.py --area storage-takeover --group queue --linux` 核对研究作业的[提交窗口](../tests/support/storage/attempt.rs)和[丢回执后的重启](../tests/issue/test_attempt_publication_reply_loss.rs)。[测试代理](../tests/support/storage/attempt/wire.rs)只拦截当前连接上实际执行并确认插入一行的发布事务，按原 Run、Attempt、Worker、围栏和清单指纹核对提交。认领及续租事务单独识别。

| 观察时点 | 核对事实 |
| --- | --- |
| 发布 COMMIT 转发前断开 | Worker 报告 `publication_unknown` 并退出 1。原写会话撤销后，重新取得单写锁并锁定原 Run，确认 `Unpublished`、冻结绑定和修订不变，无正式成员、发布或成功 Attempt。 |
| 原事务持有 Run 行锁和单写锁 | 回滚和提交成功两例均先由[低权限观察](../src/publication/reader.rs)确认 `Unresolved`，再分别截断或放行原 COMMIT。按同一 Run、Attempt、围栏、冻结绑定和发布指纹核对持锁与中断时的原件。回滚例另用隔离连接只持有 Run 行锁，权威观察的 `NOWAIT` 仍须返回 `Unresolved`，释放行锁后确认未发布。成功例按下行核对原发布。 |
| 服务端已发出 COMMIT 成功回执，代理截留后断开 | 原 Worker 同样只报告提交未知，退出 1。新控制会话必须查到唯一完整发布，独立读者核对原获胜 Attempt 和原清单。按原研究命令取消须返回 `CONFLICT`，取消前后与重启后的获胜者、发布摘要和终态一致，无重领、无改写。 |

[研究历史](../tests/issue/test_attempt_research_history.rs)核对首次失败、第二次发布及后续研究引用。现货正常发布由下文的五路单例验证。两类作业都在 Worker 和写端退出后，用另一低权限登录在只读快照中核对冻结绑定、四项成员的描述符和正文，独立重算清单指纹，并验证错主体拒绝。按用例分别记录结果，离线控制帧测试不能作为实库提交或冷读通过的依据。

约束反例只在隔离配对内对本例创建的 Run 取锁，并显式回滚。研究和现货均验证缺少发布的孤立成功 Attempt 被拒绝。研究发布后，再以原发布角色尝试更新、删除冻结绑定、结果成员和清单，核对 SQLSTATE `42501`。改写已成功 Attempt 的收尾时刻和孤立成功分别核对 `P0001` 及相应约束错误，回滚后查回原状态。测试不改权限或触发器。

#### 存储用例的定向验证

局部修复先验证原失败用例，再按影响运行相关组。例如，`python3 scripts/issue_tests.py --area storage-takeover --case supervision::pressure_never_reads_output --linux` 只在进程故障诊断空间执行持续不读输出场景。`--case` 只接受一个完整业务用例名。`--group` 只接受一个下表中的组名。两个参数互斥，不能重复或与其他区域、预检、延长验证混用。局部验证保留所用目标的完整必需用例发现、忽略检查和真实环境预检，结果只证明本次列明的用例及补入项。

| 区域 | 组名 | 业务范围 | 诊断空间 |
| --- | --- | --- | --- |
| `storage-admission` | `research` | 原决定、来源切面、并发重复受理 | `admission` |
| `storage-admission` | `manual-backtest` | 手工准备重开、原预约消费、本机生成与独立复核 | `admission` |
| `storage-takeover` | `queue` | 原 Run 恢复、发布回执丢失、队列隔离、排队取消、第四次拒绝、Attempt 历史、常驻宿主连续受理 | `queue` |
| `storage-takeover` | `spot` | 现货重放、接管和取消 | `spot` |
| `storage-takeover` | `control` | 信号、在线取消、双槽压力 | `process` |
| `storage-takeover` | `supervision` | 双槽压力、子进程退出、迟到 Worker | `process` |
| `storage-takeover` | `process` | 先执行 `control`，再执行 `supervision` 剩余项，共五项，双槽压力只运行一次 | `process` |
| `storage-takeover` | `process-faults` | 进程启动、交接、回收、分帧中断、异常退出和槽位复用，共十项 | 前九项 `process`，末项 `launch` |
| `storage-takeover` | `queue-faults` | 续租锁后跨期、锁超时、不同类型同刻入队，共三项 | `queue` |
| `storage-takeover` | `spot-faults` | 旧 Attempt 响应、矛盾拒绝、确定性拒绝，共三项 | `spot` |
| `storage-takeover` | `completion-faults` | 默认预算对照、诊断预算拒绝和预算矛盾，共三项 | 首项 `spot`，后两项 `completion` |

下表的九个名称仅供 `storage-takeover --case` 单独诊断。正式接管仍按原组合顺序执行同一套场景函数。每段核对起止、受理回执的类型与顺序、认领、子进程、候选核验、租约等待和 Worker 退出。回执数是新增作业数，同一 Run 的多次 Attempt 共用原回执。持续不读输出时由原测试直接验证进程已回收、作业及 Attempt 已取消。

| 完整名称 | 空间 | 触发条件及必查行为 | 新增回执 |
| --- | --- | --- | --- |
| `attempt::spot_replay_after_lost_ownership` | `spot` | 首轮和第三轮复算后均在发布提交前断开，第二轮失权后拒绝迟到交接。核对两次候选一致，取消后无发布 | BACKTEST × 1 |
| `attempt::spot_cancel_with_duplicate_tail` | `spot` | 双槽续租后在线取消现货，研究进程退出成功但重复尾帧仍须拒绝 | BACKTEST × 1，RESEARCH × 1 |
| `supervision::pressure_renews_both_slots` | `process` | 输出背压期间双槽续租。A 取消，B 四次续租后发布。两次 Worker 退出，重启无重领，独立核对 B 的正式结果 | RESEARCH × 2 |
| `supervision::pressure_never_reads_output` | `process` | 不恢复读取，宿主报错后取消仍生效 | RESEARCH × 1 |
| `supervision::exit_stops_after_three_failures` | `process` | 同一 Run 连续三次计算进程失败，禁止第四次认领 | RESEARCH × 1 |
| `supervision::exit_interrupts_after_start` | `process` | 启动后中断。重启时在预读屏障送入取消，原 FAILED 尝试不变，本批在空闲前完成取消，独立操作端重送仍无新尝试和发布 | RESEARCH × 1 |
| `supervision::exit_rejects_contradictory_response` | `process` | 拒绝矛盾响应并核实协议失败 | RESEARCH × 1 |
| `attempt::queue_isolates_jobs_in_batch` | `queue` | 同批作业故障隔离。三次候选复核后分别在发布提交前断开，核对原认领、过期及取消 | RESEARCH × 3 |
| `attempt::queue_dispatches_past_blocked_page` | `queue` | 前两项受阻时仍能认领第三项。发布提交前断开，前两项没有 Attempt | RESEARCH × 3 |

受理和升级保留原有 27 个用例，另发现下述独立单例。常规受理只选原有的 25 个，要求在首次业务写入前确认 V2。V1、缺证、混入升级单例或组均拒绝，不自动补装。迁移和首次安装仅由[发版入口](../scripts/release_tests.py)成对执行。选中回测准备或独立复查中的任一项，均依次执行 `storage_admission_observes_exact_backtest_v2_preparation` 和 `storage_admission_rechecks_exact_backtest_v2_preparation`。前者在本次私有目录内按原件摘要创建唯一只读文件。后者在进入业务流程前校验摘要、原始字节、目录身份和来源夹具，再独立查回原命令。完成签发、故障对照和收尾核查后才移除文件。失败时保留原件，后续执行不得复用。

用 `python3 scripts/issue_tests.py --area storage-admission --case storage_backtest_executes_original_sources_consistently --linux` 在全新独立 V2 受理诊断空间验证五路原预约。核对本批双映像、19 项预检与空队列后，依次从查询插件、CSV、JSONL、Parquet、已录制 R1 执行同一官方整日样本。逐一核实原 Integration 修订和文件格式、READY、重放、首次 Attempt 及[逐事件经济轨迹](audits/spot_next_open_2026_12_01_linux_rules.md#跨运行经济轨迹-v1)。每路只启动一次 Worker，核对唯一 Attempt 为 `SUCCEEDED`，原 Run 为 `COMPLETED`。写端退出后独立读回四个成员，重放原确认命令仍返回同一回执。[五路单例](../tests/issue/test_storage_backtest_reservation.rs)应新增五个不同的回测 Run，保留五份来源记录和前后队列快照。单例不随常规受理、升级、接管或具名组运行。

五路共用 1,080 秒的派发预算。进入存储验证后，[宿主准备](../tests/support/_backend_checks.py)耗时达到 70 秒即停止派发。从实库入口开始累计，冻结、发现、预检和队列核验均计时，装配输入后在启动业务进程前再次检查。测试进程启动后，剩余预算须超过 300 秒才能准备下一路，取得 READY 后须超过 270 秒才能首次确认入队。两处均为计算、发布和独立读回预留时间，不再等待租约过期。外层另预留 30 秒给启动与最终查回，合计按 1,180 秒规划。任一来源未执行均不能判定通过。

用 `python3 scripts/issue_tests.py --area worker-local --group series --linux` 独立核对研究长窗，无需配对。前 202 根按 2 加 200 读取，核对连续输入、跨界标签、两段各 99 对及四项相关。按[时序统计契约](research-time-series-statistics.md)从收盘价以整数分计算三点均值和下一期收益，取 Q12 后对完整对做中心化内积计算。两段按同一随机流各抽样 4096 次，每次重排平均秩后取第 25 与 4072 个有序估计。32 字节全为 `33` 和全为 `34` 的十六进制种子分别核算。按抽样次序和段内次序把各轮 99 个零基下标按单字节连接，独立核算得到的 SHA-256 分别为 `4a6aa2642f859c3c40b77a35dd8b1abaf23441152513485d8e4a388a1c7abfdb` 和 `2a8e9676b9604bf89c4023a9973b44185c2dbb0757fd1caaffc9225be749b5e4`。两组均无退化。400 次尾部精度不足的对照保持不变。

接管诊断保留Linux 调度和能力探针、诊断受理与接管两套预检，在相应队列上只执行所选业务一次。不给接管进程受理组的配置。

#### 本机故障专项

修复续租锁超时时，先用 `python3 scripts/issue_tests.py --area storage-takeover --case attempt::renewal_lock_timeout --linux` 复验原问题。验证相关边界时可改选 `--group queue-faults`。组内按下表顺序串行执行，在同一冻结源码和配对内共用一次目标发现、Linux 调度五项、受理参考组和诊断组各 19 项预检。切换空间须重新核实配对。每例仍要独立检查工件、会话、进程和原队列，重新申请作业所需的授权。

[功能入口](../scripts/issue_tests.py)在 `storage` 目标上逐一核对必需用例和下表所列全名。缺失、重复、忽略或缺少阶段核销规则均停止执行。只有显式指定全名或对应故障组才执行这些专项。正式接管的批次和延长验证见[配对隔离与完整验证](#配对隔离与完整验证)。登记、发现和真实执行分别取证。

| 完整名称 | 必查触发点及原始证据 |
| --- | --- |
| `supervision::launch_task_lost_before_spawn` | 区分创建前停止、系统确认未创建、启动任务异常。另一槽占用期间，同一槽依次验证成功回收、创建失败、再次成功回收，最后验证启动任务异常时保留未决槽位 |
| `supervision::launch_task_lost_after_handoff` | 原进程句柄交接后任务异常，同一 PID 终止并回收 |
| `supervision::late_child_gets_no_input` | 监督期限后原进程迟到，原管道没有输入，收回原进程 |
| `supervision::wait_error_retains_child` | 首次等待报错后仍以原句柄确认退出和回收 |
| `supervision::exit_waits_for_verifier` | 子进程退出后保留许可至复核汇合。原进程退出 0 且回收后，执行槽持权取消时保留正常汇合的成功结果和尾随帧导致的确证协议失败，交由锁内取消意图裁决。另一槽在释放 EOF 屏障前独立完成。仅关闭停止端、复核缺证或超时不得据此确认取消或交接候选。原进程正常回收后复核线程异常退出时，先报告未决再释放，禁止将复核缺证记为进程失败。无库屏障只验证收尾判据，实库另核原尝试终态 |
| `supervision::interrupt_before_descriptor` | 进程暂停时累计写字节和写调用均为零，原输出为空，中断后读到 EOF。未能截获该时点则失败 |
| `supervision::interrupt_after_handshake` | 派发已获许可，原派发锁、管道和派发事件一致，在首个结果输出前中断 |
| `supervision::abnormal_exit_after_success` | 原协议完整成功尾帧及 EOF 后核实异常退出，拒绝候选 |
| `supervision::wrong_exit_after_rejection` | 合法拒绝经过复算，但原进程退出码不匹配，不能认定业务拒绝 |
| `supervision::slot_reused_after_confirmed_launch_failure` | 同一 Worker 中 D 持续受监督并续租。另一槽 A 完成发布后认领 B，保留 B 创建失败的原始错误，收尾后 C 在该槽启动并完成发布。D 首次发布确认后，原会话复用原许可和候选，在第二笔事务中取得同摘要的 `AlreadyPublished`。核对唯一获胜 Attempt、修订、四成员及独立读回 |
| `attempt::renewal_loses_after_lock_expiry` | 原租约有效时受阻，在锁上限内跨期放行。共用资格判定返回 `Lost`，事务零更新并回滚 |
| `attempt::renewal_lock_timeout` | 实际续租先收到 PostgreSQL 锁超时，核对回滚、原会话撤销和独立重开 |
| `attempt::mixed_queue_same_timestamp` | 仅控制受理取时，按三份 RESEARCH、两份 BACKTEST 原回执重开。核对现货优先、同类 ID、跨页上界、前两项忙、异代排除和两份真实派发输入 |
| `attempt::spot_recovery_publishes_original_run` | 仅用 `python3 scripts/issue_tests.py --area storage-takeover --case attempt::spot_recovery_publishes_original_run --linux` 在 `spot` 诊断空间执行。整日回测在发布 COMMIT 前断连。按调度屏障记录的 PostgreSQL 写会话 PID 确认原会话退出、单写锁释放，再以 `NOWAIT` 锁定原 Run 核对未发布状态。原宿主退出、租约到期后旧 Attempt 的成功收尾影响零行。新 Attempt 持权期间单独替换为旧围栏必须失权。原 Run 两次重算结果一致，仅新 Attempt 发布四成员。重启空闲后独立冷读并核对错误主体拒绝。只新增一笔回测，不计入正式两批或拒绝帧组 |
| `attempt::spot_rejects_previous_attempt` | 同一 Run 的原响应通过对照，再对新 Attempt 的请求拒绝旧响应 |
| `attempt::spot_rejects_inconsistent_failure` | 原请求和拒绝与父端复算矛盾，拒绝候选并核对故障归属 |
| `attempt::spot_deterministic_failure_is_final` | 确定性拒绝首次即终态，重启后仍无额外认领 |
| `attempt::spot_completion_budget_control` | 默认映像复核 12 根的逐笔经济结果，正文须大于诊断预算 65,536 字节。一次候选复核，在发布提交前断线，取消后原 Attempt 到期，同代恢复只收尾 |
| `attempt::spot_diagnostic_completion_limit` | 父子进程分别在编码时证实 65,536 字节不足，按 `Execution / BACKTEST_EXECUTION_REJECTED` 终结 |
| `attempt::spot_diagnostic_budget_mismatch` | 将真实拒绝中的上限和最低需求分别改为 65,537、65,538 字节，父端复算矛盾，按 `Protocol / WORKER_PROTOCOL_REJECTED` 终结 |

前五项分别经过执行、准备验证两个用途的共用监督实现。每个用途单独核对正常对照槽和故障槽。第一项中，对照槽实际创建一个子进程，故障槽在确认创建失败前后各成功创建并回收一个子进程。创建失败须核对原始系统错误和许可归还，不能计入已创建数。后四项每个用途各创建两个子进程。只有在私有逻辑专项明确登记为无业务作业时，才允许无受理和认领，并须核实没有回执、队列历史完全不变。该类证据仅覆盖所测逻辑。两项中断各按 RESEARCH、BACKTEST 顺序取得两次独立队列锁，核对两次真实认领、创建、信号、回收及四次 Worker 退出，包含两次取消收尾。原手工确认的幂等重放不增加 Run。

两项末帧专项用 `storage` 子进程和生产分帧、监督及退出判定逻辑，分别处理受控研究面板和[六根模拟现货](../src/worker/spot/simulation.rs)。现货加载原市场 WASM 和当前测试映像内的双均线策略。成功帧按研究、现货各核对退出码 0 和 2。拒绝帧按相同次序各核对 1、0 和 2。每次都须收到完整原件和 EOF，父端另建 Runtime 复核，并核对同一子进程的创建、生命周期、回收和汇合。两例不产生业务回执或队列增量。正式 Attempt 的终结和重启行为另由真实 Worker 取证。

`storage` 目标可先核对这五项生命周期和两项末帧的私有进程行为。生命周期测试在创建前保留同一匿名管道的端点。末帧测试用独立只读目录中的 `spot-probe.wasm`，父端从 `ONLYALPHA_BACKTEST_MARKET_WASM` 取得规范绝对路径，子进程清空环境后从工作目录重开。两端各自核对长度和摘要。父端在发出请求后独立装配固定输入，收到响应后才复核结果。测试逐字节比较不同退出码的响应，并通过匿名管道中继原帧、截断帧、带尾字节和重复帧。无凭据检查仅覆盖这部分逻辑。配对专项仍须核对独立队列前后状态、完整进程身份和真实 Worker 行为。

双槽复用按 D、A、B、C 原回执及队列顺序核对四次首次认领。D 在槽 0 读完原管道输入后暂停，保留 pidfd，按实际时隙对照故障前后的心跳、截止和围栏。槽 1 先完成 A 的回收、候选复核及发布，B 首次启动须取得系统 `ENOTDIR`（20）、`NotCreated` 和唯一的 `Start` 失败。B 没有派发、回收或候选。C 在原槽创建并回收后恢复 D。暂停计入 120 秒进程预算。按原 PID 对照 D、A、C 三次创建、派发、生命周期、回收和各自的候选摘要。首个 Worker 因 B 启动失败退出 1。D、A、C 均须 `COMPLETED`，各有一个 `SUCCEEDED` Attempt，逐一独立读回。只取消 B，不等待租约过期。同代重启退出 0，B 为 `CANCELLED`，保留原 `FAILED` Attempt 且无发布。四笔均无新认领。

两项续租分别核实一份 RESEARCH 回执、原 Attempt 和接管 Attempt、一次真实租约等待、一次接管后续租和一次在线取消。锁后跨期只在原写会话撤销后运行共用取锁与资格检查，不授予测试程序续租权。锁超时由真实 Worker 发起。每例核对原心跳、到期时刻、修订和围栏值，并检查未发布。进程用例将认领、实际创建、生命周期、回收、候选复核、宿主就绪和退出分别计数。未决、确定未创建、已退出和已回收分别记录。

三项现货拒绝专项各用一份真实 BACKTEST 回执。选用 2026 年 12 月 1 日 UTC 15:53 至 16:05 的 12 根官方分钟线，结束时刻不含在内。核对[该窗口的独立摘要](../tests/support/storage/market_rule_fixture.rs)、原修订、规则和 12 份行情身份。有效目标量 `0.00001` 通过准备，执行时首开盘价 `60844.09` 计入滑点后，基准名义额 `0.60856258818` 低于 `NOTIONAL` 下限 5。整日重算及接管仍使用 1,440 根。

原管道派发完成后，只在下一次调度前观察同一 PID 的完整拒绝帧和原请求摘要。从放开派发 COMMIT 前开始计时，输入和取证共用 5 秒上限。窗口不足、未恢复宿主或未收到完整帧均判取证失败。原样回送的对照必须经 Worker 复算为 `FINISH` 阶段的 `SPOT_SIMULATION_NOTIONAL`。矛盾例只将此码改成另一有效值 `SPOT_SIMULATION_MIN_NOTIONAL`，原 Worker 必须报 `Protocol`。两例各核对一次认领、回收、退出码 1，重启前后各重开一次终态。

功能入口逐次核对现货拒绝原帧和转发帧。每次响应只能留存一对帧，必须在对应 Worker 的退出记录前留存。按受理回执核对 Run，按请求摘要和各例预期错误重建含四字节大端长度的帧，逐字节核对原件及摘要。旧响应例还要核对两次 Attempt 和请求摘要各不相同。缺帧、重复、跨次补证或错误码不符均判失败。

旧响应例在第一次原拒绝复算通过后，按终结语句的真实参数核实 Run、Attempt、围栏和拒绝原因，在 COMMIT 转发前撤销会话。核实原事务未提交、原租约自然到期和同一 Run 第二次认领。两份原件先分别交各自的 Worker 复算，随后将旧响应和新请求摘要送入生产分帧验证逻辑，并反向核对，两次都须拒绝。交叉输入只用于共用逻辑验证。保留第一次 `EXPIRED`、第二次 `FAILED` 和重启后无新认领的记录。三例均不得有候选、成员或发布。

完成预算三例使用同一[官方 12 根窗口与独立核算](audits/spot_next_open_2026_12_01_linux_rules.md#完成预算诊断窗口)，均线为 2 和 3 根，目标 0.01 BTC。各自重新取得授权、预约、READY、确认及回执，分别认领并回收一次。默认对照的计算子进程退出 0。代理在发布 COMMIT 前断开，首个 Worker 报告提交未知并退出 1。确认原事务未发布后请求取消，等原租约到期再重启收尾。重启 Worker 退出 0，原 Attempt 为 `EXPIRED`、Run 为 `CANCELLED`。两项拒绝在派发后 5 秒内核实父子、管道、请求摘要、唯一终结帧、空 `parts` 和无尾随，保留原帧和转发帧。原拒绝须为 `RESOURCE_LIMIT / ENCODE / COMPLETION / BYTES`，上限 65,536，`LOWER_BOUND` 为 65,537。另验 EOF、原 PID 退出 1、回收、父端复算和持权终结。原 Attempt 与 Run 均为 `FAILED`，首宿主退出 1，重启退出 0，两次独立查回，无重领或候选。未决、超时和失权不得作为确定性拒绝。

默认对照保留首个 Worker 的 `candidate_verified` 原帧，去掉换行后最多 2,047 字节。对照原回执、Generation、Worker、子进程 PID、首个 Attempt 和围栏值 1，逐字核对规范编码、退出状态、正文长度及三项摘要。`stopped` 的毫秒历时换算为微秒后须与原帧一致，且小于 120 秒。拒绝取证的 `spot_response` 须小于 5 秒，其中构造矛盾帧的 `spot_contradiction` 不能超过这段实耗。对照帧、拒绝请求身份和反例记录须在首次 Worker 退出后、重启收尾前留存。

##### 合法历史增长与故障分类

合法记录跨段、跨帧后，原顺序、完整内容、摘要、重开及独立复演须一致。用小块、分段计量起值和独立预期验证跨界。错序、截断、重复、篡改后重封、绑定不符、整数溢出或分配失败时拒绝交接。

现货请求分别检查五项输入并受检求和。管道按段传送，正式发布对每条成员记录分别核对 128 MiB 上限。四件原文合计超过 128 MiB 时仍须完整核验，累计值用于资源计量。父端从原请求独立计算后逐块核对帧、字节、摘要和 EOF，禁止按对端声明分配。进程、队列、现货和完成四组依次覆盖 10、3、3、3 项，按具名用例与回执核销，与数据库预检分开记录。

日常验证不自动执行上述专项。取消故障分别核对 `worker-local --group lifecycle` 的 `supervision::exit_waits_for_verifier` 和 `storage-takeover --case control::storage_takeover_cancels_active_run`。无库同步屏障证明退出后正常汇合的竞态，实库另核原 Attempt 的取消终态与退出后查回。两者均不算服务重启证明。官方原件目录仅传给实际依赖它的入口。不得在共享环境中放入配对、WASM 或角色凭据。

#### 分钟双均线单映像开发验收

仅对已授权的本机隔离空间执行。管理方在现有两库分别创建同名 `oa61m_<去连字符的语义库 UUID>_test`，应用现行迁移，核对每条原文摘要。按[本机交接要求](deployment.md#本机角色与工件交接)分配 node、reader、builder、issuer 和 ClickHouse 行情读取、策略检查、采集登录。业务配置是现行数据库环境变量名到字符串的映射，另含采集登录，不得混入签发、管理或其他凭据。

在工作树和配置目录外选择无凭据的独占目录。按插件的 `frozen-component`、`frozen-verifier` 默认特性与 `references` 特性分开编译，用项目锁定的 `wit-component` 封装，分别核对官方整日用例。行情组件放入 `verified-source/component.wasm`、`verified-source/verifier.wasm`，参考组件放入 `verified-references/reference_execution.wasm`、`verified-references/reference_verifier.wasm`，均为 0400。入口按 UTC 逐日核验 2026-12-01 至 05 的原件。首日使用[整日清单](../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json)，之后使用各日目录的 [archives.json](../test-data/crypto-backtest/binance-2026-12-05/archives.json)。现货共用已认证的标的快照。永续日界固定在 UTC 零点，资金费按原件毫秒时间封存，首笔可能略晚于零点。

管理方按迁移 0096、0100、0101 在 `backtest_source_policy` 中按日登记 GLOBAL 的 BTCUSDT.BINANCE 现货和 BTCUSDT-PERP.BINANCE 永续。独立核对 [minute_inputs](../tests/api/__init__.py) 的描述与配置摘要、原件清单、接口和标的。永续每日分别登记成交柱、MARK、INDEX 和 FUNDING。前一日只能在原安装中采集、封存和签发，切换后的安装仅按核准摘要重开旧日。业务程序无权修改策略表。

通过 `scripts/api_tests.py` 分三次显式调用，每次选一个选项并依次传入本轮 UUID 与无凭据目录下同一个绝对候选路径。先用 `--build-minute-mean` 离线编译，再由受信准备方用 `--handoff-minute-mean` 单独核对和交付，最后用 `--minute-mean` 仅运行这一例。后两步核对已冻结源码。源码变化须另行准备，不覆盖既有批准原件。测试程序不能自行核准或读取签发登录。已激活的同一开发空间复验时，另传 `--previous-minute-activation <原激活命令 UUID>`，通过正式命令查回原代际。新映像激活仍须匹配当前代际，不覆盖其他工作。

验收由正式 CLI 逐日导入，追加时以此前的完整范围作为 `base`。每日在切换修订前完成来源签发，五天共 25 项，另签发两个市场的回测能力。经因子确认和策略发布后，正式 HTTP 依次提交三个现货窗口和两个永续窗口。每次核对只读拒绝、原命令重放、来源身份、Worker 与唯一成功 Attempt，排空宿主并在新进程中重读统计和四份成员。issue、发行和 A/B 各自按明确授权执行。

| 市场与窗口 | 成交 / 闭合周期 | 期末现金 USDT | 核对重点 |
| --- | ---: | ---: | --- |
| 现货首日及跨午夜各 132 根 | 各 11 / 5 | 2307.05000000 | MA5/MA20 跨日窗口在第 60 根发出买入目标，第 87 根才发出卖出目标 |
| 现货五日 7,200 根 | 131 / 65 | 2145.05000000 | 第 3,195 根卖单跨第四个零点仍未成交，期末释放 0.003 BTC，权益为 2274.28613000 USDT |
| 永续两日 2,880 根 | 2 / 1 | 999.88698960 | 按逐日参考序列核对资金费 -0.01090040 USDT |
| 永续五日 7,200 根 | 2 / 1 | 999.70851423 | 持仓跨第四个零点，核对 15 个资金费槽及净额 -0.00118577 USDT |

#### 配对隔离与完整验证

开发者在本机显式调用 [内部执行模块](../tests/support/_backend_checks.py) 的 `prepare_native_candidates` 准备离线候选。外层在备齐未启用测试空间的配置、登录、签发登记和规则后，调用 `prepare_development_handoff(lane, batch, purpose, scope=...)`。默认件省略 scope，两个诊断用途必须由受控分配提供编译前固定的原范围。该步骤使用原生命周期锁和空间互斥，重核构建和实际端点、配对归属、启用的签发登记，独占写入四份只读交接并重开核对。首次公布前按明确的批号准备。向已分配批次增加用途时，先在同级 `.<用途>.preparing` 目录准备，配置中的路径指向最终用途。完成全部核对后再由管理方在原互斥下移入不存在的目标目录。出现中断、冲突或已有目标时保留现场。构建、发现和运行用例不补写交接。准备反例在 `issue_tests.py --area offline` 中单独验证，不抵扣实库结果。

同次执行中，每个配对的每个映像只需运行一次离线加载描述和双探针。只在该配对内存中保留完整核验成功的结果，换配对、换用途或重新执行时重新核验。每次仍核对源码、提交、工具镜像、锁文件、构建闭包、四件实物摘要、只读交接、作用域和 Generation。交接原文须与 Rust 的规范单行编码逐字节相同。读取描述期间换件、同名替换、同字节换文件或绑定改变时停止使用该配对。实际进程加载、角色授权、数据库状态、心跳、队列历史和独立复演都按原用例执行。

获权管理方在 `~/.config/onlyalpha/dev-33/current/storage/{diagnostics,formal}/` 分别准备本批明确分配的测试空间。在同一分支的 `<批号>/<用途>/` 下交付 `pair1/host.env`、`pair1/store/owners/`、`namespace`、`issuer.env`、`issuer/` 及 `approved/`。目录为 0700，配置原件为 0400、单链接。持有生命周期锁和空间互斥，核实登录、权限、迁移、文件及授权后，最后以 `allocation` 公布批号。只允许在原两库内建立本批缺失的独立测试库、命名空间、最小权限专用登录和相应反例。无管理授权或安全投递渠道时停在准备前。部分提交先查原批，不覆盖在用分配、不清库。

诊断组通过部署入口准备已启用 V2 的 `admission`，接管诊断只读引用。按需另备已启用 V2 的 `queue`、`process`、`spot`、`launch`、`completion`，仅后两者使用相应用途的诊断映像。正式配对另备 `admission`、`takeover`、`installation`。受理升级要求全新 V1，受理和接管回归要求受理已启用 V2。接管组为空队列 V2，独立安装组为全新 V1。跨组和跨批核实库、登录、语义身份和文件根独立，禁止使用其他批的配对或从历史目录查找登录。

在原 `onlyalpha-dev` 服务内按本批测试空间互斥。核实已有任务、连接、挂载和未决结果。宿主从对应 `allocation` 读取批号，仅访问明确分配的用途。`issuer.env` 只登记公开的签发登录名与主体，签发原件只交付部署进程。不得遍历旧目录取得凭据，不得用受理队列验证接管。

故障专项只接受一个全名或一个组，禁止与 `--extend-history` 混用。单选 `limit` 或 `mismatch` 对应的全名时，在同次运行先执行默认对照。若对照失败，停止依赖项。仅 `process-faults` 和 `completion-faults` 按上表切换空间，写入前须唯一确认同批所有配对和[诊断映像作用域](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#隔离诊断映像)。默认 `admission` 仅供参考。每组独立加载配置，核实实际目录及主体、独占使用权、Linux 调度五项、参考与当前空间各 19 项预检、V2、空闲及工件，收尾后再切换。逐库延续原历史，按预分配命令逐笔核对新增 Run 和消费，遇到已消费、陌生待办、历史变化或身份漂移立即停止。仅槽位复用和两项诊断预算拒绝使用各自的诊断 A/B，其 `storage` 与市场 WASM 须与参考组字节一致。其余用例四件均须一致。

仅获准角色按 `tests/support/_backend_checks.py` 的 `pair_variables` 规则逐行核实当组获准字段，仅在第一个等号处分隔，完整保留值中的空格和等号。禁止向编排进程或容器环境导入 `host.env` 或 `preflight.env`，不得用 Shell 的 `source` 加载。完整配对仍须核对独立的摄取登录，只有实际摄取才下发摄取密码。普通用例不得调用 Docker 管理接口。登录与签发故障由原有权角色核对和执行，外层只接收与批次、进程、对象及一次请求绑定的非秘密结果，独立观察方另查原登记。禁止将连接串打印到终端、日志或写入临时文件。

| 用途 | 配对字段归属前缀 |
| --- | --- |
| `admission` | `ONLYALPHA_` |
| `takeover` | `ONLYALPHA_TAKEOVER_` |
| `installation` | `ONLYALPHA_INSTALLATION_` |
| 所选诊断空间 | `ONLYALPHA_DIAGNOSTIC_` |

表中前缀只标记归属，不能用于批量导入凭据。接管诊断还需单独核对同批 `diagnostics` 中受理参考组。各业务进程只接收本组的最小配置。完整验证必须准备三组正式空间，逐组核实部署身份、双映像、测试工件、预检及版本。即使只选完整受理，仍须核对三组配对及接管库 V2，但不会启动接管业务用例。

显式指定 `--area storage-admission --linux` 依次运行 11 项基础、13 项后续和 1 项独立复核。受理空间首次启用只由 `release_tests.py --check admission-upgrade --linux` 执行。完整接管在同一队列连续执行两批。`--area storage-takeover --extend-history --linux` 再依次验证 Research Attempt 历史、双槽压力和子进程退出。`release_tests.py --check storage-installation --linux` 在第二个全新受理空间独立验证预检、迁移权限和首次启用，拒绝回落到常规受理空间。

接管每例前后核对两类 Run、原命令、修订、状态和所有 Attempt 的身份、Worker、状态与围栏值。历史和新增回执中的命令、Run 均须为规范 UUIDv4。按作业类型和原命令重算 Run，拒绝跨类型重复的命令或 Run。预分配的准备命令不能出现在作业命令中，已消费的作业命令必须精确匹配本类型的派生 Run。

先按用例登记核对创建回执的作业类型、顺序和数量，再比对旧历史不变、新增工作与本例回执完全相符。一个 Run 的多次 Attempt 只计一张回执。信号排空的 TERM 和 INT 各有两笔研究作业，在线取消和研究历史各有两笔。无作业的私有进程专项须零增量。双映像能力检查仅由 `release_tests.py --check runtime-ab --linux` 在现货诊断空间单独执行，同样要求零增量。

正式接管从全新隔离空间的空队列开始。按[接管调度](../tests/support/_backend_checks.py)每批 13 项，新增 28 笔研究和 2 笔回测。两批结束后依次应有 30、60 个终态 Run。延长验证依次核对研究历史后 62 个、压力组后 65 个、退出组后 68 个。单独诊断保留当前空间已有的全部终态历史，不套用正式批次总数。

[常驻进程用例](../tests/issue/test_serve_research.rs)在同一写连接上从空队列连续受理两笔研究。第一笔派发后暂缓输入结束，完成第二笔准备并核对台账追加后的原尝试续租，待宿主空闲再受理第二笔。中断第二笔首次派发的计算进程，核对首次失败已落库、同一宿主在原 Run 修订上认领新尝试，且仅新尝试发布。核对原预约、重复提交、当前尝试、错误发布指纹和逐字读回。关停后以观察权限重启，核对同一结果和尝试历史，拒绝变更与跨主体查询。现货回测另核对取消后的状态、未发布和越权。研究准备在实际行情读取处设置屏障，检查慢读取不占用写事务，随后中断完成事务并按原预约接续。

[认领回执连续丢失用例](../tests/issue/test_attempt_retry_limit.rs)在三次租约到期、原 Run 已失败后，通过填满答复管道并关闭输入，验证查询答复未交付时宿主报告失败。再次启动后按原命令查回受理回执，核对失败终态、第三次尝试已过期、没有第四次尝试或发布，且账本未变。

批间沿用上一例的完整观测，确认无活动作业、残留会话和单写锁。发现失联、未决、历史变化或收尾不明时立即停止本空间后续写入，保留原进程现场、卷、文件、原件与租约。先核对实际进程、连接、锁和持久事实，再经原命令查证。不得清队列、改租约或盲目重启。

存储入口打印本次源码外的 `onlyalpha-func-*/progress.jsonl` 路径。日志按单调时钟记录发现、平台、批次、逐例开始、阶段与退出，时间单位为微秒。`duration` 是阶段历时，`offset` 是相对相应 Worker 启动的事件到达时间，控制与故障屏障内只在内存计时，重叠区间不能相加。`PASS` 表示执行与收尾均通过，`FAILED` 表示已开始的验证失败，`BLOCKED` 表示环境、前置或未决工作阻塞，`NOT_RUN` 表示因前序停止而未执行。实库进度从进入验证时开始计时。`recheck` 分别记录环境、程序、源码和配对复核耗时。宿主 I/O 异常只记录阶段、工程代码位置和错误号。用例退出和外层收尾分别记账，收尾失败阻塞验收。最终复核、临时目录回收和释放配对锁后才写入 `suite_end`，缺少该记录时验收未完成。缺输出、关键计时或退出证据均不能判定通过。受保护进程的标准错误只对 Rust 明确报告的栈溢出和分配失败记录固定类别 `stack_overflow` 或 `allocation_failed`，不输出线程名、分配大小或原文。单凭退出码 134 无法判断故障类别。进度只用于定位，正式验收核对原始输出、退出码和实际持久事实。

验证在线取消时，认证宿主向 Worker 提供 `ONLYALPHA_OPERATOR_SUBJECT_ID` 及专用输入输出管道。每行一个请求，字段为 `request_id`、`op` 和 `body`。研究取消使用 `cancel_research`，现货回测使用 `cancel_backtest`，正文只含原创建命令的 `command_id`。按请求标识核对答复，随后从原 Run 查证取消与回收。在首批查询屏障内一次送达两个完整取消请求，核对一个占位、超额请求明确返回不可用。分别验证研究和回测在首次认领前取消，无 Attempt、无派发，空闲退出前已答复。分别在认领前、事务在途和派发后向已核实的宿主发送 SIGINT、SIGTERM，确认停机不引入新认领或取消。在途认领与已派发的作业须按原认领完成发布，重启后无重领。取消作业则须证明没有发布或残留成员。

发版前显式执行首次启用时使用独立的新空间，先核验 V1 扩展、两条政策和两个空目录，再验证首次安装手工资格来源。此时尚无 V2 标记、手工政策、资格切面、决定或决定组。覆盖暂存后中断、提交后丢失响应、只读重入和丢失标记拒绝。独立进程重开手工资格提交前、并发中和提交后的决定组，按各自日志截止点复算枚举 3 切面和组指纹，拒绝退役枚举 1、2 和错关联。不得删除已提交事实来制造前置条件。

接管组须预先经原部署入口启用 V2，使用独立的原件、签发身份和已封存行情。每轮接管先核对原队列与单写锁，原命令经 `research operator` 受理，关闭该控制会话后启动 `OnlyAlpha worker`。场景覆盖排队取消、认领和发布提交前后断线、原映像排空、过期接管、三次上限和独立冷读。需要等待租约的用例按 PostgreSQL 返回的截止时间等待，再查数据库确认。两轮使用不同命令与 Run，任一组缺证或用例失败均以非零退出。仅在已授权的隔离环境运行，不能用常规开发库补齐。

3.2 的数据源部署配置由 `ONLYALPHA_SOURCE_INSTALLATIONS` 指定。Binance 数据源的冻结配置钉住官方日档 ZIP、checksum、归档成员及验收用 exchangeInfo。样本为 2026-12-01 UTC 的 BTCUSDT 现货 1 分钟数据，exchangeInfo 原件 SHA-256 为 `d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8`。本地文件插件另有独立的安装目录、文件清单和配置修订。两路取数均通过正式 API 接收请求，由插件校验格式并返回标准 Bar。Backend 通过原 Intent、Attempt、WAL、ClickHouse 及 PostgreSQL 目录封存。宿主使用配对的 `ONLYALPHA_SEMANTIC_STORE_ROOT`、`ONLYALPHA_OPERATOR_SUBJECT_ID` 及获准的 ClickHouse 导入身份。查询入口与文件入口见 `OnlyAlpha market-source --help`。

录制行情通过 Backend 的来源目录选择具体修订，按原 Segment 及物理证明从 ClickHouse 实读。独立观察在供应商或原导入文件离线时仍可查原准备。本机 `storage_admission_observes_exact_backtest_v2_preparation` 场景使用 `ONLYALPHA_BACKTEST_PREPARATION_FIXTURE` 指定的只读样本，包含经正式部署签发的 A/B 发布清单和已封存的来源选择。场景经正式入口创建策略和准备、重开原命令并校验样本，R1 的物理故障仅作用于其精确 Segment。整日取 1,440 根闭合 Bar，按收盘时点可见。3.2 的验收记录原预约与规则校验，3.3 验证原预约确认、实际执行和经济结果重算。3.4 再对照正式发布和低权限冷读。候选未发布时不能计作正式 Run 统计。实库接管按需另行验证，单独记录结果。

回测准备夹具保持 `schema_version=1`。准备输入 V2、V3 的受理与重开仅使用[发布清单 V3](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#本地-backtest-准备发布清单)。夹具按同一语义库、实际签发原件和已授权主体提供下列内容。

| 字段 | 核验样本 |
| --- | --- |
| `release_a`、`release_b`、`release_generation_b` | 前两项为同一 Generation 的两份 V3 清单指纹，使用不同规则配置。第三项为另一实际映像 签发的 V3 清单指纹，与第一项共用两套组件、采集原件和模拟参数。 |
| `negative_rule_releases` | `coverage`、`price_tick` 使用 V3 清单指纹。三分钟配置须在签发时拒绝。另以同一录制修订 15:53 至 16:05 UTC 的 12 根一分钟柱，核验物理身份和正文摘要后，通过实际历史组件验证三分钟配置拒绝周期错配且无错误行号。 |

本机签发测试从各用途的 `approved/` 同级 `rule-choice-A/` 读取版本 2 部署选择和两个实际 WASM 组件。选择文件绑定本空间语义库，不随共享二进制跨库复用。隔离副本用于验证 world 互换、错产品、错预算和采集精度丢失均不能签发。另一独立副本区分退役版本、缺组件、重算摘要后的错误绑定与完整但未获签发的组合。拒绝后复核签发、预约、Attempt 和来源授权计数。原件缺失时保留缺证状态，禁止补签或改写数据库行。

[双市场分钟清单](../tests/support/storage/market_rule_fixture.rs)在联合场景中先核对 A 映像两份已签发的 V4 原件及安装探针，再保留各自市场、执行契约与 profile，双向互换规则和模型材料并重算摘要。低权限读取须明确拒绝错误的市场规则安装。B 映像单独验证同市场缺签发。每次拒绝后复核授权、预约、作业和发布均未变化。

受理场景的准备进程在本次 UUID 目录写入唯一公开上下文，复核进程将原目录只读挂载，核对同名摘要、原件和预约。业务进程直接启动 `OnlyAlpha-A`，不能访问签发目录、管理员会话或 Docker。外层按用途启动独立角色，原命令就绪后只接收一次 `START`。业务端按原操作重新观察签发、撤权及回执丢失后的结果。管理员仅在本次测试库、语义库和登录登记均一致时持锁撤权、恢复，或中断确认阻塞在本次发布锁上的唯一签发会话。

部署方在本次 `issuer/` 内分别提供 `issuer.json`、`node.json`、`builder.json`、`reader.json` 与 `withhold.json`，均使用现行四字段签发登录记录，权限为 0400。中间三份只用于对应非签发身份反例，连接配置必须与业务实际登录配置逐字节相同。最后一份与原签发登录一致，仅将端口指向本次专用的动态端口范围内的回环监听。独立部署测试先断网核对角色原件和端点。提交截断用例须实际占有该监听，通过同一开发库观察 INSERT 命令标签与 COMMIT 后截断回执。端口在用、角色混用、原件替换或恢复未确认时停止。普通业务容器不获得以上任何文件。

只读签发视图先保留空的 `issuer.json` 挂载点，再单独只读挂载本次选中的原件。空文件不能触发 READY。签发登录不复制进临时目录。A、B 各自执行 `--describe-native-runtime` 时都要只读投递同批 `/artifacts/spot-probe.wasm`，描述进程不接库。签发进程和队列观察只需要 A 与该探针。观察进程按双库只读预检投递配置，不投递摄取登录、签发原件或可写业务文件根。

Linux 的 Cargo 测试构建关闭调试信息，第三方依赖使用一级优化。保留测试配置的调试断言、溢出检查、同批程序身份核验及末帧时限。正式发布和 WASM 构建配方保持不变。

`storage_dataset_v2_seals_and_recovers_official_input` 通过正式 Backend 市场归档导入、Dataset 封存和独立查回入口，核对 2026-12-01 的 1,440 个闭合分钟槽，以及 12 行固定窗口、原修订绑定、首末收盘价和 9 个可用标签。`storage_dataset_v2_rejects_inexact_source_or_content` 对错误归档摘要、标的、窗口、缺失修订和不匹配的物化标识调用同一 Backend 入口，并复查原 Dataset。

负例另经只读回环转发在指定 ClickHouse 原分区响应中删去一行，验证正式读取拒绝不完整的 Segment。在单独临时目录复制原 Dataset 文件后，验证完整副本可查回，再翻转复制的 Parquet 分区中的一个字节，验证独立查回拒绝损坏分区。测试结束后经正式 API 复核原 Dataset 正文。

后续恢复产品验证时，以正式 UI 或版本化 API 进入真实应用，使用受控数据与隔离的测试命名空间。验证 PostgreSQL 时保留 `_test` 身份检查、低权限角色、配对状态、恢复与清理的归属约束。Rust 内存会话的测试不能证明数据库事务已经提交。

### 固定测试数据

Golden Evidence 治理（永久规则）：Golden Snapshot、已认证 Canonical Projection
或期望历史 Fingerprint 的任何变更，都必须附带显式书面 justification，并落成 `docs/audits/` 下的
独立复核记录（如[下一开盘成交基准复核](audits/spot_next_open_2026_12_01_recertification.md)），说明变更前后的
身份、语义原因、迁移理由、受影响工件与可复现的证明方式。仅为让 CI 变绿而重生成 golden 证据是被
禁止的（FORBIDDEN）；CI green 本身永远不能认证一次 baseline 变更。重生成脚本只允许作为只读复现
证明使用，其输出不得在未附 re-certification 记录的情况下提交；任何 lane 或 CI 工作流都不得自动
调用重生成脚本。

MiniQMT 冻结数据位于 [test-data/miniqmt/cn_a_share_v1](../test-data/miniqmt/cn_a_share_v1/)。第一版只承诺未复权历史日 Bar，缺少历史 ST、停牌和有效参考数据。原采集、离线 Reader 和 OnlyEngine 接线已退役。不得重采集覆盖既有冻结文件、改变原 provider 身份或删除已存在的 Evidence。

真实订单仍受独立人工授权边界约束。

以下保留具体组件的覆盖要求及原产品验收场景。当前 Rust 文件和入口按各库维护，原产品场景等待恢复正式验证环境。

## Product-style backtest acceptance

成品式 Demo 还必须覆盖配置加载、正式 Runtime API、Calendar-aware synthetic source、指标精确值、Warmup、Context 权限、
VirtualBroker/ExecutionProcessor 成交、T+1、固定 Seed 噪声、结果导出和至少 100 次完整确定性重放。指纹比较必须覆盖 MarketData
Audit、Clock、指标序列、策略信号、Order/Trade ID、Execution Audit、稳定 Event 序列及最终 Snapshot。

Strategy Ledger 必测固定资金、连续 Cash Reservation、买卖成交、Fee、Allocation 收益归因、多 Cluster/Runtime Scope、不可变
Snapshot、双视图、Risk Fail Closed、幂等、无损序列化、Replay、HWM/Drawdown 与固定时钟确定性。

Risk 测试必须使用固定 Clock 和精确 Decimal 输入，覆盖 Rule 顺序、Mandatory Profile、防绕过、Scope、Fail Closed、
Reservation 即时可见与幂等释放、OrderService 零副作用拒绝、Runtime/Cluster 隔离、Snapshot 不可变和重放确定性。
Demo 必须使用明确命名的 Placeholder 或 Virtual Broker，禁止连接真实 SDK；统一主场景禁止伪造成交。

## 组件与系统行为覆盖

按职责覆盖值对象、配置、生命周期、Registry、Loader、Event Bus、Cache、Repository、风控、Clock、撮合、因子和统计。
Rust 库的内部不变量用模块自测验证；经公开接口可观察的行为用功能测试验证。

系统功能覆盖：

- Engine 启停；
- 多 Runtime；
- 多 Cluster；
- 静态和动态加载；
- 订单到成交到持仓；
- Cache 落盘恢复；
- SIM streaming、continuity 与 durable recovery；
- Backtest；
- Web Service 调用。

## 4. 回归测试

使用 MyQuant 固定策略和固定数据。

比较：

- 信号；
- 订单；
- 成交；
- 持仓；
- 费用；
- 滑点；
- 收益；
- 回撤。

## 5. 资产模型测试

覆盖：

- 精度；
- Tick；
- Step；
- Currency；
- Money；
- A 股手数；
- 港股手数；
- 美股碎股；
- 期货乘数；
- 线性合约；
- 反向合约；
- 期权；
- Instrument 版本。

## 6. 确定性

测试应使用：

- 固定时钟；
- 固定随机种子；
- 固定数据；
- 固定配置；
- 明确舍入。

## 7. 时间模型测试

[Domain 时间测试](../crates/domain/tests/time_domain.rs)和[日历测试](../crates/domain/tests/calendar_domain.rs)是现行库功能测试。时间模型的覆盖要求包括 naive 拒绝、UTC 同瞬间、纳秒单位、IANA 时区、Venue 引用、
A 股午休、中国期货跨午夜夜盘、美股冬夏 DST、不存在/重复本地时间、提前收盘、Bar
`[start,end)`、历史 Calendar、Event/Domain 序列化、UTC/MARKET/USER_LOCAL 显示、
旧数据和不同进程 `TZ` 的确定性。恢复时区矩阵专项时覆盖 `UTC`、`Asia/Shanghai` 和
`America/New_York`；测试本身不得依赖机器本地时区。

## 8. Clock 测试

[Clock 功能测试](../crates/clock/tests/)按虚拟时钟、调度器、恢复和原生时钟组织。覆盖要求包括 Unix 纳秒精度、单调推进、Timer deadline/sequence 顺序、确定性重放、周期与取消、回调异常和关闭。测试不得使用长 sleep。

## 9. Event 与 MarketData Pipeline 测试

[Event](../crates/event/tests/) 与 [Market Data](../crates/market-data/tests/) 各自维护 Rust 库功能测试。覆盖要求包括强类型/纳秒 Event、Scope、FIFO、订阅、满载及关闭、Calendar 聚合、午休 Session 锚定、缺失与不完整窗口、Snapshot 不可变与仅闭合行情。持续 SIM 的真实服务链路、连续性和持久化恢复需要各自的验证证据。
多周期业务测试不得以 EventBus priority 或订阅注册顺序作为准备步骤。

## 10. RuntimeContext 测试

[Runtime 现行验证说明](../crates/runtime/README.md#使用与验证)列出库入口。原产品用例还要求核对 Runtime/Cluster 状态机、Context 禁止能力、Subscription 生命周期、Clock 所有权、
1m→3m 默认与显式主周期、同时间 Timer 先于 Bar、Cluster 失败隔离、多 Runtime 隔离、状态 DTO 和 100 次
确定性重放。测试必须确认停止/失败 Cluster 不再接收 Bar，Timer 与 Subscription 自动释放。

## 11. Order 测试

[Order 功能测试](../crates/order/tests/lifecycle.rs)按现行 Rust 接口组织。订单语义的覆盖要求包括 Request 校验、受控状态机、全部终态、部分成交均价、Overfill、request/trade/external
sequence 幂等、迟到 Accepted/Fill、Manager 索引、open order、Runtime 隔离、Cluster Scope、Context 禁止
能力、Placeholder、事件变更后发布、序列化和 100 次确定性重放。测试不得通过 EventBus handler 驱动
状态，不得由 Placeholder 生成 Accepted、Cancelled 或 Fill。

## 12. Position 测试

[Position 功能测试](../crates/position/tests/lifecycle.rs)按现行 Rust 接口组织。仓位语义的覆盖要求包括 NETTING Long-only 开增减平、每轮新 PositionId、Average Cost、Linear PnL、账户/Cluster 独立
成本、T+1 Bucket、Restriction、Reservation 全阶段和券商冻结去重、Unallocated、不变量、Broker Difference/Severity/
阻断、不可变 Snapshot、序列化、重复与迟到 Trade、Runtime 隔离、Event 顺序及 100 次确定性重放。券商对账测试必须
断言本地总量没有被静默覆盖。
## Account / Virtual Broker 门禁

除组件单测外，统一环境必须覆盖账户初始化、完整买入、部分成交、Broker 确认撤单、T+1、多 Cluster 共享账户、Broker/Local
冲突以及重复/乱序回报。正常成交不得手工构造 Fill。完整 projection 包含 Local Account 与 Broker Account/Order Snapshot，
同一输入至少重放 100 次并比较全部结果。

## Execution Processor 门禁

必须覆盖 Runtime/Gateway/Account Scope、显式分派、Accepted/Rejected/Cancelled、部分/完全成交、部分成交后撤单、四类
Reservation、重复 Update、重复 Trade、迟到 Accepted、乱序 Trade、中途失败、字段级 Reconciliation、固定 Mutation Step、
Audit/Snapshot 序列化、Runtime 隔离和 100 次完整重放。中途失败断言不得出现 Order/Position/Ledger/Account 完整成功事实。
所有正常成交必须由 Virtual Broker 产生并通过 Queue；Fault/Test Adapter 也只能注入标准 Broker Update。

PR4.4.2 Long Close 验收还必须覆盖共享 Exact Cost Reducer、非整数/高精度 Decimal、`1000 → 700 → 300 → 0`、
`1000 → 750 → 500 → 250 → 0`、不同 Fill Price/Fee、正负零 realized PnL、订单累计费用、`PENDING_CANCEL` 下成交、
Partial Fill 后 Cancel/Reject/Expire、Fill/Terminal duplicate 与 conflict、Overfill/Reservation 不足，以及最终累计成本严格
归零。正式 OnlyEngine + Virtual Broker 必须分别覆盖 ONE_PER_BAR 跨 Bar和 ALL_DUE 同 Bar Close Fill Plan；Recovery 必须
覆盖 execute-before-publish、Commit 前后、mid-Projection、Outbox、Fill 1/2 checkpoint 与 A→B→C，并与无故障业务投影、
Broker checkpoint 和 result fingerprint 比较。Terminal Fact 不得进入 Trade Result。

## Market Data Source 门禁

必须覆盖 Source Capability、Envelope 序列化、UTC 半开范围、InMemory/CSV/Parquet、下推过滤、Queue 背压、Processor Scope、
重复/乱序、Session-aware Gap、Lookahead、稳定多流归并、Clock 唯一推进、Snapshot Quality、Runtime 隔离、完整交易闭环和至少
100 次 Replay。正常历史场景不得直接调用 Pipeline，实时场景不得绕过 MarketData Queue。
