# ADR 0085: Research Read Model and Read-only Query/API Boundary

- Status: Accepted
- Date: 2026-08-16

## 查询与结果

正式查询只投影已核验的[研究结果](../research.md)，按确切发布与成员身份读取。查询层不重算统计，不扫描物理存储，不拼接来自不同发布的结果。界面缓存不授予发布、修改或恢复权限。

按 UTC 纳秒过滤时间序列时采用左闭右开区间。翻页游标绑定相同发布、时间范围、排序和筛选。只有严格唯一的事件时间才能单独用作游标。精确时间与十进制值按[传输契约](../architecture/product-transport-contracts.md)交换。缺失、损坏、不可读、身份不符和非法查询必须分别报告，不能修补为空结果。

## Rejected Alternatives

- Direct API access to Dataset, Calculation, Statistics Result, or Research Result Stores would expose the execution plane.
- Reading Parquet in routes would couple transport to physical persistence.
- Offset pagination would not provide the frozen timestamp-cursor contract.
- Decimal JSON numbers would lose exact semantics through float consumers.
- Artifact catalog/search/latest would invent an authority that does not exist.
- Query caching or persisted Query Results would add unnecessary state and recovery ownership.
- Calculating mean IC, ranking, optimization, or new rolling values would create a second analytics plane.
