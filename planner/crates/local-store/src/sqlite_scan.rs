//! Sequential scans of an immutable snapshot. The local export and AI have
//! different projections. No network request may use the local projection.
use super::{budget, quote, Table};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::types::ValueRef;
use serde_json::{json, Value};
use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
};
type R<T> = Result<T, &'static str>;
const READ: &str = "Не удалось дочитать таблицу SQLite. Полный проход не завершён.";
const SAVE: &str = "Не удалось записать JSON. Проверь свободное место.";
const STOP: &str = "Остановлено. Полный проход не завершён.";
const COUNT: &str = "Число прочитанных строк не совпало с SQLite. Результат отменён.";

impl Table {
    pub fn row_count(&self) -> R<u64> {
        let db = self.db.lock().map_err(|_| READ)?;
        budget(&db, 30);
        db.query_row(
            &format!("SELECT count(*) FROM main.{}", quote(&self.name)),
            [],
            |r| r.get(0),
        )
        .map_err(|_| READ)
    }
    fn local_columns(&self) -> R<Vec<String>> {
        let db = self.db.lock().map_err(|_| READ)?;
        budget(&db, 10);
        let mut stmt = db
            .prepare(&format!("PRAGMA main.table_xinfo({})", quote(&self.name)))
            .map_err(|_| READ)?;
        let mut rows = stmt.query([]).map_err(|_| READ)?;
        let mut names = vec![];
        while let Some(r) = rows.next().map_err(|_| READ)? {
            if r.get::<_, i32>(6).map_err(|_| READ)? == 0 {
                names.push(r.get(1).map_err(|_| READ)?);
            }
        }
        Ok(names)
    }
    pub fn scan_for_agent(
        &self,
        stop: &AtomicBool,
        emit: impl FnMut(u64, &[Value]) -> R<()>,
    ) -> R<u64> {
        self.visit(&self.columns, false, stop, emit)
    }
    fn visit(
        &self,
        cols: &[String],
        local: bool,
        stop: &AtomicBool,
        mut emit: impl FnMut(u64, &[Value]) -> R<()>,
    ) -> R<u64> {
        let expected = self.row_count()?;
        let db = self.db.lock().map_err(|_| READ)?;
        // A plain projection only. The callback may wait for the network. Do
        // not include that delay in the SQLite time budget for short queries.
        db.progress_handler(0, None::<fn() -> bool>);
        let projection = cols.iter().map(|c| quote(c)).collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT {projection} FROM main.{} NOT INDEXED",
            quote(&self.name)
        );
        let mut stmt = db.prepare(&sql).map_err(|_| READ)?;
        if !stmt.readonly() {
            return Err(READ);
        }
        let mut rows = stmt.query([]).map_err(|_| READ)?;
        let mut n = 0;
        let mut cells = Vec::with_capacity(cols.len());
        while let Some(row) = rows.next().map_err(|_| READ)? {
            if stop.load(Ordering::Acquire) {
                return Err(STOP);
            }
            cells.clear();
            for i in 0..cols.len() {
                cells.push(match row.get_ref(i).map_err(|_| READ)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(x) => json!(x),
                    ValueRef::Real(x) if x.is_finite() => json!(x),
                    ValueRef::Real(x) => json!({"real":x.to_string()}),
                    ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
                        Ok(s) => json!(s),
                        Err(_) if local => json!({"invalid_utf8_base64":STANDARD.encode(bytes)}),
                        Err(_) => json!({"omitted":"invalid_utf8"}),
                    },
                    ValueRef::Blob(bytes) if local => json!({"blob_base64":STANDARD.encode(bytes)}),
                    ValueRef::Blob(_) => json!({"omitted":"binary"}),
                });
            }
            n += 1;
            emit(n, &cells)?;
        }
        if n != expected {
            return Err(COUNT);
        }
        Ok(n)
    }
}
/// Local-only. The UI asks explicitly before including private/BLOB columns.
/// The caller publishes the pending file only after all counts and writes succeed.
pub fn export_json(mut out: impl Write, tables: &[&Table], wal: bool, stop: &AtomicBool) -> R<u64> {
    if tables.is_empty() {
        return Err("Выбери таблицы для выгрузки.");
    }
    write!(
        out,
        "{{\"format\":\"dayvector-tables-1\",\"wal_not_included\":{wal},\"tables\":["
    )
    .map_err(|_| SAVE)?;
    let mut total = 0;
    for (i, t) in tables.iter().enumerate() {
        if stop.load(Ordering::Acquire) {
            return Err(STOP);
        }
        if i > 0 {
            out.write_all(b",").map_err(|_| SAVE)?;
        }
        let cols = t.local_columns()?;
        write!(
            out,
            "{{\"id\":{},\"name\":{},\"columns\":{},\"rows\":[",
            i + 1,
            json!(t.name),
            json!(cols)
        )
        .map_err(|_| SAVE)?;
        let n = t.visit(&cols, true, stop, |index, cells| {
            if index > 1 {
                out.write_all(b",").map_err(|_| SAVE)?;
            }
            serde_json::to_writer(&mut out, cells).map_err(|_| SAVE)
        })?;
        write!(out, "],\"count\":{n}}}").map_err(|_| SAVE)?;
        total += n;
    }
    if stop.load(Ordering::Acquire) {
        return Err(STOP);
    }
    write!(out, "],\"total_rows\":{total}}}").map_err(|_| SAVE)?;
    out.flush().map_err(|_| SAVE)?;
    Ok(total)
}

impl Table {
    /// Foreign keys in a multi-file ZIP are meaningful only within one snapshot.
    pub(crate) fn same_database(&self, other:&Self)->bool {
        std::sync::Arc::ptr_eq(&self.db,&other.db)
    }
}
