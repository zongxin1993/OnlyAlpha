# 插件验证

[插件测试入口](../scripts/plug_tests.py)从 Cargo 工作区发现 `plugs/<插件>/tests/` 的测试目标，按插件公开接口验证能力声明、生命周期、错误处理、事件转换和市场规则。用例和夹具留在各插件目录，`tests/support/` 中的辅助文件由所属测试目标加载。[库测试入口](../scripts/unit_tests.py)只处理 `crates/` 下的 Rust 库单测与库功能测试。

## 运行和筛选

在仓库根目录运行。以下命令依次列出目标、运行全部常规离线目标、选择一个插件、选择[现货模拟目标](../plugs/onlyalpha-market-crypto/tests/spot_simulation.rs)和精确运行一个用例。

```text
python3 scripts/plug_tests.py --list
python3 scripts/plug_tests.py
python3 scripts/plug_tests.py --package onlyalpha-market-crypto
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --test spot_simulation
python3 scripts/plug_tests.py --package onlyalpha-market-crypto --case snapshot_preserves_source_date_filters_and_independent_quote_precision
```

`--list` 可配合 `--package`，只读 Cargo 元数据。包名、目标名和用例全名均精确匹配。不同目标有同名用例时，加 `--test` 限定。构建使用锁文件和本地依赖。所选范围为空、用例缺失或异常忽略、构建失败、执行结果与清单不符时均以非零状态退出。

## 工件与专项

默认运行无需额外工件的离线目标，并列出未选目标。通过 `ONLYALPHA_WASM_CORE_DIR` 提供本次构建的 core Wasm 目录后，所选插件的 `wasm_artifacts` 也会运行。该目标反复编译、装载组件，单独用 Cargo 的 `--release` 构建测试宿主。常规目标仍使用默认测试配置。

仅验证工件时使用 `--package <完整包名> --test wasm_artifacts`。如果插件只有工件测试，单独选择它时也必须提供工件。

例如，[Binance 券商插件](../plugs/onlyalpha-broker-binance/README.md)使用以下命令构建两个组件。将 `ONLYALPHA_WASM_CORE_DIR` 指向对应的 release 目录，默认是 `target/wasm32-unknown-unknown/release`，再执行第二条命令。

```text
cargo build --locked --release --target wasm32-unknown-unknown -p onlyalpha-broker-binance-component -p onlyalpha-broker-binance-verifier
python3 scripts/plug_tests.py --package onlyalpha-broker-binance
```

工件测试可使用受控本地对端。真实行情、外部账户和 Testnet 用例均需独立授权，插件入口不传入业务凭据，也不执行这些用例。

币安回测输入综合验收由 [issue_tests.py](../scripts/issue_tests.py) 调度，先运行指定的 Runtime 单测，再用官方原件运行数据插件的 `backtest-input-evidence`。执行条件见[功能测试与专项验证](testing.md#功能测试与专项验证)。跨市场能力的证明要求见[市场规则一致性验证](market_conformance_suite.md)。
