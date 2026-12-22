# Backend 3.3 Linux 全库单测实测对比

## 范围和依据

执行会话 `01a29b0e-3f81-76a3-ab4e-97344673325f` 仅在原生工作树 `/Volumes/workspace/CodexWorkSpace/95a9/OnlyAlpha` 取证。HEAD 为 `c1925c2f181036743bd6adf6e37cc6cc1dc8a656`。保留已经复审通过的调度改动，登记前源码快照为 `4ded39a7536fd4ed9b7deb791ca35f80c7ba371434b40353ad4567d17479086e`。本次只新增本地计划记录，不改调度器、用例、断言、构建配置或历史证据。主库只读，不提交、不推送。Constitution Impact 为 NO。

依据 [GrillMe 记录](2026-12-22-w33-linux-full-measure.grill.json)、[验收条款](2026-12-22-w33-linux-full-measure.acceptance.json)、[检查清单](2026-12-22-w33-linux-full-measure.checks.json)、[工程指南第 4 节](../../../AGENTS.md#4-测试与验收)、[测试规范](../../testing.md#单元测试) 和 [ADR 0159](../../adr/0159-linux-container-deployment-and-verification.md)。负责人明确指定单次 Linux 全库单测，不启动数据库、集成测试、API、MCP 测试或整个阶段验收。

## 执行和核对

1. **W33-FULL-RUN**。本会话在批准与独立预审后执行一次 Guard 检查清单。先严格检查条款和受保护路径的 Git 差异。沿用现有 Mac 编排和 Docker Linux ARM64 离线无凭据环境，Python 3.12，保留最小环境、`CARGO_BUILD_JOBS=1` 和 `RUST_TEST_THREADS=1`。在工作树根目录仅运行一次 `python3 -B scripts/unit_tests.py --linux`，无选择参数，保留完整交易长例。以检查入口的输出锁、冻结源码、Cargo 特性分组、工件校验、串行发现和按库双进程执行为准。末项核对工作树。
2. **W33-FULL-CASES**。旧批次为 Guard `68925ae327be0adda534529b9e5bd8b5` 的第 11 项，原始记录 `/Users/zongxin/.local/state/mycodexconfig/guard/logs/d4f4fbbe0fcf79b9817f1103ba500a09b75d3af8b84558ec35157ab70ae6ce36-68925ae327be0adda534529b9e5bd8b5-10.json`。已从 29 库的 1401 条成功记录复核基线。按包名与完整用例名组成键，分别从旧逐库输出和新原始 stdout 读取所有逐例结果，逐键比较出现次数。检查库集合、每库发现数、选择数、运行数、通过数、唯一汇总与总数。缺失、重复、额外、失败、忽略、过滤均须为零。即使总数相同，换名或重复抵消漏项也须报告差异。
3. **W33-FULL-PROOF**。执行会话只读对照新 Guard 原始输出、退出状态和 `target/phase33-linux/units-*/` 的 29 对 stdout、stderr。核对各库唯一退出记录、单线程参数、Runtime 首批、各库工件 SHA-256 与缓存状态。按单调时钟的半开区间计算进程并发峰值，验证两库确有重叠且未超额。独立复审者核对本批实际来源和日志，不再运行全库。
4. **W33-FULL-TIME**。两批均取 `单元测试入口总用时`，包含准备、发现、构建、执行、核对及收尾。旧值 B 为 729.095655 秒，29 库全部命中缓存。新值 T 来自本轮日志。报告 B−T 秒、(B−T)/B × 100% 的耗时降幅和 B/T 的加速倍数，保留负值。逐库重叠时间不累加为总耗时。披露工件或缓存差异及单次对比的局限，不把结果推广为阶段总耗时。
5. **W33-FULL-STOP**。从本次执行检查开始按 1800 秒硬上限计时。全库命令最多 1710 秒，其他三条各最多 10 秒，另留至少 60 秒用于停派和收尾。跟踪原命令和进程，超时前预留清理时间。真实资源危急、失联、失败、超时或叫停时停止，保留原始日志及未决状态。缺证、清单异常或结果不符不得宣称通过。不重跑、不扩大范围、不调整上限。
