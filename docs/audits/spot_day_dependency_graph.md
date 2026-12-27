# 现货整日基准迁移的依赖图复核

[第五阶段](../superpowers/plans/2026-12-09-backend-phase-one.md#第-5-步正式整日闭环重启读回和-demo-清退)要求清退独立回测示例，保留 [spot_day](../../plugs/onlyalpha-data-source-binance/benches/spot_day.rs) 和 [四项归档回放](../../plugs/onlyalpha-data-source-binance/tests/archive_replay.md)。两者都在 Binance 数据源插件的测试宿主内使用已有开发依赖。基准移入该包后，解析根与遍历顺序会改变。原工具链、锁定的第三方版本、市场工件、交易规则、经济金样和成交断言不随目录迁移改变。

## 图身份

以 Rust/Cargo 1.99.1 的隔离构建环境和 `/source` 只读挂载为准。SHA-256 覆盖 Cargo 输出的全部原始字节，包括重复边和末尾换行。历史门禁值 `99517288f7169344256a9f48fb8531c114ac20c9b5da5ea3bdca0a83f025a1c9` 与迁移前已演进的依赖图不同。按合并基线 `36541b1b` 的锁文件在同一环境重新取得旧根的对照图，避免把既有差异归于本次迁移。

| 解析根 | 行数 | 唯一包和版本 | 图 SHA-256 |
| --- | ---: | ---: | --- |
| 原示例 | 861 | 278 | `684c081f6beb0a564fbf38f7c221f4257d7d84fbada57284a949a364af3c7dfb` |
| Binance 数据源 | 863 | 277 | `8caf8b4dca59d922711a47e892e52847d8f78e43876d137013c52abccddc579a` |

逐行剔除段标题后按包名和版本去重。新旧集合的唯一差异是旧图包含独立示例包 0.11.1。新图仍有 29 个工作区包和 248 个外部包，包含虚拟券商、加密市场、Runtime、WASM 宿主、Wasmtime、wit-component 0.263.0 和 serde_json。插件仅增加回放测试特性及目标和基准目标。锁文件仅移除旧包自身条目。

## 锁文件升级后的图身份

[依赖升级 #181](https://github.com/zongxin1993/OnlyAlpha/pull/181) 后，现行原文共 21,411 字节、863 行，SHA-256 为 `aa530519ef55ed5c685c0c58643f94c934eec7f5e8ed63502e42628515f4c9e8`。工作区包和外部包仍分别为 29 和 248 个。对照迁移时的原文，`serde`、`serde_core`、`serde_derive` 从 1.0.229 升至 1.0.230，分别影响 20、8、10 行，`pin-project-lite` 从 0.2.17 升至 0.2.19，影响 9 行。仅还原这 47 处版本号便得到上表中 Binance 数据源的原始摘要。没有其他依赖边、顺序或来源变化。现行检查只接受升级后的完整原文。

## 复核方式

在合并基线的只读源码内以旧示例包为根，在迁移后的只读源码内以 `onlyalpha-data-source-binance` 为根。分别运行下列命令，比较根路径、每条边上的来源和版本、完整图的摘要及包集合差异。

```sh
cargo tree --locked --offline --target aarch64-unknown-linux-musl -p "$package" --prefix none --format '{p}'
```

[依赖图专项](../../tests/support/_backend_checks.py)对每行查验本次锁定原件和实际来源，再比对完整原文。按[测试规范](../testing.md#功能测试与专项验证)执行 `python3 scripts/issue_tests.py --area spot-dependencies --linux`。另用 `python3 scripts/issue_tests.py --linux-check bench` 检查真实基准目标的编译。两者均不作为成交与统计的验收证据。
