# ADR 0160　新 Web 工程与历史产品设计的适用范围

- 状态为 Proposed，待负责人审定替代关系
- 日期为 2026-12-23
- Constitution Impact: NO

## 背景

原前端及其服务已退役。[ADR 0150](0150-product-layout-and-programmable-quant-assets.md) 保留了旧产品包布局，[ADR 0157](0157-rust-backend-root-layout.md) 已将 Backend 定位到仓库根。研究、图表和手工回测的历史决策中仍有原框架和组件示例，容易被误用为恢复旧工程的依据。

## 提议记录的边界

沿用[工作台设计](../architecture/web-workbench.md)中确定的同仓库独立 `web/`、Vue 3、Vite、Nuxt UI 和 Node.js LTS 与 pnpm 工具链。旧 `packages/frontend`、React 与 Ant Design 示例只说明历史实现。已退役的 HTTP v2 和 Gateway v1 不作为兼容入口。

沿用 [ADR 0092](0092-web-scientific-workstation-and-browser-authority-boundary.md) 的浏览器职责、[ADR 0094](0094-web-visualization-renderer-boundaries.md) 的渲染分工、[ADR 0135](0135-chart-centric-product-driven-vertical-slice-development.md) 的图表工作流和 [ADR 0148](0148-manual-strategy-admission-for-experimental-backtest.md) 的手工回测准入。研究和回测首版通过 HTTP 完成，连续更新按需接入 WebSocket。以[产品传输契约](../architecture/product-transport-contracts.md)区分协议职责与可用入口。

## 影响

共用仓库便于在一次变更中核对接口、生成物和消费页面。独立构建要求分别维护工具链、锁文件和工件身份，并验证实际发布组合。历史页面仍可用于理解交互，不能作为新客户端的路由或契约输入。

本提案只记录上述适用关系，不改变既有业务规则、验收要求或授权范围。Web 实施、SIM 和 LIVE 仍需另行授权。
