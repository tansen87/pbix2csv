# pbix2csv 设计方案: 直读 .pbix 导出 CSV

> 状态: v2 设计稿(路线定型: **不连 Power BI Desktop 引擎, 直接解析 .pbix 文件**)
> 目标: 本地 .pbix → 每张表一个严格正确的 CSV;快、稳、可脚本化.
> 上一版(多路线评估 + DaxStudio 慢的源码分析)见 `docs/archive/v1-路线评估与DaxStudio现状分析.md`.

---

## 1. 决策记录

选"直读文件", 意味着接受三个代价、换来三个好处: 

| 放弃 | 换到 |
|---|---|
| 不能跑 DAX(只能按列 dump 表) | 不用开 Desktop, 不用抢那个随机端口 |
| 拿不到 measure、RLS 过滤后的视图 | 没有协议层(DIME / BXML / XPRESS / GSS-API), 不用碰 Microsoft 私有传输 |
| 行序是 VertiPaq 存储序, 与原导入序不同 | 可跨平台、可进 CI、可批量跑一堆 pbix |

还有一个**必须知道的安全含义**: 文件里存的是全量数据, RLS 只存在于引擎的求值阶段.所以直读导出**会绕过行级权限**——工具只应给有文件访问权的人用, CLI 里要有明确提示, 不要做成共享服务.

---

## 2. 格式分层

```
.pbix  (ZIP)
└── DataModel            原始 ZIP 条目, 内含带自身压缩的备份流
    ├── 形态 A: 未压缩 ABF       签名 STREAM_STORAGE_SIGNATURE_)!@#$%^&*(
    ├── 形态 B: XPress9 单线程   签名 "This backup was created using XPress9 compression."
    └── 形态 C: XPress9 多线程   签名 "This backup was created using multithreaded XPrs9."
        ↓ 解压
      ABF 备份
        ├── BackupLogHeader @ offset 72(4 KB)→ 虚拟目录的 offset/size
        ├── VirtualDirectory(路径/大小/偏移 列表)
        └── BackupLog(按 StoragePath 对齐的清单)
        ↓ 展开
      VertiPaq 工作区
        ├── metadata.sqlitedb       语义元数据(表/列/分区/存储映射)
        ├── <Table> (<ID>).tbl/     表数据: 每列一个分区目录
        │     └── *.dictionary  *.hidx  *.idf  *.idfmeta
        ├── H$<Table>.../           列层次结构
        └── R$<Table>.../           关系
```

解析链的**语义中心是 `metadata.sqlitedb`**: 先读它, 拿到"哪个逻辑列对应哪个存储文件、用字典还是值编码、该按什么类型输出", 再去解二进制.反过来做(先猜二进制)几乎不可能对.

---

## 3. 逐层实现规格

### 3.1 ZIP 层

用 `zip` crate 打开, 遍历条目, 重点 `DataModel`(其余 `Report/Layout`、`Metadata`、`DataMashup`、`Settings`、`SecurityBindings`、`Version` 只做展示/诊断).

注意: `DataModel` 可能是 STORED(无压缩)也可能是 DEFLATE;**不要先整体解到内存**, 用流式读取前 102 字节判形态, 再决定后续路径.

### 3.2 形态识别

读前 102 字节, 命中第 2 节三个签名之一.三者终点相同(ABF), 只是前处理不同: 

- A: 直接当 ABF 解析;
- B/C: 先过 XPress9 解压, 再当 ABF 解析;C 在 chunk 流前面多一段"块数/块大小"头部, 适合并行解码.

### 3.3 XPress9 解压(**全项目最大未知, 先做 spike**)

已知的容器结构: 

- 每个 chunk: `uncompressed_size: u32 LE | compressed_size: u32 LE | node`
- node 前 32 字节是 XPress9 头: magic `0x4e86d72a`、原始大小、编码大小、Huffman 表标志位、会话签名、块索引、CRC32;之后才是压缩载荷.

未确认的部分: 载荷到底是 MS-XCA 的 LZ77(社区资料倾向于"XPress9 是 MS-XCA LZ77 外面套了两字段的封装")还是带独立 Huffman 表的变体.

**验证策略(重要, 避免陷进去)**: 

1. 先用 Windows 自带的解压 API(`RtlDecompressBufferEx`, COMPRESSION_FORMAT_XPRESS)当 **oracle**: 拿一个小 pbix, 用它对 chunk 解压, 看 CRC32 是否匹配、解出来的字节流开头是否是 ABF 结构.5 分钟就能知道"是不是纯 LZ77".
2. oracle 通过 → 写纯 Rust 解码器, 逐 chunk 与 oracle 对拍(这是唯一靠谱的验收方式).
3. oracle 不通过 → 说明有独立 Huffman 表, 按 node 头里的标志位与表结构实现, 工作量 +3~5 天.
4. 兜底方案: Windows 下直接调 `RtlDecompressBufferEx`(工具本来就 Windows 优先), 把纯 Rust 解码器当二期优化.

Rust 侧可先试 `ms-compress`(实现了 XPRESS / LZNT1), 能覆盖就不用自己写.

### 3.4 ABF 层

- `BackupLogHeader` 固定在 offset 72, 长 4 KB, 给出虚拟目录的偏移与长度;
- `VirtualDirectory`: 条目化的路径/大小/偏移;
- `BackupLog`: XML 清单, 按 `StoragePath` 与虚拟目录对齐;
- 三者对齐后得到文件日志: `(Path, FileName, StoragePath, Size, OffsetHeader)`, 每条对应工作区里一个真实文件.

实现上不要真的落盘展开(几十 GB 的模型会炸盘), 用"虚拟只读文件系统": 一个 `trait Vfs { fn open(&self, entry) -> impl Read }`, 直接按偏移切片读, `.idf` 的随机访问也不需要临时文件.

### 3.5 工作区布局

- `metadata.sqlitedb`: 普通 SQLite 文件, `rusqlite`(bundled feature)直接打开, 无需展开到磁盘——可以把它也做成 VFS 上的内存/流式读取.
- 表目录 `<Table> (<TableID>).tbl` 下按分区/列分子目录;列存储是四个文件: `.dictionary`(字典, Huffman 压缩)、`.hidx`(哈希索引)、`.idf`(实际数据段)、`.idfmeta`(段元数据).

### 3.6 元数据(sqlitedb)

第一阶段只需要四类信息, `rusqlite` 查出来即可: 

| 需要什么 | 来源 |
|---|---|
| 表清单、表名、是否隐藏 | TMSCHEMA 的表定义 |
| 列清单、列名、DataType、是否隐藏、排序列 | TMSCHEMA 的列定义 |
| 表 → 分区(含增量刷新多分区) | TMSCHEMA 的分区定义 |
| 逻辑列 → 存储路径 / 编码方式 / 字典 ID | TMSCHEMA 的列存储信息 |

读取时**必须排除内部列** `RowNumber`(VertiPaq 的存储位置, 不是用户数据), 并默认过滤隐藏列(`--include-hidden` 打开).

### 3.7 列数据解码

每列的数据在若干 segment 里(segment 是 VertiPaq 的压缩单元, 通常 ≤100 万行): 

1. 读 `.idfmeta` 拿到 segment 清单与每段的位宽/偏移;
2. 解 `.idf` 载荷: **Hybrid RLE + bit packing**(游程 + 定宽/变宽位打包);
3. 把解出的内部 ID 映射成值: 
   - 有字典的列(字符串、高基数字典列): 查 `.dictionary`(Huffman 压缩, 需先整表解出);
   - 值编码列(数值/日期): 按位宽与缩放还原.
4. 按存储类型转成文本(对外统一是 string, 规则见 3.8).

### 3.8 输出契约: 对外一切皆文本

**决策: CSV 的每一列一律输出为字符串, 不区分类型.**

理由就是你那句"CSV 没有数据类型": 任何类型输出到 CSV 都只是"文本 + 下游自己推断".我们擅自输出 `1.5E+3`、`01/02/2024`、或者带括号的负数, 等于把解释权交给了别人的 locale.统一成文本之后, 输出契约变稳定(每格都是字符串)、不用跟下游的格式化规则打架, 代码里也砍掉 double 最短表示、decimal 精度矩阵、bool 风格开关这一整片逻辑.

但要分清两层, **"对外全 string" 不等于 "内部不需要类型"**: 

| 层 | 要类型吗 | 说明 |
|---|---|---|
| 解码(内部 ID → 值) | **要** | Decimal 是缩放整数, 不知道 scale 就会少 4 位小数;DateTime 是刻度不是原值;String 必须查字典 |
| 输出(值 → 文本) | **要, 但只有一种** | 每种存储类型转成它最自然、最无歧义的文本, 不再提供格式开关 |

所以 3.7 的解码完整保留, 3.8 只规定"转成什么文本".规则全部是固定不变式, 绝不跟 locale 走: 

| 存储类型 | 输出文本 | 细节 |
|---|---|---|
| String | 原样 UTF-8 | 空串与 NULL 都落成空字段 |
| Int64 | 十进制整数 | 无千分位、无前导零、负数用 `-` |
| Decimal | 定点小数 | 小数点固定 `.`, 按列 scale 保留尾零(`1.5000`);`--trim-zeros` 去掉 |
| Currency | 定点小数(4 位) | 同上 |
| Double | 最短往返表示 | 走 `ryu`, 不输出科学计数法 |
| Boolean | `true` / `false` | `--bool 1/0` 可切 |
| DateTime | `yyyy-MM-dd HH:mm:ss` | `--datetime iso` 切 `T` 分隔;不带时区 |
| Binary | 空 + 告警 | `--binary base64` 可开 |

空值策略要显式: 默认写空字段(`a,,c`);`--null-text NULL` 可写占位符.开了 `--quote all` 时空值会呈现为 `""`, 与裸空字段在标准解析器里等价——要在下游区分 NULL 和空串, 就靠 `--null-text`.

**代价要提前说清**: 全文本意味着类型判断全部推到下游.pandas / DuckDB 读 CSV 会自动推断, 但推断规则不保证是你要的(`""` 和裸空字段都变 NaN, 纯数字串会变 int/float, `20240101` 可能被当整数).要确定类型, 就在读入时显式指定 dtype, 别靠推断——这也是"CSV 无类型"的固有成本, 不是实现缺陷.

**解码侧的存储细节仍要靠对拍定, 不靠猜**(见第 6 节).DateTime 到底存的是 OLE 双精度还是 int64 刻度、Decimal 的 scale 从哪来, 这两格最容易写错, 而且错了不会报错、只会静默输出错值.

### 3.9 行拼装与内存模型

VertiPaq 是列存, CSV 是行存, 中间必须转置.做法: 

```
for segment in table.segments:          # 通常 100 万行/段
    let cols: Vec<Vec<Value>> = 各列 decode(segment)   # 并行解码, 受 --threads 控制
    for row in 0..segment.rows:
        sink.write_row(row)
    # 段结束即释放, 峰值内存 = 段行数 × 列数 × 平均单元格宽度
```

峰值内存与**表总行数无关**, 只与段大小有关, 这是这条路比"引擎导出"更稳的地方.字符串字典在整表范围内共享, 需要常驻(大文本列是唯一的内存风险点, 可加 `--columns` 做列裁剪).

---

## 4. CSV 写出(你这批脏字段的正面处理)

你确认的四类内容: **和分隔符相同的字符、CR、LF、TAB、双引号**.逐条对应的规则: 

