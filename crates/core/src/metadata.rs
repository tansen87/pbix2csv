//! 元数据层(S3): 读 `metadata.sqlitedb`, 把"表 → 列 → 存储文件"讲清楚.
//!
//! 依据实测(`testdata/small.pbix` 的 metadata.sqlitedb, 68 张表): 
//! 表名不带 `TMSCHEMA_` 前缀, 直接是 `Table` / `Column` / `ColumnStorage` …
//!
//! ```text
//! Table (ID, Name, IsHidden, SystemFlags)
//!   └─ Column (ID, TableID, ExplicitName, InferredName, ExplicitDataType,
//!              InferredDataType, IsHidden, ColumnStorageID, Type)
//!        └─ ColumnStorage (ID, ColumnID, StoragePosition, DictionaryStorageID,
//!                          Statistics_RowCount)
//!             ├─ DictionaryStorage (ID, StorageFileID) → StorageFile.FileName (.dictionary)
//!             └─ ColumnPartitionStorage (ColumnStorageID, SegmentStorageID, StorageFileID)
//!                  ├─ StorageFile (.idf)
//!                  └─ SegmentStorage.StorageFileID → StorageFile (.idfmeta)
//! ```
//!
//! `Column.Type`: 1=数据列, 2=计算列, 3=RowNumber(内部), 4=计算表列.
//! `ExplicitDataType == 1` 表示 Automatic, 真实类型在 `InferredDataType`.

use std::fs;
use std::path::PathBuf;

use rusqlite::{Connection, OpenFlags};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmoType {
    Automatic,
    String,
    Int64,
    Double,
    DateTime,
    Decimal,
    Bool,
    Binary,
    Other(i64),
}

