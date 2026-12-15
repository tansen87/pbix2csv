//! CSV 输出(S7): 引号、转义、换行、列数断言都在这里.
//!
//! 规则(见 DESIGN.md 第 4 节): 
//! - 编码固定 UTF-8 无 BOM;
//! - 默认全字段加引号(`quote_all`), 任何分隔符冲突都免疫;
//! - 字段内的 `"` 双写;含 CR / LF / 分隔符时(minimal 模式)强制加引号;
//! - 每行校验列数, 不匹配立刻报错, 不静默错位;
//! - `sanitize` 可以把 CR / LF / TAB 换成空格, 给"只认行"的下游用.

use std::io::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sanitize {
    None,
    /// CR / LF / TAB → 空格
    Space,
}

#[derive(Debug, Clone)]
pub struct CsvOptions {
    pub delimiter: u8,
    pub crlf: bool,
    pub quote_all: bool,
    pub sanitize: Sanitize,
    /// 空值写成什么, 默认空字段
    pub null_text: String,
    /// 字段内的双引号换成这个字符, `None` 表示按 RFC 4180 双写(`"` → `""`).
    ///
    /// 给不认双写引号的下游用(某些老 BI 工具、按 `split(',')` 自己切的脚本).
    /// 代价是不可逆: 原来就有的 `_` 和替换出来的 `_` 分不出来, 所以默认关.
    pub quote_to: Option<char>,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            crlf: true,
            quote_all: true,
            sanitize: Sanitize::None,
            null_text: String::new(),
            quote_to: None,
        }
    }
}

pub struct CsvSink<W: Write> {
    w: W,
    opts: CsvOptions,
    ncols: usize,
    row: Vec<u8>,
}

impl<W: Write> CsvSink<W> {
    pub fn new(w: W, opts: CsvOptions) -> Self {
        Self {
            w,
            opts,
            ncols: 0,
            row: Vec::with_capacity(1024),
        }
    }

    pub fn write_header(&mut self, names: &[&str]) -> io::Result<()> {
        self.ncols = names.len();
        self.row.clear();
        for (i, name) in names.iter().enumerate() {
            if i > 0 {
                self.row.push(self.opts.delimiter);
            }
            self.push_field(name);
        }
        self.end_row()?;
        Ok(())
    }

