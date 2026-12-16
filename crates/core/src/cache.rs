//! 解压结果缓存: 把 PBIX 里 DataModel 解压出的 ABF 流落到 `<exe目录>/cache`, 下次直接复用.
//!
//! 缓存文件名由 PBIX 的绝对路径 + 大小 + 修改时间算出来, 源文件变了自然换新文件;
//! 超过 3 天的旧缓存会在下次打开时自动删掉.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::sha256::Sha256;

/// 缓存保留时长: 3 天.
pub const MAX_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// 删除缓存目录里超过 `max_age` 的旧文件, 失败就跳过, 不影响正常打开.
pub fn cleanup_expired(dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "abf" && ext != "tmp" {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(modified) = meta.modified().ok() else {
            continue;
        };
        let expired = now
            .duration_since(modified)
            .map(|age| age > max_age)
            .unwrap_or(false);
        if expired {
            let _ = fs::remove_file(&path);
        }
    }
}

/// 为某个 PBIX 生成稳定的缓存文件路径.
pub fn cache_file_path(dir: &Path, pbix: &Path) -> crate::Result<PathBuf> {
    let meta = fs::metadata(pbix)?;
    let canonical = fs::canonicalize(pbix).unwrap_or_else(|_| pbix.to_path_buf());

    let mut h = Sha256::new();
    h.update(canonical.to_string_lossy().as_bytes());
    h.update(&meta.len().to_le_bytes());
    if let Ok(modified) = meta.modified() {
        if let Ok(since) = modified.duration_since(UNIX_EPOCH) {
            h.update(&since.as_secs().to_le_bytes());
            h.update(&since.subsec_nanos().to_le_bytes());
        }
    }
    let hex = h.finalize_hex();

    let stem = pbix
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model");
    let safe_stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let safe_stem = if safe_stem.is_empty() {
        "model".to_string()
    } else {
        safe_stem
    };

    Ok(dir.join(format!("{safe_stem}-{}.abf", &hex[..16])))
}