impl AmoType {
    pub fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Automatic,
            2 => Self::String,
            6 => Self::Int64,
            8 => Self::Double,
            9 => Self::DateTime,
            10 => Self::Decimal,
            11 => Self::Bool,
            17 => Self::Binary,
            other => Self::Other(other),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Automatic => "Automatic".into(),
            Self::String => "String".into(),
            Self::Int64 => "Int64".into(),
            Self::Double => "Double".into(),
            Self::DateTime => "DateTime".into(),
            Self::Decimal => "Decimal".into(),
            Self::Bool => "Bool".into(),
            Self::Binary => "Binary".into(),
            Self::Other(c) => format!("Other({c})"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColumnInfo {
    pub name: String,
    pub ty: AmoType,
    pub hidden: bool,
    pub position: i64,
    /// 字典文件(`.dictionary`), 字符串列才有
    pub dictionary: Option<String>,
    /// 值编码参数: value = (id + base_id) / magnitude
    pub base_id: i64,
    pub magnitude: f64,
    /// 哈希索引文件(`.hidx`), 值编码列通常有
    pub hidx: Option<String>,
    /// 数据段文件(`.idf`), 多分区会有多个
    pub data_files: Vec<String>,
    /// 段元数据文件(`.idfmeta`)
    pub meta_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TableInfo {
    pub id: i64,
    pub name: String,
    pub hidden: bool,
    /// `SystemFlags != 0`: 内部表(`H$...` 这类层次结构存储)
    pub system: bool,
    pub rows: u64,
    pub columns: Vec<ColumnInfo>,
}

pub struct Model {
    pub culture: String,
    pub tables: Vec<TableInfo>,
    _temp: TempFile,
}

impl Model {
    /// 从一个 `metadata.sqlitedb` 的字节流打开模型.
    ///
    /// rusqlite 只接受路径, 所以先落一个临时文件;SQLite 本身是只读打开的.
    pub fn open(bytes: &[u8]) -> Result<Self> {
        let temp = TempFile::new()?;
        fs::write(temp.path(), bytes)?;

        let conn = Connection::open_with_flags(
            temp.path(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| Error::Format(format!("打开 metadata.sqlitedb 失败: {e}")))?;

        let culture: String = conn
            .query_row("SELECT COALESCE(Culture, '') FROM Model LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap_or_default();

        let mut tables = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT ID, Name, COALESCE(IsHidden, 0), COALESCE(SystemFlags, 0) \
                 FROM [Table] ORDER BY COALESCE(SystemFlags, 0), Name",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                ))
            })?;

            for row in rows {
                let (id, name, hidden, system) = row?;
                let columns = load_columns(&conn, id)?;
                let rows = columns_rows(&conn, id)?;
                tables.push(TableInfo {
                    id,
                    name,
                    hidden,
                    system,
                    rows,
                    columns,
                });
            }
        }

        Ok(Self {
            culture,
            tables,
            _temp: temp,
        })
    }

    pub fn user_tables(&self) -> impl Iterator<Item = &TableInfo> {
        self.tables.iter().filter(|t| !t.system)
    }

    pub fn total_rows(&self) -> u64 {
        self.user_tables().map(|t| t.rows).sum()
    }
}

fn load_columns(conn: &Connection, table_id: i64) -> Result<Vec<ColumnInfo>> {
    let mut stmt = conn.prepare(
        "SELECT COALESCE(c.ExplicitName, c.InferredName) AS name, \
                CASE WHEN c.ExplicitDataType = 1 THEN c.InferredDataType \
                     ELSE c.ExplicitDataType END AS dt, \
                COALESCE(c.IsHidden, 0), COALESCE(cs.StoragePosition, 0), \
                COALESCE(ds.BaseId, 0), COALESCE(ds.Magnitude, 0.0), \
                (SELECT sf.FileName \
                   FROM DictionaryStorage ds2 \
                   JOIN StorageFile sf ON sf.ID = ds2.StorageFileID \
                  WHERE ds2.ID = cs.DictionaryStorageID), \
                (SELECT sfh.FileName \
                   FROM AttributeHierarchy ah \
                   JOIN AttributeHierarchyStorage ahs ON ahs.ID = ah.AttributeHierarchyStorageID \
                   JOIN StorageFile sfh ON sfh.ID = ahs.StorageFileID \
                  WHERE ah.ColumnID = c.ID) \
           FROM [Column] c \
           JOIN ColumnStorage cs ON cs.ID = c.ColumnStorageID \
           LEFT JOIN DictionaryStorage ds ON ds.ID = cs.DictionaryStorageID \
          WHERE c.TableID = ?1 AND COALESCE(c.Type, 1) IN (1, 2, 4) \
          ORDER BY COALESCE(cs.StoragePosition, 0)",
    )?;

    let rows = stmt.query_map([table_id], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            r.get::<_, Option<i64>>(1)?.unwrap_or(1),
            r.get::<_, i64>(2)? != 0,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (name, dt, hidden, position, base_id, magnitude, dictionary, hidx) = row?;
        let (dictionary_fallback, data_files, meta_files) = load_storage(conn, &name, table_id)?;
        out.push(ColumnInfo {
            name,
            ty: AmoType::from_code(dt),
            hidden,
            position,
            dictionary: dictionary.or(dictionary_fallback),
            base_id,
            magnitude,
            hidx,
            data_files,
            meta_files,
        });
    }
    Ok(out)
}

/// 取某一列的存储文件: 字典、`.idf`、`.idfmeta`.
fn load_storage(
    conn: &Connection,
    column_name: &str,
    table_id: i64,
) -> Result<(Option<String>, Vec<String>, Vec<String>)> {
    let mut stmt = conn.prepare(
        "SELECT sf.FileName, sm.FileName \
           FROM [Column] c \
           JOIN ColumnStorage cs ON cs.ID = c.ColumnStorageID \
           JOIN ColumnPartitionStorage cps ON cps.ColumnStorageID = cs.ID \
           LEFT JOIN StorageFile sf ON sf.ID = cps.StorageFileID \
           LEFT JOIN SegmentStorage ss ON ss.ID = cps.SegmentStorageID \
           LEFT JOIN StorageFile sm ON sm.ID = ss.StorageFileID \
          WHERE c.TableID = ?1 AND COALESCE(c.ExplicitName, c.InferredName) = ?2 \
          ORDER BY cps.ID",
    )?;

    let mut dict = None;
    let mut data_files = Vec::new();
    let mut meta_files = Vec::new();

    let rows = stmt.query_map(rusqlite::params![table_id, column_name], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
        ))
    })?;

    for row in rows {
        let (idf, meta) = row?;
        if let Some(idf) = idf {
            if idf.ends_with(".dictionary") {
                dict = Some(idf);
            } else if idf.ends_with(".idf") {
                data_files.push(idf);
            }
        }
        if let Some(meta) = meta {
            meta_files.push(meta);
        }
    }

    // 字典一般不在 ColumnPartitionStorage 里, 单独查一次更稳
    if dict.is_none() {
        dict = conn
            .query_row(
                "SELECT sf.FileName \
                   FROM [Column] c \
                   JOIN ColumnStorage cs ON cs.ID = c.ColumnStorageID \
                   JOIN DictionaryStorage ds ON ds.ID = cs.DictionaryStorageID \
                   JOIN StorageFile sf ON sf.ID = ds.StorageFileID \
                  WHERE c.TableID = ?1 AND COALESCE(c.ExplicitName, c.InferredName) = ?2",
                rusqlite::params![table_id, column_name],
                |r| r.get::<_, String>(0),
            )
            .ok();
    }

    Ok((dict, data_files, meta_files))
}

fn columns_rows(conn: &Connection, table_id: i64) -> Result<u64> {
    let rows: Option<i64> = conn
        .query_row(
            "SELECT MAX(cs.Statistics_RowCount) \
               FROM [Column] c \
               JOIN ColumnStorage cs ON cs.ID = c.ColumnStorageID \
              WHERE c.TableID = ?1",
            [table_id],
            |r| r.get(0),
        )
        .unwrap_or(None);
    Ok(rows.unwrap_or(0).max(0) as u64)
}

struct TempFile(PathBuf);

impl TempFile {
    fn new() -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok(Self(std::env::temp_dir().join(format!(
            "pbix2csv-{}-{}.sqlite",
            std::process::id(),
            nanos
        ))))
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}