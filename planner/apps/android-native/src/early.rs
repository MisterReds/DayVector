//! Start a local decode during a pause. A result is reusable only for the
//! exact input that normal post-recording inference would have received.
use crate::{giga_install as giga, voice};
use std::{
    io::Seek,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::sync_channel,
    },
    thread,
};
use zeroize::Zeroizing;

type Audio = Zeroizing<Vec<i16>>;
type R<T> = Result<T, &'static str>;
const CANCEL: &str = "Запись отменена.";
const PAUSE: usize = voice::RATE * 320 / 1000;

#[derive(Default)]
struct Detector {
    seen: usize,
    last_sound: usize,
    sent: usize,
    attempts: u8,
}
impl Detector {
    // The microphone supplies a growing buffer. Scan only new samples.
    fn observe(&mut self, pcm: &[i16], generation: &AtomicUsize) -> bool {
        if let Some(i) = pcm[self.seen..].iter().rposition(|s| !voice::quiet(*s)) {
            self.last_sound = self.seen + i + 1;
            generation.store(self.last_sound, Ordering::Release);
        }
        self.seen = pcm.len();
        if self.last_sound == self.sent
            || self.attempts >= 3
            || self.seen - self.last_sound < PAUSE
            || self.seen < voice::RATE / 2
        {
            return false;
        }
        self.sent = self.last_sound;
        if voice::check_recording(pcm).is_err() {
            return false;
        }
        self.attempts += 1;
        true
    }
}

#[cfg(test)]
pub fn record(
    dir: &Path,
    cancelled: impl Fn() -> bool + Sync,
    capture: impl FnOnce(&mut dyn FnMut(&[i16])) -> R<Audio>,
) -> R<String> {
    record_part(dir, &std::sync::OnceLock::new(), cancelled, capture)
}

pub fn record_part(
    dir: &Path,
    model: &std::sync::OnceLock<R<std::fs::File>>,
    cancelled: impl Fn() -> bool + Sync,
    capture: impl FnOnce(&mut dyn FnMut(&[i16])) -> R<Audio>,
) -> R<String> {
    overlap(
        &cancelled,
        capture,
        || {
            model
                .get_or_init(|| giga::prepare(dir, &cancelled))
                .as_ref()
                .map_err(|e| *e)?
                .try_clone()
                .map_err(|_| "Не удалось открыть GigaAM.")
        },
        |file, samples, stop| {
            file.rewind().map_err(|_| "Не удалось прочитать GigaAM.")?;
            let reader = file.try_clone().map_err(|_| "Не удалось открыть GigaAM.")?;
            giga::transcribe(reader, samples, stop)
        },
    )
}

