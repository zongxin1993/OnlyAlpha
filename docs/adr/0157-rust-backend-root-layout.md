# ADR 0157：Rust Backend 根目录与一期验证边界

- 状态：Accepted
- 日期：2026-12-09
- 决策人：仓库负责人
- Constitution Impact: NO
- 所属架构文档：[仓库与产品架构](../repository-product-architecture.md)

## 目录与依赖

根 `Cargo.toml` 同时声明 Cargo workspace 与 Backend 根包 `onlyalpha`，可执行目标名为 `OnlyAlpha`。Backend 源码放根 `src/`，按职责组织，进程命令归 `cli`，持久化接线归 `storage`。Backend 负责权限、应用用例、正式接口、持久化接线与生命周期，通过 `OnlyAlphaRuntime` 装配研究和回测。量化计算和交易执行语义由 `crates/` 负责，市场差异按插件边界接入。Backend 和插件依赖 `crates/` 的公开接口，`crates/` 的仓内依赖仅指向基础库。现有基础语义或证明不足以支持任务时，停止受影响实现，记录缺口并提交所属模块方案审批。

正式 HTTP API 采用 Axum，Utoipa 从实际路由导出 OpenAPI 供 UI 使用。MCP 使用官方 rmcp 的协议及类型化 Transport，显式登记 Agent 获准的研究工具，并与 HTTP 复用同一应用层准入、授权和业务操作。宿主管理原始 JSON 边界，正式 JSON 读写使用 `onlyalpha-json`。

## 一期范围与验证

一期范围为同一完整 UTC 日的 Binance BTCUSDT 现货及 USD-M 线性永续从因子研究到回测。独立前端、SIM、LIVE 和自动寻优另行授权。服务、契约和业务闭环的完成状态以实际验证证据为准。

Backend 功能测试放在根 `tests/`，按入口职责划分子目录，正式对外 HTTP/OpenAPI 与 MCP 分别由 `scripts/api_tests.py` 和 `scripts/mcp_tests.py` 验证。已知问题、断线恢复、接管及必要对照由 `scripts/issue_tests.py` 按需执行，升级与兼容性由 `scripts/release_tests.py` 显式选择。Backend 专用夹具放在 `tests-data/`，共享参考数据复用 `test-data/`。在目标平台上执行验收构建和测试，数据库场景复用现有 Mac Docker 数据库服务的隔离测试库。`crates/` 库单元测试由 `scripts/unit_tests.py` 运行。验证约束见 [工程指南](../../AGENTS.md#4-测试与验收)。

一期部署与验收按 [ADR 0159](0159-linux-container-deployment-and-verification.md) 执行。Mac 仅作无凭据快速反馈与外层监督。开发 Compose 只提供 PostgreSQL 和 ClickHouse。构建使用冻结只读源码、固定 Linux 工具和原锁文件。新工作须满足 [ADR 0117](0117-immutable-distribution-runtime-generation-and-new-work-activation.md#本机构建与实际加载证明) 的静态 ELF、批准基线、原安装和实际加载证明。

本机按操作准备权限。[局部无凭据检查](../testing.md#本机无凭据预检)按 [Backend 3.3 §24.10](../superpowers/plans/2026-12-12-backend-stage-3-3-worker-linux.md#2410-日常开发与正式验收分开) 直接使用当前工作树，核对源码和实际目标，隔离输入。不要求双锁、资源监督、数据库、签发或部署准备。独立数据库预检只要求本次受控角色链、测试目标、两库和授权夹具。受限预检父子及观察方仍须逐进程核对。构建、发现离线进行，权限证明缺失时在投递登录前拒绝。预检结果不授予其他用途的权限。

3.3 在同一 linux/arm64 平台验证实际 Worker、同一正式二进制启动的计算子进程和两份原生映像。Worker 实库接管由 [issue 入口](../../scripts/issue_tests.py)按需执行，未选择时不影响 3.3 验收，不计为通过。保持只读源码和工件、原服务和签发凭据隔离。接管队列单独使用已授权的配对测试空间，不能复用受理回归留下的队列。不要求交叉编译或异平台复验，单个平台的通过仅证明该平台。见 [ADR 0158](0158-worker-heartbeat-and-control-session.md)。

## 决策关系

更新 [ADR 0141](0141-rust-product-backend-and-isolated-python-calculations.md) 的根目录分配、[ADR 0150](0150-product-layout-and-programmable-quant-assets.md) 的产品宿主目录，以及 [ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 的 Backend 路径。旧 Python Backend、旧 SDK 和 [Gateway v1](0153-retire-gateway-v1.md) 的退役决定继续有效。人和 Agent 继续通过获准的正式入口操作，交易内核与统一 Runtime 的职责归属沿用 ADR 0152。
