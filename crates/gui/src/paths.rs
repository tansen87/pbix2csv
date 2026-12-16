//! 软件同目录下的 data / cache 文件夹: 放设置、校验文件和解压缓存.

use std::path::PathBuf;

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub fn data_dir() -> PathBuf {
    exe_dir().join("data")
}

pub fn ensure_data_dir() -> std::io::Result<PathBuf> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 解压结果缓存目录: `<exe目录>/cache`.
pub fn cache_dir() -> PathBuf {
    exe_dir().join("cache")
}