# OnlyAlpha

OnlyAlpha 是个人量化交易系统。本仓库当前面向后端研发，根 Cargo workspace 组织 Rust Backend、基础库及插件。仓库同时维护正式契约、示例和开发数据库配置。

[工程基本准则](docs/repository-product-architecture.md#工程基本准则)规定 Docker 只提供运行环境。后端以 Rust 编译的 `OnlyAlpha` 可执行文件发行，独立插件以 `.wasm` 二进制发行。资源监控由工程内部负责，监控和系统接口必须跨平台。

开发期只保留当前接口与认证方式。替换时同步更新调用方、样例、测试和文档，移除旧入口及兼容路径。现货执行所需的声明、工件与原工作绑定见 [ADR 0117](docs/adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md)。

Rust Backend 一期使用根 `src/`，可执行目标为 `OnlyAlpha`。当前有 [CLI](docs/cli.md) 和执行 Worker。按 [ADR 0157](docs/adr/0157-rust-backend-root-layout.md) 接入面向 UI 的版本化 HTTP/OpenAPI 及供 Agent 研究使用的 MCP。实际入口见[产品传输契约](docs/architecture/product-transport-contracts.md)。

[Web 工作台设计](docs/architecture/web-workbench.md)面向未来同仓库的独立 `web/` 工程。首版优先通过 HTTP 完成因子研究、回测和历史复盘，按需接入连续行情。当前尚未启用 Web 开发和整体验证。日常 Rust 构建无需 Node.js。

在仓库根目录运行[日常测试](docs/testing.md#日常开发)。首次使用或依赖更新后先用 `cargo fetch --locked` 准备锁定依赖。

```bash
python3 scripts/unit_tests.py
python3 scripts/plug_tests.py
python3 scripts/backend_tests.py
python3 scripts/issue_tests.py --area offline
```

四条命令分别验证 Rust 库（含文档测试）、插件主包、Backend 根包和离线回归。每轮另行调用 `python3 scripts/api_tests.py` 和 `python3 scripts/mcp_tests.py`。目前两者各自报告未就绪，执行 0 项并退出 3。实际工件和专项条件见[插件验证](docs/plugin_testing.md)与[Backend 常规测试](docs/testing.md#backend-常规测试)。故障、恢复和发版验证分别通过 `python3 scripts/issue_tests.py --list`、`python3 scripts/release_tests.py --list` 查看范围。

局部调试可用 `python3 scripts/unit_tests.py --package onlyalpha-account` 运行一个库，加 `--lib` 只跑单测，加 `--test valuation` 只跑估值功能测试。Worker 控制组可用 `python3 scripts/issue_tests.py --area worker-local --group control` 做无凭据快测。两者均可离线使用已有依赖，无需启动数据库或容器。更多选择见[日常开发](docs/testing.md#日常开发)。

一期 Worker 在 [Linux ARM64](docs/adr/0159-linux-container-deployment-and-verification.md) 直接运行 `OnlyAlpha` 和 WASM 插件。Mac 可用现有 Docker 提供 Linux 环境。开发 Compose 仅提供数据库。实际可用范围见[部署](docs/deployment.md)和[测试规范](docs/testing.md)。

- [工作区结构](docs/workspace_structure.md)
- [仓库与产品架构](docs/repository-product-architecture.md)
- [开发与验证](AGENTS.md)
- [BTCUSDT 回测示例](examples/backtest/README.md)

