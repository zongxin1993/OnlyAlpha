# 本地冻结 Bar 数据源

## 目的与职责

本插件将受保护配置选中的 CSV、JSONL 或 Parquet 文件转换为单标的、固定分钟周期的已闭合 LAST／RAW Bar。每行保留事件时间、可见时间、原修订、精度和上游事实身份。

## 边界与依赖

宿主在获准目录打开并冻结文件，将有限字节交给零导入的[执行组件](frozen-component/README.md)和[核验组件](frozen-verifier/README.md)。插件依赖已锁定的 Arrow／Parquet、OnlyAlpha 领域类型、严格 JSON 读者及冻结行情客体绑定。受保护配置由部署方固定文件 SHA-256、上游原件集合及其规范投影。发布方须独立验证原件与该投影的关系。配置来自调用者自报时不能建立上游出处。

## 公开接口

[冻结行情 WIT](../../contracts/wasm/v3/frozen-source.wit) 的两个独立 world 接收相同配置和请求。配置包含整数 `schema_version=1`、`format`（CSV、JSONL、PARQUET）、`instrument`、`minutes`、`start_ms`、`end_ms`、`objects` 和 `source_manifest`。整份文件的开盘轴采用 UTC 半开区间。请求可以选择其中完整的分钟子窗。`objects` 按角色固定小写 SHA-256，包含 `file`、`canonical_facts` 和上游原件 `upstream_*`。`source_manifest` 声明 `source_id`、`data_version`、`provider`、`venue`、`market`、`calendar_fingerprint`、`source_definition`、`content_sha256`。最后一个摘要覆盖整个 `canonical_facts`，每行按原顺序连接 32 字节事实 ID 和 32 字节规范 Bar 正文 SHA-256。规范 Bar 使用领域 `to_record` 的紧凑 JSON 编码。

文件 V1 的列顺序如下。

```text
source_id,data_version,instrument,minutes,price_kind,adjustment,start_us,end_us,event_us,visible_us,closed,revision,price_precision,quantity_precision,open,high,low,close,volume,quote_volume,trade_count,fact_id
```

- CSV 首行为上列精确表头。每个字段可用双引号包围，字段内部的双引号重复一次。使用 UTF-8、LF 或 CRLF。每条记录占一行。十进制文本使用非负普通十进制表示，时间为 UTC Unix 微秒整数。JSONL 使用相同键名，各值均为字符串，单行一个完整对象。
- Parquet 使用同序、必填的扁平列和无压缩编码，名称、非空与逻辑类型都参与校验。四个时间列为 UTC 微秒 Timestamp，closed 为 Boolean。minutes、revision、price_precision、quantity_precision、trade_count 为 Int64。OHLC 和 volume 为 Decimal128(38,8)，quote_volume 为 Decimal128(38,16)，其余列为 Utf8。嵌入式 Arrow metadata 不参与解释。
- 行内 price_kind 为 LAST，adjustment 为 RAW，closed 为 true。规范 OHLC 与数量保留声明精度。quote_volume 的领域精度为价格和数量精度之和，文件列的固定标度只表示物理编码。每行都核对范围、所属来源和原投影，不完整、超限或不一致返回错误。

## 状态与生命周期

执行和核验使用隔离实例，各自按冻结清单重开文件，保持独立的页序、行号与结束状态。单次请求最多 1,440 根 Bar，按每页最多 8 行读取。文件、规范投影与上游原件共用 8 MiB 上限。安装配置或文件发生变化时重新发布修订。

## 使用与验证

在仓库根目录运行 `python3 scripts/plug_tests.py --package onlyalpha-data-source-local`，通过[插件测试入口](../../docs/plugin_testing.md)验证 [CSV 引号边界和本地来源身份](src/tests/frozen.rs)。

用仓库工具链为 `wasm32-unknown-unknown` 以 release 构建 `onlyalpha-data-source-local-frozen-component`、`onlyalpha-data-source-local-frozen-verifier`，分别将核心模块编码为 Component Model 工件。由部署配置钉住两份工件的摘要，再经 [FrozenSource](../../crates/wasm-host/src/frozen_source.rs) 装载与查询。[格式解析](src/frozen.rs) · [Parquet 逻辑类型核验](src/parquet.rs)

本地自有行情可以仅授予 `file` 原件，配置里省略 `content_sha256`。此时 `provider=LOCAL`、`data_version=ONLYALPHA_LOCAL_BAR@1`。来源 ID 为紧凑 JSON 数组 `["ONLYALPHA_LOCAL_BAR_SOURCE_V1",venue,market,source_definition]` 的 SHA-256。每行事实 ID 为 `["ONLYALPHA_LOCAL_BAR_FACT_V1",source_id,data_version,规范 Bar 正文]` 的 SHA-256。外部来源须采用前述带上游原件和独立规范投影的配置。
