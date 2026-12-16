//! 导出后校验: 把刚写出的 CSV 重新真解析一遍, 核对列数、行数并算 SHA-256.
//!
//! 解析按 RFC 4180 的引号规则走(引号内换行、`""` 转义), 不是简单按 `\n` 切行,
//! 这样字段内换行不会再被误判成多一行.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::sha256::Sha256;
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct VerifyReport {
    /// 数据行数(不含表头)
    pub rows: u64,
    /// 表头列数(同时等于每一行的列数)
    pub columns: usize,
    pub bytes: u64,
    pub sha256: String,
}

/// 重新解析 `path`, 要求每行列数 == `expected_columns`、数据行数 == `expected_rows`,
/// 并在同一次读取里算出文件 SHA-256.
pub fn verify_csv_file(
    path: &Path,
    delimiter: u8,
    expected_columns: usize,
    expected_rows: u64,
    mut progress: impl FnMut(u64, u64),
) -> Result<VerifyReport> {
    if expected_columns == 0 {
        return Err(Error::Format("校验失败: 期望列数为 0".into()));
    }

    let mut file = File::open(path)?;
    let total_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];

    let mut total_read: u64 = 0;
    let mut in_quotes = false;
    let mut quote_pending = false;
    let mut fields: u64 = 0;
    let mut row_has_content = false;
    let mut last_was_cr = false;
    let mut rows_seen: u64 = 0;
    let mut header_cols: Option<usize> = None;

    let finish_row = |fields: u64,
                          row_has_content: bool,
                          rows_seen: &mut u64,
                          header_cols: &mut Option<usize>|
     -> Result<()> {
        if !row_has_content {
            return Ok(());
        }
        let cols = (fields + 1) as usize;
        *rows_seen += 1;
        match *header_cols {
            None => {
                *header_cols = Some(cols);
                if cols != expected_columns {
                    return Err(Error::Format(format!(
                        "校验失败: 表头有 {cols} 列, 期望 {expected_columns} 列"
                    )));
                }
            }
            Some(h) => {
                if cols != h {
                    return Err(Error::Format(format!(
                        "校验失败: 第 {} 行有 {cols} 列, 期望 {h} 列",
                        *rows_seen
                    )));
                }
            }
        }
        Ok(())
    };

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total_read += n as u64;
        hasher.update(&buf[..n]);
        progress(total_read, total_bytes);

        for &b in &buf[..n] {
            if quote_pending {
                quote_pending = false;
                if b == b'"' {
                    // 引号内的 "" 是一个转义的双引号
                    row_has_content = true;
                    last_was_cr = false;
                    continue;
                }
                in_quotes = false;
                // 落到引号外继续处理当前这个字节
            }

            if in_quotes {
                if b == b'"' {
                    quote_pending = true;
                } else {
                    row_has_content = true;
                    last_was_cr = false;
                }
                continue;
            }

            match b {
                b'"' => {
                    in_quotes = true;
                    quote_pending = false;
                    row_has_content = true;
                    last_was_cr = false;
                }
                x if x == delimiter => {
                    fields += 1;
                    row_has_content = true;
                    last_was_cr = false;
                }
                b'\r' => {
                    finish_row(
                        fields,
                        row_has_content,
                        &mut rows_seen,
                        &mut header_cols,
                    )?;
                    fields = 0;
                    row_has_content = false;
                    last_was_cr = true;
                }
                b'\n' => {
                    if last_was_cr {
                        last_was_cr = false;
                    } else {
                        finish_row(
                            fields,
                            row_has_content,
                            &mut rows_seen,
                            &mut header_cols,
                        )?;
                        fields = 0;
                        row_has_content = false;
                    }
                }
                _ => {
                    row_has_content = true;
                    last_was_cr = false;
                }
            }
        }
    }

    if quote_pending {
        // 文件正好结束在一个引号上: 那是对当前字段的收尾引号
        in_quotes = false;
    }
    if in_quotes {
        return Err(Error::Format(format!(
            "校验失败: 第 {} 行字段引号没有闭合",
            rows_seen + 1
        )));
    }
    if row_has_content {
        finish_row(
            fields,
            row_has_content,
            &mut rows_seen,
            &mut header_cols,
        )?;
    }

    if rows_seen == 0 {
        return Err(Error::Format("校验失败: CSV 里连表头都没有".into()));
    }
    let data_rows = rows_seen - 1;
    if data_rows != expected_rows {
        return Err(Error::Format(format!(
            "校验失败: 文件里有 {data_rows} 行数据, 导出统计是 {expected_rows} 行"
        )));
    }

    Ok(VerifyReport {
        rows: data_rows,
        columns: header_cols.unwrap_or(expected_columns),
        bytes: total_read,
        sha256: hasher.finalize_hex(),
    })
}

/// Parquet 版校验: 先读文件尾的元数据核对列数与总行数, 再流式计算 SHA-256.
pub fn verify_parquet_file(
    path: &Path,
    expected_columns: usize,
    expected_rows: u64,
    mut progress: impl FnMut(u64, u64),
) -> Result<VerifyReport> {
    {
        use parquet::file::reader::FileReader as _;

            let file = File::open(path)?;
            let reader = parquet::file::reader::SerializedFileReader::new(file)
            .map_err(|err| Error::Format(format!("校验失败: 无法读取 parquet: {err}")))?;
        let meta = reader.metadata();
        let file_meta = meta.file_metadata();
        let cols = file_meta.schema_descr().num_columns();
        if cols != expected_columns {
            return Err(Error::Format(format!(
                "校验失败: parquet 有 {cols} 列, 期望 {expected_columns} 列"
            )));
        }
        let rows = file_meta.num_rows();
        if rows < 0 || rows as u64 != expected_rows {
            return Err(Error::Format(format!(
                "校验失败: parquet 里有 {rows} 行, 导出统计是 {expected_rows} 行"
            )));
        }
    }

    let mut file = File::open(path)?;
    let total_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total_read: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total_read += n as u64;
        hasher.update(&buf[..n]);
        progress(total_read, total_bytes);
    }

    Ok(VerifyReport {
        rows: expected_rows,
        columns: expected_columns,
        bytes: total_read,
        sha256: hasher.finalize_hex(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pbix2csv-verify-{}-{name}",
            std::process::id()
        ));
        let mut f = File::create(&path).unwrap();
        f.write_all(bytes).unwrap();
        path
    }

    #[test]
    fn parses_quotes_newlines_and_escapes() {
        let data = b"a,b,c\r\n\"x,1\",\"line1\r\nline2\",\"say \"\"hi\"\"\"\r\n2,,plain\r\n";
        let path = temp_file("ok.csv", data);
        let report = verify_csv_file(&path, b',', 3, 2, |_, _| {}).unwrap();
        assert_eq!(report.rows, 2);
        assert_eq!(report.columns, 3);
        assert_eq!(report.bytes, data.len() as u64);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn detects_wrong_column_count_and_row_count() {
        let path = temp_file("bad.csv", b"a,b\n1\n");
        assert!(verify_csv_file(&path, b',', 2, 1, |_, _| {}).is_err());
        let _ = std::fs::remove_file(path);

        let path = temp_file("short.csv", b"a,b\n1,2\n");
        assert!(verify_csv_file(&path, b',', 2, 2, |_, _| {}).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn detects_unclosed_quote() {
        let path = temp_file("unclosed.csv", b"a,b\n\"oops,2\n");
        assert!(verify_csv_file(&path, b',', 2, 1, |_, _| {}).is_err());
        let _ = std::fs::remove_file(path);
    }
}