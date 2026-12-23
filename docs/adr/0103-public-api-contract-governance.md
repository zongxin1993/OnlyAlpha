# ADR 0103: Public API Contract Governance

- Status: Accepted
- Date: 2026-08-26
- 适用边界见 [ADR 0130](0130-development-stage-compatibility-and-contract-evolution-policy.md)、[ADR 0157](0157-rust-backend-root-layout.md) 与[产品传输契约](../architecture/product-transport-contracts.md)。

## 契约来源与审查

1. 正式 HTTP 接入时，Rust 路由和公开 DTO 是接口定义来源，Utoipa 从实际 Axum 接线导出 OpenAPI。
2. 一份可重复导出的规范 OpenAPI 文件供客户端生成和兼容性检查。禁止另行手写一套接口定义。
3. Canonical bytes are UTF-8 JSON with sorted object keys, two-space indentation, unescaped Unicode, LF line endings and exactly one
   trailing newline. Arrays are not reordered.
4. The exact contract revision is lowercase `SHA256(canonical OpenAPI bytes)`. It is computed externally and is not embedded in the
   document.
5. 兼容性比较使用不可变 Git 修订中的已接受契约原件。不得用当前工具重新生成基线，也不能在同一变更里改写基线来掩盖差异。
6. 按契约族和发布状态判断兼容性。已承诺兼容时，旧客户端的有效请求必须仍被接受，并且能读取新服务的响应。开发阶段按 ADR 0130 和工程指南同步切换全部有效调用方。
7. 变更须检查结构、项目约束和生成结果。`operationId` 变化会破坏生成客户端。严格枚举客户端无法读取新增响应枚举值，请求端允许更多枚举值则不影响既有合法请求。
8. 前端从同一份 OpenAPI 生成客户端和运行时校验，生成器与依赖按锁文件固定。实际交付前验证规范化输出、不可变基线差异及生成结果是否同步。
9. API major, contract fingerprint, `operationId`, HTTP route/method, request identity and Git baseline metadata never enter Dataset,
    Calculation, Candidate, Strategy, Research Result, Artifact or Trading semantic identity.

## 验证边界

同一组路由、DTO、工具链和依赖应生成相同字节和摘要。契约指纹在文档外计算。未提供可验证的来源、基线、变更分类和调用方证据时，不得宣称兼容性已通过。