fn overlap<T: Send>(
    cancelled: impl Fn() -> bool + Sync,
    capture: impl FnOnce(&mut dyn FnMut(&[i16])) -> R<Audio>,
    prepare: impl Fn() -> R<T> + Sync,
    decode: impl Fn(&mut T, &[i16], &dyn Fn() -> bool) -> R<String> + Sync,
) -> R<String> {
    let generation = AtomicUsize::new(0);
    thread::scope(|scope| {
        let (tx, rx) = sync_channel::<(usize, Audio)>(1);
        let worker = thread::Builder::new()
            .name("early-dictation".into())
            .stack_size(6 * 1024 * 1024)
            .spawn_scoped(scope, {
                let (prepare, decode, cancelled, generation) =
                    (&prepare, &decode, &cancelled, &generation);
                move || -> R<_> {
                    let mut model = prepare()?;
                    let mut cached = None;
                    for (id, pcm) in rx {
                        let stale = || cancelled() || generation.load(Ordering::Acquire) != id;
                        if stale() {
                            continue;
                        }
                        cached = None;
                        if let Ok(text) = decode(&mut model, &pcm, &stale) {
                            if !stale() {
                                cached = Some((pcm, text));
                            }
                        }
                    }
                    Ok((model, cached))
                }
            });
        let mut detector = Detector::default();
        let audio = capture(&mut |pcm| {
            if worker.is_ok() && detector.observe(pcm, &generation) {
                // Never wait for inference on the microphone thread.
                let _ = tx.try_send((detector.sent, Zeroizing::new(pcm.to_vec())));
            }
        });
        if audio.is_err() {
            generation.store(usize::MAX, Ordering::Release);
        }
        drop(tx);
        let pcm = audio?;
        if cancelled() {
            return Err(CANCEL);
        }
        voice::check_recording(&pcm)?;
        let (mut model, cached) = match worker {
            Ok(handle) => handle
                .join()
                .map_err(|_| "Не удалось запустить GigaAM.")??,
            Err(_) => (prepare()?, None),
        };
        if cancelled() {
            return Err(CANCEL);
        }
        if let Some((input, text)) = cached {
            if voice::trim_edges(&input) == voice::trim_edges(&pcm) {
                return Ok(text);
            }
        }
        decode(&mut model, &pcm, &cancelled)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicBool, mpsc::channel};
    use std::time::{Duration, Instant};

    fn phrase() -> Audio {
        let mut pcm = Zeroizing::new(vec![1000; voice::RATE]);
        pcm.extend(vec![0; PAUSE]);
        pcm
    }

    #[test]
    fn quiet_tail_reuses_same_audio_once() {
        let calls = AtomicUsize::new(0);
        let (tx, rx) = channel();
        let result = overlap(
            || false,
            |observe| {
                let mut pcm = phrase();
                observe(&pcm);
                rx.recv_timeout(Duration::from_secs(3)).unwrap();
                pcm.extend(vec![32; voice::RATE]);
                observe(&pcm);
                Ok(pcm)
            },
            || Ok(()),
            |_, _, _| {
                calls.fetch_add(1, Ordering::Relaxed);
                tx.send(()).unwrap();
                Ok("один".into())
            },
        );
        assert_eq!(result.unwrap(), "один");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn continuation_invalidates_work_before_stop() {
        let (tx, rx) = channel();
        let calls = AtomicUsize::new(0);
        let result = overlap(
            || false,
            |observe| {
                let mut pcm = phrase();
                observe(&pcm);
                rx.recv_timeout(Duration::from_secs(3)).unwrap();
                pcm.extend(vec![2000; 2000]);
                observe(&pcm);
                Ok(pcm)
            },
            || Ok(()),
            |_, samples, stale| {
                calls.fetch_add(1, Ordering::Relaxed);
                if samples.last() == Some(&0) {
                    tx.send(()).unwrap();
                    let start = Instant::now();
                    while !stale() && start.elapsed() < Duration::from_secs(3) {
                        thread::yield_now();
                    }
                    assert!(stale());
                    return Err("stale");
                }
                assert_eq!(samples.last(), Some(&2000));
                Ok("один два".into())
            },
        );
        assert_eq!(result.unwrap(), "один два");
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn final_audio_always_wins_even_without_callback() {
        let result = overlap(
            || false,
            |observe| {
                let mut pcm = phrase();
                observe(&pcm);
                pcm.extend(vec![500; 640]);
                Ok(pcm)
            },
            || Ok(()),
            |_, pcm, _| Ok(pcm.last().unwrap().to_string()),
        );
        assert_eq!(result.unwrap(), "500");
    }

    #[test]
    fn silence_noise_and_attempt_limit() {
        let mut detector = Detector::default();
        let generation = AtomicUsize::new(0);
        let mut pcm = vec![0; voice::RATE];
        assert!(!detector.observe(&pcm, &generation));
        for i in 0..5 {
            pcm.extend(vec![500; voice::RATE]);
            assert!(!detector.observe(&pcm, &generation));
            pcm.extend(vec![0; PAUSE - 1]);
            assert!(!detector.observe(&pcm, &generation));
            pcm.push(0);
            assert_eq!(detector.observe(&pcm, &generation), i < 3);
        }
    }

    #[test]
    fn cancellation_and_errors_never_commit_previews() {
        let cancel = AtomicBool::new(false);
        assert_eq!(
            overlap(
                || cancel.load(Ordering::Acquire),
                |observe| {
                    let pcm = phrase();
                    observe(&pcm);
                    cancel.store(true, Ordering::Release);
                    Ok(pcm)
                },
                || Ok(()),
                |_, _, _| Ok("discard".into())
            ),
            Err(CANCEL)
        );
        assert_eq!(
            overlap(
                || false,
                |observe| {
                    observe(&phrase());
                    Err("mic")
                },
                || Ok(()),
                |_, _, _| Ok("discard".into())
            ),
            Err("mic")
        );
        assert_eq!(
            overlap(
                || false,
                |_| Ok(phrase()),
                || Err::<(), _>("hash"),
                |_, _, _| unreachable!()
            ),
            Err("hash")
        );
    }

    #[test]
    #[ignore = "DV_DIR contains pinned GigaAM weights, DV_PCM is 16 kHz mono Russian speech"]
    fn compare_stop_delay() {
        let path = std::path::PathBuf::from(std::env::var_os("DV_DIR").unwrap());
        let raw = std::fs::read(std::env::var_os("DV_PCM").unwrap()).unwrap();
        let mut pcm: Vec<_> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes)
            .collect();
        while pcm.last().is_some_and(|s| voice::quiet(*s)) {
            pcm.pop();
        }
        let original = pcm.len();
        pcm.extend(vec![0; voice::RATE]);
        for pause_ms in [0, 500, 1000] {
            let n = original + pause_ms * voice::RATE / 1000;
            let record_until = Instant::now();
            let mut stop = record_until;
            let text = record(
                &path,
                || false,
                |observe| {
                    let input = Zeroizing::new(pcm[..n].to_vec());
                    let mut end = 0;
                    while end < n {
                        end = (end + 320).min(n);
                        let due = Duration::from_secs_f64(end as f64 / voice::RATE as f64);
                        thread::sleep(due.saturating_sub(record_until.elapsed()));
                        observe(&input[..end]);
                    }
                    stop = Instant::now();
                    Ok(input)
                },
            )
            .unwrap();
            let delay = stop.elapsed();
            let file = giga::prepare(&path, || false).unwrap();
            let start = Instant::now();
            let baseline = giga::transcribe(file, &pcm[..n], || false).unwrap();
            println!(
                "pause {pause_ms} ms, old {:?}, early {delay:?}, {text}",
                start.elapsed()
            );
            assert_eq!(baseline, text);
        }
    }
}