| 字段内容 | 必须做的处理 | 说明 |
|---|---|---|
| 含分隔符(`,`) | 整字段加引号 | 只要加引号, 分隔符冲突在 CSV 语义里就**不再是问题** |
| 含 CR / LF | 整字段加引号 | 这是"错行"的头号元凶: 字段内换行未加引号, 下游按行切就全乱 |
| 含 `"` | 加引号 + 内部 `"` 双写 | |
| 含 TAB | CSV 里合法, 可不加引号 | 只有导出成 TSV 时才致命 → `--format tsv` 时视为需引号 |
| 纯数字/日期 | 可不加引号 | |

**为什么会错行**: 不是字段"有毒", 是写出时漏了引号或漏了转义.所以这不是概率问题, 是确定性可以修好的.

### 4.1 两档引号策略

既然对外一切皆文本(3.8), 引号策略只留两档: 

| | minimal | all(默认) |
|---|---|---|
| 含分隔符 / CR / LF / `"` | 加引号 | 加引号 |
| 普通值 | 不加 | 加 |
| 空值 | 不加 | 加(呈现为 `""`) |

**默认 `all`**: 全字段加引号, 任何分隔符冲突都免疫, Excel / pandas / DuckDB 全部正确解析, 代价只是每字段多 2 字节.这和"一切皆文本"是同一思路的两面——把不确定性从两头都收干净.

**引号字符另有一档**: 标准做法是字段内的 `"` 双写成 `""`; 有些下游(老 BI、按 `split(',')` 自己切的脚本)不认这个约定, 所以 `CsvOptions.quote_to: Option<char>` 允许把字段内的 `"` 换成别的字符, 界面上给的是 `_`. 这是有损的——换完之后 `_` 和原文里的下划线分不出来, 也还原不回引号, 所以默认关, 且在面板里和"引号策略"分成两行两件事:

| 面板上的行 | 控制什么 |
|---|---|
| 引号 | 是否给**每个**字段套引号(`quote_all`) |
| 引号字符 | 字段里的 `"` 双写 / 换成 `_`(`quote_to`) |

### 4.2 兜底: 把换行压平

有些下游(Excel 透视、某些 BI 导入、`splitlines()` 脚本)就是不认引号里的换行.给一个显式开关: 

```
--sanitize none            # 默认, 原样保留(数据保真)
--sanitize space           # CR / LF / TAB → 空格
--sanitize escape          # CR / LF / TAB → \r \n \t 字面量(可逆)
--sanitize unit-sep        # → U+241F 等可见占位符
```

`sanitize` 一旦开启就**不是无损导出**了, CLI 必须在 stderr 打一行提醒, 并写进 manifest.

### 4.3 两道校验

1. **逐行列数断言**: `cells.len() == ncols`, 不匹配立即中断, 把原始行 dump 到 `<file>.bad.log`, 绝不静默错位;
2. **`--verify`**: 写完后重新真解析一遍 CSV(正确处理引号内换行), 核对每行列数与总行数 == 引擎侧行数.

### 4.4 writer

```rust
pub struct CsvSink<W: Write> {
    w: BufWriter<W>,        // 4 MB
    delim: u8,              // b','
    crlf: bool,
    ncols: usize,
    quote_all: bool,        // 默认 true: 全字段加引号
    row: Vec<u8>,           // 复用
}

fn needs_quote(&self, b: &[u8]) -> bool {
    self.quote_all || b.iter().any(|&c| c == b'"' || c == self.delim || c == 13 || c == 10)
}

fn write_row(&mut self, cells: &[&[u8]]) -> io::Result<()> {
    assert_eq!(cells.len(), self.ncols, "column count mismatch");
    self.row.clear();
    for (i, v) in cells.iter().enumerate() {
        if i > 0 { self.row.push(self.delim); }
        if self.needs_quote(v) {
            self.row.push(b'"');
            for &c in *v { if c == b'"' { self.row.push(b'"'); } self.row.push(c); }
            self.row.push(b'"');
        } else {
            self.row.extend_from_slice(v);
        }
    }
    if self.crlf { self.row.push(13); }
    self.row.push(10);
    self.w.write_all(&self.row)   // 一行一次 write, 不是一格一次
}
```

**编码固定 UTF-8(无 BOM), 不做开关**: 使用方明确不需要 Excel, UTF-8 一路到底最省事, 也避免"有没有 BOM"这种隐性差异进到下游.EOL 默认 CRLF(改成 LF 只是习惯问题, 两种都被正常解析器接受).

---

## 5. CLI

```
pbix2csv list   model.pbix                      # 表 / 列 / 行数 / 编码方式, 先看清再导
pbix2csv export model.pbix -o out/
    --tables Sales,Product[,]
    --columns "Sales:ProductKey,Amount"
    --preset plain|flat|minimal
    --quote all|minimal                  # 默认 all
    --eol crlf|lf                        # 默认 crlf
    --sanitize none|space|escape|unit-sep
    --null-text ""                       # 空值占位, 默认空字段
    --trim-zeros                         # Decimal 去掉尾零(默认保留)
    --datetime "yyyy-MM-dd HH:mm:ss"
    --bool true|1
    --delimiter ","
    --include-hidden
    --threads 4
    --verify
    --format csv|tsv|parquet
```

输出编码固定 UTF-8 无 BOM, 没有 `--encoding` 开关.

三个预设, 覆盖 90% 场景: 

- `--preset plain`(默认): `quote=all, eol=crlf, sanitize=none`(无损, 给程序读)
- `--preset flat`: `plain` + `sanitize=space`(给"只认行"的下游, 牺牲换行保对齐)

---

## 6. 验收: 和金标准对拍

格式工作最大的风险是"看起来对".三层对拍, 每层都必须过: 

1. **行数**: `list` 报的行数 == Desktop 里 `EVALUATE ROW("c", COUNTROWS('T'))`;
2. **值集合**: Rust 导出与 `pbixray`(Python, 同一份格式的成熟实现)按文本逐值比对(两边都按 3.8 的规则转换成同一文本), 按行多重集比较(因为行序不同);
3. **抽样人工**: 随机 50 行 × 全部列, 与 Desktop 网格肉眼对, 重点看 DateTime / Currency / 负数 / 空值 / 含引号与换行的字符串.

建议把 1、2 做成一个 `tests/parity.rs`(`#[ignore]` 的手工测试), 任何解码改动都跑一遍.

---

## 7. 里程碑

| 阶段 | 内容 | 估时 | 完成判据 |
|---|---|---|---|
| **S0 探针** | 开 ZIP、识别三种形态、XPress9 chunk 结构 | 0.5 天 | ✅ 已完成: `pbix2csv probe` |
| **S1 XPress9** | 移植 C 参考实现(`xpress9-python`, MIT)+ 容器扫描;单/多线程两种形态 | 2–4 天 | ✅ 已完成: `pbix2csv extract` |
| **S2 ABF** | 虚拟目录 + BackupLog 对齐 + 文件清单 | 1–2 天 | ✅ 已完成: `pbix2csv abf` |
| **S3 元数据** | 表/列/分区/存储映射(sqlitedb) | 2 天 | ✅ 已完成: `pbix2csv list` |
| **S4 数值列** | `.idfmeta` + `.idf`(Hybrid RLE + 位打包), 值编码 `(id + BaseId) / Magnitude` | 3 天 | ✅ 已完成: `pbix2csv col`, 与源 CSV 对拍一致 |
| **S5 字符串列** | 字典(Huffman)+ `.hidx` | 2–3 天 | ✅ 已完成: `pbix2csv col`, 12 列全部与源 CSV 一致 |
| **S6 文本化** | DateTime / bool / 空值 / 尾零与精度的文本规则 | 1 天 | ✅ 已完成: `s6_types.pbix` 22 列 110 格, 仅 20 处差异且全部可解释(见 11.8) |
| **S7 CSV + 校验** | writer、断言、`--verify`、预设 | 2 天 | ✅ 已完成: 1.52 亿行导出 92 秒, 行数精确一致 |
| **S8 工程化** | 多表、并发、进度、manifest、错误信息 | 2–3 天 | 一个目录里 20 个 pbix 批量跑完不中断 |
| **S9 GUI** | gpui-kit 壳: 选文件 → 选表 → 进度 → 结果 | 3–5 天 | ✅ 已完成: 单窗口, 后台线程导出, 与 CLI 输出逐字节一致 |

合计 **4–5.5 周**(单人, 熟悉 Rust 与 GPUI).S1 若 oracle 不通要 +3~5 天;S9 可以随时穿插做(core 稳定后就能接 GUI).

**建议的推进节奏**: S0 → S1 立刻做, 这两步能把"这事能不能成"彻底确认;S2–S4 做完就有一个"能导出数值列"的可演示版本, 可以拿去验证性能假设;S5 是工作量与风险的第二高点.

---

## 8. 风险与未知

1. **XPress9 是最大未知**.缓解: oracle 先行、纯 Rust 后补、Windows API 兜底.
2. **Huffman 字典格式**未公开文档, 需按 node 头标志位实现或用现成内核;这是 S5 的主要风险.
3. **类型细节**(DateTime 存储形态、Currency 缩放、Decimal 精度、空值表示)必须靠对拍定, 不要凭经验写.
4. **行序 ≠ 原序**: VertiPaq 为提升 RLE 压缩会重排行.需要在 README 明确写出来, 否则会被当成 bug.若要稳定顺序, 可加 `--order-by` 做外部排序(多一遍 IO).
5. **多分区**: 增量刷新的表有多个分区, 按存储序拼接;段边界与分区边界不重合时注意行数校验.
6. **新版 PBIX 的 V3 大模型格式**可能改 `DataModel` 布局, 需要版本探测 + 明确报错, 不要静默出错.
7. **加密/受保护/带敏感度标签的文件**读不了 → 明确报"不支持", 别抛晦涩错误.
8. **DirectQuery 模型**: 本地没有数据, 只能导出"空表", `list` 阶段就该提示.
9. **RLS 被绕过**: 见第 1 节, CLI 要有提示.
10. **格式知识来自社区逆向**(pbixray 等公开资料), 不要复制其代码;只用行为与文档做参考, 实现独立写.
11. **全文本输出的固有损失**: CSV 没有类型, 所有列都按字符串落地, 下游要自己转.pandas / DuckDB 会自动推断, 但 `""` 和裸空字段都变 NaN、纯数字串会变数值、`20240101` 可能被当整数——需要确定类型就读入时显式指定 dtype.真要保留类型就直接出 parquet.

---

## 9. 不做的事

- 不跑 DAX、不评估 measure、不做 RLS 求值;
- 不写 pbix、不改模型、不刷新;
- 不做服务端 / 多人共享的导出服务(RLS 被绕过, 见第 1 节);
- 不做云端 XMLA(那是另一个产品, 见 archive 里的 v1).

---

## 10. GUI(gpui-kit)

### 10.1 工程结构

core 必须与 UI 完全解耦, CLI 和 GUI 都只是薄壳: 

```
pbix2csv/                  # workspace
├── crates/core/           # 解析 + CSV 写出 + 进度事件;不依赖 gpui, 不依赖 async 运行时
├── crates/cli/            # clap 薄壳
└── crates/gui/            # gpui-kit 应用
    Cargo.toml  →  gpui-kit = "1.0"
```

