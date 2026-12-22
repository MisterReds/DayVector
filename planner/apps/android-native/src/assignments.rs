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
    created: u64,
}
impl Request {
    pub fn new(title: String, question: String, model: String, size: Size, wal: bool) -> Self {
        Self {
            title,
            question,
            model,
            size,
            wal,
            created: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }
}
#[derive(Clone)]
pub struct Card {
    pub id: Uuid,
    pub request: Request,
    pub ready: usize,
    pub finished: bool,
}
impl Card {
    pub fn status(&self) -> String {
        if self.finished {
            return "Готово".into();
        }
        let total = self.request.size.parts;
        if self.ready == total {
            "Осталась сводка".into()
        } else {
            format!("На паузе · {} из {total}", self.ready)
        }
    }
    pub fn details(&self) -> String {
        let r = &self.request;
        let left = r.size.parts - self.ready;
        let mut text = format!(
            "{}\n{} строк · {} · {}\n\n{}",
            r.title,
            r.size.rows,
            r.model,
            self.status(),
            r.question
        );
        if !self.finished {
            let send = if left == 0 {
                "Все части уже готовы. В OpenAI уйдут вопрос, статистика и сводки.".into()
            } else {
                format!("В OpenAI уйдут вопрос и оставшиеся части ({left}), затем сводки. Незавершённая часть может уйти повторно.")
            };
            text.push_str(&format!(
                "\n\n{send}\nМинимум обращений к модели — {}. Используется лимит подписки.",
                r.size.requests() - self.ready
            ));
        }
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
            cards.push(Card {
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
        )
    }
    fn fill(order: &Order) -> R<()> {
        order.write("counts", "[]")?;
        order.write("input-1", "first")?;
        order.write("input-2", "second")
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
            assert_eq!(execute(&o, &stop, |_| {}, |_, _| panic!()).unwrap(), answer);
            v.delete(id).unwrap();
            assert!(v.list().unwrap().is_empty());
            fs::remove_dir_all(root).unwrap();
        }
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
