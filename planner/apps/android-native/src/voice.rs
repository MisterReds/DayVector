//! Local Russian dictation. Audio never crosses the network boundary.
use candle_core::{Device, Tensor};
use candle_transformers::models::whisper as w;
#[path = "tiny.rs"]
mod tiny;
use ring::digest::{digest, SHA256};
use std::{fs, io::Read, path::Path, time::Duration};

pub const LIMIT: usize = w::N_SAMPLES;
pub const RATE: usize = w::SAMPLE_RATE;
const SOURCE: &str =
    "https://huggingface.co/lmz/candle-whisper/resolve/350fca02aaf05811290d202471cca9daeb954f80";
struct Asset(&'static str, usize, &'static str);
const ASSETS: [Asset; 2] = [
    Asset(
        "model-tiny-q40.gguf",
        23252000,
        "330cbde1517a775d09df5c40a26c0b8caf531d9ceee3c17194f7a5707c43cda9",
    ),
    Asset(
        "tokenizer-tiny.json",
        2480452,
        "dfc530298b6fbed1a97c6472c575b026453706e2a204c7f7038f2c9d208b0759",
    ),
];
type Result<T> = std::result::Result<T, &'static str>;
const DAMAGED: &str = "Модель повреждена. Нажмите микрофон, чтобы скачать заново.";
const NETWORK: &str = "Не удалось скачать Whisper. Проверьте сеть и повторите.";
const STORAGE: &str = "Не удалось сохранить модель. Проверьте свободное место.";
const ERROR: &str = "Не удалось распознать запись на телефоне.";
const QUIET: &str = "Не слышно речи. Попробуйте ещё раз ближе к микрофону.";
const CANCEL: &str = "Отменено";

pub fn installed(dir: &Path) -> bool {
    ASSETS
        .iter()
        .all(|a| fs::metadata(dir.join(a.0)).is_ok_and(|m| m.len() == a.1 as u64))
}
impl Asset {
    fn valid(&self, data: &[u8]) -> bool {
        data.len() == self.1
            && digest(&SHA256, data)
                .as_ref()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
                == self.2
    }
    fn verified(&self, dir: &Path) -> Result<Vec<u8>> {
        let file = dir.join(self.0);
        let mut data = Vec::new();
        if fs::File::open(&file)
            .and_then(|f| f.take(self.1 as u64 + 1).read_to_end(&mut data))
            .is_ok()
            && self.valid(&data)
        {
            Ok(data)
        } else {
            let _ = fs::remove_file(file);
            Err(DAMAGED)
        }
    }
}

pub fn download(dir: &Path, progress: impl Fn(u8) -> bool) -> Result<()> {
    fs::create_dir_all(dir).map_err(|_| STORAGE)?;
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|_| NETWORK)?;
    let total: usize = ASSETS.iter().map(|a| a.1).sum();
    let mut done = 0;
    for asset in ASSETS {
        if !progress((100 * done / total) as u8) {
            return Err(CANCEL);
        }
        if asset.verified(dir).is_err() {
            let mut response = client
                .get(format!("{SOURCE}/{}", asset.0))
                .send()
                .and_then(|r| r.error_for_status())
                .map_err(|_| NETWORK)?;
            let mut data = Vec::with_capacity(asset.1);
            let mut buf = [0u8; 32768];
            loop {
                let n = response.read(&mut buf).map_err(|_| NETWORK)?;
                if n == 0 {
                    break;
                }
                if n + data.len() > asset.1 {
                    return Err(NETWORK);
                }
                data.extend_from_slice(&buf[..n]);
                if !progress((100 * (done + data.len()) / total) as u8) {
                    return Err(CANCEL);
                }
            }
            if !asset.valid(&data) {
                return Err(NETWORK);
            }
            let tmp = dir.join("model.part");
            if fs::write(&tmp, &data)
                .and_then(|_| fs::rename(&tmp, dir.join(asset.0)))
                .is_err()
            {
                let _ = fs::remove_file(tmp);
                return Err(STORAGE);
            }
        }
        done += asset.1;
    }
    Ok(())
}

