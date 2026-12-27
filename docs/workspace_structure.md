# OnlyAlpha 工作区结构

本仓库面向后端研发。根目录的 [Cargo workspace](../Cargo.toml) 组织 Rust 组件。

| 目录 | 职责 |
|---|---|
| [`src/`](../src/) | Rust Backend 根包 `onlyalpha`，包含 [CLI](../src/cli/)、[业务准入](../src/admission/)、[存储接线](../src/storage/)与 [Worker](../src/worker/)。 |
| [crates](../crates/) | Rust 基础库。每个库的源码单测由 `unit_tests.py` 运行，`tests/` 下的集成测试和文档测试由 `func_tests.py` 运行，详见[库测试](testing.md#库测试)。[Runtime](../crates/runtime/README.md) 装配研究和交易任务，[模拟券商](../crates/broker-virtual/README.md)提供模拟场所，[回测分析](../crates/backtest-analysis/README.md)读取已核验的结果。[WASM 客体绑定](../crates/wasm-guest/README.md)供插件实现正式 WIT 接口。 |
| [plugs](../plugs/) | 市场规则、券商和数据源插件。各主包的源码单测和常规功能测试由[插件测试入口](plugin_testing.md)统一运行。[Binance 归档回放与现货基准](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md)独立执行。协议与输入边界见 [Binance 现货券商](../plugs/onlyalpha-broker-binance/README.md)、[Binance 数据源](../plugs/onlyalpha-data-source-binance/README.md)和[本地冻结行情](../plugs/onlyalpha-data-source-local/README.md)。 |
| [contracts](../contracts/) | 对外 JSON Schema 和版本化插件 WIT。 |
| [`tests/`](../tests/) | [Backend 入口](testing.md#backend-常规测试)统一运行根包源码单测和常规功能测试。api、mcp、issue、release 按职责存放功能用例，support 存放共享辅助与 Cargo 挂载。 |
| `tests-data/` | Backend 专用测试夹具的规划位置，随需要的用例创建。 |
| [test-data](../test-data/README.md) | 多个组件使用的参考数据。各库专用测试与基准位于库内。 |
| [examples](../examples/) | [因子集](../examples/factor/)、[指标与统计因子](../examples/tb-lib/)和[策略作者示例](../examples/strategy/)。 |
| [database](../database/) | PostgreSQL 和 ClickHouse 的 SQL 迁移文件。 |
| [deploy](../deploy/) | PostgreSQL、ClickHouse 的开发环境配置。 |
| [scripts](../scripts/) | [日常测试](testing.md#日常开发)包括 [unit_tests.py](../scripts/unit_tests.py)、[func_tests.py](../scripts/func_tests.py)、[plug_tests.py](../scripts/plug_tests.py)、[issue_tests.py](../scripts/issue_tests.py) 的离线回归，以及 [api_tests.py](../scripts/api_tests.py)、[mcp_tests.py](../scripts/mcp_tests.py)。其他 issue 专项和 [release_tests.py](../scripts/release_tests.py) 按需运行。 |

根包负责业务准入、权限、持久化接线和生命周期。Rust 库经公开端口装配，仓内依赖仅指向其他基础库。Rust 基础库统一版本，独立交付的插件按各自元数据发行。详见[仓库与产品架构](repository-product-architecture.md)和[发行规则](release-versioning.md)。

## 规划中的 Web 工程

Web 获准后在仓库根的 `web/` 开发，使用独立的源码、依赖、锁文件和构建命令。根 `src/` 始终归 Rust Backend，根目录不设 JavaScript 工作区。当前没有前端目录或可运行的 Web 命令。目标结构和协作方式见[工作台设计](architecture/web-workbench.md#仓库与工程组织)。
