# Backend 第四阶段实施计划

落实[一期计划](2026-12-09-backend-phase-one.md#第-4-步正式-httpmcp-与-cli)、[进程架构](../../repository-product-architecture.md#processes-and-lifecycle)、[调度决定](../../adr/0158-worker-heartbeat-and-control-session.md)和[传输契约](../../architecture/product-transport-contracts.md)。使用现有 Rust、Tokio、PostgreSQL、ClickHouse 和受控计算进程。宪章影响为 NO。每项先复现缺失行为，验证通过后独立审查。按项目指南维护源码与测试，验收记录随任务留存。

## 4.1 常驻宿主与统一应用用例

- [ ] 在根包 CLI 验证 `OnlyAlpha serve` 的参数、配置与退出。由受信宿主传入已认证的主体和允许的操作。复用原控制管道及应用层，限定研究和已获准的现货操作，拒绝主体冒用、原件签发和部署管理。此时没有网络监听，不能把本地部署入口当作产品 API。
- [ ] 在 `src/worker/control.rs` 复用单写会话、双槽调度、子进程监督和作业预算。启动预检、校验 Generation 和实际映像，取得单写权后才就绪。空队列保持等待，原队列和新受理均可唤醒，排空时停收、停领并保护已接管工作。普通请求只有一个等待位置，收尾和续租保留原时隙。区分未开始的繁忙、在途未知和已确认的回执。失权停止写入，重新启动查原身份，不补发。
- [ ] 在 `src/admission/research.rs` 分开受权读取、行情核验与装配、短事务内锁后复核。准备和受理均核验原授权、来源修订、冻结内容、执行代际和命令身份。先登记必要的跨归属操作，不提前发布。慢读取不得阻塞调度。内存按实际生命周期预留，超限不裁剪。
- [ ] 在应用层提供原命令、原准备、轻量 Run 快照与精确发布查询。按获权主体、命令种类和原 ID 查证。快照包含 Run 修订和当前尝试，接管时不能沿用原尝试进度。发布按种类、Run、发布指纹和指定成员核实。状态查询不装载报告，读取错误不能改写终态。报告与准备有界，禁止新建任务状态表。
- [ ] 先运行 `python3 scripts/func_tests.py --package onlyalpha --test cli` 及受影响用例，再运行下列验收。实际进程和实库覆盖空闲再工作、重复命令、越权、双槽调度与取消、关停后重启查回、正式结果完整性和不可用路径。通过同步点验证，不凭等待时长猜测完成。特别检查准备期间撤权、失锁、同修订新尝试、错误发布和调用方放弃等待。

### 4.1 验收入口

在同一受验源码和有效隔离配置上执行。全新配对先以 `python3 scripts/release_tests.py --check admission-upgrade --linux` 首次启用受理空间。接管的两轮均含[常驻进程验收](../../../tests/issue/test_serve_research.rs)。离线回归按既有职责运行。实库通过原配对及实际加载证明验证，环境缺证单列，禁止拿离线结果替代。

```text
git diff --check HEAD
cargo metadata --locked --no-deps --format-version 1
cargo build --locked -p onlyalpha --bin OnlyAlpha
python3 scripts/unit_tests.py
python3 scripts/func_tests.py
python3 scripts/unit_tests.py --completion-diagnostic
python3 scripts/plug_tests.py
python3 scripts/issue_tests.py --area offline
python3 scripts/issue_tests.py --preflight
python3 scripts/issue_tests.py --area storage-publication
python3 scripts/issue_tests.py --area storage-admission --linux
python3 scripts/issue_tests.py --area storage-takeover --linux
```

最后两项按[配对验证入口](../../testing.md#配对隔离与完整验证)选择对应的已实现适配。正式进程由产品二进制承载。HTTP 与 MCP 在 4.1 仍各自报告未就绪、零项、退出 3，不能计作接口通过。按[专项审查要求](../../../AGENTS.md#43-高风险验证和独立审查)独立核对权限、持久事实、异常恢复及原始结果。4.1 交付后停止。

## 4.2 HTTP、OpenAPI 与回测 CLI

- [ ] 按真实客户端核对认证和传输版本，独立处置[外部 JSON 依赖风险](https://github.com/zongxin1993/OnlyAlpha/issues/157)。从 Axum 实际路由及公开 DTO 生成 Utoipa OpenAPI 3.1，覆盖原始字节、重复键、媒体类型、精度、空体和错误。先接因子校验和研究，再接正式准入的现货与 CLI 三种调用。能力未就绪明确拒绝，不能切换市场。
- [ ] 接入时同步替换对应 CI 未就绪断言。通过 `scripts/api_tests.py` 和真实 CLI 验证不同主体、冻结引用、报告与原命令找回。覆盖 [MLflow #27300](https://github.com/mlflow/mlflow/issues/27300) 的超时重复投递。手工准备不自动确认，禁止重定向及自动重发写请求。

### 传输与验证范围

1. 使用显式启动的回环监听器。部署方独立分配 Bearer 凭据、主体与 observe 或 operate 权限。每次操作复用原始业务授权，拒绝从正文指定主体。管道、部署和发行操作不开放。
2. 用 `scripts/api_tests.py` 验证 OpenAPI 可重复导出、实际绑定、拒绝重复监听、客户端原始报文、只读权限、输入限额、精确值、重定向和超时。用正式 CLI 验证三种互斥调用与退出码。
3. 在隔离实库以授权 Generation 重验因子、研究、现货手工准备与显式确认。截断已提交的完整确认答复，核对查回只读、单 Run、原发布和账户指标。未有真实证据的部分保留为待验。

## 4.3 MCP 与跨入口验收

- [ ] 官方 rmcp 只登记明确获准的研究和回测工具，优先核对 Streamable HTTP 与实际 Codex 兼容性。按[所选版本](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)验证握手或逐请求版本与能力发现。客户端重建、断开、RPC 取消不改变已受理 Run，覆盖 [rmcp #733](https://github.com/modelcontextprotocol/rust-sdk/issues/733) 所涉会话恢复。
- [ ] 用 `scripts/mcp_tests.py` 与 HTTP、CLI 联合验证同一有效主体、原身份和意图只产生一个 Run，重新认证后能查回原发布。逐项核对一期三项传输验收。未获准不进入第五阶段，不创建 Web 工程或新增行情传输。
