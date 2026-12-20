//! Read an untrusted SQLite snapshot in its own connection. Never open a path,
//! run migrations, load extensions or accept statements supplied by a caller.
use rusqlite::{config::DbConfig, limits::Limit, types::ValueRef, Connection, MAIN_DB};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const MAX_DB: usize = 32 * 1024 * 1024;
const MAX_TABLES: usize = 64;
const MAX_COLUMNS: usize = 48;
const MAX_ROWS: usize = 300;
const MAX_TABLE_BYTES: usize = 128 * 1024;

pub struct Table {
    pub name: String,
    pub rows: usize,
    pub sample: String,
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
fn sample(db: &Connection, name: String) -> rusqlite::Result<Option<Table>> {
    let mut info = db.prepare(&format!("PRAGMA main.table_xinfo({})", quote(&name)))?;
    let mut columns = Vec::new();
    let mut partial = false;
    let mut rows = info.query([])?;
    while let Some(row) = rows.next()? {
        let col: String = row.get(1)?;
        let declared: String = row.get(2)?;
        if row.get::<_, i32>(6)? != 0
            || excluded(&col)
            || declared.eq_ignore_ascii_case("BLOB")
            || columns.len() >= MAX_COLUMNS
        {
            partial = true;
            continue;
        }
        columns.push(col);
    }
    if columns.is_empty() {
        return Ok(None);
    }
    let select = columns
        .iter()
        .map(|c| quote(c))
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = db.prepare(&format!(
        "SELECT {select} FROM main.{} LIMIT ?1",
        quote(&name)
    ))?;
    if !stmt.readonly() {
        return Ok(None);
    }
    let mut preview = columns.join(" · ");
    let mut out = vec![];
    let mut size = 0;
    let mut rows = stmt.query([MAX_ROWS as i64 + 1])?;
    while let Some(row) = rows.next()? {
        if out.len() >= MAX_ROWS {
            partial = true;
            break;
        }
        let mut values = Vec::new();
        for i in 0..columns.len() {
            values.push(match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Blob(_) => {
                    partial = true;
                    Value::Null
                }
                ValueRef::Text(bytes) => {
                    let mut len = bytes.len().min(2048);
                    while len < bytes.len() && len > 0 && bytes[len] & 0xc0 == 0x80 {
                        len -= 1;
                    }
                    if len < bytes.len() {
                        partial = true;
                    }
                    let value = String::from_utf8_lossy(&bytes[..len]);
                    json!(value)
                }
            });
        }
        let line = Value::Array(values);
        size += line.to_string().len() + 1;
        if size > MAX_TABLE_BYTES {
            partial = true;
            break;
        }
        if preview.len() < 8192 {
            preview.push('\n');
            if let Value::Array(cells) = &line {
                for (i, value) in cells.iter().enumerate() {
                    if i > 0 {
                        preview.push_str(" · ");
                    }
                    match value {
                        Value::String(text) => preview.push_str(text),
                        Value::Null => preview.push('—'),
                        _ => preview.push_str(&value.to_string()),
                    }
                }
            }
        } else if preview.len() == 8192 {
            preview.push('…');
        }
        out.push(line);
    }
    if preview.len() > 8192 {
        let mut end = 8192;
        while !preview.is_char_boundary(end) {
            end -= 1;
        }
        preview.truncate(end);
        preview.push_str("… [превью сокращено]");
    }
    let count = out.len();
    let sample = json!({"table":name,"columns":columns,"rows":out,"partial":partial}).to_string();
    Ok(Some(Table {
        name,
        rows: count,
        sample,
        preview,
        partial,
    }))
}
pub fn inspect(mut bytes: Vec<u8>) -> Result<Snapshot, &'static str> {
    if bytes.len() > MAX_DB {
        return Err("SQLite больше 32 МБ. Выбери меньшую копию.");
    }
    if bytes.len() < 100 || !bytes.starts_with(b"SQLite format 3\0") {
        return Err("Нужна обычная база SQLite 3 без шифрования.");
    }
    // sqlite3_deserialize accepts the main database image, not a WAL.
    // Adjust the private copy only. Surface this limitation in the preview.
    let wal = bytes[18..20] == [2, 2];
    if wal {
        bytes[18..20].copy_from_slice(&[1, 1]);
    }
    inspect_inner(bytes, wal).map_err(|_| {
        "Не удалось проверить SQLite. Выбери целую копию базы без пароля и отдельного журнала."
    })
}
fn inspect_inner(bytes: Vec<u8>, wal: bool) -> rusqlite::Result<Snapshot> {
    let mut db = Connection::open_in_memory()?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA query_only=ON;")?;
    db.deserialize_read_exact(MAIN_DB, bytes.as_slice(), bytes.len(), true)?;
    drop(bytes);
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65536)?;
    db.set_limit(Limit::SQLITE_LIMIT_COLUMN, 512)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_DB as i32)?;
    db.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, 60)?;
    let started = Instant::now();
    let mut ticks = 0;
    db.progress_handler(
        1000,
        Some(move || {
            ticks += 1;
            ticks > 30_000 || started.elapsed() > Duration::from_secs(4)
        }),
    );
    let check: String = db.query_row("PRAGMA main.quick_check(1)", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(rusqlite::Error::InvalidQuery);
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
    names.sort();
    let mut tables = vec![];
    for name in names {
        match sample(&db, name)? {
            Some(table) => tables.push(table),
            None => omitted += 1,
        }
    }
    Ok(Snapshot {
        tables,
        omitted,
        wal,
    })
}
