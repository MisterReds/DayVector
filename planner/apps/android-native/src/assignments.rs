//! One immutable snapshot per approved analysis. The Android adapter keeps the
//! per-account storage key in Keystore. No cleartext data or names in paths.
use crate::full_analysis::Size;
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type R<T> = Result<T, &'static str>;
const IO: &str = "Не удалось сохранить поручение. Проверь свободное место.";
const BAD: &str = "Не удалось прочитать поручение. Данные не отправлены.";
pub const ROOT: &str = "analysis-v1";
#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    pub title: String,
    pub question: String,
    pub model: String,
    pub size: Size,
    pub wal: bool,
    #[serde(default)]
    fingerprint: Option<[u8; 32]>,
    created: u64,
}
impl Request {
    pub fn new(
        title: String,
        question: String,
        model: String,
        size: Size,
        wal: bool,
        fingerprint: Option<[u8; 32]>,
    ) -> Self {
        Self {
            title,
            question,
            model,
            size,
            wal,
            fingerprint,
            created: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }
    pub fn created_at(&self) -> i64 {
        (self.created / 1000) as i64
    }
}
#[derive(Clone)]
pub struct Card {
    pub id: Uuid,
    pub request: Request,
    pub ready: usize,
    pub finished: bool,
    pub error: Option<String>,
    pub half: Option<usize>,
    remaining: usize,
    recovery: bool,
}
impl Card {
    // Input is newest first from a single unlocked account. Prefer a complete
    // result to a paused duplicate, even if that duplicate is newer.
    pub fn matching(
        cards: &[Card],
        fingerprint: Option<[u8; 32]>,
        size: Size,
        question: &str,
        model: &str,
        wal: bool,
    ) -> Option<usize> {
        let hash = fingerprint?;
        cards
            .iter()
            .enumerate()
            .filter(|(_, card)| {
                let req = &card.request;
                req.fingerprint == Some(hash)
                    && req.size == size
                    && req.question == question
                    && req.model == model
                    && req.wal == wal
            })
            .min_by_key(|(_, card)| !card.finished)
            .map(|(i, _)| i)
    }
    pub fn status(&self) -> String {
        if self.finished {
            return "Готово".into();
        }
        let total = self.request.size.parts;
        if self.ready == total {
            "Осталась сводка".into()
        } else {
            let mut status = format!("На паузе · {} из {total}", self.ready);
            if let Some(i) = self.half {
                status.push_str(&format!("\nЧасть {i} · готово ½"));
            }
            status
        }
    }
    pub fn details(&self) -> String {
        let r = &self.request;
        let left = r.size.parts - self.ready;
        let mut text = format!(
            "{}\n{} строк · {} · {}",
            r.title,
            r.size.rows,
            r.model,
            self.status()
        );
        if !self.finished {
            if let Some(reason) = &self.error {
                text.push_str(&format!("\n\n{reason}"));
            }
            text.push_str(&format!(
                "\n\nМинимум обращений к модели — {}. Используется лимит подписки.",
                self.remaining
            ));
            if self.recovery {
                text.push_str(" Запросы пойдут по одному. Части больше 48 КиБ разделю пополам.");
            }
            if left == 0 {
                text.push_str("\n\nВ OpenAI уйдут вопрос, статистика и сводки.");
            } else {
                text.push_str(&format!("\n\nВ OpenAI уйдут вопрос и оставшиеся части ({left}). Незавершённый фрагмент может уйти повторно."));
            }
        }
        text.push_str("\n\n");
        text.push_str(&r.question);
        text
    }
}

pub struct Vault {
    root: PathBuf,
    key: LessSafeKey,
}
pub struct Order<'a> {
    vault: &'a Vault,
    pub id: Uuid,
    pub request: Request,
}
impl Vault {
    pub fn open(dir: &Path, key: &[u8]) -> R<Self> {
        let key = UnboundKey::new(&AES_256_GCM, key).map_err(|_| BAD)?;
        Ok(Self {
            root: dir.join(ROOT),
            key: LessSafeKey::new(key),
        })
    }
    pub fn create(&self, request: Request, fill: impl FnOnce(&Order) -> R<()>) -> R<Order<'_>> {
        fs::create_dir_all(&self.root).map_err(|_| IO)?;
        let order = Order {
            vault: self,
            id: Uuid::new_v4(),
            request,
        };
        let path = order.dir();
        fs::create_dir(&path).map_err(|_| IO)?;
        // Publish the manifest last. There cannot be a request in flight
        // before this succeeds, even if the process dies during staging.
        if let Err(e) = fill(&order).and_then(|_| {
            order.write(
                "request",
                &serde_json::to_string(&order.request).map_err(|_| IO)?,
            )
        }) {
            let _ = fs::remove_dir_all(path);
            return Err(e);
        }
        Ok(order)
    }
    fn read(&self, id: Uuid, name: &str) -> R<String> {
        let mut bytes = fs::read(self.root.join(id.to_string()).join(name)).map_err(|_| BAD)?;
        if bytes.len() < 28 {
            return Err(BAD);
        }
        let (iv, cipher) = bytes.split_at_mut(12);
        let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| BAD)?;
        let aad = format!("dayvector/analysis/1/{id}/{name}");
        let data = self
            .key
            .open_in_place(nonce, Aad::from(aad.as_bytes()), cipher)
            .map_err(|_| BAD)?;
        String::from_utf8(data.to_vec()).map_err(|_| BAD)
    }
    pub fn get(&self, id: Uuid) -> R<Order<'_>> {
        let request = serde_json::from_str(&self.read(id, "request")?).map_err(|_| BAD)?;
        Ok(Order {
            vault: self,
            id,
            request,
        })
    }
    pub fn list(&self) -> R<Vec<Card>> {
        let mut cards = vec![];
        if !self.root.exists() {
            return Ok(cards);
        }
        for entry in fs::read_dir(&self.root).map_err(|_| BAD)? {
            let path = entry.map_err(|_| BAD)?.path();
            let Some(id) = path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if !path.join("request").try_exists().map_err(|_| BAD)? {
                // Serialized by the same account lock as create().
                let _ = fs::remove_dir_all(path);
                continue;
            }
            let order = self.get(id)?;
            let finished = order.has("answer")?;
            if finished {
                order.cleanup();
            }
            let ready = if finished {
                order.request.size.parts
            } else {
                order.completed()?
            };
            let mut half = None;
            let recovery = !finished && order.needs_recovery(ready)?;
            let mut remaining = order.request.size.requests().saturating_sub(ready);
            if recovery {
                remaining = 1; // final answer
                for i in 1..=order.request.size.parts {
                    if order.has(&format!("map-{i}"))? {
                        continue;
                    }
                    let path = order.dir().join(format!("input-{i}"));
                    // Nonce and authentication tag add 28 bytes.
                    let bytes = fs::metadata(path)
                        .map(|m| m.len().saturating_sub(28))
                        .unwrap_or(0);
                    if bytes > crate::full_analysis::SPLIT_AT as u64 {
                        let first = order.has(&format!("half-v1-{i}-1"))?;
                        let second = order.has(&format!("half-v1-{i}-2"))?;
                        if first && !second {
                            half = Some(i);
                        }
                        remaining += usize::from(!first) + usize::from(!second);
                    } else {
                        remaining += 1;
                    }
                }
            }
            cards.push(Card {
                recovery,
                remaining,
                error: if !finished && order.has("error")? {
                    order.read("error").ok().filter(|s| !s.is_empty())
                } else {
                    None
                },
                half,
                id,
                request: order.request,
                ready,
                finished,
            });
        }
        cards.sort_by_key(|c| std::cmp::Reverse(c.request.created));
        Ok(cards)
    }
    pub fn delete(&self, id: Uuid) -> R<()> {
        let path = self.root.join(id.to_string());
        fs::remove_dir_all(path).map_err(|_| "Не удалось удалить поручение.")
    }
}
impl Order<'_> {
    fn dir(&self) -> PathBuf {
        self.vault.root.join(self.id.to_string())
    }
    pub fn write(&self, name: &str, text: &str) -> R<()> {
        let mut iv = [0u8; 12];
        SystemRandom::new().fill(&mut iv).map_err(|_| IO)?;
        let aad = format!("dayvector/analysis/1/{}/{name}", self.id);
        let mut bytes = text.as_bytes().to_vec();
        self.vault
            .key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(iv),
                Aad::from(aad.as_bytes()),
                &mut bytes,
            )
            .map_err(|_| IO)?;
        let dir = self.dir();
        let temp = dir.join(format!(".{name}.tmp"));
        let save = || -> std::io::Result<()> {
            let mut f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&temp)?;
            f.write_all(&iv)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            fs::rename(&temp, dir.join(name))?;
            File::open(&dir)?.sync_all()
        };
        save().map_err(|_| IO)
    }
    pub fn has(&self, name: &str) -> R<bool> {
        self.dir().join(name).try_exists().map_err(|_| BAD)
    }
    pub fn read(&self, name: &str) -> R<String> {
        self.vault.read(self.id, name)
    }
    // 0.8.14 snapshots did not record a stop reason. Recover zero-progress
    // jobs too, but keep the fast path after an ordinary pause with progress.
    pub fn needs_recovery(&self, ready: usize) -> R<bool> {
        let parts = self.request.size.parts;
        Ok(parts > 1 && ready < parts && (ready == 0 || self.has("error")?))
    }
    pub fn completed(&self) -> R<usize> {
        let mut n = 0;
        for i in 1..=self.request.size.parts {
            if self.has(&format!("map-{i}"))? {
                n += 1;
            }
        }
        Ok(n)
    }
    pub fn memo(&self, name: &str, ask: impl FnOnce() -> R<String>) -> R<String> {
        if self.has(name)? {
            return self.read(name);
        }
        let value = ask()?;
        self.write(name, &value)?;
        Ok(value)
    }
    pub fn cleanup(&self) {
        if let Ok(files) = fs::read_dir(self.dir()) {
            for f in files.flatten() {
                if !matches!(f.file_name().to_str(), Some("answer" | "request")) {
                    let _ = fs::remove_file(f.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::full_analysis::{execute, is_answer};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    fn request() -> Request {
        Request::new(
            "example.db".into(),
            "question".into(),
            "model".into(),
            Size {
                parts: 2,
                bytes: 20,
                rows: 2,
            },
            false,
            None,
        )
    }
    fn fill(order: &Order) -> R<()> {
        order.write("counts", "[]")?;
        order.write("input-1", "first")?;
        order.write("input-2", "second")
    }
    #[test]
    fn match_is_scoped_to_identical_data_and_parameters_and_survives_reopen() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let v = Vault::open(&root, &[3; 32]).unwrap();
        let mut legacy = serde_json::to_value(request()).unwrap();
        legacy.as_object_mut().unwrap().remove("fingerprint");
        let mut req: Request = serde_json::from_value(legacy).unwrap();
        assert!(req.fingerprint.is_none());
        assert!(req.created_at() > 0);
        let size = req.size;
        v.create(req.clone(), fill).unwrap();
        let matches =
            |cards: &[Card]| Card::matching(cards, Some([7; 32]), size, "question", "model", false);
        assert_eq!(matches(&v.list().unwrap()), None);
        req.fingerprint = Some([7; 32]);
        let first = v.create(req.clone(), fill).unwrap();
        first.write("map-1", "done").unwrap();
        let cards = Vault::open(&root, &[3; 32]).unwrap().list().unwrap();
        let matched = &cards[matches(&cards).unwrap()];
        assert!(!matched.finished);
        assert_eq!(matched.ready, 1);
        for (digest, q, m, wal) in [
            (None, "question", "model", false),
            (Some([8; 32]), "question", "model", false),
            (Some([7; 32]), "changed", "model", false),
            (Some([7; 32]), "question", "different", false),
            (Some([7; 32]), "question", "model", true),
        ] {
            assert!(Card::matching(&cards, digest, size, q, m, wal).is_none());
        }
        first.write("answer", "ready").unwrap();
        req.created += 1234;
        let second = v.create(req, fill).unwrap();
        let cards = v.list().unwrap();
        assert_eq!(cards[0].id, second.id);
        assert_eq!(cards[matches(&cards).unwrap()].id, first.id);
        assert!(Vault::open(&root, &[4; 32]).unwrap().list().is_err());
        v.delete(first.id).unwrap();
        v.delete(second.id).unwrap();
        assert!(matches(&v.list().unwrap()).is_none());
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn either_completed_half_survives_reopen_and_final_failure() {
        for done in ["first", "second"] {
            let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
            let stop = AtomicBool::new(false);
            let id = {
                let v = Vault::open(&root, &[25; 32]).unwrap();
                let o = v.create(request(), fill).unwrap();
                let r = execute(
                    &o,
                    false,
                    &stop,
                    |_| {},
                    |_, input| {
                        if input == done {
                            Ok(input.into())
                        } else {
                            Err("offline")
                        }
                    },
                );
                assert_eq!(r, Err("offline"));
                o.id
            };
            let v = Vault::open(&root, &[25; 32]).unwrap();
            let cards = v.list().unwrap();
            assert_eq!(cards[0].ready, 1);
            assert!(cards[0].details().contains("На паузе"));
            let o = v.get(id).unwrap();
            let calls = AtomicUsize::new(0);
            assert_eq!(
                execute(
                    &o,
                    false,
                    &stop,
                    |_| {},
                    |stage, input| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        if is_answer(stage) {
                            assert_eq!(
                                serde_json::from_str::<serde_json::Value>(input).unwrap()
                                    ["summaries"],
                                serde_json::json!(["first", "second"])
                            );
                            return Err("summary failed");
                        }
                        assert_ne!(input, done);
                        Ok(input.into())
                    }
                ),
                Err("summary failed")
            );
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert_eq!(o.completed(), Ok(2));
            let answer = execute(
                &o,
                false,
                &stop,
                |_| {},
                |stage, _| {
                    assert!(is_answer(stage));
                    Ok("finished".into())
                },
            )
            .unwrap();
            assert!(v.list().unwrap()[0].finished);
            assert!(!o.has("input-2").unwrap());
            assert_eq!(
                execute(&o, false, &stop, |_| {}, |_, _| panic!()).unwrap(),
                answer
            );
            v.delete(id).unwrap();
            assert!(v.list().unwrap().is_empty());
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn resume_preserves_half_and_skips_completed_parts() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let v = Vault::open(&root, &[7; 32]).unwrap();
        let stop = AtomicBool::new(false);
        let o = v
            .create(request(), |o| {
                fill(o)?;
                o.write(
                    "input-1",
                    &format!("{}\n{}\n", "a".repeat(31000), "b".repeat(31000)),
                )?;
                o.write("map-2", "done")
            })
            .unwrap();
        assert_eq!(v.list().unwrap()[0].remaining, 2);
        o.write("error", "offline").unwrap();
        assert_eq!(v.list().unwrap()[0].remaining, 3);
        assert_eq!(
            execute(
                &o,
                true,
                &stop,
                |_| {},
                |_, input| {
                    if input.starts_with('a') {
                        Ok("first".into())
                    } else {
                        Err("offline")
                    }
                }
            ),
            Err("offline")
        );
        o.write("error", "offline").unwrap();
        let reopened = Vault::open(&root, &[7; 32]).unwrap();
        let card = reopened.list().unwrap().pop().unwrap();
        assert_eq!(card.remaining, 2);
        assert_eq!(card.ready, 1);
        assert_eq!(card.half, Some(1));
        assert!(card.details().contains("offline"));
        let order = reopened.get(card.id).unwrap();
        let answer = execute(
            &order,
            true,
            &stop,
            |_| {},
            |stage, input| {
                if is_answer(stage) {
                    let value: serde_json::Value = serde_json::from_str(input).unwrap();
                    assert_eq!(
                        value["summaries"],
                        serde_json::json!(["first\nsecond", "done"])
                    );
                    return Ok("answer".into());
                }
                assert!(input.starts_with('b'));
                Ok("second".into())
            },
        )
        .unwrap();
        assert!(answer.ends_with("answer"));
        assert!(!order.has("half-v1-1-1").unwrap());
        assert!(!order.has("error").unwrap());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn bad_snapshot_cannot_be_read_or_published() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let v = Vault::open(&dir, &[6; 32]).unwrap();
        assert!(v
            .create(request(), |o| {
                fs::create_dir(o.dir().join("input-1")).unwrap();
                fill(o)
            })
            .is_err());
        assert!(v.list().unwrap().is_empty());
        let o = v.create(request(), fill).unwrap();
        assert!(Vault::open(&dir, &[7; 32]).unwrap().get(o.id).is_err());
        fs::copy(o.dir().join("input-2"), o.dir().join("input-1")).unwrap();
        assert!(o.read("input-1").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn pause_after_pair_keeps_both_and_then_only_summarizes() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let v = Vault::open(&dir, &[6; 32]).unwrap();
        let o = v.create(request(), fill).unwrap();
        let stop = AtomicBool::new(false);
        let barrier = std::sync::Barrier::new(2);
        assert!(execute(
            &o,
            false,
            &stop,
            |_| {},
            |_, s| {
                barrier.wait();
                stop.store(true, Ordering::Release);
                Ok(s.into())
            }
        )
        .is_err());
        assert_eq!(o.completed(), Ok(2));
        stop.store(false, Ordering::Release);
        assert!(execute(
            &o,
            false,
            &stop,
            |_| {},
            |stage, _| {
                assert!(is_answer(stage));
                Ok("ok".into())
            }
        )
        .is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
