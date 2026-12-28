# OnlyAlpha 威胁模型

本文供开发者和审查者定位变更影响。保护对象包括调用方身份、凭据、原始市场事实、冻结定义、交易与资金状态，以及可独立复核的正式结果。以[工程宪章](PROJECT_CONSTITUTION.md)、[产品架构](docs/repository-product-architecture.md)、对应契约和已接受的 ADR 为准。报告问题请走[私密报告流程](SECURITY.md#私密报告)。

## 范围与信任边界

- **人和 Agent → 宿主。** 部署方控制主机、身份配置和授权。HTTP 与 MCP 客户端提供的内容、资源标识和操作意图均须核验。回环监听只限定网络范围，不能证明调用者身份。
- **作者与外部服务 → 计算内核。** 因子、插件、行情和交易回报分别经过编译、装配、来源与经济语义核验。宿主掌握外部能力和凭据。摘要可以核对字节一致性，不能单独证明授权、来源或市场事实。
- **宿主 → Worker → 存储。** 运行映像、主体和任务输入都需绑定。进程可能中断，响应可能丢失，读取可能遇到不同版本。PostgreSQL 承担命令、持权与发布事实，行情数据按已封存的身份读取。进程内状态和缓存不能单独证明发布成功。
- **部署与交易。** 本文覆盖当前研究、回测和组件契约。主机管理、配置分发和正式签发由部署方负责。测试交付、模拟撮合、插件认证均不授权实盘。实盘启用、策略变更和重大风险授权仍由人决定。

以下 27 条按现行契约归纳，编号用于变更审查。[#171](https://github.com/zongxin1993/OnlyAlpha/issues/171) 未附当时的逐条清单，无法确认与历史编号一一对应。验证列指出可查的用例或入口，不表示当前版本已经执行全部专项。

## 入口、身份与命令

依据为[宿主与凭据配置](docs/cli.md)、[产品传输契约](docs/architecture/product-transport-contracts.md)和[部署说明](docs/deployment.md)。

| 编号 | 必须保持的行为 | 实现 | 验证入口 |
| --- | --- | --- | --- |
| A01 | 明文 HTTP 仅监听回环地址，部署方不得转发。每次请求独立核验唯一 Bearer 凭据。 | [监听](src/http.rs)、[请求认证](src/http/service.rs) | [宿主请求测试](src/http/service/tests.rs) |
| A02 | 只读与操作权限分离。同一主体的多份凭据不得合并来源范围。受理和取消仍须核对原资源归属及适用来源。 | [凭据与业务授权](src/http/service.rs) | [凭据范围](src/http/service/tests.rs)、[跨主体和受限来源](tests/api/test_http_publication.rs) |
| A03 | 只接受已注册的方法和表示，限制请求体大小和读取时间，失败不进入业务受理。 | [路由](src/http/routes.rs)、[请求处理](src/http/service.rs) | [请求边界](src/http/service/tests.rs) |
| A04 | MCP 缺省关闭。启用后，工具发现和调用均按当前授权过滤，客户端不能指定新的业务身份。 | [MCP](src/http/mcp.rs) | [发现与调用](tests/mcp/test_mcp_transport.rs) |
| A05 | 断开连接或丢失答复不会自动取消作业。客户端按原命令查回结果，取消走单独的业务操作。 | [请求生命周期](src/http/mcp.rs) | [MCP 断连](tests/mcp/test_mcp_transport.rs)、[未知结果不重发](tests/api/test_http_transport.rs)、[HTTP 查回](tests/api/test_http_publication.rs) |
| A06 | 只有主体、命令种类、提交身份和意图一致才能复用原受理。相同提交身份更换意图必须冲突。 | [受理](src/storage/postgres/admission.rs) | [身份](tests/issue/test_storage_admission_identity.rs)、[重放](tests/issue/test_storage_admission_replay.rs) |
| A07 | 私有配置读取核对文件类型、所有者、权限、链接数和大小。凭据不得随源码或诊断材料交付。 | [配置读取](src/storage/config.rs) | [配置模块单测](src/storage/config.rs)、[冻结副本](tests/issue/test_runtime_native_artifacts.py) |

## 声明、算子与插件

依据为 [ADR 0152](docs/adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)、[ADR 0155](docs/adr/0155-unified-json-schema-and-wasm-plugin-host.md) 和 [WIT 契约](contracts/wasm/)。

| 编号 | 必须保持的行为 | 实现 | 验证入口 |
| --- | --- | --- | --- |
| B01 | JSON 解码后各层键必须唯一。外部 Schema 只解析已装配资源，不能代填默认值或授予权限。 | [解析](crates/json/src/parse.rs)、[目录](crates/json/src/schema.rs) | [严格 JSON](crates/json/src/tests/strict_json.rs) |
| B02 | 因子表达式拒绝前视、账户、执行和非确定输入。评估标签的目标表达式不能进入因子执行域。 | [表达式编译](crates/calculation/src/factor_expr/compile.rs) | [因子 DAG](crates/calculation/tests/factor_expr_dag.rs) |
| B03 | 同一冻结因子和输入的向量与事件结果逐点一致。新增后缀不得改变已产生的前缀。 | [双内核执行](crates/calculation/src/factor_expr/mod.rs) | [前缀因果与等价](crates/calculation/tests/factor_expr_dag.rs) |
| B04 | 扩展算子须通过预热、因果、双内核等价和状态恢复认证，缺证不能准入。 | [算子认证](crates/wasm-host/src/certification.rs) | [准入反例](crates/wasm-host/src/tests/sandbox_and_manager_tests.rs) |
| B05 | 装载时核对实际组件字节、摘要及 WIT 接口。纯计算组件不允许外部导入。 | [装载与接口核验](crates/wasm-host/src/sandbox.rs) | [组件边界](crates/wasm-host/src/tests/sandbox_and_manager_tests.rs) |
| B06 | 宿主限制燃料与内存。超限或组件异常不得产生可接受的计算结果。 | [计量执行](crates/wasm-host/src/sandbox.rs) | [资源边界](crates/wasm-host/src/tests/sandbox_and_manager_tests.rs) |
| B07 | I/O 组件只使用已授权路由，不能控制宿主认证字段。超时或授权撤销后停止交付。 | [宿主 I/O](crates/wasm-host/src/io.rs) | [路由、认证与撤销](crates/wasm-host/src/tests/provider_io_tests.rs) |

## 市场事实与交易

依据为[执行契约](docs/execution.md)、[保证金模型](docs/margin_model.md)、[回测结果](docs/backtest_result.md)和[券商验证接口](contracts/wasm/v3/broker-verifier.wit)。

| 编号 | 必须保持的行为 | 实现 | 验证入口 |
| --- | --- | --- | --- |
| C01 | 现货规则快照核对原始响应、标的、时点与来源。重新计算外层摘要不能改变原始事实。 | [规则快照](crates/wasm-host/src/spot_market.rs) | [快照一致性](crates/wasm-host/src/tests/spot_market.rs) |
| C02 | 永续参考历史按冻结请求核对每页与完整序列。缺口、重排、重复和尾部重叠不得当作完整历史。 | [分页与完成](crates/wasm-host/src/source_usdm_history.rs) | [参考历史](crates/wasm-host/src/tests/source_usdm_history_tests.rs) |
| C03 | 外部派发须对应原安装、意图和当前日志前缀。结果未知时观察和对账，不盲目重发。 | [券商协议](crates/broker/src/protocol.rs) | [未知结果恢复](crates/broker/src/tests/external_dispatch_tests.rs) |
| C04 | 外部成交回报须经受信验证并匹配对应派发、订单条款和订阅。模拟成交不能充当交易所事实。 | [宿主验证](crates/wasm-host/src/broker_verifier.rs)、[券商验证](plugs/onlyalpha-broker-binance/verifier/src/guest.rs) | [回报与恢复](plugs/onlyalpha-broker-binance/tests/support/verifier_recovery.rs) |
| C05 | 线性永续资金费匹配结算截点、原始标记价和费率证据，同一边界只结算一次。抵押不足仍履行已确认的义务并限制新增风险。 | [结算](crates/execution/src/perpetual.rs)、[账户](crates/account/src/manager.rs) | [永续经济事实](crates/runtime/tests/perpetual_economics.rs) |

## 运行环境、持权与结果

依据为 [ADR 0158](docs/adr/0158-worker-heartbeat-and-control-session.md)、[ADR 0159](docs/adr/0159-linux-container-deployment-and-verification.md)、[发行规则](docs/release-versioning.md)与[持久化发布契约](docs/postgresql-job-publication.md)。

| 编号 | 必须保持的行为 | 实现 | 验证入口 |
| --- | --- | --- | --- |
| D01 | 原生映像和插件绑定构建来源、用途及工件身份。Worker 必须匹配原 Generation 和执行能力，测试交接不能代替正式签发。 | [构建证据](src/runtime_generation/build_evidence.rs)、[工件核验](src/runtime_generation/storage.rs)、[Worker 能力](src/runtime_generation/work.rs) | [映像](tests/issue/test_runtime_native_artifacts.py)、[绑定](tests/issue/test_storage_generation_binding.rs) |
| D02 | 本机 PostgreSQL 只接受指定回环地址或绝对 Unix socket 目录，ClickHouse 只使用回环直连。核对实际库、角色、权限和结构。 | [PostgreSQL](src/storage/postgres.rs)、[端点](src/storage/mod.rs)、[ClickHouse](src/storage/clickhouse.rs) | [登录核验](tests/issue/test_preflight_postgres_login.rs)、[行策略](tests/issue/test_preflight_clickhouse_policy.rs) |
| D03 | 实库测试显式核对获准配对的两库及隔离命名空间，不能仅凭测试后缀获得业务权限。 | [配对核验](tests/support/_backend_checks.py)、[存储预检](src/storage/mod.rs) | [配对隔离](tests/issue/test_preflight_pair_isolation.py) |
| D04 | 控制写操作须持续持有对应角色和单写会话锁，观察权限不能替代写权。 | [会话](src/storage/postgres/session.rs) | [并发写权](tests/support/storage/source_interleavings.rs)、[观察权限](tests/issue/test_storage_observation_grant.rs) |
| D05 | 在锁内按数据库时间判断租约，收尾须匹配原 Attempt、Worker 及适用的围栏。失去持权后不能发布。 | [续租](src/storage/postgres/attempt/renewal.rs)、[持权](src/storage/postgres/attempt/lease.rs) | [过期失权](tests/issue/test_attempt_renewal_expiry.rs)、[原作业接管](tests/issue/test_storage_takeover_spot_replays_original_run.rs) |
| D06 | 结果成员、获胜 Attempt 与作业终态在同一事务内提交，部分写入不能作为成功。 | [发布事务](src/storage/postgres/publication.rs) | [发布观察](tests/issue/test_publication_observation.rs) |
| D07 | COMMIT 应答不明时保留未知状态并按原 Run 查证，禁止重发、改写为失败或清理原件。 | [提交确认](src/storage/postgres/publication.rs) | [应答丢失](tests/issue/test_attempt_publication_reply_loss.rs) |
| D08 | 冷读重新核对原绑定、获胜身份、成员和内容，不能用最新版本或缺失的证据替代原结果。 | [发布复核](src/storage/postgres/publication/readback.rs) | [读取单测](src/storage/postgres/publication/readback.rs)、[产品查询](src/publication/tests.rs) |

## 适用前提与变更审查

- **本机明文连接。** [连接校验](src/storage/postgres.rs)要求明确关闭 TLS 且限定本机端点，才使用 `NoTls`。这依赖受控的本机网络、套接字和角色配置。若引入代理、转发、远程端点或共享宿主，应重新评估 D02，不能沿用本机结论。
- **SQL 标识符。** [认领语句](src/storage/postgres/attempt/claim_sql.rs)的表名来自 `RunCommandKind` 闭合映射，运行值使用绑定参数。这项结论仅适用于该映射。若标识符的来源改变，需重新核对其允许集合与调用方。
- **列式读取。** 对 Parquet Bloom filter 等可选能力，先核对[实际读取路径](src/research_dataset/columnar.rs)、启用特性和输入来源。依赖包含某项实现不能证明产品使用了它，未核实的路径也不能直接判为无影响。

审查变更时，在合并请求中标明受影响的编号、前提变化、实现和正反例。修改信任边界时先更新所属契约，再同步本索引。按[测试说明](docs/testing.md)区分普通回归、实库和发行专项，记录未验证范围。涉及依赖和交付时同时核对[依赖策略](deny.toml)、[质量检查](.github/workflows/quality.yml)和[安全检查](.github/workflows/security.yml)。公开讨论限于已确认的设计边界。
