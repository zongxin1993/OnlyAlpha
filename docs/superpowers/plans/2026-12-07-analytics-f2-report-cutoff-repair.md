# Analytics F2 逐券收益截止诊断修复

本计划承接[已批准的 F2 接入计划](2026-12-07-analytics-f2-csi300-benchmark-and-total-return.md)和 F2-A4。沿用该计划的业务边界、验收用例和[单测入口](2026-12-07-analytics-f2-csi300-benchmark-and-total-return-checks.json)。原计划的三轮代码审查已结束，本次申请修复 `F2-CODE-06` 后再进行一次独立代码审查。

## 行为和修改范围

逐券整行已证晚于报告截止取得，但原始收盘组成回执缺取得时间时，当前投影会丢弃整行取得时点。收益仍被省略，现行公开读取路径和公司事项诊断把原因归为 `MissingAcquisition`。根据 F2-A4 和[现行截止判定](../../../crates/backtest-analysis/src/sources.rs#L438)，独立可证的截止越界应报告 `OutsideCutoff`。

在 Tushare 插件的[逐券收益归档](../../../plugs/onlyalpha-data-source-tushare/src/asset_return_archive.rs#L519)共用时序投影中保留已证晚到的整行取得凭证，供数值和公司事项诊断复用。采用数值仍需齐全的取得凭证和截止内证明。延续已证错配拒绝、原件绑定及截止内缺证处理。宪章影响限于只读归因的截止语义，无需调整正式事实归属、公开契约或外部数据权限。

## 复验和交付

- 在现有逐券收益单测补配对回归。使用已确认的两端 RAW 收盘、公司事项及整行回执，保持 `known_at` 在截止内，将整行取得设为截止后一纳秒并置空收盘回执取得时间。分别断言公开读取的收益缺项和公司事项诊断均返回 `OutsideCutoff`，且不产生对应收益或提前披露公司事项诊断。保留同形截止内缺取得时的 `MissingAcquisition` 和齐证时的原有输出。
- 审批后先完成独立计划审查，再修复并在隔离工作树 `codex/analytics-foundation` 上用 macOS arm64 原生运行 `python3 scripts/unit_tests.py`。单测通过后，绑定当前源码与原始日志，进行一次独立代码审查，核对并关闭 `F2-CODE-06`。本轮代码审查如仍阻塞，保留证据并停止。
- 独立代码审查通过且守卫缺项为空后，按原计划在本地提交 F2 实现。真实供应商验证继续待证，沿用两个 README 的验证说明。
