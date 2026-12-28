# Binance Spot 券商协议

## 目的与职责

本插件将 Binance Spot 私有 REST 和用户数据 WebSocket 协议接入 OnlyAlpha 券商 Gateway。执行组件请求宿主读取余额、订单、成交与佣金，或提交已准入的原始下单和撤单命令。独立核验组件从冻结配置、原命令和已确认的场所原文重新推导结果。Binance 拥有场所订单和成交事实，Broker Journal 记录命令、派发和观察，Runtime 负责准入、经济状态和应用回执。

## 边界与依赖

[执行组件](component/src/lib.rs)使用正式 Broker WIT 和显式授权句柄。[核验组件](verifier/src/lib.rs)在独立的零导入 Store 中运行。两者复用本插件的[协议编码](src/codec.rs)、[原文解析](src/wire_response.rs)与[订单和成交规范化](src/normalize.rs)。原始密钥、文件、时钟、TLS 和 socket 由原生宿主装配，签名请求头及含签名的 URL 不进入观察日志。

[宿主安装入口](src/component.rs)绑定执行与核验组件各自的 SHA-256、Scope、环境、账户 UID、币种精度、权限、请求预算及凭证版本。Spot Testnet 和生产使用各自冻结的 REST/WSS 域名；实际前往哪个 TCP 对端由宿主解析，TLS 校验证书与冻结域名。

## 公开接口

| 入口 | 输入与结果 |
|---|---|
| [component::SpotBinding](src/component.rs) | `install` 与 `SpotTransport::new` 共用的接入配置，包含冻结配置、访问权限和凭据版本。凭据正文由宿主解析。 |
| [component::install](src/component.rs) | 接受两个工件的实际字节和期望摘要、`SpotBinding` 以及宿主预算，返回经校验的 Broker 会话。调用方用会话创建 Gateway，提供 Journal、观察存储和当前授权。 |
| [SpotTransport](src/component_transport.rs) | 从宿主提供的 `ExplicitTlsRoots`、时钟、版本化凭证解析器和安装路由建立 HTTPS/WSS 运输。信任根无证书或含无效证书时拒绝构造。下单与撤单在最终授权内签名并对已经握手的 TLS 连接完成首次写入。 |
| [storage::open](src/storage.rs) | 独占打开指定目录，以给定条数和单条字节预算维护文件 Journal 与观察日志。重开时核对原始记录、连续位置、哈希、Scope 与 Journal 关联。 |
| [Broker Gateway](../../crates/wasm-host/src/broker_plugin.rs) | 通过会话执行读取、订阅、同步、派发与原单对账。现货资产按币种报告，多资产账户不能据此推导单币权益。现货持仓查询不返回衍生品仓位。成交查询按原订单与标的关联。 |
| [usdm_order_parameters](src/codec.rs) | 根据规范化执行意图和实际仓位模式生成 USD-M 参数；这个纯转换函数没有网络副作用。 |

## 状态与生命周期

1. 签名账户查询核对 UID、账户类型和权限；余额和佣金按冻结币种精度规范化。全量订单或成交查询遇到尚未派发的原始提交时拒绝返回部分结果。按单查询佣金只检查目标订单。已确认 Journal 前缀含场所号时，以同一标的和该数字单号查询并核对响应；尚无场所号时，按原客户端号查询。读取成交时继续检查订单归属、方向、订单条款和分页游标。WS 帧绑定订阅 ID、epoch 和采样时的 Journal 前缀。
2. 新提交需要已确认订阅和同步、原 Runtime 准入、匹配账户及当前交易授权。准备阶段只建立 TLS 连接。授权回调内按版本取凭证，签名，并在该 socket 首写订单字节。已知限流或不可用签名时钟会阻止派发。撤单绑定原订单、原客户端号、准确的场所单号和本次撤单号。
3. 受理回执只证明场所收到命令。响应丢失、超时、字段错配等保留不确定结果，之后只调查原命令。对账读取账户、原单和全部成交并重读订单。订单在两次读取之间发生变化时，本次同步停止。稳定读到的新终态交给 Broker，只有 Runtime 确认该事实并且投影与场所状态一致，重新同步才恢复交易资格。单次查询未找到、空页及 Testnet 重置均不足以证明原单未发生。
4. 发现的规范事实经独立核验后交给 Broker，再由原 Runtime 应用和确认。只有回执匹配原事实，原命令才能结案。队列满时保留已确认原件，在当前事实得到确认后按前缀重放。恢复核对 Journal 和观察日志两条前缀；连接中断或订阅终止后需按新订阅重新同步。

## 使用与验证

在仓库根目录运行 `python3 scripts/plug_tests.py --package onlyalpha-broker-binance --lib` 验证协议处理和本地回环通信。

按[插件验证](../../docs/plugin_testing.md)构建 `onlyalpha-broker-binance-component` 和 `onlyalpha-broker-binance-verifier` 的 `wasm32-unknown-unknown` release 目标，再将该目录传入 `ONLYALPHA_WASM_CORE_DIR`，以 `python3 scripts/plug_tests.py --package onlyalpha-broker-binance` 运行[实际工件功能测试](tests/wasm_artifacts.rs)。

专项在本机 HTTPS/WSS 对端验证签名、首写、撤销、限流、原单对账、成交回放、持久化回执及故障后重开。双意图用例在首笔成功、第二笔准入前中断，核对重启后没有再次拉取行情或为第二笔生成准入记录。测试凭证和测试信任根仅用于回环场所。生产后端接入及真实账户启用由部署方另行授权。

[真实 Spot Testnet 专项](tests/support/spot_testnet.rs)默认忽略。单独获得人工授权后，使用 `wasm_artifacts` 下的 `spot_testnet::authorized_spot_testnet_limits_and_cancels` 精确选择该用例并传入 `--ignored --exact`。用例执行 BTCUSDT 和 ETHUSDT 限价买入及原单撤销，验证两类场所 ACK，并保存原单对账证据。测试 Runtime 的交易模式为 LIVE，场所固定为 Spot Testnet。市价成交、佣金和订阅在本机 TLS/WSS 对端验证。

以下变量均使用 `ONLYALPHA_BINANCE_TESTNET_` 前缀。

- `AUTHORIZED=1` 表示本次人工许可。提供专用账户的 `UID`、`CREDENTIAL_VERSION`、`API_KEY`、`API_SECRET`、显式 `CA_PEM` 和 `CURRENCIES`。币种按逗号分隔为 `CODE:precision`，覆盖该账户返回的所有余额币种。
- 提供独立封装并核对过的 `EXECUTION_SHA256` 和 `VERIFIER_SHA256`。文件须与 `ONLYALPHA_WASM_CORE_DIR` 装载的组件对应。
- 提供 `BTC_LIMIT` 和 `ETH_LIMIT`，格式为 `数量@限价`。人工依据当前 Testnet 交易规则和行情确定订单条件。首写前将两笔的限价本金相加，与整次 `MAX_USDT` 比较。每笔还须满足已核验的可用资金和 Runtime 准入。
- 提供独立于仓库的 `EVIDENCE_DIR` 和全新的 `RUN_ID`，限 1 至 8 位 ASCII 字母数字。专用账户须没有其它未结委托。失败时保留原目录，使用日志中的原客户端号核对原命令。

场所协议参见 [Spot REST](https://github.com/binance/binance-spot-api-docs/blob/master/rest-api.md)、[WebSocket API](https://github.com/binance/binance-spot-api-docs/blob/master/web-socket-api.md) 和[用户数据流](https://github.com/binance/binance-spot-api-docs/blob/master/user-data-stream.md)。
