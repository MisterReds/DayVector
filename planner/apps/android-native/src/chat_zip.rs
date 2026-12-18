//! Turn a small ZIP into one text attachment. Never unpack paths on disk.
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

const BAD: &str = "Не удалось прочитать ZIP. Выбери обычный архив без пароля.";
const LARGE: &str = "В ZIP поместится до 128 записей и 1 МБ текста. Раздели архив.";
const MAX_TEXT: usize = 1024 * 1024;
pub struct TextBundle {
    pub data: Vec<u8>,
    pub summary: String,
}
pub fn collect(bytes: &[u8]) -> Result<TextBundle, &'static str> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| BAD)?;
    if zip.len() > 128 {
        return Err(LARGE);
    }
    if zip.has_duplicate_names()
        || zip.offset() != 0
        || zip.has_overlapping_entries().map_err(|_| BAD)?
    {
        return Err(BAD);
    }
    zip.validate_header_consistency().map_err(|_| BAD)?;
    let mut data = Vec::new();
    let mut remaining = MAX_TEXT;
    let mut total = 0;
    let mut included = 0;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| BAD)?;
        if entry.is_dir() {
            continue;
        }
        total += 1;
        if !entry.is_file()
            || entry.enclosed_name().is_none()
            || entry.encrypted()
            || entry
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
        {
            return Err(BAD);
        }
        let name = entry.name().map_err(|_| BAD)?.replace('\\', "/");
        if name
            .split('/')
            .any(|p| p.starts_with('.') || p == "__MACOSX")
        {
            continue;
        }
        let ext = name
            .rsplit_once('.')
            .map_or("", |(_, e)| e)
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "txt"
                | "md"
                | "csv"
                | "tsv"
                | "json"
                | "ics"
                | "xml"
                | "yaml"
                | "yml"
                | "log"
                | "rs"
                | "go"
                | "py"
                | "js"
                | "ts"
                | "html"
                | "css"
                | "toml"
        ) || !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) || entry.size() == 0
        {
            continue;
        }
        let size = entry.size();
        // Include only an ordinal and an allowlisted extension, never a local path.
        let header = format!("\n--- {}.{} ---\n", included + 1, ext);
        remaining = remaining.saturating_sub(header.len());
        if size > remaining as u64 {
            return Err(LARGE);
        }
        remaining -= size as usize;
        let mut text = Vec::new();
        entry
            .take(size + 1)
            .read_to_end(&mut text)
            .map_err(|_| BAD)?;
        if text.len() as u64 != size {
            return Err(BAD);
        }
        if text.contains(&0) || std::str::from_utf8(&text).is_err() {
            continue;
        }
        data.extend_from_slice(header.as_bytes());
        data.extend_from_slice(&text);
        included += 1;
    }
    if included == 0 {
        return Err(
            "В ZIP нет поддерживаемых текстов UTF-8. Выбери отдельный документ или изображение.",
        );
    }
    Ok(TextBundle {
        data,
        summary: format!("ZIP · текстов для OpenAI {included} из {total}"),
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
        let bundle = collect(&z).unwrap();
        assert_eq!(bundle.summary, "ZIP · текстов для OpenAI 2 из 5");
        assert_eq!(bundle.data, b"\n--- 1.txt ---\nFirst\n--- 2.md ---\nSecond");
    }
    #[test]
    fn rejects_bad_paths_oversize_binary_only_and_corruption() {
        for z in [
            pack(&[("../a.txt", b"abc")]),
            pack(&[("a.txt", &vec![1; MAX_TEXT + 1])]),
            pack(&[("a.jpg", b"abc")]),
            b"bad".to_vec(),
        ] {
            assert!(collect(&z).is_err());
        }
    }
}
