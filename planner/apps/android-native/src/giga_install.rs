//! On-demand download, resumable without holding the model in memory.
use ring::digest::{Context, SHA256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    path::Path,
    time::Duration,
};
type Result<T> = std::result::Result<T, &'static str>;
const URL: &str = "https://huggingface.co/handy-computer/gigaam-v3-e2e-ctc-gguf/resolve/59717de63d50dd9dd93b3249da6ad3f2f1c4ad6b/gigaam-v3-e2e-ctc-Q4_K_M.gguf";
const SIZE: u64 = 182_497_888;
const HASH: &str = "35581e11e048eef785657cff07e5fced794bba6d9c75143257f6452c8aeea655";
// Keep the complete Q8 download from 0.8.4. Never mix Q8 and Q4 ranges.
const OLD_SIZE: u64 = 272_151_136;
const OLD_HASH: &str = "9ccce4750dc813a493d96ca15ee251712bedec15ac9a02fa3d2bd732f08ae5eb";
const FILE: &str = "gigaam-v3.gguf";
const PART: &str = "gigaam-q4.part";
const DISK: &str = "Не удалось записать модель. Освободите 183 МБ на телефоне.";
const NETWORK: &str = "Загрузка прервана. Проверьте сеть и нажмите «Скачать» ещё раз.";
const BAD: &str = "GigaAM не прошла проверку. Скачайте модель заново.";
const CANCEL: &str = "Отменено";

pub fn installed(dir: &Path) -> bool {
    fs::metadata(dir.join(FILE)).is_ok_and(|m| matches!(m.len(), SIZE | OLD_SIZE))
}

fn verified(path: &Path, allow_legacy: bool, cancel: impl Fn() -> bool) -> Result<File> {
    let mut file = File::open(path).map_err(|_| BAD)?;
    let expected = match file.metadata().map_err(|_| BAD)?.len() {
        SIZE => HASH,
        OLD_SIZE if allow_legacy => OLD_HASH,
        _ => {
            let _ = fs::remove_file(path);
            return Err(BAD);
        }
    };
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0; 65536];
    loop {
        if cancel() {
            return Err(CANCEL);
        }
        let n = file.read(&mut buf).map_err(|_| BAD)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let hash = ctx
        .finish()
        .as_ref()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    if hash != expected {
        let _ = fs::remove_file(path);
        return Err(BAD);
    }
    file.rewind().map_err(|_| BAD)?;
    Ok(file)
}

pub fn prepare(dir: &Path, cancel: impl Fn() -> bool) -> Result<File> {
    verified(&dir.join(FILE), true, cancel)
}

pub fn transcribe(file: File, pcm: &[i16], cancel: impl Fn() -> bool) -> Result<String> {
    crate::voice::check_recording(pcm)?;
    let pcm = crate::voice::trim_edges(pcm);
    let text = crate::giga::infer(file, pcm, cancel)
        .map_err(|_| "Не удалось распознать речь в GigaAM.")?;
    if !text.chars().any(char::is_alphanumeric) {
        return Err("Не слышно речи. Попробуйте ещё раз.");
    }
    Ok(text)
}

pub fn download(dir: &Path, progress: impl Fn(u8) -> bool) -> Result<()> {
    fs::create_dir_all(dir).map_err(|_| DISK)?;
    // A partial Q8 file cannot be resumed from the Q4 URL.
    let _ = fs::remove_file(dir.join("gigaam-v3.part"));
    let path = dir.join(PART);
    let mut size = fs::metadata(&path).map(|m| m.len()).unwrap_or_default();
    if size > SIZE {
        fs::remove_file(&path).map_err(|_| DISK)?;
        size = 0;
    }
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(150))
        .build()
        .map_err(|_| NETWORK)?;
    let mut buf = [0; 65536];
    while size < SIZE {
        if !progress((100 * size / SIZE) as u8) {
            return Err(CANCEL);
        }
        let end = (size + 8 * 1024 * 1024 - 1).min(SIZE - 1);
        let mut response = client
            .get(URL)
            .header("Range", format!("bytes={size}-{end}"))
            .send()
            .map_err(|_| NETWORK)?;
        let limit = match response.status().as_u16() {
            206 if response
                .headers()
                .get("Content-Range")
                .and_then(|h| h.to_str().ok())
                == Some(&format!("bytes {size}-{end}/{SIZE}")) =>
            {
                end + 1
            }
            200 if size == 0 => SIZE,
            _ => return Err(NETWORK),
        };
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|_| DISK)?;
        while size < limit {
            let n = response.read(&mut buf).map_err(|_| NETWORK)?;
            if n == 0 || size + n as u64 > limit {
                return Err(NETWORK);
            }
            if !progress((100 * size / SIZE) as u8) {
                return Err(CANCEL);
            }
            file.write_all(&buf[..n]).map_err(|_| DISK)?;
            size += n as u64;
        }
    }
    verified(&path, false, || !progress(100))?;
    fs::rename(path, dir.join(FILE)).map_err(|_| DISK)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_partial_never_installed() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let part = dir.join(PART);
        fs::write(&part, b"invalid").unwrap();
        assert_eq!(download(&dir, |_| false), Err(CANCEL));
        assert!(part.exists());
        assert!(verified(&part, false, || false).is_err());
        assert!(!part.exists() && !installed(&dir));
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn previous_download_is_recognized_but_still_verified() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let path = dir.join(FILE);
        for size in [OLD_SIZE, SIZE] {
            File::create(&path).unwrap().set_len(size).unwrap();
            assert!(installed(&dir));
            assert_eq!(prepare(&dir, || true).unwrap_err(), CANCEL);
            assert!(path.exists());
            assert_eq!(prepare(&dir, || false).unwrap_err(), BAD);
            assert!(!installed(&dir));
        }
        fs::remove_dir(&dir).unwrap();
    }
    #[test]
    #[ignore = "Network check, 183 MB from pinned repository"]
    fn real_download() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let result = download(&dir, |_| true);
        let ready = installed(&dir);
        let _ = fs::remove_dir_all(dir);
        result.unwrap();
        assert!(ready);
    }
}