// Slaney-normalized triangular bands for Whisper's 400-point FFT at 16 kHz.
fn filters() -> Vec<f32> {
    let step = 6.4f64.ln() / 27.;
    let max = 15. + 8f64.ln() / step;
    let bounds: Vec<_> = (0..82)
        .map(|i| {
            let m = i as f64 * max / 81.;
            if m < 15. {
                m * 200. / 3.
            } else {
                1000. * ((m - 15.) * step).exp()
            }
        })
        .collect();
    let mut out = Vec::with_capacity(80 * 201);
    for b in bounds.windows(3) {
        for j in 0..201 {
            let hz = j as f64 * 40.;
            let y = ((hz - b[0]) / (b[1] - b[0])).min((b[2] - hz) / (b[2] - b[1]));
            out.push((y.max(0.) * 2. / (b[2] - b[0])) as f32);
        }
    }
    out
}

// Reverse the GPT-2 ByteLevel alphabet, joining bytes before decoding UTF-8.
fn decode(json: &[u8], ids: &[u32]) -> Result<String> {
    let mut inverse = [0u8; 512];
    let mut next = 256;
    for byte in 0..=255u8 {
        let code = match byte {
            33..=126 | 161..=172 | 174..=255 => byte as usize,
            _ => {
                next += 1;
                next - 1
            }
        };
        inverse[code] = byte;
    }
    #[derive(serde::Deserialize)]
    struct Tokenizer<'a> {
        #[serde(borrow)]
        model: Vocab<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Vocab<'a> {
        #[serde(borrow)]
        vocab: std::collections::HashMap<std::borrow::Cow<'a, str>, u32>,
    }
    let tokenizer: Tokenizer = serde_json::from_slice(json).map_err(|_| ERROR)?;
    let mut words = vec![None; 50257];
    for (s, id) in tokenizer.model.vocab {
        if let Some(slot) = words.get_mut(id as usize) {
            *slot = Some(s)
        }
    }
    let mut raw = Vec::new();
    for &id in ids {
        let s = words
            .get(id as usize)
            .and_then(Option::as_ref)
            .ok_or(ERROR)?;
        for c in s.chars() {
            raw.push(*inverse.get(c as usize).ok_or(ERROR)?)
        }
    }
    let text = String::from_utf8_lossy(&raw).trim().to_owned();
    if !text.chars().any(char::is_alphanumeric) {
        return Err(QUIET);
    }
    Ok(text)
}

