# ADR 0141：Rust 产品后端与计算隔离

- Status: Accepted
- Date: 2026-10-21
- Decision maker: repository owner, explicitly requesting all Web backend calls and backend business implementations move to Rust, and explicitly retaining isolated Python Factor/Indicator execution.
- Related: PROJECT_CONSTITUTION.md; ADRs 0104, 0117, 0124, 0130, 0135, 0139, 0140.

## 生效决定

Rust 后端负责正式接口、产品命令与查询、权限、作业调度、持久化、运行代际和恢复。每项正式事实只有一个写入归属。命令身份、原始回执、来源授权、不可变输入和结果未知时的对账路径须贯穿各层。声明接口、转发请求或在浏览器中计算均不足以证明后端能力已实现。

## 适用边界

- 根据 [ADR 0157](0157-rust-backend-root-layout.md)，产品宿主位于根 `src/`。可复用 Rust 库按 [ADR 0142](0142-library-product-boundaries-and-independent-releases.md) 管理，市场与外部服务差异由插件负责。
- 量化计算与交易状态转换归 [统一 Runtime](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)。作者回调及计算执行器不能取得产品数据库、命令执行、代际选择、晋级或交易状态的控制权。插件能力按 [ADR 0155](0155-unified-json-schema-and-wasm-plugin-host.md) 显式授予。
- Agent 按 [ADR 0150](0150-product-layout-and-programmable-quant-assets.md) 使用正式 API。实盘启用、策略变更和重大实盘风险授权由人明确操作。各产品流程按实际入口验证权限、确定性、持久化与恢复。