**工具链要求**: gpui 0.3 用了 std 里较新的 `mem::DropGuard` 和 `str::trim_prefix`, 1.95 的工具链会直接 E0658 编不过, 需要 **1.100 及以上的 stable**. 仓库根放了 `rust-toolchain.toml`(`channel = "stable"`) 把版本钉住, 否则默认工具链可能还停在旧版本上.

`gpui-kit` 是 GPUI 之上的伞壳(`gpui-base` + `gpui-component` + 资源与主题), `use gpui_kit::*;` 就能拿到 GPUI 本体和 60+ 现成组件(表格、按钮、输入框、对话框、通知等), 不用自己从零搭控件.开窗前必须先 `gpui_kit::init(cx)`.

### 10.2 线程与进度(这是 GUI 唯一的难点)

GPUI 的渲染与事件在一条线程上, **任何解析/解码都不能在这里跑**, 否则窗口直接卡死.约定: 

- core 暴露同步的 `export_table(..., &mut FnMut(rows, segs))`, 不引入 tokio;
- GUI 开一条 **std 线程**跑解析与导出, 事件走 `mpsc::channel`; 主线程用 `cx.spawn` + 80 ms `timer` 轮询取事件;
- **不用 `background_executor`**: 它要求 `Send`, 而 `AbfData`/`Model` 是 mmap + SQLite 临时文件, 跨线程搬不干净; 更重要的是线程里常驻已加载的模型, "先看表再导出"不用重复解压 2.2 GB;
- 事件不逐行发, 只在**段边界**发(一段 1,048,576 行), 天然节流.

```
事件: Opened(Vec<TableInfo>) | Progress { table, rows, bytes }
      | TableDone { name, rows, elapsed } | Done(总耗时) | Failed(msg)
```

取消: core 持 `Arc<AtomicBool>`, 每个 segment 边界检查一次;GUI 点取消即置位, 等后台 JoinHandle 收尾(不要强杀, 保证 `.part` 文件与 manifest 一致).

### 10.3 界面

单窗口, 四段式, 避免多级弹窗: 

1. **顶部**: 拖入区.`on_drop` 接 `ExternalPaths`, 也支持"选择文件".顺手展示文件大小、是否 DirectQuery(是就直接提示"本地无数据").
2. **中部左侧**: 表列表(虚拟滚动 + 搜索框);勾选表后右侧列出列, 可勾掉不想导的列.
3. **中部右侧**: 导出选项.编码固定 UTF-8 不出现;只留引号档(默认 all)、EOL、`sanitize`、空值占位、是否含隐藏列、线程数.**默认值就要能直接点"导出"**, 不要逼用户先理解概念.
4. **底部**: 进度条 + `12,345,678 行 / 340 MB / 82 MB/s` + 取消按钮;完成后变成"打开目录".

状态机: `空 → 解析中 → 就绪(选表) → 导出中 → 完成 / 失败`.任一阶段失败都留在当前页显示原因, 不要跳空白页.

### 10.4 实际实现(S9 已完成)

```
crates/gui/src/
├── main.rs      # application().with_assets().run: init → open_window
├── worker.rs    # 工作线程: 持有 AbfData + Model, 收 Open/Export 命令, 回 Opened/Progress/Exported/Failed
└── app.rs       # PbixApp: 阶段状态机 + 三个渲染区(文件 / 表 / 列) + 底部进度
```

界面按"一个窗口做一件事"设计, 只保留四个区域: 文件行、表列表(固定高 40)、列预览(占剩余空间)、底部状态与主按钮. `导出 CSV…` 是唯一的主按钮, 只在模型就绪可用.

阶段状态机: `Empty → Loading → Ready → Exporting → Done`, 任一步失败回到之前可用的阶段并在底部用 `danger` 色显示原因.

### 10.5 几个容易踩的点(都是实测踩过的)

- **关掉窗口进程不退**: `application().run` 之后, 窗口消失不代表进程退出, 任务栏会留下一个没有窗口的进程. 必须在 `new` 里注册 `cx.on_window_closed(|cx, _| cx.quit())` 并把返回的 `Subscription` 存住.
- **`window_decorations` 要显式写成 `Server`**: 系统标题栏(最小化 / 最大化 / 关闭)才由 Windows 自己画. 顺带把 `window_min_size` 设成 760×460, 否则拖窄之后列名会被挤没.
- **gpui-fast 后端不要开**: 它是 `gpui-kit` 的一个 feature, 但实测(截图对比)在本项目里 `cx.notify()` 之后窗口不重绘——界面一直停在初始状态, 而在默认后端下正常. 排查时靠日志确认 `Opened` 事件已到达, 才定位到是渲染层没刷.
- **`overflow_y_scroll()` / `on_drop()` / `drag_over()` 都属于 `StatefulInteractiveElement`**, 必须先在 `div()` 上给 `.id(...)`, 否则报 "no method named ...".
- **`Sizable` / `Disableable` 不在同一层**: `.small()` 来自 `gpui_kit::component::Sizable`, `.disabled()` 来自 `gpui_kit::base::Disableable`, 两个都得显式 `use`.
- **没有 `.when()`**: `gpui_kit::component` 的 `StyledExt` 才提供, 直接用 glob 导入时拿不到; 简单条件就用 `if` 拼 `div`.
- **`cx.prompt_for_paths` 返回 oneshot**, 要在 `cx.spawn` 里 `rx.await`, 结果形如 `Ok(Ok(Some(paths)))`; Windows 上自定义的 `prompt` 文案会变成对话框主按钮的文字.
- **debug 构建别用来测大文件**: 字典解码在 debug 下慢一到两个数量级, `big.pbix` 会几分钟都不出第一行——看起来像卡死, 其实是没优化.
- **改带中文的源码不要用 PowerShell 的 `Set-Content`**, 会把 UTF-8 读成 GBK 再写回去, 注释直接变乱码(这次又把 `Cargo.toml` 的 description 弄坏过一回).

### 10.6 S9.1 补的四件事

| 能力 | 实现 |
|---|---|
| **取消** | `ExportOptions.cancel: Option<Arc<AtomicBool>>`; 段边界检查一次, **建流阶段逐列检查**(否则读字典的几十秒里点取消没反应). 取消后返回 `cancelled: true`, GUI 直接删掉半截文件 |
| **拖入** | 根节点 `.on_drop::<ExternalPaths>` + `drag_over` 高亮; 只接受 `.pbix`, 其他文件忽略 |
| **选列** | 每列一个 `Checkbox`, 状态是与 `table.columns` 等长的 `Vec<bool>`; 表头一格三态开关(全选 / 部分 / 全不选)加"已选 n / m"; 导出时把勾中的列名交给 `ExportOptions.columns` |
| **持久化** | `%APPDATA%\pbix2csv\settings.json`, 存 `last_dir` 和 `include_hidden`; 选文件、选输出目录、切隐藏列时各写一次. 没有存窗口位置——gpui 当前版本没有稳定的退出钩子来读 bounds |

**界面结构**改成主从两栏: 左侧表列表(固定 256 宽), 右侧列清单(占剩余宽度, 表头一行放筛选与批量操作), 顶部工具栏只有标题、路径和一个"选择…", 底部状态栏 + `取消` / `导出 CSV…`. 空状态没有边框盒子, 只有一句说明和一个主按钮; 整个窗口都是放置区.

### 10.7 S9.2 补的三件事

**导出选项进了界面**, 放在工具栏右侧, 都是就地切换的按钮, 不必开对话框:

| 控件 | 值 | 落到哪 |
|---|---|---|
| 引号 | `全部` / `仅必要` | `CsvOptions.quote_all` |
| 换行 | `CRLF` / `LF` | `CsvOptions.crlf` |
| 空值 | 文本框(默认空) | `CsvOptions.null_text` |

三项都写进 `settings.json`, 下次开窗沿用. 实测(最小引号 + LF + `NULL`): 表头 `id,bigint,dbl,…` 无引号, 只有含逗号的 `"北京,上海,广州"` 带引号; 行尾是纯 LF; 空值输出 `NULL`.

**标题栏改成自绘**. `TitlebarOptions.appears_transparent = true` 让 Windows 不再画非客户区(平台层里 `hide_title_bar` 直接读这个字段), 于是顶部合成一行 36px:

```
pbix2csv │ (拖拽区, 路径居中) │ −  □  ×
```

- 拖拽区是 `div().window_control_area(WindowControlArea::Drag)`, 中间留空也能拖, 双击最大化由系统处理;
- 三个按钮各挂 `WindowControlArea::{Min, Max, Close}`, 宽 48, hover 用 `theme.muted`;
- `on_click` 另接了 `minimize_window()` / `zoom_window()` / `remove_window()`, 只作为非 Windows 平台的兜底——Windows 上点击在命中测试阶段就被系统接走, 不会再触发 `on_click`;
- 最大化图标按 `window.is_maximized()` 在 `Maximize` / `Minimize` 之间切换.

**滚动条**. gpui 原生的 `overflow_y_scroll()` 只在滚动时闪一下, 列表静置时看不出还能滚. 改成 `track_scroll(&handle)` + 同容器里放 `Scrollbar::vertical(&handle).mode(ScrollbarMode::Always)`, 表列表与列清单各一份, 常驻显示.

**这一步又踩到的点**:

- `w_28` 这类宽度档不存在(只有 24 / 32), 直接编译期报 "no method named `w_28`".
- `Scrollbar` 必须和滚动容器放在同一个 `relative()` 父节点里, 它按 handle 上报的视口 bounds 自己定位; 挂到外层就不跟随.
- 自绘标题栏之后窗口没有系统描边, 最大化时内容贴屏幕边缘, 这是预期行为(Peek 同样处理), 不需要额外补 padding.
- **工作区切到 edition 2024 后, `extern "C" { }` 必须写成 `unsafe extern "C" { }`**, 否则 `xpress9` / `xmhuffman` 两个 FFI crate 直接编译失败("extern blocks must be unsafe"). 这跟工具链版本无关, 是 edition 规则.

**状态栏右侧的耗时**: `解析 x时y分z秒` / `导出 x时y分z秒`, 每秒跳一次, **操作结束就停住**并保留最后那次的结果, 下一次操作开始时重新计时. 一开始写成"程序运行了多久", 结果是解析完还在一直走, 读起来像 bug——它本来就该跟着操作走.

实现成一个独立的 `Stopwatch` 实体: 它自己 `cx.notify()`, 只有这一小块重绘, 不会带着上千行的列清单每秒钟重排一遍. 计时用 200ms 轮询比较"当前整秒是否变了", 而不是整秒 `sleep`, 这样跳字落在真实秒边界上, 长时间跑也不会累积漂移; 停下后循环自己退出, 下次 `start` 重新起一个, 不做常驻轮询.

### 10.8 顶栏合并 + 导出选项改成浮层

原来的两行顶栏(36px 标题栏 + 44px 工具栏)合成一行 40px:

```
pbix2csv │ 选择… │ (拖拽区, 路径居中) │ 全部引号 · CRLF │ − □ ×
```

`选择…` 挪进标题栏, 空的工具栏整行删掉, 内容区多出 44px. 导出选项从"三个裸按钮"改成标题栏右侧一个按钮, 按钮文字直接写当前状态(`全部引号 · CRLF`, 设了空值占位还会追加 `· 空值 NULL`), 点开是三组带解释的选择:

- 引号: 全部字段(每个字段都套, 最保险) / 仅必要(只给含逗号、换行、引号的字段套);
- 换行: CRLF(Windows 与 Excel 默认) / LF(Unix);
- 空值占位: 输入框 + 一句"空白单元格写成这段文字, 留空则什么都不写".

