//! Continuous local dictation. AudioRecord never waits for inference.
use crate::voice::{self, QUIET, RATE};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
    sync::{mpsc, Arc, OnceLock},
    thread,
};
use zeroize::Zeroizing;
type Audio = Zeroizing<Vec<i16>>;
type R<T> = Result<T, &'static str>;
const STOP: &str = "Запись отменена.";
const DISK: &str = "Недостаточно места для продолжения записи.";
const ERROR: &str = "Не удалось обработать запись.";
const CHUNK: usize = RATE / 10;
const OVERLAP: usize = RATE * 8 / 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Model {
    Giga,
    Whisper,
}
impl Model {
    pub fn name(self) -> &'static str {
        match self {
            Self::Giga => "GigaAM",
            Self::Whisper => "Whisper Tiny",
        }
    }
    pub fn load(dir: &Path, giga: bool, whisper: bool) -> Option<Self> {
        match (giga, whisper) {
            (false, false) => None,
            (false, true) => Some(Self::Whisper),
            (true, true)
                if fs::read(dir.join("dictation-model")).is_ok_and(|v| v == b"whisper") =>
            {
                Some(Self::Whisper)
            }
            _ => Some(Self::Giga),
        }
    }
    pub fn save(self, dir: &Path) -> io::Result<()> {
        let tmp = dir.join("dictation-model.tmp");
        fs::write(
            &tmp,
            if self == Self::Giga {
                "giga"
            } else {
                "whisper"
            },
        )?;
        fs::rename(tmp, dir.join("dictation-model"))
    }
}
pub fn clock(s: u64) -> String {
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

// Audio is normally queued in RAM. If decoding falls behind, store excess
// audio in an unlinked private file. One file per outstanding backlog.
enum Packet {
    Ram(Audio, Arc<()>),
    Disk(Arc<File>, u64, usize),
}
impl Packet {
    fn read(self) -> R<Audio> {
        match self {
            Self::Ram(pcm, _guard) => Ok(pcm),
            Self::Disk(file, offset, n) => {
                let mut bytes = Zeroizing::new(vec![0; 2 * n]);
                file.read_exact_at(&mut bytes, offset).map_err(|_| ERROR)?;
                Ok(Zeroizing::new(
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(i16::from_le_bytes)
                        .collect(),
                ))
            }
        }
    }
}
pub struct Sink<'a> {
    dir: &'a Path,
    tx: mpsc::Sender<Packet>,
    ram: Arc<()>,
    file: Option<(Arc<File>, u64)>,
    block: Audio,
}
impl<'a> Sink<'a> {
    fn new(dir: &'a Path, tx: mpsc::Sender<Packet>) -> Self {
        Self {
            dir,
            tx,
            ram: Arc::new(()),
            file: None,
            block: Zeroizing::new(Vec::with_capacity(CHUNK)),
        }
    }
    pub fn push(&mut self, mut input: &[i16]) -> R<()> {
        while !input.is_empty() {
            let n = input.len().min(CHUNK - self.block.len());
            self.block.extend_from_slice(&input[..n]);
            input = &input[n..];
            if self.block.len() == CHUNK {
                self.flush()?;
            }
        }
        Ok(())
    }
    fn flush(&mut self) -> R<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        if self
            .file
            .as_ref()
            .is_some_and(|(f, _)| Arc::strong_count(f) == 1)
        {
            self.file = None;
        }
        let packet = if Arc::strong_count(&self.ram) <= 200 {
            Packet::Ram(
                std::mem::replace(&mut self.block, Zeroizing::new(Vec::with_capacity(CHUNK))),
                self.ram.clone(),
            )
        } else {
            if self.file.is_none() {
                let path = self.dir.join(format!(".audio-{}", uuid::Uuid::new_v4()));
                let f = OpenOptions::new()
                    .create_new(true)
                    .read(true)
                    .write(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(|_| DISK)?;
                fs::remove_file(path).map_err(|_| DISK)?;
                self.file = Some((Arc::new(f), 0));
            }
            let (file, pos) = self.file.as_mut().unwrap();
            let data = Zeroizing::new(
                self.block
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<_>>(),
            );
            file.write_all_at(&data, *pos).map_err(|_| DISK)?;
            let packet = Packet::Disk(file.clone(), *pos, self.block.len());
            *pos += data.len() as u64;
            self.block.fill(0);
            self.block.clear();
            packet
        };
        self.tx.send(packet).map_err(|_| ERROR)
    }
}

