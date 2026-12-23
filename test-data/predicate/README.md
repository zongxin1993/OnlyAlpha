# 标量比较参考向量

本目录保存独立计算的真值与数值边界。读取时保留原始文本、空值位置、左右操作数顺序和既定预期，不用被测实现重生成答案。这些文件只描述测试数据，不能据此推断策略接口支持某种表达式或具备交易权限。

| 文件 | 内容 |
| --- | --- |
| [boolean-v1.tsv](boolean-v1.tsv) | 六类布尔与终结操作的真值表。单目操作右侧固定为 `null`。 |
| [integer-refs-v1.tsv](integer-refs-v1.tsv) | 整数双引用比较，包含大整数、两种大小方向、相等值与空值。 |
| [decimal-refs-v1.tsv](decimal-refs-v1.tsv) | 十进制定点数双引用比较，覆盖不同小数位和带符号的零。 |
| [decimal-literal-v1.tsv](decimal-literal-v1.tsv) | 输入与字面量比较。`literal_left` 标明字面量位置。 |
| [integer-literal-v1.tsv](integer-literal-v1.tsv) | 整数输入与字面量的比较及其位置。 |
| [scalar-equality-v1.tsv](scalar-equality-v1.tsv) | 布尔、文本等标量的相等与不等比较。 |

文件使用 UTF-8、LF 换行和制表符分隔。双引用表按左右操作数记录，字面量表用 `literal_left` 指明位置，标量相等表同时保留两类字段。各表的字段顺序见首行，结果为 `true`、`false` 或 `null`。