改的原因是原来的 `引号 全部` 看不出是个开关, 更看不出另一档是什么——文字里没有"引号"和"全部"的对应关系, 也没有选中态. 现在一行说明直接写出后果, 单选点给选中态, 按钮上的摘要让不打开浮层也知道当前怎么导.

实现用 `gpui_component::popover::Popover`(锚点 `TopRight`, 偏移 6px): 它自己处理定位、点外部关闭和阴影, 不用手写绝对定位层. 浮层内容的 `cx` 是 `Context<PopoverState>` 而不是 `Context<PbixApp>`, 所以改状态走 `cx.entity().downgrade()` 存下来的 `WeakEntity`, 在 `Radio::on_click` 里 `weak.upgrade()` 后 `update` 回主视图; `Radio` 的 `on_click` 回调给的是"点击后的 bool", 点了已选中项可能给 false, 因此统一按固定目标值写入(`set_quote_all(true/false)`), 不信回调里的值.

顺带记两个 gpui 类型上的坑: `WeakEntity::upgrade()` 返回的是 `Option<Entity<T>>` 而不是 `Result`; 浮层里拿不到 `Context<PbixApp>`, 所以把主题色(`muted`/`hover`)当参数传进去, 比给辅助函数硬塞两种 `Context` 类型省事.

### 10.9 多表导出, 不再问路径

导出从"一次一张、每次都弹保存框"改成"勾几张导几张、不问路径":

- 左侧表列表每一项前面加了勾选框(与右侧"看哪张表的列"分开: 勾选决定导不导, 点行决定看哪张表), 表头有 `已选 n / 总数` 与一格三态开关;
- 文件名固定 `p2c_表名.csv`, 目录固定 pbix 所在目录, 表名里的 `/ : * ? " < > |` 换成 `_`;
- 写之前先 `remove_file`, 同名旧文件直接删掉——比"截断"更彻底: 万一新结果比旧的短, 也不会有旧尾巴留在后面;
- 底部按钮按勾选数量变文案(`导出 CSV` / `导出 3 张表`), 导出**串行**执行: 一张写完再派下一张, 而不是并发抢磁盘;
- 每张表导出完在列表里留一条 `✓ 已导出 · 1分18秒 · 11.6 GB`, 正在写的那张显示"正在导出";
- 底部状态栏 `导出 2/3 · G10 · 1,234 / 152,008,007 行`, 收尾是 `已导出 3 张表 · 总字节`.

**串行队列怎么接的**: 没有改后台线程协议, 仍是"一条命令一个结果".GUI 里存 `queue`(要导的表下标) 和 `queue_pos`; 收到 `Exported` 就记下这张表的结果、`queue_pos += 1`, 队列没空就立刻 `start_next` 派下一张, **并且让轮询继续**(`finished = false`), 只有队列空了才 `finish_batch` 收尾.取消或失败都直接清空队列, 已写好的那几张不动.

**失败要说清楚剩几张**: 中途某张表失败时, 错误信息除了原因还会补一句"还有 n 张表没导出"——不然用户看到报错, 不知道后面那些是没跑还是跑完了.

**验证**: 手头三份样本都只有一张表, 所以用两个临时改动把多表路径跑了一遍(跑完已撤): ①同一张表重复进队列, 验证串行推进与收尾计数(`已导出 2 张表 · 4.2 KB`); ②在 `Opened` 里复制出一张假表 `T2_测试`, 验证多行 UI、勾选、`导出 2 张表` 文案与逐表落盘; 假表导出会在后台报"模型里没有表", 正好验到失败分支——红字提示、队列清空、按钮恢复可用, 第一张表的标记留着.取消分支用 big.pbix 实测: 半截文件被删除, 状态回到"已取消, 未完成的文件已删除".

### 10.10 左/右/下那条蓝细线

系统开着「强调色用于标题栏和窗口边框」时, Windows 会给每个带原生边框的窗口描一圈 1px 强调色线.我们把系统标题栏关掉、客户区自己填满, 那圈线就只剩左、右、下三条边露着.

照 `Peek/docs/index.md` §platform::window::remove_os_border 的做法, 新建 `crates/gui/src/window_fix.rs`, 在 `open_window` 的闭包里、第一帧之前调一次:

1. Win11 走 `DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE)`, 按窗口改掉这个颜色, 投影保留;
2. 这台机器是 Win10 19045, 该属性不存在、调用失败, 退回 `DWMWA_NCRENDERING_POLICY = DWMNCRP_DISABLED`——线正是非客户区画的, 关掉就没了.代价是 Win10 上没有系统投影, 缩放命中本来就是 gpui 自己的 `WM_NCHITTEST` 算的, 不受影响.

取 HWND 用 `raw_window_handle::HasWindowHandle`(gpui 的 `Window` 实现了它), DWM 调用走 `windows` crate, 两者都只在 `cfg(windows)` 下引, 见 `crates/gui/Cargo.toml` 的 target 依赖.

**中间试错**: 先按"Win10 上没有 `DWMWA_BORDER_COLOR` 就换 `DwmExtendFrameIntoClientArea(-1)` 玻璃化"改过一版, 实测那圈线照旧在(客户区边界第 1 个像素仍是 `0,120,215`), 还多出一层投影, 所以放弃玻璃化.

**怎么验的**: 屏幕取色.`GetWindowRect`/`GetClientRect` 拿到窗口 1016×688、客户区 1000×680, 再 `CopyFromScreen` 逐像素打印四条边: 修之前客户区边界那一列有一个明显不同的像素(基线是 `49,49,49`, 玻璃化那版直接是强调色 `0,120,215`), 修之后边界从桌面色直接跳到内容白, 没有中间那一道.

### 10.11 点导出后那十几秒在干什么

"导出 CSV"点下去之后不是立刻开始写行, 中间有一段什么都不显示的等待.那段是**建流**: 每列要读自己的字典页(`.dictionary`, 数值列也有)、解 `.idfmeta` 的段索引, 大表的日期字典能到几十 MB.big.pbix 上 release 版这段约 20 秒(debug 版一列就能卡十几秒), 写完这些才开始按段吐行.

以前进度回调只在段边界触发, 于是建流期间界面停在 `0 / 152,008,007 行`, 看起来像卡死.

改法是把回调改成带阶段的枚举 `ExportProgress::{Preparing{column, columns, name}, Writing{rows, segment, segments}}`: 建流阶段每开始一列报一次, 写行阶段照旧每段报一次.界面据此分两态:

- 建流: 状态栏 `导出 1/1 · G10 · 正在准备第 5/5 列 created_time`, 进度条切 `loading(true)` 的不确定态(没有行数可算百分比, 硬画 0% 是假信息);
- 写行: 回到 `12,582,912 / 152,008,007 行 · 段 12 / 145` 与真实百分比.

CLI 也顺带受益: stderr 会打出 `准备第 2/12 列 month(读字典)`.取消仍然在建流阶段逐列检查, 所以卡在字典上时点取消也会立刻生效(实测取消后半截文件被删).

改的文件: `core/src/export.rs`(枚举 + 两处上报)、`cli/src/main.rs`、`gui/src/worker.rs`(`Event::Preparing`)、`gui/src/app.rs`(`preparing` 字段 + 两态状态栏与进度条).`cargo test` 14 个仍全过.

### 10.12 外壳改成"两张卡片"

参考 winc / Peek 那种编辑器外壳(用户给的截图): 画布是米色, 左树右文档各是一张浅一点的卡片, 卡片之间留 8px 空隙、不画分隔竖线.

结构:

```
页面底色 #EFEAE0, 四边留 8px
┌ 左卡片 264 (#FAF8F3, 圆角 10) ┐ 8px ┌ 右卡片 (flex, 同色同圆角) ────────────┐
│ pbix2csv           [打开 .pbix] │     │ 路径(拖拽区)      全部引号 · CRLF  − □ × │
│ ☑ 表 1/1                        │     │ ☑ 列 已选 22/22          隐藏列         │
│ [x] s6_types  5 行 · 22 列      │     │ 列清单…                                │
│                                │     │ ───────────────────────────────────── │
└────────────────────────────────┘     │ 状态 / 耗时                        导出 │
                                       └────────────────────────────────────────┘
```

- 打开文件的入口变成左卡片右上角一个 `folder-open` 图标按钮(带 tooltip), 窗口三键放到右卡片右上角, 都是 26×26、圆角 6 的小按钮;
- **`pbix2csv` 字标本身也是拖拽区**: 顶栏就 40px 高, 能按住拖的地方越多越顺手, 不用非得瞄准中间那条空白;
- 关闭按钮 hover 是砖红 `#C4402F` 配米白图标(`danger` / `danger_foreground`), 另外两个仍是中性 hover——三者靠颜色区分, 不靠图标区别;
- 两处 header 的空白都挂了 `WindowControlArea::Drag`, 中间没有系统标题栏, 拖窗口靠这两条;
- 卡片 `.rounded(radius_lg).border_1().overflow_hidden()`: 圆角靠 `overflow_hidden` 裁掉里面列表的直角, 否则列表背景会把下面两个圆角顶成方角;
- 表列表原来那圈 `w_64 / border_r_1` 删掉, 宽度交给左卡片, 竖线由"两张卡片之间的空隙"替代.

**配色只改全局语义色**: 新文件 `gui/src/palette.rs`, 在 `gpui_kit::init` 之后调 `Theme::update`, 一次改掉 `background / secondary / muted / border / foreground / muted_foreground / selection / primary* / scrollbar*` 与 `radius / radius_lg`.这样按钮、输入框、单选点、进度条、滚动条全部跟着变暖, 不用在每个控件上覆写颜色; 主按钮是墨色底(比彩色更贴这套米色).

**坑**: `Theme` 的字段是 `Hsla`, 直接写 `rgb(0x...)` 编译不过, 要 `.into()`; 另外 `Theme::global_mut` 只改 `colors`, 不改 `tokens`(渲染用的那份)且不刷新窗口, 一定走 `Theme::update`.验证方式同样是屏幕取色: 页面 `239,234,224`、卡片 `250,248,243`, 两张卡片之间那条缝也是页面色, 说明确实是空隙而不是描边.

### 10.13 底栏拆掉: 导出进左卡片, 进度改提示条

原来右卡片底部那条 60px 工具条里塞了状态文字、耗时、进度条、导出、取消五样, 平时只有一行灰字加一个按钮, 看着像卡片被截了一块.按 `docs/design/` 里的方案二改:

