# pbix2csv

直读本地 `.pbix` 文件, 把每张表导出成严格正确的 CSV. 不依赖 Power BI Desktop、不依赖 .NET / ADOMD、不走 XMLA 协议.

- 设计文档: [`docs/DESIGN.md`](docs/DESIGN.md)
- 历史: `docs/archive/`(v1 多路线评估, 含 DaxStudio 导出慢的根因分析)

## 为什么不用现成工具

DaxStudio 的整模型导出按 `TOPNSKIP` 1 万行一批反复扫表, 且逐单元格走 `GetFieldType()` + 装箱 + CsvHelper; 导出极慢. 同时它对含分隔符、CR/LF、TAB、双引号的字段处理不够稳, 会错行.

本项目的目标只有两条: **不错行**、**够快**.

输出契约另有一条: **所有列一律按文本输出** (CSV 本来就没有类型, 类型交给下游自己推断), 因此不带 locale、不带千分位、日期固定 `yyyy-MM-dd HH:mm:ss`、小数点固定 `.`; 编码固定 UTF-8 无 BOM.细节见设计文档 3.8.

## 形态

- **core**: 解析与 CSV 写出, 纯逻辑, 不依赖 UI.
- **cli**: 脚本化、批量跑.
- **gui**: `CPUI` 桌面应用(选 pbix → 勾表 → 导出), 一次可以导出多张表, 文件写在 pbix 同目录的 `p2c_表名.csv`, 同名旧文件会被覆盖. 纯 CPU 渲染, 不依赖 GPU / 显卡驱动 / WebView2.

## 怎么跑

需要 **Rust 1.100 以上的 stable**. 仓库根的 `rust-toolchain.toml` 已经钉住 `stable`.

```sh
# CLI
cargo run -p pbix2csv-cli -- list  testdata\small.pbix
cargo run -p pbix2csv-cli -- export testdata\small.pbix --table GL_TEST -o out.csv --verify
cargo run -p pbix2csv-cli -- export testdata\small.pbix --tables all -o out --format parquet --verify
cargo run -p pbix2csv-cli -- export testdata\small.pbix testdata\s6_types.pbix --tables all -o out --verify

# 桌面端 (建议 release, debug 下字典解码慢一两个数量级)
cargo run --release -p pbix2csv-gui
```

CLI 的 `--verify` 会重读输出校验行数/列数/sha256, 并在输出文件旁写 `<文件名>.manifest.json`; 多表或批量导出时 `-o` 是输出目录, 多个 pbix 会各自放进 `<pbix 文件名>/` 子目录. 解压缓存与 GUI 共用软件同目录的 `cache`, 可用 `--no-cache` 关闭.