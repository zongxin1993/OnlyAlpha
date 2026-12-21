# OnlyAlpha 工作区结构

本仓库面向后端研发。当前 Rust 组件由根目录的 [Cargo workspace](../Cargo.toml) 组织，旧前端工程及 `packages/` 目录已移除。

| 目录 | 职责 |
|---|---|
| [`src/`](../src/) | 一期 Rust Backend 源码，根包 `onlyalpha` 当前提供 `OnlyAlpha` CLI。 |
| [crates](../crates/) | Rust 基础库。`runtime` 装配研究、回测、模拟和实盘任务，`broker-virtual` 提供模拟场所，其他库各自负责所属交易语义。 |
| [plugs](../plugs/) | 市场规则、券商和数据源插件。 |
| [contracts](../contracts/) | 对外 JSON Schema 和版本化插件 WIT。 |
| [`test/`](../test/) | 按功能划分的一期 Backend 功能测试。当前已有 [`test/cli/`](../test/cli/)，`test/storage/` 随持久化接入。 |
| `tests-data/` | Backend 专用测试夹具的规划位置，随需要的用例创建。 |
| [test-data](../test-data/) | 多个组件使用的参考数据。各库专用测试与基准位于库内。 |
| [examples](../examples/) | 因子、策略与回测示例。 |
| [database](../database/) | PostgreSQL 和 ClickHouse 的 SQL 迁移文件。 |
| [deploy](../deploy/) | PostgreSQL、ClickHouse 的开发环境配置。 |
| [scripts](../scripts/) | 仓库工程工具。每轮分别运行 [unit_tests.py](../scripts/unit_tests.py)、[api_tests.py](../scripts/api_tests.py)、[mcp_tests.py](../scripts/mcp_tests.py)。按需选择 [issue_tests.py](../scripts/issue_tests.py) 和 [release_tests.py](../scripts/release_tests.py)。 |

原产品宿主已退役。重建后的产品宿主将负责权限、准入、数据库访问和生命周期。Rust 库通过公开端口接收装配，仓内依赖仅指向其他基础库。Rust 基础库统一版本，独立交付的插件按各自的元数据发行。详见[仓库与产品架构](repository-product-architecture.md)和[发行规则](release-versioning.md)。