- **导出 / 取消进左卡片底部**: `render_left_action` 在表列表下面放一个通栏按钮, 平时是"导出 CSV / 导出 n 张表", 导出中原地变成"取消"(点一次转"取消中…"并禁用).它和表列表在同一个容器里, 语义上是"选哪些表 → 导这些表";
- **`render_footer` 整个删除**, 右卡片内容直接到底, 不再有那条空白带;
- **进度改成底部居中的提示条**(`render_toast`): 480 宽、距底 16px 居中、`.occlude()` 防止点击落到下面的列表上; 它是**两层**: 外层是页面米色的一圈壳(圆角 16, 1px 描边, 6px 内边距, 阴影挂在这层), 内层才是内容面板(圆角 11, `popover` 底色, 自己也有 1px 描边).两层是为了让提示条从卡片上"浮"起来的时候有个明确的边界, 单层只靠阴影在浅色卡上几乎看不出来;
- **耗时(`Stopwatch`)挂在提示条第一行右侧**: 导出中逐秒走, 结束后停在最后那个值, 和"已完成/失败"同屏; 解析阶段提示条还没出现, 那时它显示在左卡片标题行, 两处互斥(`stage == Loading` 才放左边), 不会重复出现.
- 提示条三态: 导出中(绿点 + `正在导出 G10 · 1/1` + 进度条 + 行数/建流列号)、完成(对勾 + `已导出 3 张表 · 4.2 GB`)、失败(红点 + 错误原文); **只有点 × 才消失**, 完成也不自动收;
- 打开结果目录做成"点结果本身": 原来 `×` 左边有个 `打开文件夹` 文字按钮, 占 76px 宽、还把提示条从 40px 撑到 52px 高(文字 12px, 按钮 28px). 改成第一行整体可点——不摆图标也不写"打开", 只靠悬停时的浅底 + tooltip(`打开所在文件夹`, 350ms 后出)说明用途; 点下去 `explorer <dir>` 打开 pbix 同目录(`std::process::Command`, 不引新依赖). 文案因此拿到整行宽度, 长表名不再被挤掉; 失败态不给这个入口, 点错误文字不该顺手开一个文件夹;
- 建流阶段没有行数可算百分比, 进度条走 `loading(true)` 不确定态, 右侧文字报"正在准备第 3/5 列 created_time";
- **耗时(`Stopwatch`)挂到左卡片标题行**: 它以前在最底栏, 底栏没了会跟着消失; 放在字标右边、打开图标左边, 解析时就不再需要提示条也能看到秒数.(后来导出的耗时移进提示条, 见上一段; 左卡片只在解析阶段显示它.)

`status_line()` 拆成 `toast_title()` / `toast_detail()`: 前者是提示条第一行(导出中/完成/失败/已取消), 后者只在导出中有内容(建流报列、写行报行数).`toast_open` 控制显隐, 在开始导出、失败、取消、收尾四处置 true.

**滚动条只留滑块**: 默认的槽会带一层比卡片略深的底色, 在卡边上就是一条灰带.两处滚动条都加 `.styles(|s| s.track(|t| t.bg(surface).border_color(surface)).track_hover(..).track_active(..))`, 三种状态的槽都填卡片色(`theme.secondary`), 边框也同色——这样右边只剩那根滑块, 和卡片背景连成一片.实测取色: 列表右侧 `211,203,186`(滑块) 与 `250,248,243`(卡片), 中间的槽不再是第三色.

### 10.14 导出按钮改成右下角浮动

方案二用了半天, 又换回 `docs/design/03-导出浮在右下.png` 那种: 左卡片底部那条通栏按钮撤掉, 两张卡片都变成"内容到底"的干净边缘, 导出按钮浮在右卡片右下角(`bottom/right` 各 16px).

- 浮动件是 `render_export_action`: 胶囊形(`rounded(px(999.))`), 平时"导出 / 导出 n 张表", 导出中原地变"取消"; 外面再包一层同样圆角的 div 用来挂阴影(阴影形状取自包裹元素, 直接挂在 Button 上会被它自己的圆角切);
- **只在 `self.file.is_some()` 时出现**: 空状态上放一颗禁用按钮纯属噪音, 那时主操作是"选择文件";
- 浮层会压住列清单最后几行, 所以列表内容尾部加了一个 56px 的空 div 当避让, 滚到底时最后一行能停在按钮上方, 而不是被盖住;
- 表列表、列清单、提示条都没动, 只把原来那条通栏按钮的位置让出来.

阴影和提示条同一套(`BoxShadow::new(...).blur_radius(px(8.)).spread_radius(px(-3.))`), 这样"浮在卡片上"的两块东西看起来是同一层.

### 10.15 导出挪进标题行

浮动胶囊只存在了一会儿, 最终定在标题行: 右卡片顶部一行从右往左是

```
路径(拖拽区) … 全部引号 · CRLF │ 导出 │ − □ ×
```

- `render_export_action` 变成标题行里的一个小按钮(`Button::small()`), 紧挨在"CSV 导出规则"右边、窗口三键左边; 导出中原地变"取消"(outline);
- 浮动层、外层 `relative()` 容器、列清单尾部那 56px 避让一起删掉——列表重新铺到卡片底边;
- 空状态也显示按钮(禁用), 因为标题行里它是"这一屏的固定动作", 藏起来反而跳.

标题行宽度是硬约束: 1000px 窗口下路径还剩约 380px, 760px 最小窗口时路径会被挤到 ~140px 并截断, 但按钮组本身不换行、不压缩(`flex_shrink_0`).

### 10.16 "CSV 导出规则"重做: 补分隔符与字段内换行, 改成两层壳

旧浮层只有引号 / 换行 / 空值三项, 且是组件自带的那一块面板; 两处不够用:

- **分隔符没暴露**: `CsvOptions.delimiter` 一直是 `,`, 字段里逗号多的人只能自己再转一遍; 现在给出 `,` / `|` / `;` / `^` 四档(尖角号是后来补的, 正则式的数据里常出现);
- **字段内换行没暴露**: `CsvOptions.sanitize` 有 `None` / `Space` 两档, 但界面没入口 —— 而它才是"只认行的下游工具不错行"的开关. 新面板把它写成 **字段内换行: 保留原样 / 换成空格**, 默认**换成空格**(`sanitize_space: true`);
- 两项都进了 `Settings` 持久化(`delimiter` 字符串 + `sanitize_space` 布尔, 认不出的分隔符退回逗号), 导出时直接喂给 `CsvOptions`.

排版从"三组单选点"改成"五行: 左标签 + 右分段控件 + 一句解释"(方案一):

```
分隔符      [, 逗号] [| 竖线] [; 分号] [^ 尖角号]
引号        [全部字段] [仅必要]
换行        [CRLF] [LF]
字段内换行  [保留原样] [换成空格]
空值占位    [            例如 NULL            ]
────────────────────────────────────────────
当前：逗号 · 全部引号 · CRLF · 字段内换行换空格        Esc 关闭
```

- **两层壳**: `Popover::appearance(false)` 关掉组件自带的背景 / 边框 / 阴影 / 内边距, 自己画"外层米色壳(472 宽, 圆角 16, 6px 内边距, 阴影挂这层)+ 内层亮面板(`popover` 底, 1px 描边, 圆角 11)", 和提示条同一套构造. 外部点击照旧关闭(`overlay_closable` 默认开).
- **分段控件**: 一条浅槽 `bg(muted)` + 2px 内边距里并排放格子; 选中的格子抬成 `popover` 底 + 描边 + 500 字重, 未选只有 `muted` 文字、hover 浮起. 一排格子比一排单选点更省高度, 也一眼能看出是几选一.
- 分隔符的格子里把字符本身用等宽字体放前面(` , 逗号 `), 不用只写名字 —— 用户选的是符号.
- 行标签定宽 66px, 控件那一列必须再包一层 `div().flex()`, 否则会跟着列宽拉满整行(第一版就是这样, 槽子横贯到面板右边).
- 中文解释一律全角标点, 底部状态行 `当前：…` 也补上分隔符与字段内换行两档, 因为分段控件只显示当前档, 看不出全集.
- `csv_summary()` 前面加分隔符名字, 标题行按钮变成 `逗号 · 全部引号 · CRLF`.

### 10.17 列清单加搜索

列多的表(样本 s6_types 22 列, 真实模型上百列)靠眼睛找太费劲:

- 搜索框(占位 `搜索列名`)放在表头那一行、"已选 n / m" 右边, 宽 168px; 只在选了表之后出现, 不再单独占一行;
- 匹配规则是**列名小写包含查询串**, 纯前端过滤;
- 过滤只影响显示, 勾选状态仍按真实列号记(`choice[t][真实列号]`), 清掉搜索就恢复全量, 不会因为看不见就丢掉勾选;
- 过滤时表头多一个 `匹配 N`, 否则看不出列表被筛过; 空结果显示 `没有匹配的列`, 和没选表时的 `选中一张表后在这里挑列` 分开;
- 换表时清空搜索(`set_value("", window, cx)`), 免得多表切换时新表看起来"少了一大半列";
- 输入框是独立实体, `new()` 里 `cx.observe(&column_filter, …)` 订阅一次, 敲字才会带动列表重画;
- 表头那一格开关作用于整张表 / 全部列, 不跟随过滤结果; 三态是把"全选 + 全不选"两个按钮合成一格: 全选是实心勾, 选了一部分是实心横杠, 一个没选是空格子, 点一下在全选和全不选之间切.

### 10.18 标题栏换成"设置 + 检查更新"

左卡片标题行原来放的是 `pbix2csv` 字标, 现在换成两个窗口级动作的图标按钮:

```
[⚙ 设置(占位)] [⟳ 检查更新]         …拖拽区…        [解析耗时] [📂 打开 .pbix]
```

- 字标没了, 拖窗口完全交给中间那段 `WindowControlArea::Drag`; 标题行左内边距从 16 收到 8, 让图标和上下元素对齐;
- 两个图标都用 `Button::ghost().small()`, 和"打开 .pbix"同尺寸同色, 自带 tooltip;
- **设置是占位**: 有图标有 tooltip(`设置(还没做)`), 点了不做任何事, 等设置页真做的时候再换;

**检查更新**照 Peek 的路子: 一个入口, 状态机全在弹层里走完, 不另开窗口.

- `UpdatePhase`: `Idle` / `Checking` / `Latest{version}` / `Available{version,url}` / `NoRelease` / `Failed{message}`;
- 弹层每次展开都重查(`on_open_change` 里收到 `true` 就 `start_update_check`), 不缓存旧结果;
- 查的是 GitHub 的 `releases/latest`(`https://api.github.com/repos/tansen87/pbix2csv/releases/latest`), **用系统自带 `curl.exe`**, 不引 HTTP 依赖: `-sS -m 15 -w "\n%{http_code}"`, 按最后一行状态码分流 —— `200` 解析 `tag_name`/`html_url`, `404` 是"仓库还没发过版本"(`NoRelease`), 其余算失败;
- 版本比较自己做(`version_parts` + `is_newer`), 去掉前导 `v` 按点分段数字比, 解析不出的当 0, 不为这个引 `semver`;
- 五种状态分别给一句人话 + 下一步: 检查中(`Progress::loading(true)`)、已是最新、`有新版本 vX` + `打开下载页`(`cx.open_url`)、还没有发布版本、检查失败(错误原文 + "需要能连上 GitHub");
- 卡片和提示条 / 导出规则同一套两层壳(288 宽); 底栏左边是 `上次检查 x 秒前`, 右边是 `重新检查`(检查中不给, 免得连点), 失败/无版本时正文不再各带一个按钮;
- `on_open_change` 每次渲染都会报一次 `open`, 必须自己记 `update_open` 只在"由关到开"时启动检查, 否则会每帧重开一次、永远停在"正在检查"; `Idle` 和 `Checking` 也要分开 —— 没查过不能显示成"正在检查…";
- 按钮外面必须再包一层 `div().flex()`, 否则会跟着列宽拉满卡片(和导出规则里同一个坑).

**还没做**: 真正的下载、minisign 验签、安装器交接(Peek 那套 `latest.json` + NSIS). 现在只查版本并把人送到 release 页.

### 10.19 主色换成墨青, 标题栏加亮暗切换

