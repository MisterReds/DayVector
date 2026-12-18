//! One in-memory attachment, never persisted in history or sent as a URL.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
pub const LIMIT: usize = 5 * 1024 * 1024;
pub struct Document {
    pub label: String,
    pub archive: Option<String>,
    mime: &'static str,
    ext: &'static str,
    data: Vec<u8>,
}
impl Document {
    pub fn new(name: &str, ty: &str, data: Vec<u8>) -> Result<Self, &'static str> {
        if data.is_empty() || data.len() > LIMIT {
            return Err("Нужен непустой файл до 5 МБ.");
        }
        let bad = "Формат файла не поддерживается или не соответствует содержимому.";
        let lower = name.to_ascii_lowercase();
        let suffix = lower.rsplit_once('.').map_or("", |(_, v)| v);
        let bundle = if matches!(
            ty,
            "application/zip" | "application/x-zip-compressed" | "application/x-zip"
        ) || (suffix == "zip" && matches!(ty, "" | "application/octet-stream"))
        {
            Some(crate::chat_zip::collect(&data)?)
        } else {
            None
        };
        let (ext, mime) = match ty {
            _ if bundle.is_some() => ("txt", "text/plain"),
            "application/pdf" if data.starts_with(b"%PDF-") => ("pdf", "application/pdf"),
            "image/png" if data.starts_with(b"\x89PNG\r\n\x1a\n") => ("png", "image/png"),
            "image/jpeg" if data.starts_with(b"\xff\xd8\xff") => ("jpg", "image/jpeg"),
            "image/webp" if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") => {
                ("webp", "image/webp")
            }
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                if data.starts_with(b"PK\x03\x04") =>
            {
                (
                    "docx",
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                )
            }
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                if data.starts_with(b"PK\x03\x04") =>
            {
                (
                    "xlsx",
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                )
            }
            "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                if data.starts_with(b"PK\x03\x04") =>
            {
                (
                    "pptx",
                    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                )
            }
            "text/plain"
            | "text/csv"
            | "text/markdown"
            | "application/json"
            | "text/tab-separated-values"
            | "text/calendar"
                if std::str::from_utf8(&data).is_ok() && !data.contains(&0) =>
            {
                match (ty, suffix) {
                    ("text/csv", _) | (_, "csv") => ("csv", "text/csv"),
                    ("text/tab-separated-values", _) | (_, "tsv") => {
                        ("tsv", "text/tab-separated-values")
                    }
                    ("application/json", _) | (_, "json") => ("json", "application/json"),
                    ("text/markdown", _) | (_, "md") => ("md", "text/markdown"),
                    _ => ("txt", "text/plain"),
                }
            }
            _ => return Err(bad),
        };
        let safe: String = name
            .chars()
            .filter(|c| {
                !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            .take(90)
            .collect();
        let label = format!(
            "{} · {} КБ",
            if safe.is_empty() { ext } else { &safe },
            data.len().div_ceil(1024)
        );
        let (archive, data) = match bundle {
            Some(b) => (Some(b.summary), b.data),
            None => (None, data),
        };
        Ok(Self {
            archive,
            label,
            mime,
            ext,
            data,
        })
    }
    pub fn content(&self) -> Value {
        let url = format!("data:{};base64,{}", self.mime, STANDARD.encode(&self.data));
        if self.mime.starts_with("image/") {
            json!({"type":"input_image","image_url":url})
        } else {
            json!({"type":"input_file","filename":format!("document.{}",self.ext),"file_data":url})
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inline_and_no_original_filename() {
        let pdf = Document::new("Secret.pdf", "application/pdf", b"%PDF-1.4".to_vec()).unwrap();
        assert_eq!(pdf.content()["filename"], "document.pdf");
        assert_eq!(
            pdf.content()["file_data"],
            "data:application/pdf;base64,JVBERi0xLjQ="
        );
        let img = Document::new("a.jpg", "image/jpeg", vec![255, 216, 255]).unwrap();
        assert_eq!(img.content()["type"], "input_image");
    }
    #[test]
    fn bounds_and_mime() {
        assert!(Document::new("a.pdf", "application/pdf", vec![1]).is_err());
        assert!(Document::new("a.txt", "text/plain", vec![255]).is_err());
        assert!(Document::new("a.csv", "text/csv", vec![65; LIMIT + 1]).is_err());
        assert!(Document::new("a.csv", "text/plain", b"t,2".to_vec()).is_ok());
    }
}
