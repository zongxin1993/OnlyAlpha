# OnlyAlpha 工作区结构

本仓库面向后端研发。当前 Rust 组件由根目录的 [Cargo workspace](../Cargo.toml) 组织，旧前端工程及 `packages/` 目录已移除。

| 目录 | 职责 |
|---|---|
| [`src/`](../src/) | Rust Backend 根包 `onlyalpha`，包含 [CLI](../src/cli/)、[业务准入](../src/admission/)、[存储接线](../src/storage/)与 [Worker](../src/worker/)。 |
| [crates](../crates/) | Rust 基础库。`runtime` 装配研究、回测、模拟和实盘任务，`broker-virtual` 提供模拟场所，其他库各自负责所属交易语义。 |
| [plugs](../plugs/) | 市场规则、券商和数据源插件。 |
| [contracts](../contracts/) | 对外 JSON Schema 和版本化插件 WIT。 |
| [`tests/`](../tests/) | 按 api、mcp、issue、release 组织功能测试，support 存放共享辅助与 Cargo 挂载。 |
| `tests-data/` | Backend 专用测试夹具的规划位置，随需要的用例创建。 |
| [test-data](../test-data/) | 多个组件使用的参考数据。各库专用测试与基准位于库内。 |
| [examples](../examples/) | [因子集](../examples/factor/)、[指标与统计因子](../examples/tb-lib/)、[策略作者示例](../examples/strategy/)及回测示例。 |
| [database](../database/) | PostgreSQL 和 ClickHouse 的 SQL 迁移文件。 |
| [deploy](../deploy/) | PostgreSQL、ClickHouse 的开发环境配置。 |
| [scripts](../scripts/) | 仓库工程工具。每轮分别运行 [unit_tests.py](../scripts/unit_tests.py)、[api_tests.py](../scripts/api_tests.py)、[mcp_tests.py](../scripts/mcp_tests.py)。按需选择 [issue_tests.py](../scripts/issue_tests.py) 和 [release_tests.py](../scripts/release_tests.py)。 |

根包负责业务准入、权限、持久化接线和生命周期。Rust 库经公开端口装配，仓内依赖仅指向其他基础库。Rust 基础库统一版本，独立交付的插件按各自元数据发行。详见[仓库与产品架构](repository-product-architecture.md)和[发行规则](release-versioning.md)。

## 规划中的 Web 工程

Web 获准后在仓库根的 `web/` 开发，使用独立的源码、依赖、锁文件和构建命令。根 `src/` 始终归 Rust Backend，根目录不设 JavaScript 工作区。当前没有前端目录或可运行的 Web 命令。目标结构和协作方式见[工作台设计](architecture/web-workbench.md#仓库与工程组织)。

## 如何查阅已退役的资料

历史决策、审计和带摘要的计划保留原引用。遇到已经移除的目标，可用 `git show <提交>:<仓库内路径>` 核对原文。不要据此恢复旧接口、配置或测试入口。

| 原引用 | 可核对的历史版本 |
| --- | --- |
| ADR 0064 引用的 A 股 P4.3 验证报告 | `c9311f09:docs/reports/p4_3_cn_a_share_production_durable_product_conformance.md` |
| ADR 0139 和原迁移计划引用的谓词职责与策略决策章节 | `54f71d7c:docs/rust-kernel-development.md` 和 `54f71d7c:docs/strategy.md` |
| Backend 阶段计划和现货审计中的旧测试路径 | 见[早期验证记录的路径](testing.md#早期验证记录的路径) |