原来 `primary` 是墨黑 `#2D2A24`, 在白底米色外壳里显得像"禁用"——导出、选择文件、勾选框全是一块死黑. 换成 **A 墨青**:

| token | 亮色 | 暗色 |
| --- | --- | --- |
| `primary` | `#2B5D63` | `#35686F` |
| `primary_hover` | `#35707A` | `#3F7C84` |
| `primary_active` | `#1F474C` | `#2A5359` |
| `primary_foreground` | `#FAF8F3` | `#F5F8F8` |

暗色另配一套暖石墨底: `background #1B1916 / secondary #232019 / popover #26231D / muted #2E2A22 / border #3A352B / foreground #EDE6D9 / muted_foreground #9C9384 / selection #3B3527`, 砖红抬到 `#D0553F`; 亮色那套保持不变.

`palette::apply(cx, dark)` 现在两件事都做, 三个坑记在这:

1. **`change` 必须在 `update` 之前**: `Theme::change(mode, …)` 会加载该模式的注册主题并覆盖颜色, 顺序反了就白写(Peek 也踩过同一条);
2. **只改字段带不动按钮**: 组件的 `Button::primary` 读的是 `theme.tokens.button_primary`, tooltip 读 `theme.tokens.popover`, 而注册主题里这些 token 是显式值, 不回落. 所以设完字段之后还要把 `tokens.{primary*, button_primary*, danger*, button_danger*, background, secondary, popover, muted, border, foreground, muted_foreground, selection}` 一起对齐, 否则出现"底色换了但按钮还是旧的墨黑";
3. **开窗会再冲一次色**: `gpui-kit` 建窗时按系统外观重载注册主题, 所以 `main` 里在 `open_window` 之后要再 `palette::apply(cx, dark)` 一遍, 否则记住的暗色启动后仍是亮色.

标题栏 `检查更新` 右边加了主题按钮(`⚙ ⟳ ☀/☾`): 图标显示**当前**是哪一档(亮色太阳, 暗色月亮), tooltip 写的是要做的动作(`切到暗色/切到亮色`), 点击走 `toggle_theme`: 改 `dark` 字段 → 存 `settings.dark` → `palette::apply` → `cx.notify()`. 启动时 `main` 先读一次 `app::initial_dark()` 铺好色再开窗, 避免第一帧闪白.

进度条也归到墨青: 它读的是 `theme.tokens.progress_bar`, 和按钮那个 `button_primary` 一样不跟着字段走, 在对齐 token 的那一段里显式写成 `primary`.

**已知小问题**: 暗色下 tooltip 仍是浅底深字(读的是注册主题的 popover token, 上面的对齐没盖住它). 浅底提示在深色界面里能看清, 先留着; 真要改得在 `Theme::edit` 之后单独再写一次 token, 或者自己画 tooltip.

### 10.20 窗口图标

图标源文件 `docs/p2c_icon.png`(48×48, 32 位带 alpha), 编译期 `include_bytes!` 嵌进二进制, 运行时不依赖外部文件.

**gpui 的 `WindowOptions.icon` 在 Windows 后端是空的** —— 源码里搜不到 `WM_SETICON`, 设了也没用(`WM_GETICON` 返回 0). 所以新增 `crates/gui/src/window_icon.rs`, 在 `open_window` 里自己挂:

1. PNG → RGBA(用 `image`, 版本钉 `0.25`, 和 gpui 内部那份同一个 semver 段, 免得 `RgbaImage` 类型对不上);
2. 转成 BGRA、行序**自下而上**的 32 位 DIB, 另配一张全 0 的 AND 掩码(每行按 WORD 补齐);
3. `CreateBitmap` + `CreateIconIndirect` 得到 `HICON`, 再 `SendMessageW(WM_SETICON, ICON_BIG/ICON_SMALL)`;
4. 两张位图用完 `DeleteObject`, 图标句柄交给窗口, 不自己 `DestroyIcon`.

验证: 取 `WM_GETICON` 拿到句柄 → `Icon::FromHandle` → 存 PNG 比对, 48×48、透明背景正常.

**exe 图标**走资源段(照 Peek 的做法): `crates/gui/p2c.rc` 里一行 `1 ICON "icons/p2c.ico"`, `build.rs` 用 `embed-resource` 编进链接期. id 必须是 1 —— 那是 shell 在没有别的图标时挑的那个. 没有资源编译器时不挡构建, 只是 exe 没图标.

`icons/p2c.ico` 由 `docs/p2c_icon.png` 生成, 六档 16/24/32/48/64/128/256, 每帧是 PNG 压缩数据(Vista 起支持). 生成时踩了个 PowerShell 的坑: `BinaryWriter.Write([uint16]…)` 会被 PS 选成 `Write(int)` 写成 4 字节, ICO 头直接错位, 整张图变成噪点 —— 最后用一段 C# 里强类型的代码写才正确.

---

## 11. 实测记录(2026-12-14, 样本 testdata/test.pbix)

样本 28,836 字节, ZIP 内 9 个条目, `DataModel` 是 STORED(未再压缩), 23,637 字节.`pbix2csv probe` 输出: 

```
DataModel
  形态         XPress9(单线程)
  签名         "This backup was created using XPress9 compression."
  签名长度     102 字节
  chunk 数     1
  解压后合计   452.0 KB(462848 字节)
    #0   uncompressed=462848  compressed=23527  magic=ok payload=23495
         node = 4e86d72a 00071000 0002df32 0006cab0 00000000 6df6ef06 00000000 84750dde
```

据此确认(与文档 3.3 的假设一致, 但补上了精确边界): 

| 项 | 实测值 |
|---|---|
| 签名 | UTF-16LE, 50 字符 + 1 个 NUL = **102 字节** |
| chunk 头 | `u32 uncompressed` + `u32 compressed`, **compressed 含 32 字节 node 头** |
| node 头 | 32 字节, 前 4 字节固定 `0x4e86d72a`, 其后 7 个 u32 语义待 S1 确认 |
| 载荷起点 | 102 + 8 + 32 = **142** |
| 本样本 | 单 chunk 就装下整个 ABF(462 KB) |

**Windows 自带解压 API 试过, 全部不行**: `RtlDecompressBufferEx` 分别用 LZNT1(2)/XPRESS(3)/XPRESS_HUFF(4) 都返回 `0xC0000242`(STATUS_BAD_COMPRESSION_BUFFER), LZMS(5) 连 workspace 都查不到.结论: XPress9 不是 MS-XCA 里那几种格式, Windows 里没有现成解码器 —— 这与社区"xpress8 是 MS-XCA LZ77"的说法不冲突, XPress9 是另一个东西.

因此 S1 走"移植参考实现"的路: `xpress9-python`(MIT)内含 Microsoft Xpress9 的 C 库, `pbixray`(MIT)展示了容器层用法.多线程形态的布局也一并确认: 

```
跳过 102 字节签名后, 依次读 5 个 u64: 
  main_chunks_per_thread, prefix_chunks_per_thread,
  prefix_thread_count, main_thread_count, chunk_uncompressed_size
然后: prefix_thread_count 个 group, 再 main_thread_count 个 group;
每个 group = chunks_per_thread 个 [u32,u32,payload];
**同一个 group 内共享一份历史窗口, 必须顺序解压;group 之间互相独立, 可并行**;
输出顺序 = prefix groups 依次, 再 main groups 依次.
```

这条"group 内顺序、group 间并行"的约束在实现时要写进类型里(一个 group 一个 decoder 实例), 否则多线程样本会解出乱码.

### 11.2 S1/S2 实测(同一份样本)

解压: `DataModel` 23,637 字节 → **462,848 字节** ABF, 1 个 chunk, **2.4 ms**(单线程 C 解码器).头 32 字节 `ff fe 53 00 54 00 ...`, 即 BOM + `STREAM_STORAGE_SIGNATURE_`, 与 pbixray 的判定一致.

ABF: **85 个条目**(头部记 `Files=88`), 合计 355,735 字节.三段 XML 的**编码不统一**, 这点文档里原本没写, 实现时踩了一次: 

| 段 | 位置 | 编码 |
|---|---|---|
| `BackupLogHeader` | offset 72, 长度 **4024**(页 4096 减去 72 字节签名) | UTF-16LE, 无 BOM, 页尾 `\0` 补齐 |
| `VirtualDirectory` | `m_cbOffsetHeader`=438272, `DataSize`=24366 | **UTF-8** |
| `BackupLog` | 虚拟目录里最后一个 `BackupFile`(`LOG`, offset 359971, size 76902) | **UTF-16LE + BOM** |

坑: 头部不是"从 72 读 4096 字节", 那会多读 72 字节把下一段的二进制吃进来;正确长度是 `0x1000 - 72 = 4024`, 并在第一个 NUL 处截断.

### 11.3 metadata.sqlitedb 结构(S3 的依据)

导出来是标准 SQLite 3(316 KB, 68 张表).**表名不带 `TMSCHEMA_` 前缀**, 直接叫 `Table` / `Column` / `Partition`…… 关键几张与关联路径: 

```
Table (ID, Name, IsHidden, SystemFlags, TableStorageID)
  └─ Column (ID, TableID, ExplicitName, ExplicitDataType, IsHidden, ColumnStorageID, Type)
       └─ ColumnStorage (ID, ColumnID, StoragePosition, DictionaryStorageID,
                         Statistics_RowCount, Statistics_DBType, Statistics_XMType)
            ├─ DictionaryStorage (ColumnStorageID, Type, DataType, StorageFileID, Size)
            └─ ColumnPartitionStorage (ColumnStorageID, PartitionStorageID, SegmentStorageID, StorageFileID)
                 ├─ SegmentStorage (StorageFileID → *.idfmeta, SegmentCount)
                 └─ StorageFileID → *.idf
StorageFile (ID, StorageFolderID, FileName)
StorageFolder (ID, Path)      -- 形如 "GL TEST (12).tbl\27.prt"
```

样本里的实际情况: 13 张表, 其中 12 张是 `SystemFlags=1`、名字形如 `H$GL TEST (12)$year (15)` 的内部层次表, **只有 1 张用户表 `GL_TEST`**(100 行、12 列 + `RowNumber`).这也说明 `list` 阶段必须按 `SystemFlags` 过滤, 否则会把内部表全列出来.

> 顺带一个结论: 这个样本是"12 列全 text + 100 行"的极小模型, 能验证正确性, 但验证不了 segment 边界与性能, 后面仍需要一份大样本.

### 11.4 big.pbix(2.2 GB, 多线程形态)

| 项 | 实测值 |
|---|---|
| ZIP | 2,354,852,395 字节, `DataModel` STORED |
| 形态 | XPress9 多线程(`"This backup was created using multithreaded XPrs9."`) |
| 组头 | `main_chunks_per_thread=148`、`prefix_chunks_per_thread=149`、`prefix_thread_count=7`、`main_thread_count=3`、`chunk_uncompressed_size=2 MiB` |
| chunk | **1487 个, 分 10 个 group** |
| 解压后 | **3,118,010,368 字节(2.9 GB)** |
| 耗时 | `list` 全流程 **13.6 s**(解压 2.9 GB + ABF 解析 + 查 sqlitedb) |
| ABF | 40 个条目, 3,117,953,195 字节;头部在 3,117,998,080 |
| 模型 | 1 张用户表 `G10`, **152,008,007 行 × 5 列, 5 列全是 String** |
| 存储 | `idx` 字典 197.9 MB、`idx` 数据段 395.9 MB(单 partition `20.prt`) |

三条结论: 

