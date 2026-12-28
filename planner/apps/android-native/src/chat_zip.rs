//! Bounded ZIP reads. SQLite streams to a private snapshot, never an archive path.
use crate::document::{database_name, Document, LIMIT};
use planner_local_store::sqlite_preview::{inspect_reader, MAX_DB};
#[cfg(test)]
use std::io::Cursor;
use std::{
    io::{Read, Seek},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive};

const BAD: &str = "Не удалось прочитать ZIP. Проверь целостность архива.";
const PASSWORD: &str = "ZIP защищён паролем. Выбери копию без пароля.";
const MAX_ENTRIES: usize = 2048;
const MAX_FILES: usize = 512;
pub const ZIP_LIMIT: usize = 256 * 1024 * 1024;

#[derive(Clone)]
pub struct Archive {
    pub database: bool,
    pub wal: bool,
    pub files: Vec<Document>,
    pub selected: Vec<bool>,
    pub total: usize,
    pub skipped: String,
}

impl Archive {
    pub fn is_video(&self) -> bool {
        self.files
            .first()
            .is_some_and(|file| file.frame().is_some())
    }
    pub fn summary(&self) -> String {
        let n = self.selected.iter().filter(|&&b| b).count();
        if self.database {
            let count = self.files.iter().filter(|f| f.source.is_some()).count();
            let extras = n.saturating_sub(count);
            return if extras > 0 {
                format!("SQLite · таблиц {count} + {extras} файлов")
            } else {
                format!("SQLite · таблиц {count}")
            };
        }
        if self.is_video() {
            return if n == 0 {
                "Выбери кадры".into()
            } else {
                format!("Кадры · {n} из {}", self.total)
            };
        }
        let kind = "ZIP";
        if n == 0 {
            return format!("{kind} · выбери данные");
        }
        format!("{kind} · выбрано {n} из {}", self.total)
    }
    pub fn choose(&mut self, flags: Vec<bool>) -> Result<(), &'static str> {
        if flags.len() != self.files.len() || !flags.contains(&true) {
            return Err("Отметь хотя бы один пункт.");
        }
        let mut budget = Budget::default();
        for (f, &yes) in self.files.iter().zip(&flags) {
            if yes {
                budget.include(f)?;
            }
        }
        self.selected = flags;
        Ok(())
    }
}

