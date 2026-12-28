# 2026-12-01 BTCUSDT 现货样本再认证

本例按 [Crypto 市场规则](../../plugs/onlyalpha-market-crypto/README.md)核算固定测试输入。适用范围是冻结模拟和无库核对。[本机测试自动交接](../adr/0159-linux-container-deployment-and-verification.md#决策)核实际工件，仍须由原部署身份签发 V3 并联查原 Generation 与数据库授权。本文不签发执行资格。

## 来源和切换

2026-12-28 按 6.1 分段历史源码复编执行件和验柱件，沿用 2026-12-25 冻结的 BTCUSDT 规则。新工作按本节核验并重新安装、签发和激活。六柱探针保留模拟规则和时钟。已发布的 Run 仍按各自的原件查证。

### 官方样本

[现货日包与规则](../../test-data/crypto-backtest/binance-2026-12-01/spot/)保存四份原始字节。重新获取[官方日包](https://data.binance.vision/data/spot/daily/klines/BTCUSDT/1m/BTCUSDT-1m-2026-12-01.zip)和同名 `.CHECKSUM`，核对[清单](../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json)的 ZIP、校验文件、唯一成员及其 1,440 根的时间网格。目录中的 `original.csv` 与唯一成员逐字节相同。

向 [Binance 官方接口](https://data-api.binance.vision/api/v3/exchangeInfo?symbols=%5B%22BTCUSDT%22%5D) 发送 GET 请求，接受 JSON。HTTP 200，Date 为 2026-12-25 02:45:18 UTC，响应头记录的 SHA-256 为 `894ae5d56bac365c2b844e04fa45e3b7474e0775c80f7a3556dda629351adbe3`。原文 `serverTime=1798166718887` 对应 `1798166718887000000` 纳秒。本次规则只用于冻结模拟，不能据此推断交易所在 12 月 1 日的实际规则。

| 对象 | 字节 | SHA-256 |
| --- | ---: | --- |
| [单标的响应原文](../../test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json) | 5,428 | `d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8` |
| 规范 BTCUSDT 对象 | 5,015 | `f0c29a4e317fe5ad719f8d445bd6df37966f7a63a456ae7d096543a9e1f619db` |
| [去掉自身指纹的规则快照](../../tests/support/storage/market_rule_fixture.rs) | 5,329 | `1a0b9e917b0f71d46a9f385a8d551a9b785561c2ddb612deec2d8b7b8d4512d0` |

报价步长 0.01，数量步长 0.00001，市价最小名义额 5 USDT。市价上限 196.13607615 BTC，自身步长为零。[数量边界](../../plugs/onlyalpha-market-crypto/src/tests/spot_quantity.rs)允许 196.13607，拒绝 196.13608。精确上限本身不满足 LOT_SIZE。十组整日样本的最大目标 0.16844 BTC 仍低于该上限。

历史查询另行保存[请求参数与收件时间](../../test-data/crypto-backtest/binance-2026-12-01/spot/history-pages.json)、[标的查询原文](../../test-data/crypto-backtest/binance-2026-12-01/spot/capture-lookup.json)和[两根分钟线原文](../../test-data/crypto-backtest/binance-2026-12-01/spot/capture-klines.json)。标的查询关闭权限集展示，不能替代规则快照。离线验证逐项对照日包前两行，将归档开闭时间从微秒换算到毫秒。

### 组件复现

6.1 在 `e720a546` 上扩展 [Domain 分段来源复核](../../crates/domain/src/market_source.rs)，该库也在现货组件的编译依赖中。Domain 引用工作区已锁定的 base64 和 flate2。规则、WIT 和逐柱计算不变。先按原始分钟线、模拟探针和[上批认证值](https://github.com/zongxin1993/OnlyAlpha/blob/e720a54691cf19d6a7997103d14a61ca0cedf684/docs/audits/spot_next_open_2026_12_01_linux_rules.md#组件复现)独立还原六组经济轨迹和两项单点反例，随后只替换参数中的执行组件摘要。逐条核对计数、事件和终态相同。

本批在 macOS arm64 使用 Rust 和 Cargo 1.99.1，锁文件 SHA-256 为 `01eb322a17508ad5a08b82bffe042e083f0427a175ef4979cfd82c5f843e8506`。在工程根目录按下列参数构建。每轮使用独立输出目录。将 Cargo 主目录、工具链和项目路径映射到稳定名称。用 wasm-tools 1.263.0 封装，关闭 debug names 并验证两个组件。

```sh
export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$(rustc --print sysroot)=/rust --remap-path-prefix=$PWD=/source"
cargo build --target-dir target/execution --release --locked --offline --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component
cargo build --target-dir target/history --release --locked --offline --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component --features historical-bars
mkdir -p target/spot
wasm-tools component new --debug-names=false target/execution/wasm32-unknown-unknown/release/onlyalpha_market_crypto_component.wasm -o target/spot/spot-probe.wasm
wasm-tools component new --debug-names=false target/history/wasm32-unknown-unknown/release/onlyalpha_market_crypto_component.wasm -o target/spot/spot-history.wasm
wasm-tools validate target/spot/spot-probe.wasm
wasm-tools validate target/spot/spot-history.wasm
```

实际两轮同类 core 和组件逐字节相同。按 [WIT](../../contracts/wasm/v3/market.wit) 重开，最终组件无外部导入，分别只导出 market 和 market-history 1.0.0。交付前核对下表并将探针及父目录设为只读。构建差异须重新核实，禁止按候选自行覆盖预期值。

| 对象 | 字节 | SHA-256 |
| --- | ---: | --- |
| 执行 core | 2,247,838 | `50ab86df155bc94de59ae4a288a4d228514cf9c1f3032e46cadbbbf403f79127` |
| 执行组件 | 2,276,067 | `e2ff1841ef3fdfc7196b85ca3cb8a22381e1c10078def5b399876b8ff1bdaaf6` |
| 验柱 core | 1,190,744 | `c6ba03fa415f5dd93a6220a864e9655391849d21450887fd8388761708002faf` |
| 验柱组件 | 1,187,599 | `3d16b6817d362b903add814eee29d4951c3481f6fb1881eb10390770eada48fd` |

### 跨运行经济轨迹 v1

按[逐事件编码](spot_next_open_2026_12_01_recertification.md#逐事件编码)独立重建整数分信号、下一根开盘成交、半偶取整的本金与费用、账户变动及回撤。同日 262 买、261 卖，累计费用 316.77644797 USDT。期末现金 9022.17268635 USDT，持有 0.01 BTC，权益 9619.13588635 USDT，最大回撤 −0.03811135。[逐分钟参考表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)逐字节一致。

| 根数 | 成交 | 轨迹字节 | 参数指纹 | economic_trace_v1_sha256 |
| ---: | ---: | ---: | --- | --- |
| 6 | 2 | 5130 | `792856c7166017cc7fad34e34ce26c75177ebe3e74d816963e6b8fc78b902888` | `cbc3f244eee24475001c66539837220fc6e122c11562c446847e08ae864c106a` |
| 136 | 49 | 115897 | `e72f8864cc72ac23020f89df83aa68bca2a0ff25409a6dc650339c21aa160321` | `bf2b19f7bd254233d15b0bda06b6daac88c7dca6ab388139f1d5829765fd371f` |
| 360 | 125 | 310101 | `dd32422be9fa1b93011fca6170f7364acb8cb10f620a3a16e9909fe6a165fba7` | `8cf680395da8f71882eb54392307e092c5778cde987fc9c524aae2362ab97a73` |
| 720 | 270 | 647659 | `e628a51f043c662422ac34c0f04229c04e1e1c285aabe71fd3dc5fb5d8a17a1d` | `b57cabbdfac900ce1cc0b9878bce8ac1ecf94e5ce79809ee7faf471c1c0fab30` |
| 1440 | 523 | 1276390 | `98a89c5dec299d3812de7c36983d8fa6eab656e83c9c98750fde82995a3e95d0` | `6a36fd3e81e9a308c126d9d19cc4736c1138c983b0a505e934648d44fbe6a565` |
| 12 | 3 | 9931 | `63101c848adc38ad687e5373ca78a2675bfe5b11347de4bec63eca897ba639a8` | `c5dfa6d8feab9927f4caa04d4cec8db193afa8ea8e3812942eaeccef25eed305` |

分别从未改动的整日轨迹开始。第 262 笔成交费用末位加一得到 `01397416da266d9e2a4e6d118d8c2e59f91c8b9ea65a5a4877c0d1c93162baa3`。仅将账户点 1006 的估值权益末位加一得到 `8ae3d6f4dee7e5b167f8c446c1466609841bfd82c9d6b2cfa051a3aeeee5f997`。

### 主线 #191 组件复现

以 `e78ea74e` 为对照，沿用[上一批构建参数](#2026-12-27-组件复现)。来自 [Domain](../../crates/domain/src/market_rules.rs) 和 [Fee](../../crates/fee/src/model.rs) 的摘要计算改为直接传入规范编码字节。[现货费率校验](../../plugs/onlyalpha-market-crypto/src/spot.rs)把十进制费率与整数 1 精确比较，仍拒绝大于 1 的费率。这些 Clippy 修复改变了生成的指令及布局。使用旧身份将拒绝新组件，因此同时切换执行、历史验柱、归档回放和 Worker 探针绑定。行情原件、规则、算术、舍入和策略保持不变。

macOS arm64，Rust 和 Cargo 1.99.1，目标 `wasm32-unknown-unknown`，初次复编使用的 Cargo.lock SHA-256 为 `5307166d7a2b4c36c165bc22c80f568cc3a2cdd221ac7ba189b1d09a1fc07f3d`。固定路径映射，使用独立输出目录和 wasm-tools 1.263.0。未改动主线复现了上一批执行 core 和执行组件。新源码的两份同类 core 和封装组件逐字节相同。两份组件经验证均无外部导入，分别只导出 `onlyalpha:provider/market@1.0.0` 和 `onlyalpha:provider/market-history@1.0.0`，与原 WIT 一致。

主线 `3d468f4b` 将 tracing 更新到 0.1.45，该批 Cargo.lock SHA-256 为 `cdaf8c8864edf01e5ca6c36eb86050f5fe8f28d69c82421f0b3e0a453198f748`。使用新锁文件按相同参数重新构建两种 core 并封装，按下表逐件核对。组件与首次认证件逐字节相同，WIT 和经济轨迹绑定不变。复现该批使用该锁文件以及[对应的归档回放命令](https://github.com/zongxin1993/OnlyAlpha/blob/e720a54691cf19d6a7997103d14a61ca0cedf684/plugs/onlyalpha-data-source-binance/tests/archive_replay.md)。

| 对象 | 字节 | SHA-256 |
| --- | ---: | --- |
| 执行 core | 2,253,081 | `277dfada80af900b07e88d492e687326b489e34c50cd237e4bb70d4deb60ac8a` |
| 执行组件 | 2,281,310 | `cfedbbd9c01408d280376dd6710595ffcdb985eb8d9481422d7d51b444fec42b` |
| 验柱 core | 1,197,596 | `c2be222d7b6877858501d10c89b6ccbec32adc69956a7b31c63b14174371fd74` |
| 验柱组件 | 1,194,451 | `f09da04f1ee19902c2cc146f48e5a9982c6477d50a9aff5ef88ef2144ee93249` |

### 主线 #191 跨运行经济轨迹

按[逐事件编码](spot_next_open_2026_12_01_recertification.md#逐事件编码)，从官方 ZIP 的唯一 CSV 成员独立推导分钟柱、2/3 收盘均线信号、下一开盘成交、现金与估值。以整数和有理数分别对本金和费用做半偶取整。先复现[上一批六组轨迹和两项反例](#2026-12-27-跨运行经济轨迹)，再只替换参数数组下标 18 的执行组件摘要。账户事件、轨迹长度和终态不变。[逐分钟参考表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)仍为 89,878 字节，SHA-256 为 `d77c01ec365a0be3e0c37ce879e13d68cbaa847b015ec4c376fda5b2981b4f3e`。

整日 262 买、261 卖，累计费用 316.77644797 USDT。期末现金 9022.17268635 USDT，持有 0.01 BTC，权益 9619.13588635 USDT，最大回撤 −0.03811135。六柱使用模拟输入。12 根使用[独立预热窗口](#完成预算诊断窗口)。

| 根数 | 成交 | 轨迹字节 | 参数指纹 | economic_trace_v1_sha256 |
| ---: | ---: | ---: | --- | --- |
| 6 | 2 | 5130 | `f94994114429037e042e4fbcad256609c7fba9f7df66f25b8d02b5f375825402` | `864a62b1d11089971dba1f3846e48cd0b183721a20ee16146d2613c4fc2058a1` |
| 136 | 49 | 115897 | `b8a06bae57da149f1110043c1fbd4565f1bc57f990778a4baf487dfbd4fbea8d` | `9d6d133fb532a4e95480bd29d0a91ec0369df8adcb88e21cd2d078601f9cdccf` |
| 360 | 125 | 310101 | `1afb95deb304ffccc0d69c7ad18faa7c889d223d22391c3030e2b1251a0e62f6` | `8e45b73838d81946ea646dfa52fec2a3c5c947c4e3dbc18695558df303bc3d50` |
| 720 | 270 | 647659 | `5d0d4f83a6b7d13f93ce0d5e88c557533935262d72766fc54071e02061e84be7` | `9cd7c58e4eebd02ba268a0bfced547074eeced446d1a4504912a75ee52a83f77` |
| 1440 | 523 | 1276390 | `c7b8a343f20ecb0146e12a60d6b5cbc18b5add812194852536086a9c08fcbc0f` | `7ad8eede5aa73fcd7b14064558a3be8f10ed335e85ad9fe9eba053ccc5434478` |
| 12 | 3 | 9931 | `23a91a4e7fea849624135fe2aa0696272d4d63d08b8f6daa5661ee0fa250cd6f` | `44e46f8a83e3dd567448fbc7e0194c0664903983bebf9847de728714f61d4c64` |

两项反例各自从未改动的整日轨迹开始。仅将第 262 笔成交费用末位加一得到 `c85a55208b9b32b6279fa93371c5e801a17fe995cf6ff980087ecd77a3cb9d94`。仅将账户点 1006 的估值权益末位加一得到 `4f9f6963a874f0227b0d44f211d8923ccbfd2f0fd6a347c2cd6370b7e7c06336`。本次核算不证明实库签发、激活、发布或恢复。

### 2026-12-27 组件复现

[依赖修复 #173](https://github.com/zongxin1993/OnlyAlpha/issues/173) 将 serde、serde_core、serde_derive 更新至 1.0.230，将 pin-project-lite 更新至 0.2.19。以合并提交 `a2fe5698` 的市场、JSON 和 WASM 源码及本次依赖为准。执行组件身份参与参数指纹。使用相同原始分钟线和模拟探针，先独立还原[上一批认证](https://github.com/zongxin1993/OnlyAlpha/blob/aee9d24936c672de19762820de71f97ad99f664d/docs/audits/spot_next_open_2026_12_01_linux_rules.md#组件复现)的六组轨迹和两项单点反例，随后仅切换参数中的执行组件摘要。现货规则及经济数值不变。

本批在 macOS arm64 使用 Rust 和 Cargo 1.99.1，锁文件 SHA-256 为 `5307166d7a2b4c36c165bc22c80f568cc3a2cdd221ac7ba189b1d09a1fc07f3d`。在工程根目录按下列参数构建。每轮使用独立输出目录。将 Cargo 主目录、工具链和项目路径映射到稳定名称。用锁定的 wit-component 0.263.0 封装，关闭 debug names 并启用验证。以下命令中的 wasm-tools 对应 1.263.0。

```sh
export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$(rustc --print sysroot)=/rust --remap-path-prefix=$PWD=/source"
cargo build --target-dir target/execution --release --locked --offline --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component
cargo build --target-dir target/history --release --locked --offline --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component --features historical-bars
mkdir -p target/spot
wasm-tools component new --debug-names=false target/execution/wasm32-unknown-unknown/release/onlyalpha_market_crypto_component.wasm -o target/spot/spot-probe.wasm
wasm-tools component new --debug-names=false target/history/wasm32-unknown-unknown/release/onlyalpha_market_crypto_component.wasm -o target/spot/spot-history.wasm
wasm-tools validate target/spot/spot-probe.wasm
wasm-tools validate target/spot/spot-history.wasm
```

实际两轮同类 core 和组件逐字节相同。按 [WIT](../../contracts/wasm/v3/market.wit) 重开，最终组件无外部导入，分别只导出 market 和 market-history 1.0.0。交付前核对下表并将探针及父目录设为只读。构建差异须重新核实，禁止按候选自行覆盖预期值。

| 对象 | 字节 | SHA-256 |
| --- | ---: | --- |
| 执行 core | 2,253,216 | `acce054b1bb24e22a706a32d096570f341a4e8b0e4de0382239320660be5c18c` |
| 执行组件 | 2,281,445 | `0a4d1c0a5b6fab6de2d0e0ffcb40f36feabe02d565304112815fee82980d729b` |
| 验柱 core | 1,197,600 | `91ef3982071f2732d5b159a97211969f231e6bd79834c7f3a99f5d52a4ec7c7f` |
| 验柱组件 | 1,194,455 | `e598710b7a0d557fe742013d0a07bb136bb333caa047636f6f092fc5f873782c` |

### 2026-12-27 跨运行经济轨迹

按[逐事件编码](spot_next_open_2026_12_01_recertification.md#逐事件编码)独立重建整数分信号、下一根开盘成交、半偶取整的本金与费用、账户变动及回撤。同日 262 买、261 卖，累计费用 316.77644797 USDT。期末现金 9022.17268635 USDT，持有 0.01 BTC，权益 9619.13588635 USDT，最大回撤 −0.03811135。[逐分钟参考表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)逐字节一致。

| 根数 | 成交 | 轨迹字节 | 参数指纹 | economic_trace_v1_sha256 |
| ---: | ---: | ---: | --- | --- |
| 6 | 2 | 5130 | `0d41b6097c3afaea9c028bea0e3d7f44337dba0896037675ca26dea1631ef134` | `8ea6de486e877006c0f5552f5e598093fdf22adc6c9b943a61b5a17ab00b6873` |
| 136 | 49 | 115897 | `713b35587cbde58b0e72dfbbc1b3f551174db3bd8681a4658c26645bf67064c2` | `0a599468e2cb7da19d0a65992677739c3e217a05f090e49cb2226e6c883d6fef` |
| 360 | 125 | 310101 | `f67af2d28c243f21779b945c8c89dc8ed2f53de72d1785c08bc828ec99f00efd` | `63b61f1b83ffc7727f77a0af6279579a06ffa8f295282f32e83e3a4aa83a0fe1` |
| 720 | 270 | 647659 | `f04e3ffe357818a34f0af2770ac6fc02fcf79e46983f9e25aed278b8b506412f` | `2df33e7f26bcaf011d2a9a395a0fa1be17b564477b3665279fe9d52bc4fe6984` |
| 1440 | 523 | 1276390 | `eb51a825b4a32dcce9595ac8b0d39656e42984eeeb3e360cc991b56cfa960c91` | `daf3c81a8e457f4046d8789abddd00d450424ae188981e707709e9231d156d47` |
| 12 | 3 | 9931 | `24963828caa0aaa0df2b5ac7a87d34e73825901aa95e98fd61a52c3bce9d8a64` | `deafff538cb6e994745c31dcd65c09e11750aa8994c237b4b595aea3c4aa0211` |

分别从未改动的整日轨迹开始。第 262 笔成交费用末位加一得到 `ce4b2e989d9ea4204f115907d62d12583ce0b444b54d25daeabb8cbe9d6e5328`。仅将账户点 1006 的估值权益末位加一得到 `cabd0cf31444803fdcd54d610c7fbd1d230116a2a4f80202b3a839228c350b83`。

## 2026-12-25 JSON 升级前的组件与轨迹

原锁文件 SHA-256 为 `fe7ffa2c2d2a57e209effbc737d520c91a3c2355aff801990b81af495d9a9df5`。仅用于复核旧批次。

| 对象 | 字节 | SHA-256 |
| --- | ---: | --- |
| 执行 core | 2,253,935 | `2396d45c6b446fe3bc9b26ad44cb6f57dbc4ac19ce6b507204e13bf9ce83b069` |
| 执行组件 | 2,282,960 | `1305fe41c9aa95247ed89537ab8720729787c8e0a013dc96c42dcd3e49a6d395` |
| 验柱 core | 1,193,638 | `8219c34a4dc4730a22dc33cb2e33fc04dd4bad0e4db8730ae7ba061cbfc3649f` |
| 验柱组件 | 1,191,289 | `1e3644bd105669bf8c7d2f8fa25182eec04258ab75990c37d5bdc9610bd37acb` |

### 旧批次轨迹

按[逐事件编码](spot_next_open_2026_12_01_recertification.md#逐事件编码)独立重建整数分信号、下一根开盘成交、半偶取整的本金与费用、账户变动及回撤。先复原 12 月 24 日的轨迹与反例，再切换参数。同日 262 买、261 卖，累计费用 316.77644797 USDT。期末现金 9022.17268635 USDT，持有 0.01 BTC，权益 9619.13588635 USDT，最大回撤 −0.03811135。[逐分钟参考表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)逐字节一致。

| 根数 | 成交 | 轨迹字节 | 参数指纹 | economic_trace_v1_sha256 |
| ---: | ---: | ---: | --- | --- |
| 6 | 2 | 5130 | `d0a4191e13126dbe21f5d801e825ac6510449e5b80f14091b71b1e27f75b1ffc` | `12d30aba47fea2347080329b1054a5163247f306c8017c1c672cb70d9c98dcba` |
| 136 | 49 | 115897 | `ae0d159a5350598ada33263ebf8e14519ff8db27150a24178968d30e0e3d4000` | `267e610219b155f5fe655506a5ac472add1ec753f5eef01a505ae28d38c3f986` |
| 360 | 125 | 310101 | `c2f871006c7c610388d1041c5bef85f3cf6e5004aec03e683e35ef2ed7d5f69e` | `437422a8a8da6e6276bffeae2b980c813c1fb822b76ee3b78c6525e66da85c97` |
| 720 | 270 | 647659 | `58c080222a74b95d00b695e6a09a1ac90d502b51ccb60cac67dfab680f4f4ada` | `f39ab7924f729b1300fa8c44f16cd19646b69a59877ba8c0adc5e562f562eb86` |
| 1440 | 523 | 1276390 | `690f780cf3c718a4f36604a6ba3b6453d82114181af7d1aafe9079d26105c718` | `bf004332aef2a63cf9086acc1a4c581c6e88d703ba4e008030abc160cba9b6a7` |
| 12 | 3 | 9931 | `e6650368b0a68c0efe628645afeb0ef62ab987739055305ac1f4bfd8c63d6d49` | `afbe1b6d5611f0549f3ef8017b7cdc3ac5530be9fd297160494f6558b54be107` |

分别从未改动的整日轨迹开始。第 262 笔成交费用末位加一得到 `3bd340ceeeb8948defb884a075e564f3f49ed7747158e758707f184b417c4591`。仅将账户点 1006 的估值权益末位加一得到 `d3f5d6dc09425018464538b56d8e75572bb460cf1a7a86dddf1716103d28ccbc`。

## 2026-12-24 历史批次

本批于 2026-12-24 更换现货执行、验柱组件和官方单标的响应。旧构建身份无法证明本次从锁定源码构建的实际组件，旧快照也无法证明这次取得的规则。两件组件和规则原件一起切换，六柱探针只更换执行件，继续使用原模拟时钟和模拟规则。原 Run 仍按自己的证据查证。本页后半部保留 2026-12-19 的实测、旧指纹和容量分析，不能用旧身份签发新工作。

### 构建与交付

本批实测主机为 Linux x86_64，Rust 和 Cargo 均为 1.99.1，[Cargo.lock](../../Cargo.lock) 的 SHA-256 为 `1436418465fefdd4f9820db2f52fc8704a452a14ff9c82c40d025a2aaade0b0a`。前一轮候选含本机绝对路径，未纳入基准。最终两轮分别使用独立输出目录，构建参数为 `cargo build --target-dir <本轮目录> --release --locked --offline --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component`。验柱另加 `--features historical-bars`。两次构建均设置 `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS` 为 `--remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$(rustc --print sysroot)=/rust --remap-path-prefix=$PWD=/source`，三个源路径均在构建前展开。

封装使用 wit-component 0.263.0，关闭 debug names，启用验证。两轮的同类 core 和组件逐字节一致。对照 [WIT](../../contracts/wasm/v3/market.wit) 检查目标 world，执行、验柱件均无导入，分别只导出 market、market-history 1.0.0。构建类型、端点核验和平台覆盖各自记录。

| 对象 | 字节 | SHA-256 |
| --- | ---: | --- |
| 执行 core | 2,254,004 | `c16ad3cd0550a0e78fdfb7065aba7fd8a3c9b073284cd136d02dc9dc567c4e99` |
| 执行组件 | 2,283,029 | `067bf772fd22afeb76aecdbcb74eb608c42ec2c023410a52fcc0d4bfa57df959` |
| 验柱 core | 1,193,587 | `6bf60d0ec9ab54809d1c92b3325c0c5a6c10aec5b1153e94c17e0596a6d43a23` |
| 验柱组件 | 1,191,238 | `888d6790c8a86820876ec6f9fa066076c20225d181ba696fe06978f9c300027f` |

[本机探针](../../tests/support/storage/supervision/spot_vector.rs)通过 `ONLYALPHA_BACKTEST_MARKET_WASM` 取得独立只读目录中的 `spot-probe.wasm`。文件须为规范路径的单链接普通文件，文件和目录均无写位。[签发准备](../../tests/support/_backend_checks.py)另按语义库核对 `rule-choice-A/backtest-market-rule.json`。同级 `market-rule-inputs/` 按内容 SHA-256 命名两件 `.wasm` 和一份 `.json` 原件，权限均为 `0400`。更换组件或原件后须重新安装和签发，不能套用先前的清单、探针或 Generation。

### 官方原件与规则

[Binance 单标的响应](https://data-api.binance.vision/api/v3/exchangeInfo?symbols=%5B%22BTCUSDT%22%5D)为 HTTP 200，响应头 Date 为 2026-12-24 04:21:45 UTC。响应中的 `serverTime=1798086105888` 毫秒给出采集时标 `1798086105888000000` 纳秒。此快照用于冻结模拟，不推断 12 月 1 日的实际场所规则。原请求记录和响应头的 SHA-256 分别为 `3d44a77f6035807ebf7d287e5ccb9b537879906a6db93b4f326472c438f06412`、`a35d4deceea5398d5e5b3caa2c7fab66f877c8321318da2db4126468fc468fe0`。

| 核对对象 | SHA-256 |
| --- | --- |
| 响应原件，5,428 字节 | `b514f6abb3644700c13e7a7799a59ddc3e26f36a6b885359101db1310fcb2918` |
| 规范 BTCUSDT 对象 | `da7316ce4d5aaa3d318bba4df04421c294c5a08551906ee4d222f3656f4a833f` |
| [规则快照](spot_next_open_2026_12_01_recertification.md#字节与输入指纹) | `52ea030a911bdf1e4cdbeb81e2e6f62e350e984a32ab9a97d65fb0a6e7905cfc` |

BTCUSDT 允许现货市价单。报价步长 0.01，数量步长 0.00001，市价最小名义额 5 USDT。市价数量上限从 238.86278204 增至 261.18198650 BTC，市价过滤器自身步长为零。与 LOT_SIZE 联合核对后，[边界断言](../../plugs/onlyalpha-market-crypto/src/tests/spot_quantity.rs)接受 261.18198，拒绝 261.18199，精确上限本身也不满足 LOT_SIZE。十组整日样本最高目标仅 0.16844 BTC，均未跨越变化区间。

### 2026-12-24 跨运行经济轨迹 v1

重开[日源清单](../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json)所指的现货 ZIP、官方校验文件和唯一 CSV。三个摘要与[原件表](spot_next_open_2026_12_01_recertification.md#原件绑定和时钟)一致。逐行核对 1,440 根的开闭时刻，按标的精度重建规范柱，核对整日、前两根、12 根窗口和六根模拟柱的数组摘要，以及下表各窗口中逐柱摘要序列的指纹。

按[独立核算方法](spot_next_open_2026_12_01_recertification.md#独立推导方法)以整数分比较均线，下一开盘处理前一根的意图，本金和手续费各自半偶取整。逐次重算预留、成交、收盘估值、权益高点及回撤，按[逐事件编码](spot_next_open_2026_12_01_recertification.md#逐事件编码)构造轨迹。先精确复原上一批六条轨迹和两个单点反例，再用本批参数计算下表。独立预期未读取 Runtime 完成正文或 Worker 输出。

| 根数 | 成交 | 轨迹字节 | 参数指纹 | economic_trace_v1_sha256 |
| ---: | ---: | ---: | --- | --- |
| 6 | 2 | 5130 | `e7a6c134012107a56d4f93ed229da72f4fc7a65d41dd2dddfee5533fd6fe16a3` | `50c1cb76cec98cac01e50415852d27e4db65921c413f7ba12175a63099d9dd27` |
| 136 | 49 | 115897 | `8d580e165e5dd629c5bb673336702e51ee8ccac64079c0bb91104798f680ac6c` | `5312b9769170b8bff048790fd0153bf18f1e673ffc6caea6225f45d03a4aad51` |
| 360 | 125 | 310101 | `2f1807c9ca362427c31ab6db8a452a43ed7cb51b1576cb383638ba423ba152e9` | `621185326c3e7214e8350f8e8d0ecf43c52d66eabd9169b326a650f32074de3a` |
| 720 | 270 | 647659 | `fc29b77538230d39b54271c9ad93942b0fd86276ae3f1a344b1ea4af7b29fb07` | `115fa21b1bd595f73f1ab05ccb799416e58a0aa78bad629a79f6b49af1a9b1f1` |
| 1440 | 523 | 1276390 | `30fc6f2a4cb788f0789180512bfeb23153a98698eae1ddff6584bec1f30aeaad` | `5afc9e97115b5b62fc7aed0c2f725f0086393da0617da8debf00d54f3650d5f1` |
| 12 | 3 | 9931 | `b988635b1354ce24238b3f0e4e46daa08b826979d016699a985bbc3ebc392b9e` | `4cefe6db1a47f623c1ed8c0ebb2363928e1671acb8259450d4efa36731c0b5b3` |

六柱在第 4、6 根成交，手续费 0.00200000 USDT，期末空仓，余额 9999.99760000 USDT。整日 523 笔，累计费用 316.77644797 USDT，期末现金 9022.17268635 USDT，持有 0.01 BTC，期末权益 9619.13588635 USDT。[逐分钟参考表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)复算结果为 89,878 字节，SHA-256 仍为 `d77c01ec365a0be3e0c37ce879e13d68cbaa847b015ec4c376fda5b2981b4f3e`。按[数量公式](spot_next_open_2026_12_01_recertification.md#样本数量与执行事实)另核十组整日样本，成交、资金不足次数、现金、费用和权益均符合[基准](../../plugs/onlyalpha-data-source-binance/benches/spot_day.rs)原断言。

两个[单点反例](spot_next_open_2026_12_01_recertification.md#独立摘要与单点反例)分别从未改动的整日轨迹开始。第 262 笔成交费用末位加一得到 `631111c6c4f2146b53e2d9c90c30e213c22e4f088e95e6000434790de3edf954`。仅将账户点 1006 的估值权益末位加一得到 `15ee461d35c548ae92c39cd0f689a08c5778322fb8c71a5612d0e7ec6a8f14a4`，同值收盘点保持原样。

### 完成预算诊断窗口

官方 UTC 15:53 至 16:05 的 12 根独立预热，结束时刻不含在内。第 4、7、10 根成交，累计费用 1.83227293 USDT，期末权益 9997.55379693 USDT。上表是独立推导的轨迹字节和摘要，不能代替本批真实 Worker 的完成正文、原预约、提交与复演证据。

## 2026-12-19 历史批次

以下各节中“本批”均指当时批次，保留当时的构建、规则、计量和运行结果。

原始命令、标准输出、诊断和退出码位于会话 `01a268a2-56a1-7e42-96fa-5884ebc2312c` 的 `w33-binary-2411/`。以下用该目录内的相对路径标识证据。[上一批审计](spot_next_open_2026_12_01_recertification.md)保留为历史对照。运行时只接受当前现货声明和探针。

| 对象 | 退役身份 | 本批身份 |
| --- | --- | --- |
| 市场执行组件 | 2,247,444 字节，`1484c61ce4c208e6b151210b1df79200b02aa9acb9fab57e86e3fa394902c63d` | 2,281,870 字节，`0b3e233af00417c7268e75ad13fb484a2de19a4d583907084aba51d867530058` |
| 官方单标的响应 | `17c1af454f64fa886870ea0c9b4faf276c98f10385084d13062c442cd1248afc` | 5,428 字节，`1f7d5842984eaeb09125f95bde3f1d4c367f6187a9d600b45823e9c58116ba4b` |
| 采集时标，UTC 纳秒 | 1796821814425257000 | 1797675174874000000 |
| 规则指纹 | `8d3d254b995c10cb54b077f191a6a5a3b80446a5364cd7a6c9d7d230c5afbfcb` | `c61dc50b1f93cfe2327544f892904905fa99ab1a8d9fb17bf27300fb88d04e2f` |
| [日源清单](../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json) | `6015e32397d755f822ab80fef1c0e6431e6b641027536308916338e1bc37c33e` | `8804440f249ede9c75fcdb7bad992f031b23351b281b94c2c12f26a7da2b4da1` |

用 `wasm-linux-release` 与 `r12-wasm-repro` 核对 Linux ARM64、Rust 1.99.1、只读 `/source`、相同依赖锁和 `wasm32-unknown-unknown` release 默认特性。后者的冻结源码摘要为 `5cf9e99370d45b598b780ca2b926ee0a58acc9739c79830811605ee2a291933d`，锁文件为 `1436418465fefdd4f9820db2f52fc8704a452a14ff9c82c40d025a2aaade0b0a`。两份源码的测试声明位置曾使 WIT 宏和市场代码的行号变化，`r12-wasm-build` 的不一致产物隔离保留。把测试声明移到文件末尾后，两份生产代码逐字节相同。不能据此推断退役件与本批的差异只来自构建平台。

用 wasm-tools 1.263.0 的 `component new --debug-names=false` 封装。执行 core 共 2,252,845 字节，摘要 `c7deec0c3f07cdf7ef62733a56ba82ed7b6ee8d9d975427924ad19066d0fe449`。core 与封装件分别同候选逐字节一致。另开 `historical-bars` 特性生成验柱 core 共 1,192,021 字节，摘要 `a96befeb0f32c1cdcdc599ea9a39c31ec11d8be52443ef33485ab5b7cabb55cf`。验柱组件共 1,189,672 字节，摘要 `9bde1be423b8caef4f38987112d57533d93a421f652bef03ecbea143f0c858d4`。两件分别通过 validate、[对应 world](../../contracts/wasm/v3/market.wit) 的 targets 检查，根 world 仅导出 market 或 market-history 1.0.0，无导入。测试目录只投递已复核的执行件与规则原件，见 `r12-readonly-pair`。不得以 WIT 检查代替真实宿主预算、metadata 和部署核准。

## 规则与独立复算

`current-rebuilt-rules` 留存 Binance 官方 HTTPS 单标的 [exchangeInfo](https://data-api.binance.vision/api/v3/exchangeInfo?symbols=%5B%22BTCUSDT%22%5D) 原件、请求和响应头。响应内 serverTime 为 1797675174874 毫秒，乘一百万得到采集时标。其整秒与 HTTP Date 的 2026-12-19 10:12:54 UTC 一致。这是交易所响应时刻，不能推断本机收件时间或 12 月 1 日规则。对唯一 BTCUSDT 对象按键排序、紧凑 UTF-8 编码，摘要为 `cf0b6a96a49e0c7815b5cacf0d8208912ca3a1c5966095a3e34a57c3605afe8a`。按[规则快照](../../plugs/onlyalpha-market-crypto/src/spot.rs)写版本、类型、时标、`exchangeInfo#` 加原件摘要、规范标的摘要及标的对象，排除自身指纹后求 SHA-256。

`day-rule-fixed-quantity-crosscheck` 核实 BTC/USDT、交易状态、市价单、报价与佣金精度 8。价格步长 0.01，LOT_SIZE 为 0.00001 至 9000 BTC、步长 0.00001。MARKET_LOT_SIZE 上限由 148.085402 变为 238.86278204 BTC，独立步长为零。两个数量过滤同时适用，因此 238.86278 合规，238.86279 在资金检查前因市价上限拒绝。市价最小名义额 5 USDT 生效，最大名义额开关关闭。整日 0.01 BTC 交易未跨越新旧规则的差异区间。

`official-archives-crosscheck` 记录重新下载后 14 个回执引用的更新，逐项核对四份 1,440 根日档的 ZIP、checksum、CSV 和资金费分页、精确边界。见 `current-day-reopen` 的 40 份重开结果。按[独立方法](spot_next_open_2026_12_01_recertification.md#独立推导方法)从原始开收盘价整数分计算均线，下一开盘才允许成交。买卖本金分别乘 10002、9998，以 10⁻⁸ USDT 计，费用独立按千分之一半偶取整。[逐根参考表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)仍为 89,878 字节，摘要 `d77c01ec365a0be3e0c37ce879e13d68cbaa847b015ec4c376fda5b2981b4f3e`。

| 根数 | 成交 | 费用 | 期末现金 | 期末权益 |
| ---: | ---: | ---: | ---: | ---: |
| 135 | 48 | 28.53552132 | 9964.35197448 | 9964.35197448 |
| 136 | 49 | 29.13255410 | 9366.72215902 | 9966.05765902 |
| 360 | 125 | 75.07903972 | 9310.02827634 | 9914.54157634 |
| 720 | 270 | 163.39633102 | 9808.92400258 | 9808.92400258 |
| 1440 | 523 | 316.77644797 | 9022.17268635 | 9619.13588635 |

## Linux 实际回放

`r12-linux-golden` 保存了只读源码、输入和可执行文件的核对命令、输出与退出码。冻结源码摘要为 `c5f765817979aa5b48233574b9de10b36226661c1fb3344a0ce0f72c961b9b61`，`spot_day` 可执行文件摘要为 `40623d7232148733878c902cedc35f06d792683dc19d597b1f613fb2231200ec`。构建耗时约 496 秒，按 Cargo 输出定位同一程序后分窗执行。各窗均由 [Runtime 重新装配并独立复演](../../plugs/onlyalpha-data-source-binance/benches/spot_day.rs)，按[逐根核对入口](../../plugs/onlyalpha-data-source-binance/benches/spot_day/mod.rs)核实交易、账户和权益，对账为 MATCHED，拒绝集合为空，现金、手续费与期末权益逐项符合上表。第一窗第 135 根收盘时共 48 笔，第 136 根开盘买入构成第 49 笔。

| 根数 | 成交笔数 | 完成正文（字节） | 运行总耗时（秒） |
| ---: | ---: | ---: | ---: |
| 136 | 49 | 7,551,933 | 3.591 |
| 360 | 125 | 19,490,345 | 7.119 |
| 720 | 270 | 41,775,188 | 14.187 |
| 1,440 | 523 | 81,046,404 | 32.055 |

整日交易推进 7.410 秒，收尾 10.529 秒，独立复演 10.446 秒。以上是单次基准观测。正文对应基准自己的输入绑定，不能据此认定正式 Worker 的完成字节、带身份的原运行轨迹或 G16 超限样本已获证。

## 2026-12-19 跨运行经济轨迹 v1

沿用[事件编码](spot_next_open_2026_12_01_recertification.md#逐事件编码)和同一组逐柱摘要序列。`r12-trace-values` 从原始开收盘价、模拟六根价格和精确分数独立重算开盘、执行前缀、预留、估值、权益点及终态。先复原全部六项旧轨迹及两处单点反例，再针对同一事件序列替换参数数组的工件摘要。官方输入另换规则指纹，六根探针仍用独立模拟规则。参数指纹和轨迹分别重算，未从 Runtime 输出生成期望。

| 根数 | 轨迹字节 | 参数指纹 | economic_trace_v1_sha256 |
| ---: | ---: | --- | --- |
| 6 | 5130 | `0d67fc9f6d14ed8e86c3385e3ca3fafdab5872ff8452106b5f35e1d70ce0c736` | `2d88c136c52b32a31036af16c6f17af1c0639004746bfe8fd507be6b38c2c1fc` |
| 136 | 115897 | `c0db2f1d69a7c70c93fd06cf2e7dbda102bcecfb3e2086b94c141155be0787a9` | `cb43f4ce813f14945fb72ce138ad091e6008a3dc806b529dcc4cef6b825525f3` |
| 360 | 310101 | `949753d89d1461bde6c86e25a1fa8b640f7392601122fb3ec1d7e9e97af70225` | `981f56ec80507514f83fbddbeb6563802047c9d51b1abdee1af138823e006421` |
| 720 | 647659 | `9d67d83063ac6609772404dd3e3f6093be898271f0a72d8b5f869c0cd5e42f9e` | `e8334000c47c378c36c37558fd008acf35578581af7a070479bca656d03bf277` |
| 1440 | 1276390 | `af48ce03270f0a30322fa7fd252e95ffd049ee74784abbf5a9d10d385cffd4ba` | `00371fb9648aad483baf497ebcbaaaed111688f765ec133df1b7086f450edb85` |
| 12 | 9931 | `04bae3f0f0d30e4d194b4f0d2c29af7ddceaa13209dd726034e023fec03f3ef5` | `45360fe49b5d01ee06b98defe295ba36ac1881d2afa081a33e68658e23ff3241` |

整日第 262 笔成交手续费末位加一时，摘要为 `78826b87bba22de2edee1568ebe8a25c3845dfc18fb4896182b9418460642d1c`。仅改账户点 1006 的估值权益末位时，摘要为 `2bdfa14459a7acd7a99cb41e2ce9a174cb231f22bef8a4bf7f2402960104f605`。同值收盘点独立保留。初次核算 `r12-trace-independent` 因两个位置共用可变数组导致第二个反例未通过，已保留该次失败。

### 2026-12-19 完成预算诊断窗口

按[原窗口](spot_next_open_2026_12_01_recertification.md#完成预算诊断窗口)从 UTC 15:53 取 12 根，单独预热，第 4、7、10 根成交。累计费用 1.83227293，期末权益 9997.55379693。上表轨迹长度不代表完成正文长度。只有真实 Worker 的原身份、窗口、完整候选与独立复演全部匹配才能核销。

### 样本容量与预检峰值

按[数量推导](spot_next_open_2026_12_01_recertification.md#样本数量与执行事实)重新核对本批数量边界。两组数量过滤同时适用，按 0.00001 BTC 的步长，市价上限变为 23,886,278 个步长。可执行的最低看多开盘价仍为 59,367.90 USDT。冻结本金、滑点和手续费不变，首次买入 16,823 步后结余 0.55123133 USDT，16,824 步则差 0.04316021 USDT。最小名义额排除 1 至 8 步。因此 9 至 16,823 步仍是该日从空仓开始出现成交的必要条件。不得据此排除其他目标量的准备、未成交或拒绝记录。

**窗口与拒单的共同约束。** `r12-window-bound` 从官方收盘价整数分出发，对 2/3、2/4、3/4 各自的每个连续窗口重新预热。按 `快线和 × 慢线长度` 与 `慢线和 × 快线长度` 比较，排除最后一根无后继开盘的信号。三组均无平局，分别核对 1,034,641、1,033,203、1,033,203 个窗口。每窗以空仓开始，按看多与清仓的目标变化次数计算完全可成交时的笔数。首次看多计一次，首次清仓不计。每个同向信号段最多完成一笔，拒绝后允许在后续开盘重算。三组分别至多 523、370、412 笔。

按[开盘处理](../../crates/runtime/src/trading/finite_owner.rs)，每个可执行信号至多有一次开盘处理。对长度 n、慢线长度 s 的上述窗口，成交和开盘拒单之和不超过 n − s。对只可能因买入资金不足被拒、持仓可正常整笔卖出的路径，每个看多信号对应下一根的持仓收盘或一次买入拒绝，二者互斥。因而持仓收盘次数加资金不足拒单数依次至多 702、707、703。若卖出也可能被拒，不能套用该持仓上界。以上枚举覆盖信号窗口，没有枚举每个窗口的全部订单数量和业务身份。

在上文的同一冻结源码和同一 `spot_day` 可执行文件上，`r12-linux-golden`、`r12-g16-length`、`r12-g16-funds` 和 `r12-g16-ranges` 分别保留每次原始报告。均使用本批规则、官方 1,440 根和完整独立复演。`r12-independent-economics` 先按整数和分数运算逐根推导十组预期，再核对实际成交、拒绝数量和首次拒绝位置、现金、费用、期末权益和留存事实数。下表拒单全部为资金不足。最后五列单位为字节，前四项加根对象的 92 字节得到总长。`r12-g16-parts` 核对了该等式、协议条数和来源步骤。协议、场所来源和检查点已经包含在因果证据内。

| 均线 | 目标 BTC | 成交 | 拒单 | 执行事件 | 经济结果 | 收盘曲线 | 因果证据 | 完成正文 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2/3 | 0.00009 | 523 | 0 | 32,656,647 | 35,905,746 | 292,339 | 12,174,622 | 81,029,446 |
| 2/3 | 0.01 | 523 | 0 | 32,655,574 | 35,921,991 | 292,347 | 12,176,400 | 81,046,404 |
| 2/3 | 0.1 | 523 | 0 | 32,656,634 | 35,944,304 | 292,347 | 12,178,259 | 81,071,636 |
| 2/3 | 0.10226 | 523 | 0 | 32,670,534 | 35,961,306 | 292,347 | 12,179,685 | 81,103,964 |
| 2/4 | 0.01 | 370 | 0 | 23,835,734 | 26,632,815 | 292,016 | 9,354,156 | 60,114,813 |
| 2/4 | 0.11662 | 370 | 0 | 23,847,461 | 26,670,276 | 292,016 | 9,356,777 | 60,166,622 |
| 2/4 | 0.168 | 2 | 706 | 18,984,542 | 140,710 | 284,971 | 1,279,972 | 20,690,287 |
| 2/4 | 0.16844 | 0 | 707 | 18,900,306 | 11,868 | 276,481 | 1,242,657 | 20,431,404 |
| 3/4 | 0.01 | 412 | 0 | 26,260,247 | 29,165,702 | 292,118 | 10,123,324 | 65,841,483 |
| 3/4 | 0.11286 | 412 | 0 | 26,272,851 | 29,202,851 | 292,118 | 10,126,081 | 65,893,993 |

**中间计量与最终长度。** [来源编码](../../crates/broker/src/source_recovery.rs)用 [encode_record](../../crates/json/src/encode.rs) 写入可按原值重开的紧凑 JSON，数字和保留键受[记录校验](../../crates/json/src/record.rs)约束。对原值重开后长度不变的路径，记来源长度为 S，九个独立值的长度和为 V，协议条数为 k，协议各项长度和为 P。[完成编码器](../../crates/runtime/src/trading/backtest/completion.rs)先计 S 和含 10 字节标点的九元组，依次计入协议的非负前缀，再扣回原 S 并计入重开后的 S。故这些计量最大为 `S + V + 10 + P`。最终长度为 `S + V + P + 216 + max(k − 1, 0)`。`r12-g16-envelope` 用单字节值独立核算固定部分，并覆盖 0、1、2、14、343、3,661 条协议。216 包含因果对象、协议数组、根对象的键和标点及版本号，与表内仅根对象的 92 口径不同。

本批最大样本为 2/3、0.10226 BTC。其 3,661 条协议共 4,065,910 字节，4,450 个来源步骤所在的来源正文为 3,921,112 字节，账户检查点为 3,908,955 字节。最终长度比上述中间计量多 3,866 字节。目标量改为 0.01 BTC 后，成交笔数相同，最终长度短 57,560 字节。资金不足的两组也分别保留了 9 条和 0 条执行事实，预检峰值为 10 条和 1 条。

### 买卖都可能被拒时的条数上界

[目标换算](../../crates/runtime/src/trading/callback.rs)只对目标与实际持仓的差额下单。[开盘处理](../../crates/runtime/src/trading/finite_owner.rs)在拒绝时不发生交易，成交时核对整笔数量。[拒绝分类](../../crates/runtime/src/trading/backtest/next_open.rs)只把买入资金不足单列，其余风险拒绝不能按卖出成功计。对本批固定正目标和零目标，可以把持仓记为 1 或 0。下面允许每次有意图时任意选择成交或拒绝，以覆盖两侧风险拒绝，不声称每种选择都能在正式规则下发生。

从空仓、零成交开始。每次按上一根收盘信号处理下一开盘，记累计成交为 t，拒单为 r，持仓收盘为 h。开盘前持仓为 t 除以 2 的余数。目标相同只保留原持仓。目标不同则分两支，拒绝时 r 加一并保留持仓，成交时 t 加一并切换持仓。每支分别将开盘后的持仓加到 h。按相同 t 合并，分别保留 r、h、r+h 的最大值。未来允许的转移只取决于持仓和下一信号，因此这三列可以分别取最大值，不能把三列拼成一条实际轨迹。

任一子窗口预热完成后使用整日信号的连续片段。把片段向前补到整日时，允许拒绝此前所有买入使片段仍从空仓起步。片段结束后允许拒绝所有新意图，已取得的 t 不变，r 与 h 均不减。因此整日计算也给出每个子窗口的上界。用[事件编码](../../crates/runtime/src/trading/backtest/playback.rs)和[原分项公式](spot_next_open_2026_12_01_recertification.md#完成正文的字节计量)，对每个 t 先算留存执行事实 e = 4t + h，再求最大值。外层事件 m = 2n + e + 1。末列含数组标点、序号及外层键，不含各事件 body。

| 均线 | t 上界 | r 上界 | t+r 上界 | h 上界 | h+r 上界 | e 上界 | m 上界 | 事件外层字节上界 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2/3 | 523 | 1,035 | 1,433 | 1,433 | 2,164 | 3,264 | 6,145 | 388,618 |
| 2/4 | 370 | 1,108 | 1,433 | 1,433 | 2,159 | 2,728 | 5,609 | 353,242 |
| 3/4 | 412 | 1,100 | 1,432 | 1,432 | 2,161 | 2,874 | 5,755 | 362,878 |

`r12-g16-risk-bound` 对长度 0 至 9 的全部 1,023 个二值序列逐条枚举分支，按成交数核对三个最大值。随后从官方收盘价重算三组信号，核对上表，并检查前述 13 份实测报告均满足各自窗口和成交数下的三个上界。未用这些报告拟合上界。

### 正式身份与市场规则拒单的长度

以下字节数按紧凑 UTF-8 JSON 计，值的引号和对象内标点均已包括。`r12-g16-identity-widths` 复算固定规则指纹、全部开盘价范围、对象键和各值的最大宽度。只覆盖这批官方日、同一规则和手工双均线策略。

- [手工准备](../../src/admission/backtest/preparation.rs)把行情修订摘要作为 `data_version`。经[准入校验](../../src/admission/backtest.rs)后该值为 64 个小写十六进制字符。[基准使用的归档版本](../../plugs/onlyalpha-data-source-binance/src/spot_archive.rs)为 35 字节的 `BINANCE_SPOT_BTCUSDT_KLINE_1M_CSV@2`。同一行数和序号下，每次直接写入该字段增加 29 字节。行数、序号均至多四位时，[Source 和开盘投影](../../crates/runtime/src/trading/backtest/inputs.rs)在正式路径分别至多 366 和 559 字节，基准路径分别至多 337 和 530 字节。
- [Worker 重开](../../src/worker/spot.rs)核对 36 字节 UUID，[装配](../../src/worker/spot/calculation.rs)将其传入 [Scope](../../crates/broker/src/model.rs)。[基准](../../plugs/onlyalpha-data-source-binance/benches/spot_day.rs)使用 14 字节的 `spot-day-bench`。两个 Scope 的长度分别为 228、206 字节。只计直接出现的值，二者经过哈希后同为 64 字节。不能把 22 和 29 各加一次就当作整份正文的差额。
- [策略定义](../../crates/strategy/src/definition.rs)按[规范十进制](../../crates/strategy/src/callback.rs)限制有效数字和整数展开位数，规范化后最多 28 位有效数字、12 位小数。[标的步长](../../plugs/onlyalpha-market-crypto/src/instrument.rs)及[数量构造](../../crates/domain/src/value.rs)进一步要求目标不超过五位小数，超精度直接失败。正目标小于 10²⁸，按五位小数表示最多 34 字节。原始开盘价为五位整数、至多两位小数，乘冻结系数后小于 10⁵，至多六位小数。由[价量乘积](../../crates/wasm-host/src/spot_market/fee.rs)得到的普通十进制原文最多 33 位整数、一个小数点、11 位小数。该上界允许各项同时取最大宽度，不要求这种组合可以成交。
- [收盘信号](../../crates/runtime/src/trading/backtest/callback.rs)按较长的 SELL、四位序号、19 位时标和上述数量计，最多 429 字节。包含未执行末信号的 END 正文最多 576 字节。单独的 `NO_PENDING` 正文为 23 字节。
- [规则快照](../../crates/wasm-host/src/spot_market.rs)为 5,410 字节。[市场规则拒绝](../../plugs/onlyalpha-market-crypto/src/spot.rs)按最长原因 `MARKET_LOT_SIZE` 逐处计入，规则判定最多 5,841 字节，含该判定的 admission 最多 5,926 字节。再计信号、开盘投影、执行价、状态、原因和对象标点，单条此类 OPEN 正文最多 7,091 字节。若每次意图都被市场规则拒绝，初始空仓始终不变，只有看多时有意图。三组最多分别为 702、707、703 次，按 `7091 × 次数 + 23 × (1440 − 次数)` 得全部 OPEN 正文分别至多 4,994,856、5,030,196、5,001,924 字节。资金不足及其他风控拒绝发生在市场规则接受后，保留完整费用和预留依据，不能套用这个长度。

### 完成正文中重复身份的实测开销

`r13-g16-raw` 和 `r13-g16-flat` 使用同一份 Linux [spot_day](../../plugs/onlyalpha-data-source-binance/benches/spot_day.rs) 基准程序，SHA-256 为 `40623d7232148733878c902cedc35f06d792683dc19d597b1f613fb2231200ec`。四份正文均经独立复演。前三份再按 `r13-g16-copy-counts` 解析、逐字节重新编码并核对原始长度，统计直接写入的两个身份。最后一列仅按相同行数、排列和内容，将每次 Scope 内身份加 22 字节、每次行情版本加 29 字节。

| 分钟数 | 目标 BTC | 成交 | 资金不足 | 实测字节 | 运行身份次数 | 行情版本次数 | 仅调整身份宽度的估算字节 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 136 | 0.01 | 49 | 0 | 7,551,933 | 8,555 | 49 | 7,741,564 |
| 1,440 | 0.168 | 2 | 706 | 20,690,287 | 9,527 | 708 | 20,920,413 |
| 1,440 | 0.01 | 523 | 0 | 81,046,404 | 91,577 | 523 | 83,076,265 |
| 1,440 | 0.16844 | 0 | 707 | 20,431,404 | 未统计 | 未统计 | 未估算 |

523 笔样本的事件、经济结果、账户检查点、协议记录、来源五项值分别占 32,655,574、35,921,991、3,905,687、4,069,572、3,921,112 字节。按 `r13-g16-day-control` 复算，剩余 572,468 字节包括收盘曲线、权益点、执行绑定等其他内容及外层键和标点。只换身份宽度增加 2,029,861 字节。该次执行、收尾和独立验证分别耗时 6.813、8.957、8.982 秒，基准全程 27.443 秒，未包含实库 Worker 的认领、续租或接管。

上表为指定样本的量级估算，不能推导合法历史的累计上限，也不能代替实际 Worker、双映像和独立认证。按[合法历史增长与故障分类](../testing.md#合法历史增长与故障分类)核对分段、重开和独立复演。
