//! A temporary, read-only SQLite snapshot. Only table capabilities leave this module.
//! No caller-provided SQL, planner connection, original path or archive path is used.
use rusqlite::{config::DbConfig, limits::Limit, types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[path = "sqlite_query.rs"]
mod query;
pub use query::Query;
#[path = "sqlite_scan.rs"]
mod scan;
pub use scan::export_json;

pub const MAX_DB: usize = 512 * 1024 * 1024;
const MAX_TABLES: usize = 512;
const BAD: &str =
    "Не удалось прочитать SQLite. Выбери целую копию без шифрования и отдельного журнала.";
const IO: &str = "Не удалось скопировать SQLite. Проверь файл и свободное место.";
pub struct Table {
    db: Arc<Mutex<Connection>>,
    pub name: String,
    pub columns: Vec<String>,
    pub preview: String,
    pub partial: bool,
}
pub struct Snapshot {
    pub tables: Vec<Table>,
    pub omitted: usize,
    pub wal: bool,
}
fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
fn excluded(name: &str) -> bool {
    let lower = name.to_lowercase();
    name.len() > 160
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        || [
            "password",
            "passwd",
            "secret",
            "token",
            "credential",
            "cookie",
            "apikey",
            "api_key",
            "private_key",
            "session",
            "парол",
            "токен",
        ]
        .iter()
        .any(|p| lower.contains(p))
}
fn budget(db: &Connection, seconds: u64) {
    let started = Instant::now();
    let mut ticks = 0usize;
    db.progress_handler(
        2000,
        Some(move || {
            ticks += 1;
            ticks > 250_000 || started.elapsed() > Duration::from_secs(seconds)
        }),
    );
}
fn discover(db: &Connection, name: &str) -> rusqlite::Result<(Vec<String>, bool)> {
    let mut info = db.prepare(&format!("PRAGMA main.table_xinfo({})", quote(name)))?;
    let mut columns = Vec::new();
    let mut partial = false;
    let mut rows = info.query([])?;
    while let Some(row) = rows.next()? {
        let col: String = row.get(1)?;
        let ty: String = row.get(2)?;
        if row.get::<_, i32>(6)? != 0 || excluded(&col) || ty.eq_ignore_ascii_case("BLOB") {
            partial = true;
        } else {
            columns.push(col);
        }
    }
    Ok((columns, partial))
}
fn cell(value: ValueRef<'_>, max: usize, clipped: &mut bool) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => json!(n),
        ValueRef::Real(n) => json!(n),
        ValueRef::Blob(_) => {
            *clipped = true;
            Value::Null
        }
        ValueRef::Text(bytes) => {
            let mut len = bytes.len().min(max);
            while len < bytes.len() && len > 0 && bytes[len] & 0xc0 == 0x80 {
                len -= 1;
            }
            *clipped |= len < bytes.len();
            json!(String::from_utf8_lossy(&bytes[..len]))
        }
    }
}
fn preview(db: &Connection, name: &str, cols: &[String]) -> rusqlite::Result<String> {
    let mut out = cols
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ");
    let mut clipped = cols.len() > 12;
    let select = cols
        .iter()
        .take(12)
        .map(|c| quote(c))
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = db.prepare(&format!(
        "SELECT {select} FROM main.{} LIMIT 3",
        quote(name)
    ))?;
    let mut rows = stmt.query([])?;
    for _ in 0..2 {
        let Some(row) = rows.next()? else {
            break;
        };
        out.push('\n');
        for i in 0..cols.len().min(12) {
            if i > 0 {
                out.push_str(" · ");
            }
            let v = cell(row.get_ref(i)?, 120, &mut clipped);
            match v {
                Value::String(text) => out.push_str(&text),
                Value::Null => out.push('—'),
                _ => out.push_str(&v.to_string()),
            }
        }
    }
    if clipped || rows.next()?.is_some() {
        out.push_str("… [превью сокращено]");
    }
    Ok(out)
}
/// The caller supplies its private cache directory. Unlink the new file once
/// SQLite holds a read-only descriptor so even process death releases the copy.
pub fn inspect_reader(
    mut input: impl Read,
    size: usize,
    cache: &Path,
) -> Result<Snapshot, &'static str> {
    use std::os::unix::fs::OpenOptionsExt;
    if size > MAX_DB {
        return Err("SQLite больше 512 МБ. Выбери меньшую копию.");
    }
    let mut header = [0u8; 100];
    if size < 100
        || input.read_exact(&mut header).is_err()
        || !header.starts_with(b"SQLite format 3\0")
    {
        return Err("Нужна обычная база SQLite 3 без шифрования.");
    }
    let wal = header[18..20] == [2, 2];
    if wal {
        header[18..20].fill(1);
    }
    let path = cache.join(format!("dv-read-{}.sqlite", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|_| IO)?;
    let opened = (|| {
        file.write_all(&header).map_err(|_| IO)?;
        let rest = size - header.len();
        let copied = std::io::copy(&mut input.take(rest as u64 + 1), &mut file).map_err(|_| IO)?;
        if copied != rest as u64 {
            return Err(BAD);
        }
        drop(file);
        Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| BAD)
    })();
    fs::remove_file(path).map_err(|_| IO)?;
    inspect_inner(opened?, wal, size).map_err(|_| BAD)
}
fn inspect_inner(db: Connection, wal: bool, size: usize) -> rusqlite::Result<Snapshot> {
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    db.execute_batch("PRAGMA cache_size=-4096; PRAGMA query_only=ON; PRAGMA mmap_size=0;")?;
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 512 * 1024)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 32 * 1024 * 1024)?;
    db.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, 60)?;
    budget(&db, 12);
    query::register(&db)?;
    if size <= 32 * 1024 * 1024 {
        let check: String = db.query_row("PRAGMA main.quick_check(1)", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    let mut stmt = db.prepare("PRAGMA main.table_list")?;
    let mut rows = stmt.query([])?;
    let mut names = vec![];
    let mut omitted = 0;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if row.get::<_, String>(2)? != "table" || name.to_ascii_lowercase().starts_with("sqlite_") {
            continue;
        }
        if excluded(&name) || names.len() >= MAX_TABLES {
            omitted += 1;
            continue;
        }
        names.push(name);
    }
    drop(rows);
    drop(stmt);
    names.sort();
    let shared = Arc::new(Mutex::new(db));
    let conn = shared.lock().unwrap();
    let mut tables = vec![];
    for name in names {
        let (columns, partial) = discover(&conn, &name)?;
        if columns.is_empty() {
            omitted += 1;
            continue;
        }
        let Ok(preview) = preview(&conn, &name, &columns) else {
            omitted += 1;
            continue;
        };
        tables.push(Table {
            db: shared.clone(),
            name,
            columns,
            partial,
            preview,
        });
    }
    Ok(Snapshot {
        tables,
        omitted,
        wal,
    })
}

#[path = "sqlite_export_reader.rs"]
mod export_reader;
pub use export_reader::read_export;
