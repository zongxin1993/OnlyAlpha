# ADR 0142: Library/product boundaries and independent releases

- Status: Accepted
- Date: 2026-10-26
- Decision maker: repository owner, through explicit GrillMe decisions and authorization to persist the design and migration plan.
- Related: PROJECT_CONSTITUTION.md; ADRs 0107, 0115–0117, 0129, 0130, 0139–0141.
- Owning architecture: [Repository and product boundaries](../repository-product-architecture.md).

## 工程与职责

同仓库维护根 Cargo workspace。按 [ADR 0149](0149-flat-rust-library-layout.md) 组织 `crates/` 下的可复用 Rust 库。根 `src/` 承载 [Rust Backend](0157-rust-backend-root-layout.md)，插件和公开契约分别归 `plugs/` 与 `contracts/`。规划中的[工作台](../architecture/web-workbench.md)在根 `web/` 独立构建和交付。

## 发行与依赖

The Rust library set has one SemVer release line. Backend and frontend each have their own SemVer line and named immutable
tags (`libs-vX.Y.Z`, `backend-vX.Y.Z`, `frontend-vX.Y.Z`). Plugins have their own distribution versions and unambiguous named
tags; private asset/Provider semantic identities retain their owning contracts. Only selected changed release units advance;
an unrelated change or documentation-only change does not force all product/library versions to advance. Version starting
numbers are not assigned by this decision. Keep one metadata authority per release unit, not a second version ledger.

Backend 按进程生命周期、资源、故障隔离和权限需要装配运行角色。运行角色共用产品模块和一个 Rust 可执行目标。Agent 通过正式 API 工作。量化执行归 [OnlyAlphaRuntime](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)，插件按 [ADR 0155](0155-unified-json-schema-and-wasm-plugin-host.md) 绑定精确工件、能力和代际，禁止原生动态库热卸载。

Development uses local workspace paths. Formal releases verify that every selected library/plugin source closure equals its
immutable released source content, and bind locks, toolchain, target, features and build inputs. Path plus a version assertion
or Cargo.lock alone does not prove source identity. Start with immutable source artifacts and hashes, without a private Cargo
registry. Frontend/backend may have different versions only within explicitly verified API-compatible combinations; default
delivery uses a tested pair. No old-development-version shim or general rolling-upgrade promise is introduced.

发行条件、版本元数据与兼容性验证见[发行规则](../release-versioning.md)。
