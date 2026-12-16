#[cfg(all(debug_assertions, not(target_os = "android")))]
pub mod hierarchy_fixture;
mod store;
pub mod subtasks;
mod transport;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{error::Error, net::SocketAddr, path::Path};
use uuid::Uuid;

pub type Failure = Box<dyn Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncHalt {
    HistoryChanged,
    CursorExpired,
}
impl std::fmt::Display for SyncHalt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::HistoryChanged => {
                "remote history changed; no local task, cursor or outbox was reset"
            }
            Self::CursorExpired => {
                "remote cursor expired; no local task, cursor or outbox was reset"
            }
        })
    }
}
impl Error for SyncHalt {}

pub use store::{OutboxItem, Replica};
pub use transport::{HttpsTrust, SyncApi};

const MAX_COMMAND: usize = 32 * 1024;
const MAX_CURSOR: usize = 140;
const MAX_PAGES: usize = 16;
const MAX_PUSHES: usize = 64;

#[derive(Deserialize)]
struct Meta {
    generation: Uuid,
    protocol_versions: Vec<u8>,
    scope: String,
    #[serde(default)]
    capabilities: Vec<String>,
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    #[serde(default)]
    fixture_capabilities: Vec<String>,
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Commit>,
    next_cursor: String,
    has_more: bool,
}

#[derive(Serialize, Deserialize)]
struct Commit {
    op_id: Uuid,
    cursor: String,
    task: Value,
}

impl Commit {
    fn validate(&self) -> Result<(Uuid, i64)> {
        check_cursor(&self.cursor)?;
        if self.op_id.is_nil() {
            return Err("empty operation ID in server response".into());
        }
        let id = self
            .task
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing task UUID")?;
        let id = Uuid::parse_str(id)?;
        if id.is_nil() {
            return Err("empty task UUID in server response".into());
        }
        let revision = self
            .task
            .get("version")
            .and_then(Value::as_i64)
            .filter(|n| *n > 0)
            .ok_or("invalid task version")?;
        Ok((id, revision))
    }
}

fn check_cursor(v: &str) -> Result<()> {
    if v.is_empty() || v.len() > MAX_CURSOR || !v.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("invalid server cursor envelope".into());
    }
    Ok(())
}

#[derive(Serialize)]
pub struct SyncReport {
    pub acknowledged: usize,
    pub pulled: usize,
    pub conflicts: usize,
    pub rejected: usize,
    pub more_pages: bool,
}

enum Submission {
    Accepted(Commit),
    Conflict(Value),
    Rejected(Value),
}

#[derive(Debug)]
pub struct LegacySubtaskConflict;
impl std::fmt::Display for LegacySubtaskConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Старый обмен приостановлен: подзадача записана как обычная задача. Очередь сохранена.")
    }
}
impl Error for LegacySubtaskConflict {}

pub fn sync(replica: &mut Replica, api: &SyncApi) -> Result<SyncReport> {
    replica.check_embedded_legacy()?;
    let meta = api.meta()?;
    if meta.generation.is_nil() || !meta.protocol_versions.contains(&1) || meta.scope != "replica" {
        return Err("server API v1 and a replica token are required".into());
    }
    replica.pin_generation(meta.generation)?;
    let mut report = SyncReport {
        acknowledged: 0,
        pulled: 0,
        conflicts: 0,
        rejected: 0,
        more_pages: false,
    };
    pull(replica, api, meta.generation, &mut report)?;
    if report.more_pages {
        return Ok(report);
    }
    for _ in 0..MAX_PUSHES {
        let Some(queued) = replica.next_pending()? else {
            break;
        };
        match api.submit(&queued.wire)? {
            Submission::Accepted(commit) => {
                if commit.op_id != queued.op_id || commit.validate()?.0 != queued.task_id {
                    return Err("invalid or unrelated receipt; command retained".into());
                }
                replica.accepted(&commit)?;
                report.acknowledged += 1;
            }
            Submission::Conflict(problem) => {
                replica.fail(queued.op_id, "conflict", problem)?;
                report.conflicts += 1;
            }
            Submission::Rejected(problem) => {
                replica.fail(queued.op_id, "rejected", problem)?;
                report.rejected += 1;
            }
        }
    }
    pull(replica, api, meta.generation, &mut report)?;
    Ok(report)
}

fn pull(
    replica: &mut Replica,
    api: &SyncApi,
    generation: Uuid,
    out: &mut SyncReport,
) -> Result<()> {
    for _ in 0..MAX_PAGES {
        let old = replica.cursor()?;
        let page = api.changes(old.as_deref())?;
        check_cursor(&page.next_cursor)?;
        if page.items.len() > 50 || (page.items.is_empty() && page.has_more) {
            return Err("invalid journal page".into());
        }
        if let Some(last) = page.items.last() {
            if last.cursor != page.next_cursor || old.as_deref() == Some(&page.next_cursor) {
                return Err("journal page did not advance coherently".into());
            }
        } else if old.as_ref().is_some_and(|v| *v != page.next_cursor) {
            return Err("empty journal page attempted to advance the cursor".into());
        }
        replica.apply_page(generation, old.as_deref(), &page)?;
        out.pulled += page.items.len();
        out.more_pages = page.has_more;
        if !page.has_more {
            break;
        }
    }
    Ok(())
}

/// CLI helper. This is the single explicit plaintext HTTP fixture entry point.
pub fn sync_fixture(db: &Path, address: SocketAddr, token_file: &Path) -> Result<SyncReport> {
    let token = zeroize::Zeroizing::new(transport::read_token_file(token_file)?);
    let api = SyncApi::fixture_loopback(address, &token)?;
    sync(&mut Replica::open(db)?, &api)
}

/// CLI helper for verified HTTPS. Android clients should call SyncApi::https
/// with a Keystore-backed credential callback; do not use a plaintext file.
pub fn sync_https(
    db: &Path,
    origin: &str,
    token_file: &Path,
    ca_file: Option<&Path>,
) -> Result<SyncReport> {
    let api = verified_api(origin, token_file, ca_file)?;
    sync(&mut Replica::open(db)?, &api)
}

fn verified_api(origin: &str, token_file: &Path, ca_file: Option<&Path>) -> Result<SyncApi> {
    use std::io::Read;
    let mut pem = Vec::new();
    let trust = if let Some(path) = ca_file {
        if !path.is_file() {
            return Err("private CA file must be a regular file".into());
        }
        std::fs::File::open(path)?
            .take(transport::MAX_CA + 1)
            .read_to_end(&mut pem)?;
        HttpsTrust::CustomCaOnly(&pem)
    } else {
        HttpsTrust::WebPki
    };
    SyncApi::https(origin, trust, || transport::read_token_file(token_file))
}