#[derive(Default)]
struct Budget {
    bytes: usize,
    text: usize,
    media: usize,
}
impl Budget {
    fn include(&mut self, file: &Document) -> Result<(), &'static str> {
        let n = file.len();
        if self.bytes + n > LIMIT {
            return Err("Выбери файлы общим размером до 5 МБ.");
        }
        if file.is_text() {
            if self.text + n > 1024 * 1024 {
                return Err("Выбери до 1 МБ текста за одно сообщение.");
            }
            self.text += n;
        } else {
            if self.media >= 12 {
                return Err("Выбери до 12 документов и изображений.");
            }
            self.media += 1;
        }
        self.bytes += n;
        Ok(())
    }
}
#[cfg(test)]
fn database(bytes: Vec<u8>) -> Result<Archive, String> {
    open_db(bytes.as_slice(), bytes.len(), &std::env::temp_dir())
}
pub fn open_db(reader: impl Read, size: usize, cache: &Path) -> Result<Archive, String> {
    from_snapshot(inspect_reader(reader, size, cache)?)
}
pub fn from_snapshot(db: planner_local_store::sqlite_preview::Snapshot) -> Result<Archive, String> {
    if db.tables.is_empty() {
        return Err("В SQLite нет доступных обычных таблиц с текстом или числами.".into());
    }
    let mut skipped = String::new();
    if db.wal {
        skipped.push_str("Журнал WAL не прочитан. Последние изменения могут отсутствовать. ");
    }
    if db.omitted > 0 {
        skipped.push_str(&format!("Пропущено таблиц {}.", db.omitted));
    }
    let total = db.tables.len();
    Ok(Archive {
        database: true,
        wal: db.wal,
        files: db.tables.into_iter().map(Document::table).collect(),
        selected: vec![true; total],
        total,
        skipped,
    })
}
#[cfg(test)]
fn collect(bytes: &[u8]) -> Result<Archive, String> {
    open_zip(Cursor::new(bytes), bytes.len(), &std::env::temp_dir())
}
pub fn open_zip(reader: impl Read + Seek, size: usize, cache: &Path) -> Result<Archive, String> {
    if size > ZIP_LIMIT {
        return Err("Выбери ZIP до 256 МБ.".into());
    }
    let mut zip = ZipArchive::new(reader).map_err(|_| BAD)?;
    if zip.len() > MAX_ENTRIES {
        return Err("В ZIP больше 2048 записей. Раздели архив.".into());
    }
    if zip.has_duplicate_names()
        || zip.offset() != 0
        || zip.has_overlapping_entries().map_err(|_| BAD)?
    {
        return Err(BAD.into());
    }
    zip.validate_header_consistency().map_err(|_| BAD)?;
    let mut files = Vec::new();
    let mut selected = Vec::new();
    let mut budget = Budget::default();
    let mut total = 0;
    let mut remaining = 40 * 1024 * 1024;
    let mut db_remaining = MAX_DB;
    let mut has_db = false;
    let mut wal = false;
    let mut attempts = 0;
    let mut oversized_db = false;
    let mut reasons = Vec::new();
    let mut unsupported = std::collections::BTreeSet::new();
    let (mut private, mut large, mut compression) = (0, 0, 0);
    for i in 0..zip.len() {
        let raw = zip.by_index_raw(i).map_err(|_| BAD)?;
        if raw.is_dir() {
            continue;
        }
        total += 1;
        if raw.encrypted() {
            return Err(PASSWORD.into());
        }
        if !raw.is_file()
            || raw.enclosed_name().is_none()
            || raw
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
        {
            return Err(BAD.into());
        }
        let name = raw.name().map_err(|_| BAD)?.replace('\\', "/");
        if name
            .split('/')
            .any(|p| p == ".." || p.starts_with('.') && p != "." || p == "__MACOSX")
        {
            private += 1;
            continue;
        }
        if !matches!(
            raw.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            compression += 1;
            continue;
        }
        let size = raw.size();
        drop(raw);
        let db_name = database_name(&name);
        if files.len() >= MAX_FILES || size > MAX_DB as u64 {
            oversized_db |= db_name;
            large += 1;
            continue;
        }
        let mut entry = zip.by_index(i).map_err(|_| BAD)?;
        let mut header = [0; 16];
        let head = &mut header[..(size as usize).min(16)];
        entry.read_exact(head).map_err(|_| BAD)?;
        let mut reader = (&*head).chain(entry);
        if db_name || head.starts_with(b"SQLite format 3\0") {
            attempts += 1;
            if attempts > 2 || size > db_remaining as u64 {
                large += 1;
                continue;
            }
            db_remaining -= size as usize;
            match open_db(&mut reader, size as usize, cache) {
                Ok(db) => {
                    has_db = true;
                    wal |= db.wal;
                    if !db.skipped.is_empty() {
                        reasons.push(db.skipped);
                    }
                    for mut table in db.files {
                        if files.len() >= MAX_FILES {
                            large += 1;
                            continue;
                        }
                        table.label = format!(
                            "{} · {}",
                            table.label,
                            super::document::short_name(&name, "SQLite")
                        );
                        files.push(table);
                        selected.push(false);
                    }
                }
                Err(reason) => reasons.push(reason),
            }
            continue;
        }
        if size > remaining.min(LIMIT) as u64 {
            large += 1;
            continue;
        }
        let mut bytes = Vec::new();
        reader
            .take(size + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| BAD)?;
        if bytes.len() as u64 != size {
            return Err(BAD.into());
        }
        remaining -= bytes.len();
        match Document::single(&name, "", bytes) {
            Ok(file) if file.is_text() && file.len() > 1024 * 1024 => large += 1,
            Ok(file) => {
                selected.push(file.is_text() && budget.include(&file).is_ok());
                files.push(file);
            }
            Err(_) => {
                let ext = name
                    .rsplit_once('.')
                    .map(|(_, e)| e)
                    .filter(|e| {
                        !e.is_empty()
                            && e.len() <= 10
                            && e.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                    .map(|e| e.to_ascii_uppercase())
                    .unwrap_or_else(|| "прочие".into());
                unsupported.insert(ext);
            }
        }
    }

    if !unsupported.is_empty() {
        reasons.push(format!(
            "не прочитаны {}",
            unsupported
                .into_iter()
                .take(6)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if oversized_db {
        reasons.push("SQLite превышает лимит архива. Выбери базу отдельно до 512 МБ".into());
    }
    if large > 0 {
        reasons.push(format!("превышен лимит у {large}"));
    }
    if private > 0 {
        reasons.push(format!("скрытых файлов {private}"));
    }
    if compression > 0 {
        reasons.push(format!("другой способ сжатия у {compression}"));
    }
    let skipped = reasons.join(". ");
    if total == 0 {
        return Err("В ZIP нет файлов.".into());
    }
    if files.is_empty() {
        return Err(format!("Не удалось прочитать файлы ZIP. {skipped}"));
    }
    if attempts > 0 || oversized_db {
        for (file, yes) in files.iter().zip(&mut selected) {
            *yes = file.source.is_some();
        }
        total = files.len();
    }
    Ok(Archive {
        database: has_db,
        wal,
        files,
        selected,
        total,
        skipped,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn pack(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in files {
            w.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated),
            )
            .unwrap();
            w.write_all(body).unwrap();
        }
        w.finish().unwrap().into_inner()
    }
    #[test]
    fn combines_only_visible_text_and_omits_paths() {
        let z = pack(&[
            ("personal/a.txt", b"First"),
            ("b.md", b"Second"),
            ("c.zip", b"nested"),
            (".git/config.txt", b"secret"),
            ("d.txt", &[0xff]),
        ]);
        let doc = Document::new("hidden.zip", "", z).unwrap();
        assert_eq!(
            doc.archive.as_ref().unwrap().summary(),
            "ZIP · выбрано 2 из 5"
        );
        let mut parts = vec![];
        doc.append(&mut parts);
        assert_eq!(parts.len(), 1);
        let text = parts[0]["text"].as_str().unwrap();
        assert!(text.contains("First") && text.contains("Second"));
        for word in ["hidden", "personal", "nested", "secret"] {
            assert!(!text.contains(word));
        }
    }
    #[test]
    fn rejects_bad_paths_oversize_binary_only_and_corruption() {
        for z in [
            pack(&[("../a.txt", b"abc")]),
            pack(&[("a.txt", &vec![65; 1024 * 1024 + 1])]),
            pack(&[("a.jpg", b"abc")]),
            b"bad".to_vec(),
        ] {
            assert!(collect(&z).is_err());
        }
    }
    #[test]
    fn mixed_archive_selection_and_encodings() {
        let utf16 = [255, 254, 0x2f, 4];
        let z = pack(&[
            ("RU.TXT", &[207, 240, 232, 226, 229, 242]),
            ("b.csv", &utf16),
            ("c.pdf", b"%PDF-1.5"),
            ("d.png", b"\x89PNG\r\n\x1a\n"),
        ]);
        let mut d = Document::new("files.zip", "", z).unwrap();
        let a = d.archive.as_mut().unwrap();
        assert_eq!(a.selected, [true, true, false, false]);
        assert!(a.choose(vec![false; 4]).is_err());
        a.choose(vec![true; 4]).unwrap();
        let mut p = vec![];
        d.append(&mut p);
        assert_eq!(p[0]["type"], "input_file");
        assert_eq!(p[1]["type"], "input_image");
        let text = p[2]["text"].as_str().unwrap();
        assert!(text.contains("Привет") && text.contains("Я"));
    }
    fn sqlite(sql: &str) -> Vec<u8> {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(sql).unwrap();
        let bytes = db.serialize(rusqlite::MAIN_DB).unwrap().to_vec();
        bytes
    }
    #[test]
    fn sqlite_auto_catalog_includes_tables_and_keeps_other_files_local() {
        let data = sqlite(
            r#"CREATE TABLE "a""tasks" ("t""itle" TEXT, token TEXT, img BLOB, hidden TEXT AS (token));
            INSERT INTO "a""tasks" VALUES ('Встреча','SECRET',x'cafe');
            CREATE TABLE contacts(name TEXT); INSERT INTO contacts VALUES ('PRIVATE');
            CREATE VIEW v AS SELECT * FROM contacts;
            CREATE TABLE passwords(value TEXT);"#,
        );
        for (name, bytes) in [
            (
                "backup.zip",
                pack(&[("folder/db.sqlite", &data), ("misc.txt", b"OTHER")]),
            ),
            ("db.sqlite", data.clone()),
            ("no_extension", data),
        ] {
            let mut d = Document::new(name, "application/octet-stream", bytes).unwrap();
            let mut parts = vec![];
            d.append(&mut parts);
            assert!(parts.is_empty());
            let draft = crate::conversation::Draft {
                file: Some(std::sync::Arc::new(d.clone())),
                text: "read".into(),
                ..Default::default()
            };
            assert!(draft.message(&[]).is_ok());
            assert_eq!(d.tables().count(), 2);
            assert!(!draft.has_single_use_inputs());
            if name.ends_with("zip") {
                let mut mixed = d.clone();
                let archive = mixed.archive.as_mut().unwrap();
                archive.choose(vec![true; archive.files.len()]).unwrap();
                let with_extras = crate::conversation::Draft {
                    file: Some(std::sync::Arc::new(mixed.clone())),
                    ..Default::default()
                };
                assert!(with_extras.has_single_use_inputs());
                let next = crate::conversation::Draft {
                    file: mixed.follow_up(),
                    ..Default::default()
                };
                assert!(!next.has_single_use_inputs());
            }
            let a = d.archive.as_mut().unwrap();
            assert_eq!(a.files.len(), if name.ends_with("zip") { 3 } else { 2 });
            assert!(a.database && a.files[0].preview().contains("Встреча"));
            assert_eq!(a.selected.iter().filter(|yes| **yes).count(), 2);
            d.append(&mut parts);
            assert!(parts.is_empty(), "raw preview is local");
            let table = d.tables().next().unwrap();
            let query = serde_json::from_value(serde_json::json!({"op":"rows","table":1})).unwrap();
            let text = table.read(&query).unwrap().to_string();
            assert!(text.contains("Встреча") && text.contains("\"excluded_fields\":true"));
            for sensitive in [
                "SECRET",
                "PRIVATE",
                "OTHER",
                "token",
                "img",
                "hidden",
                "contacts",
                "db.sqlite",
                "folder",
            ] {
                assert!(!text.contains(sensitive));
            }
        }
    }
    #[test]
    fn sqlite_large_table_and_wal_warning() {
        let mut data=sqlite("CREATE TABLE tasks (id INTEGER); WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<305) INSERT INTO tasks SELECT i FROM n;");
        data[18..20].fill(2);
        let db = database(data).unwrap();
        assert!(db.skipped.contains("WAL"));
        let query = serde_json::from_value(serde_json::json!({"op":"count","table":1})).unwrap();
        assert_eq!(
            db.files[0].source.as_ref().unwrap().read(&query).unwrap()["rows"][0][0],
            305
        );
        assert!(!db.files[0].preview().contains("[301]"));
    }
    #[test]
    fn broken_sqlite_is_never_sent_as_binary() {
        let z = pack(&[("db.sqlite", b"encrypted")]);
        assert!(collect(&z).err().unwrap().contains("SQLite"));
        let mut data = sqlite("CREATE TABLE example(t TEXT)");
        data.truncate(101);
        assert!(database(data).is_err());
    }
}