    pub fn write_row(&mut self, cells: &[Option<&str>]) -> io::Result<()> {
        // 列数不一致是数据侧的问题, 报错让人看得见; 以前这里断言, panic 会把整条
        // 导出线程带走, 界面上只会看到"一直在导出"却永远不结束
        if cells.len() != self.ncols {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("列数不匹配: 表头 {} 列, 数据 {} 列", self.ncols, cells.len()),
            ));
        }

        self.row.clear();
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                self.row.push(self.opts.delimiter);
            }
            match cell {
                Some(v) => self.push_field(v),
                None => {
                    let null_text = self.opts.null_text.clone();
                    self.push_field(&null_text);
                }
            }
        }
        self.end_row()?;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }

    fn end_row(&mut self) -> io::Result<()> {
        if self.opts.crlf {
            self.row.push(b'\r');
        }
        self.row.push(b'\n');
        self.w.write_all(&self.row)
    }

    fn push_field(&mut self, value: &str) {
        let bytes = value.as_bytes();
        let quote_to = self.opts.quote_to;
        // 引号被换掉之后就不再是"需要加引号"的理由; 分隔符和换行仍然是
        let needs_quote = self.opts.quote_all
            || bytes.iter().any(|&c| {
                (c == b'"' && quote_to.is_none())
                    || c == self.opts.delimiter
                    || c == b'\r'
                    || c == b'\n'
            });

        if needs_quote {
            self.row.push(b'"');
        }

        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            match (c, self.opts.sanitize) {
                (b'"', _) => match quote_to {
                    Some(rep) => {
                        let mut buf = [0u8; 4];
                        self.row.extend_from_slice(rep.encode_utf8(&mut buf).as_bytes());
                    }
                    None => {
                        self.row.push(b'"');
                        self.row.push(b'"');
                    }
                },
                (b'\r', Sanitize::Space) => {
                    // CRLF 折成一个空格, 避免一个换行变两个空格
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    self.row.push(b' ');
                }
                (b'\n' | b'\t', Sanitize::Space) => self.row.push(b' '),
                _ => self.row.push(c),
            }
            i += 1;
        }

        if needs_quote {
            self.row.push(b'"');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(cells: &[Option<&str>], opts: CsvOptions) -> String {
        let mut buf = Vec::new();
        {
            let mut sink = CsvSink::new(&mut buf, opts);
            sink.write_header(&vec!["c"; cells.len()])
                .expect("表头应写入成功");
            sink.write_row(cells).expect("行应写入成功");
        }
        String::from_utf8(buf).expect("输出必须是 UTF-8")
    }

    #[test]
    fn delimiter_does_not_split_field() {
        let out = render(&[Some("a,b"), Some("c")], CsvOptions::default());
        assert_eq!(out, "\"c\",\"c\"\r\n\"a,b\",\"c\"\r\n");
    }

    #[test]
    fn quote_is_doubled() {
        let out = render(&[Some("say \"hi\"")], CsvOptions::default());
        assert_eq!(out, "\"c\"\r\n\"say \"\"hi\"\"\"\r\n");
    }

    #[test]
    fn embedded_newline_stays_in_one_row() {
        let out = render(&[Some("l1\r\nl2"), Some("x")], CsvOptions::default());
        assert_eq!(out, "\"c\",\"c\"\r\n\"l1\r\nl2\",\"x\"\r\n");

        // 回读必须只有 1 条数据行
        let rdr = csv_reader(out.as_bytes());
        assert_eq!(rdr.len(), 2);
        assert_eq!(rdr[1], vec!["l1\r\nl2".to_string(), "x".to_string()]);
    }

    #[test]
    fn tab_and_pipe_are_plain_chars() {
        let out = render(&[Some("a\tb|c")], CsvOptions::default());
        assert_eq!(out, "\"c\"\r\n\"a\tb|c\"\r\n");
    }

    #[test]
    fn custom_delimiter() {
        // 换成 `;` 后, 逗号就是普通字符; 而字段里出现 `;` 时才需要引号
        let mut opts = CsvOptions::default();
        opts.delimiter = b';';
        opts.quote_all = false;
        let out = render(&[Some("a,b"), Some("c;d")], opts);
        assert_eq!(out, "c;c\r\na,b;\"c;d\"\r\n");

        // `^` 同理: 正则里常见的字符, 想当分隔符用也没问题
        let mut opts = CsvOptions::default();
        opts.delimiter = b'^';
        opts.quote_all = false;
        let out = render(&[Some("a^b"), Some("c")], opts);
        assert_eq!(out, "c^c\r\n\"a^b\"^c\r\n");
    }

    #[test]
    fn sanitize_replaces_control_chars_with_space() {
        let mut opts = CsvOptions::default();
        opts.sanitize = Sanitize::Space;
        let out = render(&[Some("a\r\nb\tc")], opts);
        // CRLF 只折成一个空格
        assert_eq!(out, "\"c\"\r\n\"a b c\"\r\n");
    }

    #[test]
    fn minimal_mode_quotes_only_when_needed() {
        let mut opts = CsvOptions::default();
        opts.quote_all = false;
        let out = render(&[Some("plain"), Some("a,b")], opts);
        assert_eq!(out, "c,c\r\nplain,\"a,b\"\r\n");
    }

    #[test]
    fn null_written_as_placeholder() {
        let mut opts = CsvOptions::default();
        opts.null_text = "NULL".to_string();
        let out = render(&[Some("x"), None], opts);
        assert_eq!(out, "\"c\",\"c\"\r\n\"x\",\"NULL\"\r\n");
    }

    #[test]
    fn lf_line_endings() {
        let mut opts = CsvOptions::default();
        opts.crlf = false;
        let out = render(&[Some("a")], opts);
        assert_eq!(out, "\"c\"\n\"a\"\n");
    }

    #[test]
    fn lone_quote_becomes_four_quotes() {
        // 只有 1 个双引号最容易被手写 CSV 弄错: 字段值 `"` 落地是 4 个引号 ——
        // 外层一对包住字段, 里面那个自己再双写一遍
        let out = render(&[Some("\"")], CsvOptions::default());
        assert_eq!(out, "\"c\"\r\n\"\"\"\"\r\n");

        // minimal 模式也一样: 反向解析回来还是 1 个引号
        let mut opts = CsvOptions::default();
        opts.quote_all = false;
        let out = render(&[Some("\"")], opts);
        assert_eq!(out, "c\r\n\"\"\"\"\r\n");
        assert_eq!(csv_reader(out.as_bytes())[1], vec!["\"".to_string()]);
    }

    #[test]
    fn quote_at_both_edges() {
        // 值本身以引号开头结尾时, 两端各连写 3 个: 外层起始引号 + 双写的那一个
        let out = render(&[Some("\"abc\"")], CsvOptions::default());
        assert_eq!(out, "\"c\"\r\n\"\"\"abc\"\"\"\r\n");
        assert_eq!(csv_reader(out.as_bytes())[1], vec!["\"abc\"".to_string()]);
    }

    #[test]
    fn minimal_mode_quotes_a_field_holding_one_quote() {
        // 不带其它特殊字符、只有 1 个引号的字段, 也必须加引号, 否则会顶开字段边界
        let mut opts = CsvOptions::default();
        opts.quote_all = false;
        let out = render(&[Some("a\"b"), Some("plain")], opts);
        assert_eq!(out, "c,c\r\n\"a\"\"b\",plain\r\n");
        assert_eq!(csv_reader(out.as_bytes())[1], vec!["a\"b".to_string(), "plain".to_string()]);
    }

    #[test]
    fn sanitize_keeps_quotes_doubled() {
        // 换行被压成空格时, 引号照样双写, 两件事互不影响
        let mut opts = CsvOptions::default();
        opts.sanitize = Sanitize::Space;
        let out = render(&[Some("a\"b\r\nc")], opts);
        assert_eq!(out, "\"c\"\r\n\"a\"\"b c\"\r\n");
    }

    #[test]
    fn quote_to_replaces_instead_of_doubling() {
        let mut opts = CsvOptions::default();
        opts.quote_to = Some('_');
        let out = render(&[Some("he said \"hi\"")], opts);
        assert_eq!(out, "\"c\"\r\n\"he said _hi_\"\r\n");

        // 落地的字段里不该再出现双引号, 读回来是替换后的值
        assert!(!out.contains("\"\""));
        assert_eq!(csv_reader(out.as_bytes())[1], vec!["he said _hi_".to_string()]);
    }

    #[test]
    fn quote_to_in_minimal_mode_needs_no_quotes() {
        // 引号被换掉后, 字段里没有分隔符/换行, 就不必再加引号了
        let mut opts = CsvOptions::default();
        opts.quote_all = false;
        opts.quote_to = Some('_');
        let out = render(&[Some("a\"b"), Some("x,y")], opts);
        assert_eq!(out, "c,c\r\na_b,\"x,y\"\r\n");
    }

    #[test]
    fn quote_to_keeps_delimiter_quoting() {
        // 含分隔符时照样要包引号, 只是里头的引号变成了 `_`
        let mut opts = CsvOptions::default();
        opts.quote_to = Some('_');
        let out = render(&[Some("a,\"b\"")], opts);
        assert_eq!(out, "\"c\"\r\n\"a,_b_\"\r\n");
    }

    #[test]
    fn quote_to_replaces_every_quote_one_by_one() {
        // 替换是"一个引号换一个下划线", 不是"一段引号换一个":
        // 两个连着的引号(原本双写出来的那种)会变成两个下划线
        let mut opts = CsvOptions::default();
        opts.quote_to = Some('_');
        let out = render(&[Some("a\"b"), Some("\"\""), Some("x\"\"y")], opts);
        assert_eq!(out, "\"c\",\"c\",\"c\"\r\n\"a_b\",\"__\",\"x__y\"\r\n");
        assert_eq!(
            csv_reader(out.as_bytes())[1],
            vec!["a_b".to_string(), "__".to_string(), "x__y".to_string()]
        );
    }

    #[test]
    fn column_count_mismatch_is_an_error_not_a_panic() {
        // 曾经的 assert_eq! 会 panic, 在 GUI 里表现为"一直导出中"; 现在必须是错误
        let mut buf = Vec::new();
        {
            let mut sink = CsvSink::new(&mut buf, CsvOptions::default());
            sink.write_header(&["a", "b"]).expect("表头");
            let err = sink
                .write_row(&[Some("只有一列")])
                .expect_err("列数不对必须报错");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.to_string().contains("列数不匹配"));
        }
    }

    // 极简 CSV 解析, 只为验证"一行还是一条数据"
    fn csv_reader(bytes: &[u8]) -> Vec<Vec<String>> {
        let text = String::from_utf8_lossy(bytes).to_string();
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut field = String::new();
        let mut in_quotes = false;
        let mut chars = text.chars().peekable();

        while let Some(c) = chars.next() {
            if in_quotes {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        field.push('"');
                    } else {
                        in_quotes = false;
                    }
                } else {
                    field.push(c);
                }
                continue;
            }
            match c {
                '"' => in_quotes = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' if chars.peek() == Some(&'\n') => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
        if !field.is_empty() || !row.is_empty() {
            row.push(field);
            rows.push(row);
        }
        rows
    }
}