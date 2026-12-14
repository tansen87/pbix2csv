# 本地 PBIX → CSV: Rust 实现方案(v2, 范围收窄到本地文件)

## 0. 先说结论

你提的两件事是独立问题, 混在一起会互相拖累: 

| 问题 | 本质 | 能不能根治 |
|---|---|---|
| **导出会"错行"** | CSV 写入契约没兜住(引号 / 换行 / 分隔符 / 编码 / 结尾符) | **能**, 这是确定性的工程问题, 不是"字段有毒" |
| **导出极慢** | 取数方式: `TOPNSKIP` 每次 1 万行反复扫表 | **能**, 换成"一次请求 + 流式落盘", 量级差别 |

范围收窄到"本地 PBIX"之后, 路线也变了: **没有 HTTP 入口, 只剩两条**——连本地引擎(要自己实现 Microsoft 的私有传输层), 或者直接解析 .pbix 文件(跳过引擎).两条都能做成 Rust 工具, 成本差一倍, 取舍见第 3 节.

**但先别写代码.** 第 2 节有个 10 分钟的实验, 能直接验证诊断、并锁定后面所有决策.

---

## 1. 先纠正一个前提

上一版按"云端 XMLA"给的主线, 你既然只用本地 PBIX, 那条线作废.本地 PBIX 的现实是: 

- Power BI Desktop 打开文件时会在后台起一个 `msmdsrv.exe`(完整的 SSAS Tabular 引擎), 监听**随机 TCP 端口**.端口号在
  `%LocalAppData%\Microsoft\Power BI Desktop\AnalysisServicesWorkspaces\AnalysisServicesWorkspace*\Data\msmdsrv.port.txt`
  (Store 版在 `%userprofile%\Microsoft\Power BI Desktop Store App\...`), 同目录还有 `msmdsrv.pid.txt`.
- 这个实例**没有 HTTP 入口**.DaxStudio / Tabular Editor / SSMS 连它, 走的是 `TCP + DIME 分帧 + 二进制 XML + XPRESS 压缩 + GSS-API(NTLM/Kerberos)`, 也就是 [MS-SSAS] 规范里那套.
- 所以"用 Rust 写本地 PBIX 导出器", 绕不开这层协议——除非走"直接解析文件".

一个能省很多事的开关: `PBI Desktop.exe /diagnosticsport:1680 some.pbix` 可以把端口固定, 调试期很有用.

---

## 2. 先做这个 10 分钟实验(不用写一行 Rust)

DaxStudio 自己的两条导出路径, 恰好就是"分批"和"单请求"的对照: 

```powershell
# A. 分批路径: Export Data(内部 TOPNSKIP 1 万行一批)—— 你说的"极慢"
dscmd export csv C:\temp\a -s localhost:PORT -d "<GUID>" -t "Sales"

# B. 单请求路径: 查询导出(一次性 reader 直写, 不分页)
dscmd csv C:\temp\b.csv -s localhost:PORT -d "<GUID>" -q "EVALUATE 'Sales'"
```

源码依据: `ExportDataWizardModel.ExportDataToCsvFilesAsync` 是
`for (offset=0; offset<totalRows; offset+=10000) { EVALUATE TOPNSKIP(10000, offset, 'T') }`, 每批一个新请求；
而 `ResultsTargetTextFile` 是拿一个 reader, `while(reader.Read())` 直接写文件, **没有分批**.

**如果 B 比 A 快一个数量级, 诊断就确认了**: 慢在分批扫表, 不在 C#、不在 ADOMD、不在 CSV 写出.Rust 版的价值 = 把 B 这种"单请求"做成稳定、正确、能并行、内存恒定的工具.

如果 A 和 B 差不多慢, 说明瓶颈在引擎序列化或 ADOMD 缓冲本身, 结论要改——那时优先做"直接解析 .pbix".

这个实验还顺带给出两个基准数: 单表耗时、CSV 字节数.后面所有优化都对着它比.

---

## 3. 两条技术路线