1. 多线程布局与文档 11.1 的推断一致, **group 内顺序、group 间独立**;流式解压 + 临时文件 mmap 跑通, 峰值内存与文件大小无关(Drop 时临时文件自动删掉).
2. 152M 行 × 5 列大致对应 **10–15 GB CSV**, 这就是 S4/S7 的真实性能目标, 而不是小样本那种 100 行.
3. 这个样本 5 列全是 String, 所以 decimal / datetime / currency 的解码分支**仍未被真实数据覆盖**(只有小样本的 `debit`/`credit` 两个 Double 列).S4 的类型细节要么继续只用小样本, 要么再补一份带日期/金额列的模型.

### 11.5 S4 实测: 数值列解码

| 项 | 实测值 |
|---|---|
| `.idfmeta` 字段宽度 | Kaitai 的 `u8` = **8 字节**(`num_segments` / `records` / `base_id` 都是 8), `u1` 才是 1 字节, `u4` 4 字节 |
| `debit` 段 | records=100, base_id=1, compression_class=`0xABA5A`(HybridRLE), sub=`0xABA56` → **bit_width=32**, min_data_id=3, has_nulls=false |
| `.idf` | primary=16 条 `(data_value, repeat)`, 实际只有 `(3, 68)` 与 `(0xFFFFFFFF, 32)`, 后 14 条零填充; sub=17 个 64 位字 |
| 哨兵规则 | `data_value + 已消费个数 == 0xFFFFFFFF` → 这一段取位打包流, 已确认 |
| 值换算 | `value = (id + BaseId) / Magnitude`, 本例 BaseId=-3、Magnitude=100;首个位打包 id=25,750,443 → **257,504.4** |
| 对拍结果 | 与源 CSV(`D:\init\Deaktop\test_data\EasyCsv\xan\GL_TEST.csv`)比多重集: `debit` / `credit` **各 100 行完全一致** |

两个踩过的坑, 记下来省得再来一次: 

- 按 `u8`=1 字节读 `.idfmeta` 会立刻错位, 报"标记不匹配 `\<1:CS\\0`";改成 8 字节后所有字段(records=100、min=max=3/31,350,442)才对上.
- 前 68 行解出全 0 不是 bug: VertiPaq 为压缩把相同值排在一起, 存储序就是 `0` 在前. 所以**对拍只能比多重集, 不能比逐行顺序**.

### 11.6 S5 实测: 字符串字典与 Huffman

走的是 FFI: `vendor/xmhuffman`(`xmhuffman_kernel.h` + `xmhuffman_kernel.c`, 共约 10 KB, MIT), 只做三件事——展开 128 字节半字节码长表、建规范 Huffman 表、按位偏移解字符串.

`.dictionary`(字符串字典)的层: 

```
s32 type(=2) + 6×s32 hash
i64 store_string_count, s8 compressed, i64 longest, i64 page_count
page_count × Page { u64 mask, u8 nulls, u64 start, u64 count, u8 compressed,
                    "\\xDD\\xCC\\xBB\\xAA",
                    [compressed] u32 total_bits, u32 charset_id, u64 len,
                                 [u8 charset_used], u32 decode_bits,
                                 u8 encode_array[128], u64 buf_size, bytes,
                    [uncompressed] u64×3 + UTF-16LE 字符 + padding,
                    "\\xCD\\xAB\\xCD\\xAB" }
u64 handle_count, u32 elem_size(=8), handle_count × (u32 bit_offset, u32 page_id)
```

三种字符集模式(按 `charset_id` 区分): 

| `charset_id` | `charset_used` | 每个符号 | 解码 |
|---|---|---|---|
| `0x000ABA92`(general) | — | 1 字节 | 字节序列按 **UTF-16LE** 解释 |
| `0x000ABA91`(charset-based) | 0 | 1 字节 | 按 **latin-1** |
| `0x000ABA91`(charset-based) | ≠0 | 2 字节 `[sym, charset_used]` | 已经是 UTF-16LE 就绪 |

数据 ID 从 **3** 开始(2 是 NULL 哨兵), 页按顺序解码、页内按 handle 的位偏移切分.

验证结果: 小样本 `GL_TEST` 的 **12 列全部与源 CSV 多重集一致**(10 个字符串列 + 2 个 Double 列), 含 `description` 里的 `/`、10 位账号、中文没有乱码.

一个尚未解决的工程问题: 当前 `decode_column_text` 会把整列物化成 `Vec<Option<String>>`, 对 1.52 亿行的 `G10` 会吃十几 GB 内存. 流式分段输出是 **S7** 的活, 现阶段不拿大样本跑列解码.

---

### 11.7 S7 实测: 流式导出

两个关键事实: 

1. `.idf` 里段是**顺序排列**的, 所以不需要随机访问, 用游标 `next_idf_segment(bytes, &mut pos)` 按需读一段即可. 这样峰值内存只跟"一段 × 列数"有关, 和表总行数无关.
2. `.idfmeta` 的 SDOs **不能用来切分**. 实测 `year` / `debit` 的 CSDOs 都是 `size=0, offset=16`, 而且 `has_subsegment=true` 时里面还嵌一层 CSDOs: 

```
180: "<1:SDOs\0"  "<1:CSDOs\0"  i64=0(段大小)  i64=16(段偏移)
     "<1:CSDOs\0"  i64=136  i64=1  "CSDOs:1>\0"   ← 嵌套
     "CSDOs:1>\0"  "SDOs:1>\0"
```

一开始按 `size` 切片, 于是每列都报"第 0 段没有 SDOs 偏移". 改成游标顺序读之后彻底绕开这个问题.

段大小是 **1,048,576 行/段**(大样本 `G10` 152,008,007 行 → 145 段).

实测(`release`, `x86_64-pc-windows-msvc`):

| 样本 | 行数 | 建流 | 导出 | 吞吐 | 体积 |
|---|---|---|---|---|---|
| `small.pbix` / `GL_TEST` | 100 | 0.4 ms | 1.2 ms | — | 12.3 KB |
| `big.pbix` / `G10`(limit 1000 万) | 10,000,000 | 23.2 s | 11.3 s | 88 万行/秒 | 774 MB |
| `big.pbix` / `G10`(limit 3000 万) | 30,000,000 | 26.1 s | 29.2 s | 103 万行/秒 | 2.3 GB |
| `big.pbix` / `G10`(全量) | 152,008,007 | 29.2 s | **91.7 s** | **166 万行/秒** | 11.56 GB |

全量那一次从头到尾(解 2.2 GB XPress9 + 建流 + 写 11.6 GB CSV)约 **2 分 15 秒**, 行数与 `metadata.sqlitedb` 里的 `152,008,007` 完全一致.

- **建流**(读字典 + 解析 idfmeta)是一次性开销, 5 列字典约 23–30 s, 与行数无关.
- 峰值工作集 3.87 GB, 其中 2.9 GB 是解压后 ABF 的 mmap; 真正堆内存是"1 段 × 5 列"的字符串, 百 MB 级.
- 逐行校验 1000 万行: 标准 CSV 解析器读出 **0 个列数异常**; `idx` 列 1000 万个值**单调递增且零重复**(错位会立刻表现为大量重复).
- 全量文件按字节数 `\r\n`: **152,008,008 条 = 表头 + 152,008,007 行**, 一条不多——说明没有任何字段漏出裸换行(否则行数会变多).

小样本整表导出与源 CSV 的**整行多重集完全一致**(12 列). 另附 8 个 `csv.rs` 单元测试, 覆盖分隔符、`"` 双写、字段内 CRLF、TAB、`sanitize`、`quote=minimal`、`null-text`、LF 换行.

**注意**: CSV 的行序是 VertiPaq 的**物理存储序**(RLE/字典排序), 不等于原表顺序, 也不等于 `idx` 顺序. 需要确定顺序请导出后自行排序, 或后续加 `--order-by`.

### 11.8 S6 实测: 类型 → 文本

样本 `testdata/s6_types.pbix`(22 列 × 5 行, CSV 见 `testdata/s6_types.csv`, 生成脚本 `make_s6_types.py`).

**最重要的发现: 数值列也有字典.** 之前以为只有字符串列有 `.dictionary`, 实际上 Double / Decimal / DateTime 也会走字典, 此时 `.idf` 里存的是"第几个值", 字典里才是真正的数: 

```
0   s32 type        0=long(i64)  1=real(f64)  2=string(见 11.6)
4   6 × s32         保留 / 未解
28  i32 count
32  i32 (?)         这类文件里恒 0
36  i32 elem_size   8
40  count 个值
```

**头长不是固定的.** 不是所有模型都带 32 那个空位: 有的文件在 28 之后直接写 `elem_size`, 数据从 36 开始.按 40 字节头去读这种文件, 36 处读到的其实是第一个值的低 4 字节——第一个值刚好是 4, 就会得到"元素宽度异常: 4".元素宽本身也可能是 4(32 位存的 long / real).所以解析器不硬认偏移, 把 `(紧头 36, 宽在 32)` 和 `(带空位 40, 宽在 36)` 两组、宽 8 / 4 两种都当候选, 用 `头长 + count * 宽 == 文件长度` 挑能自洽的那组;紧头排在前面, 因为带空位的文件 32 处是 0 不会误命中, 反过来紧头文件的 36 处是数据, 很容易读成 4 或 8.只有 1 条记录时两种读法长度都碰得上, 靠这个顺序才不会挑错.

三处验证: `dbl` 字典里直接躺着 `0.1`、`0.3333333333333333`、`1e20`;23 MB 的 `LocalDateTable.Date` 字典满足 `40 + count*8 == 文件长度`(2,958,829 个 f64);`dec4` 是 i64 的 `12345678`.数据 ID 与字典下标的关系是 `index = id - 3`.

**各类型的真实存储形态**: 

| 类型 | 存储 | 换算 |
|---|---|---|
| String | 字符串字典 + Huffman | 见 11.6 |
| Int64 | 值编码 | `(id + BaseId) / Magnitude` |
| Double | real 字典(f64)或值编码 | 直接用 |
| Decimal / Currency | long 字典(i64, **放大 10⁴**) | `12345678` → `1234.5678` |
| DateTime | real 字典(f64, **OLE 日序**) | `46024.127835648149` → `2026-01-02 03:04:05` |
| Bool | 值编码, 0/1 | → `false` / `true` |

DateTime 是 OLE 日序这一点, 用 `2026-01-02 03:04:05` 对应的 `46024.127835648149` 直接确认, 不用猜刻度.

**输出规则**(全部输出字符串): 

| 情况 | 输出 |
|---|---|
| 整数 | `42`(无小数点) |
| 浮点 | 最短往返、**不用科学计数法**: `1e20` → `100000000000000000000`, `1e-20` → `0.00000000000000000001` |
| Decimal | 放大 10⁴ 还原, **去掉尾零**: `12345.6700` → `12345.67`, `0.0000` → `0` |
| DateTime | `yyyy-MM-dd HH:mm:ss`, 亚秒非零补 `.fff` |
| Bool | `true` / `false` |
| null | 空字段(可用 `--null-text` 改写) |

**一个必须说清楚的精度事实**: Power BI 的 DateTime 分辨率是 **1/300 秒**, 所以 `.999` 和 `.001` 存进模型时就已经不是原值了.实测 `2038-01-19 03:14:07.999` 存成 `…07.999999`, 量化为 1/300 秒后是 **`03:14:08.000`**;`.001` 同理退化成 `.000`.这不是解码误差, 是模型精度本身的限制——`.123`、`.500` 这类能落在 1/300 网格上的值都原样保留.

