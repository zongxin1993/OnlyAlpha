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

Backend 功能测试放在根 `test/`，按被测功能划分子目录，入口为 `scripts/func_test.py`。Backend 专用夹具放在 `tests-data/`，共享参考数据复用 `test-data/`。在 Mac 宿主运行已批准的构建和测试，数据库场景复用现有 Mac Docker 数据库服务的隔离测试库。库单元测试继续由 `scripts/unit_tests.py` 运行。验证约束见 [工程指南](../../AGENTS.md#4-测试与验收)。

ADR 0117 的 3.2 正式 Research 工件验证使用同一 Mac 的 Docker Desktop 运行一次性 Linux arm64 构建与验收。用冻结只读源码、原 Cargo 锁文件、固定工具链与镜像摘要构建正式 `OnlyAlpha` ELF。Linux 进程核对原运行映像与工作绑定，连接既有 `onlyalpha-dev` 内部网络中的配对隔离数据库。Mac 原生回归继续核对宿主能力。此例外限 ADR 0117 工件与受理验证。 [ADR 0117](0117-immutable-distribution-runtime-generation-and-new-work-activation.md#native-rust-research-input-admission)

## 决策关系

更新 [ADR 0141](0141-rust-product-backend-and-isolated-python-calculations.md) 的根目录分配、[ADR 0150](0150-product-layout-and-programmable-quant-assets.md) 的产品宿主目录，以及 [ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 的 Backend 路径。旧 Python Backend、旧 SDK 和 [Gateway v1](0153-retire-gateway-v1.md) 的退役决定继续有效。人和 Agent 继续通过获准的正式入口操作，交易内核与统一 Runtime 的职责归属沿用 ADR 0152。
