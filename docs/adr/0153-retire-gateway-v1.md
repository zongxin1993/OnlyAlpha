# ADR 0153：清退 Gateway v1 协议

- 状态：Accepted
- 日期：2026-11-29
- 决策人：仓库负责人
- 关联模块：[仓库与产品架构](../repository-product-architecture.md)、[插件能力](../plugin-capabilities.md)

## 背景

原 Backend、算法子进程和 P9.K.7 测试网关已退役。当前工作树没有 Gateway v1 协议的生产调用方，计算桥的私有算法客户端只剩本库测试调用。

## 决策

从当前开发树移除 `contracts/gateway/v1`、计算桥、Rust 消息绑定、`gateway-codegen` 和旧私有计算客户端。此决定替代 [ADR 0149](0149-flat-rust-library-layout.md) 中 Gateway 绑定及生成工具的归属条款，以及 [ADR 0101](0101-verification-authority-convergence.md) 中 `gateway-protocol` 专用门禁的要求。该门禁的检查入口已随旧实现退役，其历史检查结果按当时的策略和提交解读。

[ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 仍要求 L4 券商和数据源插件使用版本化 IPC／gRPC 契约。实现新的进程边界时，由使用该边界的组件制定并验证协议。限权、UNKNOWN 状态和对账仍遵循各自的现行契约。

本段的后续承载安排由 [ADR 0155](0155-unified-json-schema-and-wasm-plugin-host.md) 替代为受限 I/O WASM；Gateway v1 清退决定不变，不恢复该历史协议。

## 备选方案

曾考虑迁移 v1 绑定至独立库。当前券商、行情插件及 Runtime 通过各自的公开接口装配，仓内没有使用该投影的生产接线。

## 结果

已发行的 `v0.11.1` 标签继续提供该版本的 Gateway v1 协议源及历史语义。本次清退适用于当前开发树，不新发 Gateway 版本。

## 验证

核对工作区依赖和活动文档，确认当前代码中没有 v1 调用方或生成入口。核对旧协议专用门禁与其余门禁的声明，并按仓库要求在主机运行 Rust 库单测，进行独立审查。