**与源 CSV 的差异**: 110 格中 20 格不同, 全部可归类: 

| 类别 | 例子 | 责任方 |
|---|---|---|
| 尾空白被裁 / 纯空白变空 | `'  padded  '` → `'  padded'`, `'\t'` → `''` | Power Query 解析 CSV |
| 越界日期变 null | `0001-01-01` → 空(模型只支持 1899-12-30 ~ 9999-12-31) | Power BI 模型 |
| 亚秒精度 | `.999` → `08.000` | 模型的 1/300 秒 |
| 数字格式选择 | `1e20` → 全数字, `0.00` → `0` | 我们的输出规则(有意为之) |

边界值全部正确: `1899-12-31 23:59:59`、`1900-01-01`、`2000-02-29`、`9999-12-31 23:59:59`、i64 上下界、`9007199254740993` 未退化成 `…992`.

## 12. 参考资料

- PBIXRay 文档(PBIX/ABF/XPress9/VertiPaq 解码的公开说明与 API 行为): https://www.pbixray.com/docs/
- PBIXRay: DataModel 分层(ZIP → XPress9 → ABF → VertiPaq 工作区): https://www.pbixray.com/posts/datamodel-engine/
- PBIXRay: `.idf` / `.idfmeta` 列数据重建: https://www.pbixray.com/posts/
- VertiPaq 字典与哈希索引: 同上站点
- DaxStudio 导出实现(对照, 仅作行为参考): `src/DaxStudio.Core/Exports/ExportDataWizardModel.cs`
- XPress9 与 MS-XCA 的关系、Windows 自带解码器: https://www.pbixray.com/posts/
### 10.21 发布版不挂控制台

main.rs 顶上一条 `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`: release 的 PE 子系统是 WINDOWS_GUI, 双击不再先弹黑框; debug 仍是 CONSOLE, 本地跑还能看到 panic 和日志. 核对办法是读 PE 头 NumberOfRvaAndSizes 后面那个 Subsystem 字段(偏移 e_lfanew + 24 + 68): release = 2, debug = 3, 再枚举进程窗口类确认只有 `Zed::Window` 一类, 没有 `ConsoleWindowClass`.

### 10.22 设置窗口(居中)

齿轮不再是空壳: 点开是屏幕正中的一层遮罩 + 一张卡片, 外观和"检查更新"同一套两层壳(米色壳 + 亮面板, 圆角 16 / 11), 只是把弹层换成了居中的遮罩.

**只有右上角的 × 能关**. 最早遮罩自己也接了 `on_click`, 结果是点卡片里任何一个按钮/输入框/勾选框都会把窗口关掉 —— 遮罩和卡片是兄弟节点, 点中卡片后事件仍然漏到了遮罩上. 现在遮罩只留 `occlude()`(挡住下层、压暗背景), 不接任何点击处理; 也不再有"点空白关闭"这个行为, 免得冒泡再踩一次.

里面四块, 都是"看一眼就懂、改完立刻生效":

| 项 | 落地方式 |
| --- | --- |
| 主题 亮色/暗色 | 和标题栏那个太阳/月亮是同一个 `toggle_theme`, 两处分段与图标永远一致 |
| 文件名前缀 | 默认 `p2c_`, 输入框边打边存(没有"保存"按钮); 写文件时过一遍 `safe_prefix` —— 去掉 `\ / : * ? " < > |`, 空的退回 `p2c_` |
| 一次性导完后自动打开文件夹 | `finish_batch` 里看 `auto_open_folder`, 直接 `explorer <pbix 目录>` |
| 启动时自动检查更新 | `new()` 末尾调一次 `start_update_check`, 静默查, 结果留在卡片里 |

底部"关于"一行是版本号(`env!("CARGO_PKG_VERSION")`)加两个入口: `打开仓库`(`cx.open_url` 到 GitHub) 和 `打开设置文件`(`explorer /select, settings.json`); 再下面一行左边是 `改动会自动保存`, 右下角 `恢复默认` 把导出相关的偏好一次性复位(引号/换行/分隔符/字段内换行/空值占位/文件名前缀), 并同步清掉两个输入框里的旧值 —— 只改字段的话面板上还显示旧文字, 看着像没生效. 没有"完成"按钮: 改动本来就是即时生效的.

新增的三个设置字段(`prefix` / `auto_open_folder` / `auto_check_update`)都带 `serde` 默认值, 老 `settings.json` 不用迁移.

### 10.23 自动检查更新: 每天最多一次

`Settings.update_checked_on` 存一个本地日期(`2026-12-15`), 启动时只有 `!= today_stamp()` 才查; 查完(不管成败, 含手动查)都把今天写进去并落盘, 所以一天里反复开关窗口也只碰一次 GitHub.

日期用 `GetLocalTime` 取**本地**日历, 不是"距上次 24 小时" —— 早上开机就该查得到, 而不是等到昨天那个时刻; 非 Windows 走 `SystemTime` + civil-from-days 折算.

实测(debug 的 stderr 打了探针): 把 `update_checked_on` 清空启动, 探针 `stored="" today=2026-12-15`, 之后 `settings.json` 里被写成 `2026-12-15`; 再启动一次探针 `stored="2026-12-15" today=2026-12-15`, 门就没放开.

### 10.24 空态不显示表列表

没打开文件时左卡片只留标题行那排图标(设置 / 检查更新 / 主题 / 打开), `☐ 表 0 / 0` 和空列表整块不渲染 —— 一个空列表没有可操作的东西, 留着只是噪音. 门开在 `render_left_card`: `self.file.is_some()` 才挂 `render_table_pane`; `file` 在 `load()` 一开始就被赋值, 所以"正在读取"那条仍然能看到.

### 10.25 更新源: GitHub / Gitee

`Settings.update_source` 存 `github` / `gitee`, 设置里两格分段切换; 切换后会清掉上一个源的结果(`UpdatePhase::Idle` + `update_checked_at = None`), 因为"GitHub 上已是最新"拿到 Gitee 上没有意义.

两个地址:

| 源 | 接口 | 仓库页 |
| --- | --- | --- |
| GitHub | `api.github.com/repos/tansen87/pbix2csv/releases/latest` | `github.com/tansen87/pbix2csv` |
| Gitee | `gitee.com/api/v5/repos/tansen87/pbix2csv/releases/latest` | `gitee.com/tansen87/pbix2csv` |

两边都是公开仓库, 匿名读即可; 返回的 `tag_name` / `html_url` / `body` 字段名一致, 所以一个解析函数吃两个源. 404 一律当"这个源还没发过版本", 不混进"检查失败". 卡片标题旁会标出当前源(检查更新 **GitHub**), 否则两个地址给出不同结果时会被当成 bug. 卡片正文除了版本号, 还带发布说明的前四行(`notes_preview`, 多于四行补一个省略号), 以及 `打开下载页`.

版本号还是 `crates/gui/Cargo.toml` 的 `0.1.0`, 打 `v0.1.0` 标签推上去就是第一个 release 的起点; 下载与安装(Peek 那套 latest.json + minisign + NSIS)仍未接, 现在到"看到新版本 → 去下载页"为止.

### 10.26 安装包与自动安装

发版产物从"一个 exe"变成 NSIS 安装包 + 同名 `.sha256`, 走 `installer/pbix2csv.nsi` 与 `.github/workflows/release.yml`(推 `v*` 标签触发).

安装器是 **per-user**(`$LOCALAPPDATA\Programs\pbix2csv`, `RequestExecutionLevel user`), 所以应用内可以把安装器直接拉起来, 不需要 UAC. 静默安装(`/S`)时 `.onInit` 先 `taskkill /IM pbix2csv-gui.exe`, 等 800ms 让文件锁释放再覆盖 —— 否则 `File` 会失败留下半装状态; 装完再 `Exec` 新 exe, 用户不用去开始菜单找.

应用侧:`fetch_latest_release` 解析附件(`pick_assets`), 按名字认 `<名字>-setup.exe` 与同名 `.sha256`, 两个都在才给"下载并安装"; 下载到 `%LOCALAPPDATA%\pbix2csv\updates`, 用系统自带 `certutil -hashfile` 算摘要核对(不引 `sha2`), 不一致直接删文件并报错, 一致才 `/S` 跑安装器然后退出. `UpdatePhase` 因此多了 `Downloading` / `Installing` 两态.

Gitee 镜像在同一次 workflow 里做: 建/更 release, 再 `attach_files` 传同样两个附件; 需要仓库 secret `GITEE_TOKEN`, 没配就跳过这一步, 不让 GitHub 那边的发布失败. 不写 `latest.json` —— 应用直接按附件名找, 省掉"清单里的 URL 指向哪个源"这个问题.

### 10.27 CLI 二期对齐

`export` 从"一次一张表、只出 CSV"补齐到与 GUI 同一套导出规则:

```
pbix2csv export model.pbix --table GL_TEST -o out.csv --verify          # 旧用法保持兼容
pbix2csv export model.pbix --tables all -o out/ --format parquet --verify
pbix2csv export a.pbix b.pbix --tables all -o out/ --verify             # 多文件, 失败不中断
pbix2csv export data/ --tables all -o out/ --recursive --prefix out_
```

- **多表**: `--table <表名>` 单表模式与旧行为一致(`-o` 是文件); `--tables all` 或 `--tables 表1,表2` 进入目录模式(`-o` 是输出目录), 文件名为 `{prefix}{表名}.{csv|parquet}`, 默认 `prefix=p2c_`, 表名非法字符替换为 `_`; 重复表名自动去重.
- **批量文件**: `files` 可以传多个 `.pbix` 或目录(`--recursive` 递归找), 多文件输出时每个 pbix 放一个 `<输出目录>/<pbix 文件名>/` 子目录, 避免同名表覆盖; 单个文件失败只记一条失败, 继续后续文件, 最后汇总并以失败退出码结束.
- **Parquet**: `--format csv|parquet` 复用 `core::parquet_export`, 列/行数上限/隐藏列选项与 CSV 一致.
- **校验与 manifest**: `--verify` 导出后重读文件: CSV 按 RFC 4180 解析核对每行列数与总行数, Parquet 读文件尾元数据核对, 同时算 SHA-256; 不一致删除输出文件并报错. 通过后写 `<输出文件名>.manifest.json` 到输出文件旁, 字段与 GUI 的 `data/*.manifest.json` 一致(`tool/version/exported_at/format/source_pbix/table/output/columns/rows/table_rows/limit/bytes/sha256/elapsed_ms/verify`, CSV 另带 `csv_options`). manifest 直接手写 JSON, CLI 不新增依赖.
- **缓存**: 默认走 `load_abf_cached`, 缓存目录是 `<cli 可执行文件目录>/cache`, 与 GUI 共用同一套 `cache_file_path` 与 3 天清理; `--no-cache` 退回纯 `load_abf`, 适合对比排查或临时文件.
- **验证**: 实测 `small.pbix` 单表 CSV / Parquet `--verify` 通过(manifest 可被 JSON 解析, 行数/列数/sha256 正确); 两文件 `--tables all` 批量导出生成各自子目录与 manifest; 目录里混入损坏 pbix 时好的文件照常导出、坏文件汇总报错且退出码为 1; `--limit` / `--columns` / `--quote all` / `--eol lf` 写入结果与 manifest 一致.