| | **路线 A: 连本地引擎** | **路线 B: 直接解析 .pbix** |
|---|---|---|
| 原理 | 端口发现 → TCP → DIME 分帧 → 认证 → XMLA `Execute` → 流式解析 rowset → CSV | 解 ZIP → 解 XPress9 → 解析 ABF → 读 `metadata.sqlitedb` → 按列解 `.idf / .idfmeta / .dictionary / .hidx` → 拼行 → CSV |
| 需要开 Desktop | 是(文件必须在 Desktop 里打开) | **否**, 只要文件 |
| 能跑 DAX | 能(任意 `EVALUATE`) | 不能, 只能按列 dump |
| 数据保真 | 与 Desktop 一致(计算列/计算表/RLS 语义都走引擎) | 仅导入表；计算列/表在 VertiPaq 里能读到, 但类型与格式要自己还原；RLS 行不参与；DirectQuery 表**没有本地数据** |
| 行顺序 | DAX 输出顺序 | **存储顺序**(VertiPaq 为压缩会重排), 与 Desktop 看到的不同 |
| 难度 | ★★★★(协议层是硬骨头) | ★★★★★(格式层, 但有公开文档和 Python 参考实现) |
| 跨平台 | Windows only | 可跨平台(CI/批处理有优势) |
| 估时 | 2–3 周 | 再 1.5–2 周 |

**建议先 A.** 保真度无争议(你要的是"和 Desktop 里一样的数据"), 而且同一套 DAX 流式通道以后想加"查询导出"可以直接复用；协议是 Microsoft 公开规范, 不是逆向.

**B 是补位**: 不想开 Desktop、要在 Linux/CI 批量跑、或模型大到引擎单次结果集装不下时用.B 不是玄学——`PBIXRay` 这个 Python 库已经把整条格式链路(XPress9 → ABF → sqlitedb → idf 解码 → 按段流式出表)跑通并写了文档, 可行性已被证明；Rust 版等于重写它, 工作量大但可估.

---

## 4. 路线 A 的实现要点

### 4.1 连接

```
1) 端口发现
   ...\AnalysisServicesWorkspaces\AnalysisServicesWorkspace*\Data\
       msmdsrv.port.txt   ← 端口
       msmdsrv.pid.txt    ← pid, 用它反查是哪个 pbix(Get-CimInstance Win32_Process 取命令行)
   多实例时按 pid/启动时间挑；也支持 --port 手动指定

2) TCP → GSS-API 握手(NTLM / Negotiate, 用 sspi crate)
   本地回环 + 同用户, NTLM 通常能过；若实例要求加密, 后续每条 DIME 记录的数据段
   走 sspi 的 wrap/unwrap(NTLM 下是 RC4 + 签名, sspi 已有, 不用自己写密码学)

3) Discover(建议做): 取 catalog 名
   PBI Desktop 的数据库名是 GUID, 用 DBSCHEMA_CATALOGS 查, 
   或直接读 msmdsrv 工作目录里的 metadata
```

### 4.2 报文

DIME 记录布局([MS-DIME] 2.2): `VERSION(1) | MBZ(1) | OPTIONS(2) | OPTIONS_LENGTH(4) | ID_LENGTH(4) | TYPE_LENGTH(4) | DATA_LENGTH(4) | ID | TYPE | DATA | 4 字节对齐填充`, `OPTIONS` 的 MB 位标记消息结束.第一条记录的数据段是 caps 协商 payload, 其余记录拼起来才是 SOAP 信封.

**关键减负点: caps 由客户端决定.** 第一帧把 `REQ_SX`、`REQ_XPRESS`、`RESP_SX`、`RESP_XPRESS` 全置 0, 就能让服务器**回纯文本 XML、不压缩**, BXML 与 XPRESS 解码整体推迟到性能阶段([MS-SSAS] 3.2.3).这一条能砍掉第一版约三分之一工作量.

```xml
<Envelope xmlns="http://schemas.xmlsoap.org/soap/envelope/"><Body>
  <Execute xmlns="urn:schemas-microsoft-com:xml-analysis">
    <Command><Statement>EVALUATE 'Sales'</Statement></Command>
    <Properties><PropertyList>
      <Catalog>3b3dff0-....</Catalog>
      <Format>Tabular</Format>
      <Culture>en-US</Culture>   <!-- 固定, 保证小数点与日期可复现 -->
      <Timeout>0</Timeout>        <!-- 大表必须不限时 -->
    </PropertyList></Properties>
  </Execute>
</Body></Envelope>
```

坑: DAX 里的 `&`、`<`、`>` 必须 XML 转义, `EVALUATE FILTER(T, T[x] > 1)` 原样发会 500.

### 4.3 流式解析

tabular rowset 结构固定: 先 `<xsd:schema>`(列名 + `xsi:type`), 再 `<root>` 里一串 `<row>`, 每行按列序一串 `<c>`, 空值是 `<c xsi:nil="true"/>`.