struct Segments {
    rx: mpsc::Receiver<Packet>,
    carry: Audio,
    ended: bool,
    total: u64,
}
impl Segments {
    fn next(&mut self, observe: &mut dyn FnMut(&[i16]), cancel: &impl Fn() -> bool) -> R<Audio> {
        let mut pcm = Zeroizing::new(Vec::with_capacity(16 * RATE));
        pcm.extend_from_slice(&self.carry);
        let prefix = pcm.len();
        self.carry = Zeroizing::default();
        let mut quiet = 0;
        loop {
            if cancel() {
                return Err(STOP);
            }
            let Ok(packet) = self.rx.recv() else {
                self.ended = true;
                if pcm.len() == prefix
                    || (prefix > 0 && !pcm[prefix..].iter().any(|&x| !voice::quiet(x)))
                {
                    return Ok(Zeroizing::default());
                }
                if pcm.len() < RATE / 3 && self.total > RATE as u64 {
                    pcm.resize(RATE / 3, 0);
                }
                return Ok(pcm);
            };
            let block = packet.read()?;
            self.total += block.len() as u64;
            for frame in block.chunks(320) {
                if frame.iter().map(|&v| i64::from(v).pow(2)).sum::<i64>()
                    <= 100 * 100 * frame.len() as i64
                {
                    quiet += frame.len();
                } else {
                    quiet = 0;
                }
            }
            pcm.extend_from_slice(&block);
            // Prefer a pause. Continuous speech gets an overlapping window.
            if pcm.len() >= 6 * RATE && quiet >= RATE * 4 / 10 {
                return Ok(pcm);
            }
            if pcm.len() >= 15 * RATE {
                self.carry.extend_from_slice(&pcm[pcm.len() - OVERLAP..]);
                return Ok(pcm);
            }
            observe(&pcm);
        }
    }
}

fn append(text: &mut String, part: &str, overlap: bool) {
    let mut remaining = part.trim();
    if overlap {
        let norm = |s: &str| {
            s.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        };
        let left: Vec<_> = text.split_whitespace().rev().take(7).map(norm).collect();
        let right: Vec<_> = remaining.split_whitespace().take(7).map(norm).collect();
        for n in (1..=left.len().min(right.len())).rev() {
            if left[..n].iter().rev().eq(right[..n].iter()) {
                for _ in 0..n {
                    remaining = remaining
                        .split_once(char::is_whitespace)
                        .map_or("", |p| p.1.trim_start());
                }
                break;
            }
        }
    }
    if !remaining.is_empty() {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(remaining);
    }
}

