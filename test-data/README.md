# 共享测试数据

本目录保存跨组件的参考输入、独立预期和可重复使用的受控夹具。库专用数据放在对应测试或基准目录，Backend 专用夹具放在 `tests-data/`。用例归属和运行范围见[测试规范](../docs/testing.md)。

## 参考输入与核对内容

| 范围 | 数据及用途 |
| --- | --- |
| 时间与领域值 | [Clock](clock/README.md) 核对定时器顺序与恢复。[Domain](domain/) 覆盖精度、舍入、区间、交易日历与事实记录。见[时间职责划分](../docs/rust-kernel-development.md#time-responsibility-map)。 |
| 事件及行情 | [事件](event/README.md)记录身份、因果关系和投递顺序。依次核查行情[构建](market-data-construction/README.md)、[状态](market-data-state/README.md)、[投递](market-data-delivery/README.md)和[管线操作](market-data-pipeline/operations-v1.jsonl)。 |
| 计算 | [计算契约](calculation/README.md)覆盖定义、参数、状态和读取身份。[标量比较](predicate/README.md)保留空值与操作数顺序。 |
| 交易 | [风险](risk/README.md)、[订单](order/README.md)、[券商](broker/)与[执行](execution/README.md)分别核对预留、状态转换、模拟响应、成交入账和对账。 |
| 资金与持仓 | [账户](account/README.md)、[持仓](position/README.md)、[策略账本](strategy-ledger/README.md)、[费用](fee/README.md)、[保证金](margin/README.md)和[结算](settlement/README.md)各自给出经济预期和适用边界。 |
| 市场与回测 | [加密货币回测](crypto-backtest/)包含受控输入和来源清单。整日验收另按[测试规范](../docs/testing.md#功能测试与专项验证)核验 Binance 官方原件。另见 [A 股参考集](reference/cn_a_share_v1/)和[回测基准输入](backtest-benchmarks/)。 |
| 插件通信 | [回环 TLS 材料](private-protocol-tls/README.md)仅用于离线 HTTPS 与 WSS 测试。 |

## TA-Lib 数值对照

[参考集](ta-lib-0.8.3/)按指标分目录。各说明记录输入、独立结果、参考版本和适用误差。比较时保留预热位置、缺值、有效输出范围和参数拒绝结果，不用被测实现的输出覆盖独立答案。

| 分组 | 参考说明 |
| --- | --- |
| 默认参数与组合用例 | [factor-defaults](ta-lib-0.8.3/factor-defaults/README.md)、[batch-one](ta-lib-0.8.3/batch-one/README.md) |
| 均线、动量和振荡指标 | [moving-averages](ta-lib-0.8.3/moving-averages/README.md)、[macd](ta-lib-0.8.3/macd/README.md)、[macdfix](ta-lib-0.8.3/macdfix/README.md)、[sma-oscillators](ta-lib-0.8.3/sma-oscillators/README.md)、[lagged-momentum](ta-lib-0.8.3/lagged-momentum/README.md)、[coppock](ta-lib-0.8.3/coppock/README.md)、[kst](ta-lib-0.8.3/kst/README.md)、[imi](ta-lib-0.8.3/imi/README.md)、[dpo-eri](ta-lib-0.8.3/dpo-eri/README.md) |
| 波动、通道和价格区间 | [trange](ta-lib-0.8.3/trange/README.md)、[atr](ta-lib-0.8.3/atr/README.md)、[kc](ta-lib-0.8.3/kc/README.md)、[cksp](ta-lib-0.8.3/cksp/README.md)、[rolling-price-range](ta-lib-0.8.3/rolling-price-range/README.md)、[vhf](ta-lib-0.8.3/vhf/README.md)、[bar-strength](ta-lib-0.8.3/bar-strength/README.md) |
| 量价和资金流 | [ad](ta-lib-0.8.3/ad/README.md)、[adosc](ta-lib-0.8.3/adosc/README.md)、[adr-efi](ta-lib-0.8.3/adr-efi/README.md)、[marketfi](ta-lib-0.8.3/marketfi/README.md)、[wad](ta-lib-0.8.3/wad/README.md) |
| 趋势与形态 | [aroon](ta-lib-0.8.3/aroon/README.md)、[fractal](ta-lib-0.8.3/fractal/README.md)、[ichimoku](ta-lib-0.8.3/ichimoku/README.md) |
| SWAK 滤波 | [swak](ta-lib-0.8.3/swak/README.md)、[swak-2php](ta-lib-0.8.3/swak-2php/README.md)、[swak-bp](ta-lib-0.8.3/swak-bp/README.md)、[swak-hp](ta-lib-0.8.3/swak-hp/README.md) |
