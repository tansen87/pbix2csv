# pbix2csv

直读本地 `.pbix` 文件, 把每张表导出成严格正确的 CSV.不依赖 Power BI Desktop、不依赖 .NET / ADOMD、不走 XMLA 协议.

- 设计文档: [`docs/DESIGN.md`](docs/DESIGN.md)
- 历史: `docs/archive/`(v1 多路线评估, 含 DaxStudio 导出慢的根因分析)

## 为什么不用现成工具

DaxStudio 的整模型导出按 `TOPNSKIP` 1 万行一批反复扫表, 且逐单元格走 `GetFieldType()` + 装箱 + CsvHelper；导出极慢.同时它对含分隔符、CR/LF、TAB、双引号的字段处理不够稳, 会错行.

本项目的目标只有两条: **不错行**、**够快**.

输出契约另有一条: **所有列一律按文本输出**(CSV 本来就没有类型, 类型交给下游自己推断), 因此不带 locale、不带千分位、日期固定 `yyyy-MM-dd HH:mm:ss`、小数点固定 `.`；编码固定 UTF-8 无 BOM.细节见设计文档 3.8.

## 形态

- **core**: 解析与 CSV 写出, 纯逻辑, 不依赖 UI.
- **cli**: 脚本化、批量跑.
- **gui**: `gpui-kit` 桌面应用(拖入 pbix → 选表 → 进度 → 打开目录).

## 现状

设计阶段, 尚无代码.推进顺序见 `docs/DESIGN.md` 第 7 节(S0 探针 → S1 XPress9 → … → S9 GUI).