```rust
match reader.read_event_into(&mut buf)? {
    Event::Start(e) if e.name().as_ref() == b"xsd:element" => { /* 收集 name / type */ }
    Event::Start(e) if e.local_name().as_ref() == b"row"   => cells.clear(),
    Event::Text(t)  if in_cell => cells.push(t.unescape()?),
    Event::Empty(e) if e.local_name().as_ref() == b"c"     => cells.push(""),
    Event::End(e)   if e.local_name().as_ref() == b"row"   => sink.write_row(&cells)?,
    Event::Eof => break,
    _ => {}
}
```

四个必须注意: 

1. 用 **local name** 匹配, 别把 `xsd:` 前缀写死；
2. 值**原样透传**到 CSV——XMLA 返回的本来就是格式化好的字符串(日期 ISO、小数点由 `Culture` 决定), 不要 `parse::<f64>()` 再格式化, 既慢又引入精度与本地化差异；
3. 列数按 schema 校验, 不是数第一行有几个 `<c>`；
4. 响应可能含**多个 `<root>`**(一条查询多个 `EVALUATE`), 按 root 计数分文件.

### 4.4 并发与批策略

- 表间并发: `tokio::Semaphore`, 默认 2(本地引擎核数有限, 开多了互相抢)；每表独立连接.
- `--batch-rows 0`(默认)单请求；`--batch-rows N` 只在引擎报内存/结果集超限时用, 捕获 Fault 后自动减半并从已导出行数续跑, 写 `.part` + manifest.
- `--legacy-paging` 开关保留(对齐 DaxStudio 的 1 万行行为), 只在排查兼容问题时用.

---

## 5. CSV 正确性: 把"错行"从根上掐掉

先列清"错行"的 7 个真实成因, 逐条封死: 

| 成因 | 现象 | 处理 |
|---|---|---|
| 字段含 **CR / LF**(多行文本、备注、地址) | 下游按行切 → 后面全部串位 | 该字段整体加引号；`--sanitize-newlines` 可替换成空格 |
| 字段含分隔符 `,`(或本地化后的 `;`) | 列数变多 | 命中即加引号；**分隔符固定 `,`**, 不跟 locale 走 |
| 字段含双引号 | 引号失配, 解析炸 | 双写转义 |
| 首尾有空格/制表符 | 被 trim 或对齐错乱 | 字符串列一律加引号 |
| 混写 CRLF 与 LF | 不同解析器行为不一致 | 统一 EOL, 默认 CRLF |
| UTF-16 无 BOM | 被当 UTF-8 读, 整片乱码 | 默认 UTF-8 无 BOM；`--encoding utf16` 时**强制写 BOM** |
| `TOPNSKIP` 分页无排序保证 | 行重复/缺失(不是错位, 但同样破坏"行数=表行数") | 默认单请求, 从根上不存在 |

两道保险: 

1. **逐行列数断言**: 写入时校验 `cells.len() == ncols`, 不匹配立刻报错并把原始行 dump 到 `*.bad.log`, 绝不静默错位；
2. **`--verify` 校验模式**: 写完后重新真解析一遍 CSV(处理引号内的换行), 核对每行列数一致、行数与引擎返回一致.

writer 本身(约 100 行, 比任何 CSV 库都快, 行为完全可控): 

```rust
pub struct CsvSink<W: Write> {
    w: BufWriter<W>,        // 4MB
    delim: u8,              // b','
    eol: (u8, u8),          // CR, LF
    ncols: usize,
    quoted: Vec<bool>,      // 按 schema: 字符串列恒 true
    row: Vec<u8>,           // 复用缓冲
}

fn write_row(&mut self, cells: &[&str]) -> io::Result<()> {
    assert_eq!(cells.len(), self.ncols, "column count mismatch");
    self.row.clear();
    for (i, v) in cells.iter().enumerate() {
        if i > 0 { self.row.push(self.delim); }
        let b = v.as_bytes();
        let need = self.quoted[i]
            || b.iter().any(|&c| c == b'"' || c == self.delim || c == 13 || c == 10);
        if need {
            self.row.push(b'"');
            for &c in b { if c == b'"' { self.row.push(b'"'); } self.row.push(c); }
            self.row.push(b'"');
        } else {
            self.row.extend_from_slice(b);
        }
    }
    self.row.push(self.eol.0);
    self.row.push(self.eol.1);
    self.w.write_all(&self.row)   // 一行一次 write, 不是一格一次
}
```

**另外认真建议**: 如果这些"有毒字段"是长期困扰, 输出 **parquet**(可选开关)能一次性消灭整类问题——列式、二进制、没有引号与换行概念、体积小 3–8 倍.CSV 留给需要人眼看的场景.

