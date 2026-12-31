# 因子研究输入准备

研究准备把已确认的研究意图、不可变因子版本、精确参数、实际执行工件与数据范围绑定在一起。[因子发布](private-factor-authoring.md)、[构建与参数认证](factor-program.md)、研究授权、作业受理和结果发布分别核验。提案、草稿、图表预览和预检成功均不能替代正式事实。

## 定义与授权

1. 检查已确认的提案、发布命令与回执，按确切版本核对表达式、参数、注册表和输入定义。原版本缺失、内容变化或构建不匹配时停止，不能改用最新版本。
2. 由 [Calculation](../crates/calculation/README.md) 编译声明式因子。因子只读取在对应时点已可见的数据。预测区间的未来信息只用于独立的研究标签。
3. 明确展示研究假设、样本、预热、标签、来源、预算及权限。按[对话研究契约](conversational-factor-research.md)单独确认研究。准备时复核授权和输入，不能从此前确认因子推断已同意执行研究。

## 连续多段研究

[HTTP 和 MCP](architecture/product-transport-contracts.md#因子详情与研究范围)统一使用有序 `sources` 数组，单段也必须传一项。逐项复制研究行情目录中的 `source_revision_fingerprint` 和 `source_scope`。同一市场、标的、来源、数据版本和构造规则下，按原开盘区间无缝衔接，允许各段绑定各自的接入修订。重叠、缺口、乱序、重复修订、缺少任一授权或原件都不能拼接。复用原命令时连同顺序一起核对。单段沿用原修订指纹，多段的组合摘要只标识本次有序选择。

所有段形成一个 Dataset。总行数含预热最多 32,768 行，仍需满足实际原件、目录、冻结记录和传输字节预算。只在首段开始前计算一次所需历史。预热行占用原始行情，首个观察时刻取预热后第一根的闭合时刻。标签可跨日，末尾缺失保留 null，不另取窗口外行情。整个观察窗按行数等分，奇数时后段多一行。每段最多 16,384 行，较长段行数乘 `sampling.replicates` 不得超过 8,388,608，超限请求直接拒绝。单段达到 16,384 行时最多重采样 512 次。四项比较族在 95% 置信度下无法据此给出区间，仍交付可用点估计，区间标为 `TAIL_RESOLUTION`。研究子进程的输入和返回帧分别以 10 MiB 和 8 MiB 为限。

例如用连续三日共 4,320 根一分钟成交柱计算 SMA，取一步标签和长度 5 的期望区块。5 周期预热 4 行，两段各有 2,157 对。20 周期预热 19 行，两段分别有 2,149 和 2,150 对。以上计数以完整、无缺值的成交柱为前提。研究者显式选择每次请求的参数。在 95% 置信度和四项比较族下，3,200 次重采样满足尾部样本要求。若只请求 400 次，即使点估计有效，区间也会标为 `TAIL_RESOLUTION`。

## 两市场的整日研究

当前 [HTTP 和 MCP](architecture/product-transport-contracts.md) 已提供因子校验、单标的研究准备、查重、受理、状态及正式成员查询。因子校验只查已发布修订和精确参数对应的 READY 证书。[Binance 冻结来源](../plugs/onlyalpha-data-source-binance/src/frozen.rs)分别提供现货和 USD-M 线性永续成交柱。同一冻结因子在两个市场分别执行整日研究，与[对应的分钟回测](job-execution-contract.md#双市场分钟回测的冻结与交接)按各自可见的成交柱逐点对账。

### 同一因子和两份输入

只发布一份 `$close` 修订，参数为 `{}`，无需预热。两次研究和[两种分钟回测](manual-backtest-strategy-validation.md#双市场分钟模型)共同核对原确认与发布命令、修订指纹、规范表达式、精确参数、算子注册表、数值规范、程序及对应工件的构建证书。执行映像或构建身份变化时复核相应证书。相同的表达式文本不足以证明同一修订。

| 研究对象 | 唯一因子输入 | 对账对象 |
| --- | --- | --- |
| `BINANCE_SPOT` | `BTCUSDT.BINANCE` 现货成交柱的收盘价 | `BTC_SPOT_MINUTE_BACKTEST_V1` |
| `BINANCE_USDM` | `BTCUSDT-PERP.BINANCE` 合约成交柱的收盘价 | `BTC_USDM_MINUTE_BACKTEST_V1` |

每个市场分别授权、准备、查重、提交和发布，分别持有原准备命令、创建命令、行情修订、Dataset Snapshot 和 Run。通过 `source_revision_fingerprint` 和 `source_scope` 核对封存来源。范围内的市场、标的、构造身份和数据版本取自该修订。不得将回测市场枚举直接写入原来源以改变其含义。永续的普通 MARK、INDEX 和结算记录用于回测估值或结算，不进入 `$close` 或研究标签。

### 可见时间和有效配对

两份样本均按 UTC 开盘时刻选择 `[2026-12-01T00:00Z, 2026-12-02T00:00Z)` 的 1,440 根连续一分钟柱。每根在开盘后 60 秒闭合并可见，研究观察窗为 `[2026-12-01T00:01Z, 2026-12-02T00:01Z)`。最后一根在次日零点可见，不能为补标签读取次日开盘的柱。

冻结 `forecast_bars=1`，研究标签为 `Lead($close, 1) / $close - 1`。完整日样本的 1,440 个因子观察对应 1,439 个非空标签，最后一行标签为 null。按[现行统计方法](adr/0147-time-series-association-and-dependent-uncertainty.md)，先在完整时间轴计算标签，再分别统计开发段和样本外段。

| 样本段 | UTC 观察窗，左闭右开 | 观察数 | 排除的末行 | 完整配对数 |
| --- | --- | ---: | --- | ---: |
| 开发段 | 12 月 1 日 00:01 至 12:01 | 720 | 12:00 的标签依赖样本外首行 | 719 |
| 样本外段 | 12 月 1 日 12:01 至 12 月 2 日 00:01 | 720 | 次日 00:00 缺后继柱 | 719 |

两段合计 1,438 对。开发段末行保留原标签，统计时排除。样本外首行的价格变化可以改变这条跨界标签，不能改变此前可见的因子值、交易决策或开发段入样的配对。每段按预先冻结的抽样参数和比较族分别给出 Pearson、Spearman、区间及诊断。上述数量只说明本次完整样本，不能用来补齐缺行或作为交易准入门槛。

### 正式受理和读回

同一主体在 HTTP 与获准 MCP 上重放同一市场的完整意图和原命令时，只能查到同一回执和 Run。更换来源、样本或因子绑定后复用命令须拒绝。沿用[原权限边界](cli.md#本机-http-与契约导出)，逐次核对凭据的主体和读写权限，MCP 另查启用授权。因子校验核对私有修订归属，研究准备、提交、查询和取消按相应的原行情修订核对来源范围。跨主体校验、无权读取原行情修订或只读凭据提交时，均不得泄露受保护的内容或创建作业。

按原 Run、获胜 Attempt 和发布指纹核对四个正式成员。`CALCULATION_VALUES` 逐点核对时间、收盘价和标签。`STATISTICS` 核对两段计划、有效配对、排除项和统计值。`RESEARCH_REPORT` 核对计划与成员摘要。`CAUSAL_EVIDENCE` 核对快照、标的、预热、因子修订、表达式、计算结果和研究计划。重开原冻结绑定时一并核对来源、认证和输入轴。缺件、指纹错配或未发布时不返回成功报告。

每个市场将研究向量结果与对应回测事件结果按相同来源修订、标的、柱区间和可见时点逐点核对。研究标签不进入交易链。重启后只读查证原发布，禁止重新计算因子或产生另一份结果。

## Explicit input window

The first window planner uses nonnegative UTC event nanoseconds and a fixed bar duration, consistent
with the supported single-instrument Statistics slice. The observation interval is `[start,end)`;
its width must be a positive exact number of bars. Forecast horizon `h` is positive and smaller than
the observation capacity. Calendar/nonuniform bar planning needs its own admitted contract; a fixed
duration here does not certify compatibility with a selected source's calendar/alignment.

Dataset event coverage requested for this Factor is `[start-history*bar,end)`. It includes exactly
the preceding history, without future data beyond the agreed observation end. The first planned
Target is declared close-to-future-close return, so Dataset columns include `close` even for a
constant or volume-only Factor. Target calculation remains a separate Research Evaluation graph;
this requirement does not create a Target Definition, compute returns or feed Target into Feature.

Eligible observation times are strictly before `end-h*bar`; crossing-boundary labels are excluded
as in ADR 0147. The resulting `observation_capacity` and `pair_capacity` are grid capacities, not
actual available rows, complete samples or independent observations. Missingness/quality and actual
statistics are determined later from verified inputs. Boundary overflow/underflow, zero/nonintegral
duration or an impossible horizon fails explicitly; no truncation, clamping, implicit acquisition or
scope widening occurs. Warmup coverage is part of the visible Research proposal requiring the separate
Human authorization before data access/preparation.

The input-window identity binds the exact Factor preparation, Revision, all boundaries, bar spacing,
horizon, columns and capacities under `ONLYALPHA_RESEARCH_FACTOR_INPUT_WINDOW_V1`. It is **not** a
Dataset Snapshot identity, native Source Scope or immutable source proof. Dataset `[start,end)` event
membership and market Source interval-ownership rules must be related explicitly by the materializer;
equal endpoint numbers alone never prove that relation. No DataFrame/query/chart window substitutes
for the owning immutable Dataset, full source lineage and physical proof.

UTC 时间用整数运算转换，保留原始精度，禁止经浮点秒往返。

## Native immutable Dataset boundary

[Backend 物化入口](../src/research_dataset.rs)逐段通过行情存储核对已封存的精确修订、定义、来源范围与构造身份。仅接受单标的、等窗等步长的原生固定周期柱。原区间 `(s,e]` 的闭合时刻对应 Dataset 事件窗 `[s+bar,e+bar)`。物理读取前核对网格、预热、预测终点和行数，读取时累计核对各段原件预算。按原顺序保留每段来源和谱系，重开时重新核对全部修订。

Dataset V2 retains the original 27-column Arrow/Decimal(38,18) schema, length-framed canonical row
content hash, Snapshot fingerprint and materialization-lineage identity. Semantic identity does not
depend on compressed Parquet bytes. Those bytes receive separate physical hashes. Publication uses
protected descriptor-relative paths, a fully synced exclusive staging directory and no-replace
atomic publication. Existing exact content is verified and reused; corrupt or rebound objects are
refused. A crash after publication and before acknowledgement can re-read the same Snapshot and
lineage, without generating another semantic identity. Reads validate schema, row/content identities,
partition bytes, row counts and compressed/logical byte budgets. Native source proof and original
Revision/Manifest/Seal/segment/physical evidence remain in retained provenance.

时间、Decimal 精度与可表示性由所属读取方核对。不得静默截断、舍入或改变来源。未确认发布结果时，通过原物化身份观察并核对，不能生成新身份绕过未决状态。

## Product preparation and deployment owners

部署方负责建立并核实 PostgreSQL、语义库命名空间、受保护的文件根、身份与政策绑定。新部署须在受控条件下成套初始化。已有部署精确重开原件，禁止补建空目录或另选身份绕过缺证。业务进程不得自行签发部署凭据、执行隐式迁移或修补资格原件。见[部署与工件交接](deployment.md)。

准备成功只证明数据、因子、参数和范围满足对应前置条件。正式提交时复核执行授权、不可变输入、原命令、作业和运行代际的关联。处理权限撤销、中断、取消和结果未知时，沿原作业保留核查路径。受理、认领、准备完成与正式发布分别证明，见[有限作业契约](job-execution-contract.md)和[PostgreSQL 发布](postgresql-job-publication.md)。

### Explicit Strategy research owner extension

基础 `ONLYALPHA_FACTOR_RESEARCH_OWNER_PROFILE_V1`、指纹和 `.onlyalpha-semantic-store.json` 保持原样。
原 `source_roots` 映射中的 `research/qualification-decisions` 用于核验空目录。
添加策略证据时沿用同一语义库和 PostgreSQL 绑定，保留已有因子结果、模型和对话数据。

启用手工资格需要先安装不可变的 `.onlyalpha-strategy-research-owner-extension-v1.json`。V1 扩展记录如下。

```json
{
  "schema_version": 1,
  "contract": "ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V1",
  "semantic_store_id": "<original namespace UUID>",
  "base_profile_fingerprint": "<original V1 profile fingerprint>",
  "file_source_extensions": [
    {
      "family": "QUALIFICATION_DECISION",
      "owner": "strategy/qualification-decisions",
      "source_schema_version": 1,
      "enumeration_contract_version": 2
    }
  ],
  "extension_fingerprint": "<canonical fingerprint of the preceding fields>"
}
```

#### 启用手工回测资格来源

先停止旧 Node 写入。由部署方完成 [PostgreSQL 迁移与角色核验](postgresql-job-publication.md)，核对语义库及受保护目录后，在原部署环境依次执行所需的显式操作。PostgreSQL 连接使用既有受保护配置，须显式选择 `sslmode=disable`，不得把 DSN 放进命令行。应用启动、Worker、只读查询和重放都不安装配置。

1. `OnlyAlpha runtime-generation initialize-deployment` 只负责新部署的基础 profile 与原语义库绑定。已绑定的部署保留原身份和全部原件。
2. `OnlyAlpha runtime-generation extend-strategy-research` 负责 V1、两个旧来源目录及 `experimental-backtest/1` 和 `experimental-sim/1`。已提交时只读核验，不安装手工政策。
3. `OnlyAlpha runtime-generation extend-manual-backtest` 是启用枚举 3 的唯一操作。原物理 `AuthoritySession` 持有单写锁，验证迁移账本、原 namespace、profile、V1 和两条政策，按既有顺序取得来源屏障后锁定 PostgreSQL frontier。两个资格文件目录均须为空。首次安装时发现已发布的决定组、单项决定、资格切面、资格决定或无法识别的原件均拒绝。来源日志与当前业务行要双向一致，拒绝漏记、未知或未支持的历史。

第三步在 `research/strategy/qualification-policies/manual-backtest/1/manifest.json` 安装固定政策。门槛为 `MANUAL_STRATEGY_TO_BACKTEST`，仅接受 `STRATEGY_VALIDATION` 的 `strategy.execution_validation_passed EQ 1`，聚合为 ALL，缺证拒绝。签名沿用资格政策的规范编码与域 `onlyalpha.strategy.qualification-policy`。最后同步暂存记录并以不可覆盖方式发布 `research/.onlyalpha-strategy-research-owner-extension-v2.json`。扩展指纹是下列正文去掉自身指纹字段后按规范编码计算的 SHA-256。

```json
{
  "schema_version": 2,
  "contract": "ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V2",
  "semantic_store_id": "<原语义库 UUID>",
  "base_profile_fingerprint": "<原基础 profile 指纹>",
  "v1_extension_fingerprint": "<原 V1 扩展指纹>",
  "policy_fingerprint": "<manual-backtest/1 指纹>",
  "postgres_source_extensions": [
    {
      "family": "QUALIFICATION_DECISION",
      "owner": "public.qualification_command_admission",
      "source_schema_version": 2,
      "enumeration_contract_version": 3
    }
  ],
  "extension_fingerprint": "<扩展指纹>"
}
```

首次部署中断时，只能由同一显式操作核对原阶段并接续。已落盘的政策、暂存内容、语义库和指纹必须完全一致。发布结果不明时先查原标记。已有标记的重入只读复核，缺政策、配置互换、损坏、已有枚举 3 切面或决定却缺标记时均拒绝修补。禁止删除旧记录后重新初始化。旧二进制必须通过迁移账本精确匹配才可写入。

#### 按原日志截止点重开

资格来源只接受枚举 3。采集与重开都核验 V2 扩展及其全部原绑定，并在持锁时检查两处资格目录为空。原决定组的全部 PostgreSQL 切面必须共用同一截止点。按该截止点复算日志前缀与组身份，当前采集还要核对业务行。缺件、错关联、枚举 1、2 或未知版本均拒绝。

手工资格决定只由业务事务在 `qualification_command_admission` 一次写入。触发器用原资格命令 UUID 记录 `QUALIFICATION_DECISION` 的版本、定位及摘要，读取时沿 [原验证、冻结和政策](manual-backtest-strategy-validation.md) 逐条重评。手工资格拒绝不计为 Research 失败。文件只保留部署配置和原证明，不记录新的业务决定。

Run status, original receipt recovery and Human cancellation consume the original committed Run
grant and operational facts; they must remain available independently of current Agent/Source
availability. A complete historical Decision explanation additionally reads the original retained
Novelty Group/witness and original cuts. Missing historical proof is explicitly unavailable, not a
replacement current projection, a scientific failure or certified absence. Original numeric artifacts
remain immutable. Neither operational completion nor a readable metric alone is Qualification.