#[derive(Default, Debug)]
pub struct Transcript {
    pub text: String,
    pub warning: Option<&'static str>,
}
pub fn run(
    dir: &Path,
    model: Model,
    cancelled: impl Fn() -> bool + Sync,
    capture: impl FnOnce(&mut Sink) -> R<()>,
    progress: impl Fn(u64, &str) + Send,
) -> R<Transcript> {
    let verified = OnceLock::new();
    pipeline(dir, &cancelled, capture, progress, |segments| {
        let capture = |observe: &mut dyn FnMut(&[i16])| segments.next(observe, &cancelled);
        match model {
            Model::Giga => crate::early::record_part(dir, &verified, &cancelled, capture),
            Model::Whisper => {
                voice::transcribe(dir, &segments.next(&mut |_| {}, &cancelled)?, &cancelled)
            }
        }
    })
}
fn pipeline(
    dir: &Path,
    cancel: &(impl Fn() -> bool + Sync),
    capture: impl FnOnce(&mut Sink) -> R<()>,
    progress: impl Fn(u64, &str) + Send,
    mut decode: impl FnMut(&mut Segments) -> R<String> + Send,
) -> R<Transcript> {
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let consumer = thread::Builder::new()
            .name("voice-segments".into())
            .stack_size(6 * 1024 * 1024)
            .spawn_scoped(scope, move || -> R<Transcript> {
                let mut segments = Segments {
                    rx,
                    carry: Zeroizing::default(),
                    ended: false,
                    total: 0,
                };
                let mut out = Transcript::default();
                let mut problem = None;
                while !segments.ended {
                    if cancel() {
                        return Err(STOP);
                    }
                    let before = segments.total;
                    let overlap = !segments.carry.is_empty();
                    let result = decode(&mut segments);
                    if cancel() {
                        return Err(STOP);
                    }
                    match result {
                        Ok(words) => append(&mut out.text, &words, overlap),
                        Err(e) if e == QUIET => {}
                        Err(e) => {
                            problem = Some(e);
                            if segments.total == before || e == ERROR || e == STOP {
                                break;
                            }
                            append(
                                &mut out.text,
                                &format!("[{} · не распознано]", clock(before / RATE as u64)),
                                false,
                            );
                        }
                    }
                    if segments.total > before {
                        progress(segments.total / RATE as u64, &out.text);
                    }
                }
                if out.text.is_empty() {
                    return Err(problem.unwrap_or(QUIET));
                }
                out.warning = problem;
                Ok(out)
            })
            .map_err(|_| ERROR)?;
        let mut sink = Sink::new(dir, tx);
        let recording = capture(&mut sink);
        let flushed = sink.flush();
        drop(sink);
        let mut result = consumer.join().map_err(|_| ERROR)?;
        if cancel() {
            return Err(STOP);
        }
        if let Err(e) = recording.and(flushed) {
            match &mut result {
                Ok(out) => out.warning = Some(e),
                Err(_) if e != ERROR => return Err(e),
                _ => {}
            }
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };
    fn temp() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&p).unwrap();
        p
    }
    #[test]
    fn preferences_survive_restart_and_model_removal() {
        let d = temp();
        assert_eq!(Model::load(&d, false, false), None);
        assert_eq!(Model::load(&d, true, true), Some(Model::Giga));
        Model::Whisper.save(&d).unwrap();
        assert_eq!(Model::load(&d, true, true), Some(Model::Whisper));
        assert_eq!(Model::load(&d, true, false), Some(Model::Giga));
        assert_eq!(Model::load(&d, true, true).unwrap().name(), "Whisper Tiny");
        assert_eq!(Model::load(&d, true, false).unwrap().name(), "GigaAM");
        fs::create_dir(d.join("dictation-model.tmp")).unwrap();
        assert!(Model::Giga.save(&d).is_err());
        assert_eq!(Model::load(&d, true, true), Some(Model::Whisper));
        fs::remove_dir_all(d).unwrap();
        assert_eq!(clock(7199), "1:59:59");
        assert_eq!(clock(7200), "2:00:00");
    }

    #[test]
    fn text_is_ready_before_capture_stops_and_tail_is_flushed() {
        let d = temp();
        let (tx, rx) = mpsc::channel();
        let out = pipeline(
            &d,
            &|| false,
            |sink| {
                sink.push(&vec![400; 6 * RATE])?;
                sink.push(&vec![0; RATE / 2])?;
                let first = rx.recv_timeout(Duration::from_secs(4)).unwrap();
                assert_eq!(first, "Фраза 1");
                sink.push(&vec![700; RATE + 17])?;
                Ok(())
            },
            |_, s| {
                tx.send(s.to_string()).unwrap();
            },
            |seg| {
                let p = seg.next(&mut |_| {}, &|| false)?;
                if p[0] == 400 {
                    Ok("Фраза 1".into())
                } else {
                    assert_eq!(p.last(), Some(&700));
                    assert_eq!(seg.total as usize, 7 * RATE + RATE / 2 + 17);
                    Ok("Фраза 2".into())
                }
            },
        )
        .unwrap();
        assert_eq!(out.text, "Фраза 1 Фраза 2");
        fs::remove_dir(d).unwrap();
    }

    #[test]
    fn delayed_consumer_sees_exact_samples_in_order_without_named_recording() {
        let d = temp();
        let (tx, rx) = mpsc::channel();
        let mut sink = Sink::new(&d, tx);
        for n in 0..700 {
            sink.push(&[n; CHUNK]).unwrap();
        }
        assert!(sink.file.is_some());
        assert!(fs::read_dir(&d).unwrap().next().is_none());
        for n in 0..700 {
            let data = rx.recv().unwrap().read().unwrap();
            assert!(data.iter().all(|v| *v == n));
        }
        sink.push(&[1; CHUNK]).unwrap();
        assert!(sink.file.is_none());
        fs::remove_dir(d).unwrap();
    }
    #[test]
    fn cancellation_and_capture_failure() {
        let d = temp();
        let cancelled = AtomicBool::new(false);
        let out = pipeline(
            &d,
            &|| cancelled.load(Ordering::Acquire),
            |sink| {
                sink.push(&[400; RATE])?;
                cancelled.store(true, Ordering::Release);
                Ok(())
            },
            |_, _| {},
            |s| {
                s.next(&mut |_| {}, &|| false)?;
                Ok("отменено".into())
            },
        );
        assert_eq!(out.unwrap_err(), STOP);
        let out = pipeline(
            &d,
            &|| false,
            |sink| {
                sink.push(&[400; RATE])?;
                Err("mic")
            },
            |_, _| {},
            |s| {
                s.next(&mut |_| {}, &|| false)?;
                Ok("сохранено".into())
            },
        )
        .unwrap();
        assert_eq!(out.warning, Some("mic"));
        assert_eq!(out.text, "сохранено");
        fs::remove_dir(d).unwrap();
    }
    #[test]
    fn overlap_only_at_a_forced_boundary() {
        let mut text = "Завтра в девять, встреча".to_owned();
        append(&mut text, "Девять встреча с Олегом", true);
        assert_eq!(text, "Завтра в девять, встреча с Олегом");
        append(&mut text, "Олегом", false);
        assert!(text.ends_with("Олегом Олегом"));
    }
    #[test]
    fn simulated_two_hours_bounded_windows_no_gaps() {
        let d = temp();
        let mut expected = 0;
        let mut count = 0;
        let total = 7200 * RATE;
        let result = pipeline(
            &d,
            &|| false,
            |sink| {
                let mut samples = [0i16; CHUNK];
                for n in 0..total / CHUNK {
                    for (i, v) in samples.iter_mut().enumerate() {
                        *v = (((n * CHUNK + i) % 30000) + 500) as i16;
                    }
                    sink.push(&samples)?;
                }
                Ok(())
            },
            |_, _| {},
            |seg| {
                let overlap = seg.carry.len();
                let pcm = seg.next(&mut |_| {}, &|| false)?;
                if pcm.is_empty() {
                    return Err(QUIET);
                }
                assert!(pcm.len() <= 15 * RATE);
                for (i, &v) in pcm.iter().enumerate() {
                    assert_eq!(v, (((expected - overlap + i) % 30000) + 500) as i16);
                }
                expected += pcm.len() - overlap;
                count += 1;
                Ok(format!("Часть-{count}"))
            },
        )
        .unwrap();
        assert_eq!(total, expected);
        assert_eq!(count, result.text.split_whitespace().count());
        assert!(result.warning.is_none());
        println!("{expected} samples in {count} windows");
        fs::remove_dir(d).unwrap();
    }
    #[test]
    #[ignore = "Local synthetic PCM fixtures and checked model weights"]
    fn real_segments() {
        let dir = std::path::PathBuf::from(std::env::var_os("DV_DIR").unwrap());
        let model = if std::env::var_os("DV_TINY").is_some() {
            Model::Whisper
        } else {
            Model::Giga
        };
        let files = std::env::var("DV_PCM").unwrap();
        let result = run(
            &dir,
            model,
            || false,
            |sink| {
                for file in files.split(':') {
                    let bytes = fs::read(file).unwrap();
                    let audio: Vec<_> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(i16::from_le_bytes)
                        .collect();
                    sink.push(&audio)?;
                    sink.push(&vec![0; RATE * 3])?;
                }
                Ok(())
            },
            |s, t| println!("{} | {}", clock(s), t),
        )
        .unwrap();
        assert!(result.warning.is_none());
        assert!(result.text.to_lowercase().contains("молоко"));
        if model == Model::Giga {
            for word in [
                "Андреем",
                "18:30",
                "11:00 созвон",
                "командой",
                "247",
                "23 декабря",
            ] {
                assert_eq!(result.text.matches(word).count(), 1, "{word}");
            }
        }
    }
}
