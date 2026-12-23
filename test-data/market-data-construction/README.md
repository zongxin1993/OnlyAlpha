# 行情构建参考数据

[模型向量](models-v1.jsonl)给出 recipe1、graph1、requirement1、resolution plan3、identity2 和 compiled lane1 的独立记录。指纹以按键排序的紧凑 JSON 的 UTF-8 字节计算 SHA-256，开高低收、成交量及笔数由独立预期给出。

[操作向量](operations-v1.jsonl)使用受控的上海交易日历，以收盘时刻为逻辑初始化时间。[构建用例](../../crates/market-data-construction/tests/conformance.rs)还在窗口内用新执行器从检查点恢复，核对后续聚合。来源身份、重复输入及不完整恢复的拒绝条件须单独验证。
