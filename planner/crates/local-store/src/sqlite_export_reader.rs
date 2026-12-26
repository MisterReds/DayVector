//! Read the canonical dayvector-tables-1 stream emitted by sqlite_scan.
//! Fixed delimiters and order, JSON decoding for values. Never execute file text.
use super::{inspect_inner, quote, Snapshot, MAX_DB, MAX_TABLES};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params_from_iter, types::Value as Cell, Connection};

use std::{
    io::{BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
type R<T> = Result<T, &'static str>;
const BAD: &str = "Неверная структура JSON DayVector или число строк. Выбери исходную выгрузку.";
const IO: &str = "Не удалось подготовить таблицы JSON. Проверь свободное место.";
fn expect(r: &mut impl Read, lit: &str) -> R<()> {
    let mut buf = [0u8; 96];
    r.read_exact(&mut buf[..lit.len()]).map_err(|_| BAD)?;
    if &buf[..lit.len()] != lit.as_bytes() {
        return Err(BAD);
    }
    Ok(())
}
fn next(r: &mut impl BufRead) -> R<u8> {
    r.fill_buf().map_err(|_| BAD)?.first().copied().ok_or(BAD)
}
fn parse<T: serde::de::DeserializeOwned>(r: &mut impl Read, max: u64) -> R<T> {
    T::deserialize(&mut serde_json::Deserializer::from_reader(r.take(max))).map_err(|_| BAD)
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Special {
    BlobBase64(String),
    InvalidUtf8Base64(String),
    Real(String),
}
fn read_cell(r: &mut impl BufRead) -> R<Cell> {
    Ok(match next(r)? {
        b'n' => {
            expect(r, "null")?;
            Cell::Null
        }
        b'"' => Cell::Text(parse(r, 48 * 1024 * 1024)?),
        b'{' => match parse::<Special>(r, 48 * 1024 * 1024)? {
            Special::BlobBase64(s) | Special::InvalidUtf8Base64(s) => {
                Cell::Blob(STANDARD.decode(s).map_err(|_| BAD)?)
            }
            Special::Real(s) if matches!(s.as_str(), "inf" | "-inf") => {
                Cell::Real(s.parse().map_err(|_| BAD)?)
            }
            _ => return Err(BAD),
        },
        b'-' | b'0'..=b'9' => {
            // Preserve the delimiter for the surrounding row.
            let mut n = Vec::new();
            while !matches!(next(r)?, b',' | b']') {
                if n.len() > 64 {
                    return Err(BAD);
                }
                n.push(next(r)?);
                r.consume(1);
            }
            let num: serde_json::Number = serde_json::from_slice(&n).map_err(|_| BAD)?;
            if let Some(i) = num.as_i64() {
                Cell::Integer(i)
            } else if num.is_f64() {
                Cell::Real(num.as_f64().ok_or(BAD)?)
            } else {
                return Err(BAD);
            }
        }
        _ => return Err(BAD),
    })
}
pub fn read_export(input: impl Read, size: usize, cache: &Path) -> R<Snapshot> {
    if size > MAX_DB {
        return Err("JSON больше 512 МБ.");
    }
    let mut r = BufReader::new(input.take(size as u64 + 1));
    expect(
        &mut r,
        r#"{"format":"dayvector-tables-1","wal_not_included":"#,
    )?;
    let wal: bool = parse(&mut r, 6)?;
    expect(&mut r, r#","tables":["#)?;
    let path = cache.join(format!("dv-json-{}.sqlite", uuid::Uuid::new_v4()));
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|_| IO)?;
    let db = Connection::open(&path);
    std::fs::remove_file(path).map_err(|_| IO)?;
    let db = db.map_err(|_| IO)?;
    db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA cache_size=-4096; PRAGMA max_page_count=131072; BEGIN").map_err(|_|IO)?;
    let mut total = 0u64;
    let mut index = 0;
    loop {
        index += 1;
        if index > MAX_TABLES {
            return Err(BAD);
        }
        expect(&mut r, &format!("{{\"id\":{index},\"name\":"))?;
        let name: String = parse(&mut r, 1024)?;
        expect(&mut r, ",\"columns\":")?;
        let columns: Vec<String> = parse(&mut r, 512 * 1024)?;
        if columns.is_empty()
            || columns.len() > 2000
            || name.contains('\0')
            || columns.iter().any(|c| c.contains('\0'))
        {
            return Err(BAD);
        }
        let names = columns
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(",");
        let table = quote(&name);
        db.execute(&format!("CREATE TABLE {table}({names})"), [])
            .map_err(|_| BAD)?;
        let args = vec!["?"; columns.len()].join(",");
        let mut stmt = db
            .prepare(&format!("INSERT INTO {table} VALUES({args})"))
            .map_err(|_| BAD)?;
        expect(&mut r, ",\"rows\":[")?;
        let mut count = 0u64;
        while next(&mut r)? != b']' {
            if count != 0 {
                expect(&mut r, ",")?;
            }
            expect(&mut r, "[")?;
            let mut row_bytes = 0usize;
            let mut row = Vec::with_capacity(columns.len());
            for j in 0..columns.len() {
                if j != 0 {
                    expect(&mut r, ",")?;
                }
                let value = read_cell(&mut r)?;
                row_bytes += match &value {
                    Cell::Text(s) => s.len(),
                    Cell::Blob(b) => b.len(),
                    _ => 8,
                };
                if row_bytes > 32 * 1024 * 1024 {
                    return Err(BAD);
                }
                row.push(value);
            }
            expect(&mut r, "]")?;
            stmt.execute(params_from_iter(row)).map_err(|_| IO)?;
            count += 1;
        }
        expect(&mut r, &format!("],\"count\":{count}}}"))?;
        total += count;
        if next(&mut r)? == b']' {
            break;
        }
        expect(&mut r, ",")?;
    }
    expect(&mut r, &format!("],\"total_rows\":{total}}}"))?;
    if !r.fill_buf().map_err(|_| BAD)?.is_empty() || r.get_ref().limit() != 1 {
        return Err(BAD);
    }
    db.execute_batch("COMMIT").map_err(|_| IO)?;
    inspect_inner(db, wal, size).map_err(|_| BAD)
}
