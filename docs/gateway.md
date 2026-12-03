# Gateway 设计

本页保留早期 Gateway 职责设计。以下类型对应原实现。现行市场、行情和券商接线以[插件系统](plugin_system.md)及 [WIT 与宿主核验契约](plugin-wit-host-contract.md)为准。

## 1. 类型

```text
OnlyMarketGateway
OnlyTradeGateway
OnlyGatewayManager
OnlyGatewayConfig
OnlyGatewayState
OnlyInstrumentProvider
```

## 2. Market Gateway

负责：

- 连接；
- 订阅；
- Tick/Bar；
- 重连；
- 状态；
- 数据标准化；
- 时间戳校验；
- Instrument 关联。

## 3. Trade Gateway

负责：

- 登录；
- 账户；
- 持仓；
- 下单；
- 撤单；
- 委托回报；
- 成交回报；
- 重连；
- 状态恢复。

## 4. 标准化

所有外部对象必须转换为 OnlyAlpha 领域对象后再进入 Event Bus。

数据源与券商通过 [WASM 宿主入口](plugin_entry_points.md)装配。券商观测经过原始证据记录、Journal 和 Runtime 的验证与应用。插件不得直接修改订单、资金、仓位或策略状态。详见[Broker 插件契约](broker_plugin.md)。

## 5. 幂等和去重

必须处理：

- 重复回报；
- 乱序回报；
- 重连补发；
- 本地与远端 ID 映射；
- 查询与推送冲突。

## 6. 安全

真实交易 Gateway 默认关闭。

启用真实交易必须：

- 明确配置；
- 明确环境；
- 明确账户；
- 风控通过；
- 日志完整；
- 禁止测试代码误触发。
