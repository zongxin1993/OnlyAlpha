# 插件验证

插件的功能测试按公开接口核对能力声明、生命周期幂等、失败回滚、标准事件转换和确定性。市场政策的精确数值对照由所属插件维护，例如[现货模拟政策测试](../plugs/onlyalpha-market-crypto/tests/spot_simulation.rs)。

常规[仓库单测](../scripts/unit_tests.py)只选择 `crates/` 下的 Rust 库。插件功能测试按授权范围另行选择。上述现货用例不随常规单测运行。

当前获准的币安回测输入专项使用 `python3 scripts/issue_tests.py --area backtest-input --linux`。它先运行指定的 Runtime 单测，再运行数据插件的 `backtest-input-evidence` 集成目标。输入原件、环境和失败条件见[功能测试与专项验证](testing.md#功能测试与专项验证)。跨市场能力的证明要求见[市场规则一致性验证](market_conformance_suite.md)。
