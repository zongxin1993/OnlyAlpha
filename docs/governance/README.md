# 工程规范与宪章核验

[项目宪章](../../PROJECT_CONSTITUTION.md)规定产品目标、权限与不可变约束。[工程指南](../../AGENTS.md#1-阅读顺序与规范冲突)规定阅读顺序和冲突处理。架构与公开契约、已接受的 ADR、路线图、任务约定依次受上位规范约束。源码和测试只能证明当前实现。

普通工程变更不得修改宪章或[固定指纹](PROJECT_CONSTITUTION.sha256)。任务与宪章冲突时停止受影响的工作，报告 `PLAN_CONFLICT` 和所需决定。只有仓库负责人在普通开发流程之外作出的明确治理决定才能改变宪章。Git 写权限和 [CODEOWNERS 归属](../../.github/CODEOWNERS)不授予修改宪章的权限。

## 提交前核验

在仓库根目录对照本次开发基线分别检查文件内容和版本差异。以下命令适用于已获取远端主线的 Linux 环境。

```sh
sha256sum -c docs/governance/PROJECT_CONSTITUTION.sha256
git diff --exit-code origin/master -- PROJECT_CONSTITUTION.md docs/governance/PROJECT_CONSTITUTION.sha256
```

第一项检查正文是否匹配固定指纹。第二项检查正文和指纹是否与开发基线一致，防止同时改动两份文件后仅凭摘要匹配放行。任一检查失败都须先核实差异，禁止通过重新生成指纹消除异常。
