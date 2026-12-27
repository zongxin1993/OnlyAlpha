# 插件验证

[插件测试入口](../scripts/plug_tests.py)从 Cargo 工作区选择清单位于 `plugs/<插件>/Cargo.toml` 的 Rust 插件主包。默认运行各主包的单元测试和常规离线功能测试，分别汇总两类用例数。

- **单元测试**通过 Cargo 的 `--lib` 目标运行，覆盖[源码内联单测](../plugs/onlyalpha-data-source-binance/src/spot_rest.rs)和由测试模块挂载的 [`src/tests/` 单测](../plugs/onlyalpha-data-source-local/src/tests/frozen.rs)。插件没有独立功能测试目标时仍执行单测。单独放入目录但未挂载的文件不会被 Cargo 编译。
- **功能测试**按主包 `tests/` 下的 Cargo 集成目标运行，通过公开接口验证能力声明、生命周期、错误处理、事件转换和市场规则。辅助模块和夹具随所属目标加载。需要 WASM 工件或外部服务的目标按下方条件处理。

嵌套的组件和核验器包用于构建 WASM 工件，不作为独立插件主包调度。基础库的[单元测试](../scripts/unit_tests.py)和[功能测试](../scripts/func_tests.py)分别运行，选择方式见[库测试](testing.md#库测试)。

## 运行和筛选

[日常开发](testing.md#日常开发)按改动选择插件和目标。共享契约变化时覆盖受影响的插件和宿主。完整离线回归使用默认范围。以下命令在仓库根目录运行，依次列出目标、运行默认范围、选择一个插件、只跑单测、选择[现货模拟功能目标](../plugs/onlyalpha-market-crypto/tests/spot_simulation.rs)和精确运行单个用例。

```text
python3 scripts/plug_tests.py --list
python3 scripts/plug_tests.py
python3 scripts/plug_tests.py --package onlyalpha-market-crypto
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --lib
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --test spot_simulation
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --lib --case spot::quantity_tests::market_quantity_floor_is_checked_before_cash
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --case snapshot_preserves_source_date_filters_and_independent_quote_precision
```

`--list` 只读 Cargo 元数据，可配合 `--package` 列出单个插件的目标和运行条件。`--lib` 和 `--test` 互斥，两者及 `--case` 均需指定 `--package`。包名、目标名和用例全名均精确匹配。`--case` 在已选范围内查找唯一用例，跨目标重名时用 `--lib` 或 `--test` 限定。

构建使用锁文件和本地依赖。入口核对包、目标类型、源码路径和工件身份，并将逐例结果与用例清单、忽略清单和汇总逐一比对。目标为空、用例缺失或异常忽略、构建失败、执行结果与清单不符时均以非零状态退出。

## 工件与专项

按默认范围运行时，入口列出未选目标及原因。通过 `ONLYALPHA_WASM_CORE_DIR` 提供本次构建的 core Wasm 目录后，所选插件的 `wasm_artifacts` 也会运行，结果计入功能测试。该目标反复编译、装载组件，单独用 Cargo 的 `--release` 构建测试宿主。单测和常规功能目标使用默认测试配置。

仅验证工件时使用 `--package <完整包名> --test wasm_artifacts`，未提供工件时会报错。脚本只为该目标启用 `wasm-test`，直接运行默认 Cargo 测试不会装载工件。`--lib` 始终只执行主包单测，无需工件。

例如，[Binance 券商插件](../plugs/onlyalpha-broker-binance/README.md)使用以下命令构建两个组件。将 `ONLYALPHA_WASM_CORE_DIR` 指向对应的 release 目录，默认是 `target/wasm32-unknown-unknown/release`，再执行第二条命令。

```text
cargo build --locked --release --target wasm32-unknown-unknown -p onlyalpha-broker-binance-component -p onlyalpha-broker-binance-verifier
python3 scripts/plug_tests.py --package onlyalpha-broker-binance --test wasm_artifacts
```

协议单测和工件测试可使用受控本地对端。真实行情、外部账户和 Testnet 用例均需独立授权。插件入口不传入业务凭据，显式选择 Binance 数据插件的 `public_contract` 或工件目标中已忽略的真实服务用例也会被拒绝。

币安数据插件的两个回测专项由 [issue_tests.py](../scripts/issue_tests.py) 单独调度，不能通过 `plug_tests.py --test` 选择。

- `python3 scripts/issue_tests.py --area archive-replay` 使用已认证的市场执行 core 和仓内冻结归档。此处 `ONLYALPHA_WASM_CORE_DIR` 指向市场工件目录。[受控 TLS 采集](../plugs/onlyalpha-data-source-binance/tests/archive_replay.md#受控-tls-采集)另用当前数据源工件运行 `wasm_artifacts`。
- `python3 scripts/issue_tests.py --area backtest-input --linux` 先运行指定的 Runtime 单测，再用官方原件运行数据插件的 `backtest-input-evidence`。执行条件见[功能测试与专项验证](testing.md#功能测试与专项验证)。跨市场能力的证明要求见[市场规则一致性验证](market_conformance_suite.md)。