---

## 6. 性能预算

本地回环没有带宽问题, 只剩三段成本: 

| 环节 | 现状(分批) | 目标(单请求流式) |
|---|---|---|
| 引擎产出 | 每 1 万行重扫一遍表 | 一遍 |
| XMLA 文本解析 | ADOMD 内部 + 对象装箱 | quick-xml 流式, 单核 200–300 MB/s |
| CSV 写出 | 逐格 CsvHelper | 手写 >1 GB/s, 基本可忽略 |

估算: 中等表从"分钟级"到"十几秒级", 大表(千万行)改善更明显, 预期 **5–50×**(区间取决于原表大小与字段宽度, 用第 2 节基准校准).第一版先把"正确 + 单请求"做出来、测出真实数字, 再决定是否上 BXML/XPRESS(体积小 30–40%、解析更快, 还能再提 20–40%).

---

## 7. 里程碑(重排后)

| 阶段 | 内容 | 估时 | 判定 |
|---|---|---|---|
| **M0 验证** | 第 2 节实验 + 抓一份真实响应当 fixture(Wireshark 或临时 C# 小工具) | 0.5 天 | 拿到 A/B 基准, 决策锁定 |
| **M1 连通** | 端口发现 + TCP/DIME + NTLM + 纯文本 XML + `Execute` + 单表流式 CSV | 3–5 天 | `daxcsv export --port 50761 --table Sales -o sales.csv` 出正确文件 |
| **M2 正确性** | CSV 契约(引号/EOL/编码/断言/`--verify`)、列名与类型、多根结果集 | 2–3 天 | 含多行/引号/逗号的字段 100% 不错行 |
| **M3 规模化** | 表发现、多表、并发、进度(行/秒 + MB/秒)、manifest 断点续跑 | 3–4 天 | 整模型一条命令跑完, 中断可续 |
| **M4 提速** | BXML + XPRESS、解析与写盘双线程流水线、零拷贝 | 3–5 天 | 相对 M3 再快 30%+ |
| **M5 离线(可选)** | 直接解析 .pbix(XPress9 → ABF → sqlitedb → idf) | 1.5–2 周 | 不开 Desktop 也能导 |

路 A 走完 M1–M4 约 2–3 周(单人、熟悉 Rust 异步 IO 的前提下).

---

## 8. 风险

1. **GSS-API seal/unseal 是最大不确定项**.先试"连接级认证、不加密载荷"；实例拒绝再加 wrap/unwrap(`sspi` 有现成接口).真卡住时的降级方案是装 IIS + `msmdpump.dll` 走 HTTP, 代价是部署重.
2. **Windows only**(本地引擎决定, 绕不开；M5 才可能跨平台).
3. **契约污染**: Desktop 小版本基本不动传输层, 但 BXML 细节偶有变化；纯文本 XML 路径更稳.
4. **DirectQuery 模型**: 数据不在本地, 路线 A 能查但受源端限制, 路线 B 无数据可导.
5. **与 DaxStudio 输出不完全一致**: 它会清洗列名(去方括号)、按 locale 格式化日期.提供 `--compat daxstudio`, 别默认开.
6. **许可证**: DaxStudio 是 MS-RL, 按 Microsoft 公开规范独立实现协议, 不要逐文件翻译其代码.

---

## 9. 如果只想马上止血(半天, 不写 Rust)

改 DaxStudio 三处, 编译一次: 

- `ExportDataWizardModel`: `MaxBatchSize` 从 `10000` 提到 `500000`；
- 单元格循环把 `reader.GetFieldType(i)` 提到循环外缓存(现在每格都在调)；
- `StreamWriter` 外套 `BufferedStream(1MB)`, 并显式设 `csvWriter.Configuration.NewLine = CRLF`.

通常能拿 5–20 倍且不改架构.Rust 版真正多出来的是: 不依赖 .NET/ADOMD、单二进制、内存恒定、能并行、能出 parquet、以后能接 GUI(比如你熟的 GPUI).

---

## 10. 需要你确认

1. 第 2 节的实验能跑吗？把 A/B 两个耗时发我, 用真实数字定 M1 的目标值.
2. "有毒字段"具体是哪一类——多行文本、含引号、含逗号、还是控制字符？这决定默认是否开 `--sanitize-newlines`.
3. 这些表通常是**导入模式**还是 **DirectQuery**？DirectQuery 会改变整条路线的收益判断.