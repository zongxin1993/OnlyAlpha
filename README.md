# OnlyAlpha

OnlyAlpha 是个人量化交易系统。本仓库当前面向后端研发，根 Cargo workspace 组织 Rust Backend、基础库及插件。仓库同时维护正式契约、示例和开发数据库配置。

[工程基本准则](docs/repository-product-architecture.md#工程基本准则)规定 Docker 只提供运行环境。后端以 Rust 编译的 `OnlyAlpha` 可执行文件发行，独立插件以 `.wasm` 二进制发行。资源监控由工程内部负责，监控和系统接口必须跨平台。

开发期只保留当前接口与认证方式。替换时同步更新调用方、样例、测试和文档，移除旧入口及兼容路径。现货执行所需的声明、工件与原工作绑定见 [ADR 0117](docs/adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md)。

Rust Backend 一期使用根 `src/`，可执行目标为 `OnlyAlpha`。当前提供 [CLI、回环 HTTP v1、OpenAPI、按凭据启用的 MCP](docs/cli.md) 和执行 Worker。实际入口见[产品传输契约](docs/architecture/product-transport-contracts.md)。

[Web 工作台设计](docs/architecture/web-workbench.md)面向未来同仓库的独立 `web/` 工程。首版优先通过 HTTP 完成因子研究、回测和历史复盘，按需接入连续行情。当前尚未启用 Web 开发和整体验证。日常 Rust 构建无需 Node.js。

当前以实现主要功能为先。在仓库根目录按[改动范围](docs/testing.md#日常开发)选择验证。首次使用或依赖更新后先用 `cargo fetch --locked` 准备锁定依赖。运行 `python3 scripts/unit_tests.py` 验证全部 Rust 基础库和 Backend 的单元测试，运行 `python3 scripts/func_tests.py` 验证库集成测试、文档测试和 Backend 常规功能测试。按包或目标验证时可参考以下示例。

```bash
python3 scripts/unit_tests.py --package onlyalpha-account
python3 scripts/func_tests.py --package onlyalpha-account --test valuation
python3 scripts/plug_tests.py --package onlyalpha-market-crypto
python3 scripts/func_tests.py --package onlyalpha --test cli
```

本地验证受影响的行为和调用方。主线代码推送由 [CI](.github/workflows/quality.yml) 异步执行[常规离线回归](docs/testing.md#集成与阶段验收)。HTTP/OpenAPI 经 `python3 scripts/api_tests.py` 验证。MCP 经 `python3 scripts/mcp_tests.py` 验证。插件工件和 Backend 的范围见[插件验证](docs/plugin_testing.md)与[Backend 常规测试](docs/testing.md#backend-常规测试)。开发和章节回归默认排除 issue 和 release 专项。Linux A/B 双映像验证归入 release。仅在明确指定专项后执行，故障回归和发版验证分别通过 `python3 scripts/issue_tests.py --list`、`python3 scripts/release_tests.py --list` 查看。

开发和验收按[实际环境能力](docs/adr/0159-linux-container-deployment-and-verification.md)选择目标，分别记录操作系统、CPU 架构和已验证的功能。实库测试复用本机现有的 PostgreSQL 和 ClickHouse 隔离空间。[数据库配置模板](.env.example)列出通用设置。业务进程可直接读取环境变量，或用 `ONLYALPHA_ENV_FILE` 指定私有 `.env`。环境变量优先。测试只连接独立测试库，详见[隔离库配置](docs/testing.md#本机隔离库配置和发布观察)。Worker 的工件核验与进程管理另有平台适配要求，详见[部署说明](docs/deployment.md)和[测试规范](docs/testing.md)。

- [工作区结构](docs/workspace_structure.md)
- [仓库与产品架构](docs/repository-product-architecture.md)
- [开发与验证](AGENTS.md)
- [正式回测客户端](docs/cli.md#回测客户端)与[Binance 归档回放和现货基准](plugs/onlyalpha-data-source-binance/tests/archive_replay.md)