pub fn check_recording(samples: &[i16]) -> Result<()> {
    if samples.len() > LIMIT
        || samples.len() < RATE / 3
        || !samples
            .chunks(320)
            .any(|s| s.iter().map(|&v| i64::from(v).pow(2)).sum::<i64>() > 120 * 120 * 320)
    {
        return Err(QUIET);
    }
    Ok(())
}
pub fn quiet(sample: i16) -> bool {
    sample.unsigned_abs() <= 64
}
// Drop only sustained near-silence at the edges. Keep a 280 ms margin
// and never alter pauses inside an utterance. Align with GigaAM's 40 ms grid.
pub fn trim_edges(pcm: &[i16]) -> &[i16] {
    const HOP: usize = 640;
    const GUARD: usize = 7;
    let voiced = |chunk: &[i16]| chunk.iter().any(|s| !quiet(*s));
    let Some(first) = pcm.chunks(HOP).position(voiced) else {
        return pcm;
    };
    let last = pcm.chunks(HOP).rposition(voiced).unwrap_or(first);
    let from = first.saturating_sub(GUARD) * HOP;
    let to = ((last + 1 + GUARD) * HOP).min(pcm.len());
    &pcm[from..to]
}
pub fn transcribe(dir: &Path, samples: &[i16], cancel: impl Fn() -> bool) -> Result<String> {
    check_recording(samples)?;
    if cancel() {
        return Err(CANCEL);
    }
    let tokenizer = ASSETS[1].verified(dir)?;
    let cfg: w::Config =
        serde_json::from_slice(include_bytes!("../voice/config-tiny.json")).map_err(|_| ERROR)?;
    let cpu = &Device::Cpu;
    let mut weights = tiny::Weights::new(ASSETS[0].verified(dir)?).map_err(|_| DAMAGED)?;
    let pcm: Vec<_> = samples.iter().map(|&s| s as f32 / 32768.).collect();
    let mel = w::audio::pcm_to_mel(&cfg, &pcm, &filters());
    let frames = mel.len() / 80;
    let mel = Tensor::from_vec(mel, (1, 80, frames), cpu)
        .and_then(|m| m.narrow(2, 0, w::N_FRAMES))
        .map_err(|_| ERROR)?;
    if cancel() {
        return Err(CANCEL);
    }
    let features = weights.encode(mel, &cancel).map_err(|_| ERROR)?;
    let mut decoder = weights.decoder(features, &cancel).map_err(|_| ERROR)?;
    // Start, Russian, transcribe, no timestamps. Special tokens never enter the draft.
    let mut ids = vec![50258u32, 50263, 50359, 50363];
    const EOS: usize = 50257;
    for step in 0..(12 + samples.len() * 9 / RATE).min(180) {
        if cancel() {
            return Err(CANCEL);
        }
        let mut scores = decoder.scores(&ids).map_err(|_| ERROR)?;
        for &id in &cfg.suppress_tokens {
            scores[id as usize] = f32::NEG_INFINITY
        }
        if step == 0 {
            scores[220] = f32::NEG_INFINITY;
            scores[EOS] = f32::NEG_INFINITY
        }
        let (id, _) = scores[..=EOS]
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .ok_or(ERROR)?;
        if id == EOS {
            break;
        }
        ids.push(id as u32);
        let n = ids.len();
        if (1..=8).any(|k| n >= 4 + 4 * k && ids[n - 4 * k..n - k] == ids[n - 3 * k..]) {
            return Err(QUIET);
        }
    }
    decode(&tokenizer, &ids[4..])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trimming_keeps_quiet_edges_and_internal_pauses() {
        let mut pcm = vec![0; RATE * 10];
        pcm[RATE] = 1000;
        pcm[RATE * 8] = 1000;
        let trimmed = trim_edges(&pcm);
        assert_eq!(trimmed.len(), RATE * 7 + 15 * 640);
        assert_eq!(trimmed[7 * 640], 1000);
        assert_eq!(trimmed[7 * 640 + RATE * 7], 1000);
        assert_eq!(trim_edges(&[0; 300]), &[0; 300]);
    }
    #[test]
    fn silence_and_limits_before_loading() {
        for n in [0, 100, RATE, LIMIT + 1] {
            assert_eq!(transcribe(Path::new(""), &vec![0; n], || false), Err(QUIET));
        }
        assert_eq!(
            transcribe(Path::new(""), &vec![300; RATE], || true),
            Err(CANCEL)
        );
    }
    #[test]
    fn split_utf8_and_bad_ids() {
        let vocab = br#"{"model":{"vocab":{"\u00d0":1,"\u00a1":2}}}"#;
        assert_eq!(decode(vocab, &[1, 2]).unwrap(), "С");
        assert!(decode(vocab, &[50258]).is_err());
    }
    #[test]
    fn rejects_modified_file() {
        let d = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&d).unwrap();
        let a = Asset(
            "test",
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        );
        fs::write(d.join("test"), "abc").unwrap();
        assert_eq!(a.verified(&d).unwrap(), b"abc");
        fs::write(d.join("test"), "xyz").unwrap();
        assert_eq!(a.verified(&d), Err(DAMAGED));
        assert!(!installed(&d));
        assert_eq!(download(&d, |_| false), Err(CANCEL));
        fs::remove_dir(&d).unwrap();
    }
    #[test]
    #[ignore = "Network check, downloads 26 MB from the pinned source"]
    fn install_from_source() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let result = download(&dir, |_| true);
        let ready = installed(&dir);
        let _ = fs::remove_dir_all(dir);
        result.unwrap();
        assert!(ready);
    }
    #[test]
    #[ignore = "Requires pinned Whisper files and a synthetic Russian 16 kHz mono s16le fixture"]
    fn fixture() {
        let dir = std::path::PathBuf::from(std::env::var("DV_VOICE").unwrap());
        let data = fs::read(std::env::var("DV_PCM").unwrap()).unwrap();
        let samples: Vec<_> = data
            .chunks_exact(2)
            .map(|x| i16::from_le_bytes([x[0], x[1]]))
            .collect();
        let text = transcribe(&dir, &samples, || false).unwrap();
        println!("{text}");
        for word in ["завтра", "10", "молоко"] {
            assert_eq!(text.to_lowercase().matches(word).count(), 1);
        }
    }
}
