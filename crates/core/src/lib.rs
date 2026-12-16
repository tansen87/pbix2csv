//! pbix2csv-core: 直读 .pbix 文件导出 CSV.
//!
//! 当前进度: S0 容器探针(ZIP 条目 / DataModel 形态 / XPress9 chunk 头).

pub mod abf;
pub mod cache;
pub mod column;
pub mod container;
pub mod csv;
pub mod dictionary;
pub mod error;
pub mod export;
pub mod format;
pub mod metadata;
pub mod parquet_export;
pub mod probe;
pub mod sha256;
pub mod verify;
pub mod xpress9;

pub use error::{Error, Result};