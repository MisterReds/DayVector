//! Protected snapshots and explicit peer exchange. Files are immutable.
//! Compare logical objects, never replace an SQLite file or copy credentials.
#[path = "vault_folder.rs"]
pub(crate) mod folder;
#[path = "vault_imports.rs"]
mod imports;
use super::*;
use crate::vault_crypto::{self, VAULT_LIMIT};
use rusqlite::OptionalExtension;
use zeroize::Zeroizing;

type Clock = BTreeMap<String, u64>;
type Hash = [u8; 32];
const BAD_VAULT: &str = "Не удалось проверить структуру защищённой копии.";
const STALE: &str = "Данные изменились после просмотра. Открой файл заново.";
const BUSY_SYNC: &str =
    "Обмен копиями недоступен для базы с серверной синхронизацией. Создать резервную копию можно.";
const MAX_PEERS: usize = 64;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extra {
    #[serde(deserialize_with = "bounded_vec::<_,_,VAULT_TASKS>")]
    trash: Vec<String>,
    #[serde(deserialize_with = "bounded_vec::<_,_,VAULT_TASKS>")]
    reminders: Vec<(String, u16)>,
    #[serde(default, deserialize_with = "bounded_vec::<_,_,10000>")]
    drafts: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "imports::History::empty")]
    imports: imports::History,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    data: Data,
    extra: Extra,
    version: u32,
    created: i64,
    sender: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stamp: Option<folder::Stamp>,
    clocks: BTreeMap<String, Clock>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Head {
    hash: Hash,
    clock: Clock,
}
type Heads = BTreeMap<String, Head>;
#[derive(Default, Debug, Clone)]
pub struct VaultReport {
    pub created: i64,
    pub can_restore: bool,
    pub tasks: usize,
    pub notes: usize,
    pub blocks: usize,
    pub reminders: usize,
    pub trash: usize,
    pub drafts: usize,
    pub imports: usize,
    pub mod_values: usize,
    pub added: usize,
    pub updated: usize,
    pub kept: usize,
    pub unchanged: usize,
    pub incoming_trash: usize,
    pub changes_visibility: bool,
    pub examples: Vec<String>,
    pub conflicts: Vec<Conflict>,
}
#[derive(Debug, Clone)]
pub struct Conflict {
    pub local: String,
    pub incoming: String,
}
pub struct VaultPreview {
    pack: Pack,
    report: VaultReport,
    base: Option<Heads>,
    device: String,
    changes: BTreeSet<String>,
    conflicts: Vec<String>,
}
impl VaultPreview {
    pub fn report(&self) -> &VaultReport {
        &self.report
    }
    pub fn merging(&self) -> bool {
        self.base.is_some()
    }
}
fn fingerprint<T: Serialize>(v: &T) -> StoreResult<Hash> {
    let data = Zeroizing::new(serde_json::to_vec(v)?);
    Ok(digest(&SHA256, &data)
        .as_ref()
        .try_into()
        .map_err(|_| BAD_VAULT)?)
}
fn merge_clock(into: &mut Clock, other: &Clock) -> StoreResult<()> {
    for (device, counter) in other {
        let n = into.entry(device.clone()).or_insert(0);
        *n = (*n).max(*counter);
    }
    if into.len() > MAX_PEERS {
        return Err("Слишком много устройств в истории обмена.".into());
    }
    Ok(())
}
fn advance(clock: &mut Clock, device: &str) -> StoreResult<()> {
    let v = clock.entry(device.to_owned()).or_default();
    *v = v.checked_add(1).ok_or(BAD_VAULT)?;
    if clock.len() > MAX_PEERS {
        return Err(BAD_VAULT.into());
    }
    Ok(())
}
fn dominates(a: &Clock, b: &Clock) -> bool {
    a != b
        && b.iter()
            .all(|(peer, n)| a.get(peer).is_some_and(|m| m >= n))
}
fn identity(db: &Connection) -> StoreResult<Option<String>> {
    Ok(db
        .query_row(
            "SELECT device FROM vault_identity WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}
fn read_local(db: &Connection, backup: bool) -> StoreResult<(Data, Extra)> {
    let data = read_data(db, VAULT_LIMIT)?;
    data.validate_with(VAULT_TASKS, VAULT_ROWS)?;
    let mut limit = VAULT_LIMIT;
    let extra = Extra {
        trash: rows(
            db,
            "SELECT task_id FROM local_trash ORDER BY task_id",
            &mut limit,
            |r| r.get(0),
        )?,
        reminders: rows(
            db,
            "SELECT task_id,minutes FROM task_reminders ORDER BY task_id",
            &mut limit,
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
        drafts: if backup {
            rows(
                db,
                "SELECT slot,payload FROM editor_drafts ORDER BY rowid",
                &mut limit,
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        } else {
            vec![]
        },
        imports: if backup {
            imports::History::read(db, &mut limit)?
        } else {
            imports::History::default()
        },
    };
    Ok((data, extra))
}
fn hashes(data: &Data, extra: &Extra) -> StoreResult<BTreeMap<String, Hash>> {
    let mut blocks: BTreeMap<&str, Vec<&Block>> = BTreeMap::new();
    for b in &data.blocks {
        blocks.entry(&b.task_id).or_default().push(b);
    }
    let mut checks: BTreeMap<&str, Vec<&Check>> = BTreeMap::new();
    for c in &data.checklist {
        checks.entry(&c.task_id).or_default().push(c);
    }
    let hidden = extra.trash.iter().collect::<BTreeSet<_>>();
    let alerts = extra
        .reminders
        .iter()
        .map(|(k, v)| (k, *v))
        .collect::<BTreeMap<_, _>>();
    if hidden.len() != extra.trash.len()
        || alerts.len() != extra.reminders.len()
        || alerts.values().any(|&m| m > 10080)
    {
        return Err(BAD_VAULT.into());
    }
    let mut result = BTreeMap::new();
    for c in &data.tasks {
        let payload = (
            c,
            blocks.get(c.id.as_str()),
            checks.get(c.id.as_str()),
            hidden.contains(&c.id),
            alerts.get(&c.id),
        );
        result.insert(c.id.clone(), fingerprint(&payload)?);
    }
    if hidden
        .iter()
        .chain(alerts.keys())
        .any(|id| !result.contains_key(*id))
    {
        return Err(BAD_VAULT.into());
    }
    for n in &data.knowledge {
        result.insert(format!("note:{}", n.id), fingerprint(n)?);
    }
    Ok(result)
}
fn local_heads(db: &Connection, data: &Data, extra: &Extra, device: &str) -> StoreResult<Heads> {
    let mut q = db.prepare("SELECT record,digest,clock FROM vault_versions")?;
    let mut old = BTreeMap::new();
    for item in q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Hash>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (id, hash, clock) = item?;
        old.insert(
            id,
            Head {
                hash,
                clock: serde_json::from_str(&clock)?,
            },
        );
    }
    let mut heads = Heads::new();
    for (id, hash) in hashes(data, extra)? {
        let previous = old.remove(&id);
        let changed = previous.as_ref().is_none_or(|p| p.hash != hash);
        let mut clock = previous.map(|p| p.clock).unwrap_or_default();
        if changed {
            advance(&mut clock, device)?
        }
        heads.insert(id, Head { hash, clock });
    }
    Ok(heads)
}
fn record(db: &Connection, device: &str, heads: &Heads) -> StoreResult<()> {
    db.execute("INSERT OR IGNORE INTO vault_identity VALUES(1,?)", [device])?;
    let mut stmt=db.prepare("INSERT INTO vault_versions VALUES(?,?,?) ON CONFLICT(record) DO UPDATE SET digest=excluded.digest, clock=excluded.clock WHERE digest!=excluded.digest OR clock!=excluded.clock")?;
    for (id, h) in heads {
        stmt.execute(params![id, h.hash, serde_json::to_string(&h.clock)?])?;
    }
    Ok(())
}
fn allow_merge(db: &Connection) -> StoreResult<()> {
    let ok:bool=db.query_row("SELECT generation IS NULL AND cursor IS NULL AND NOT EXISTS(SELECT 1 FROM local_sync WHERE enabled) AND NOT EXISTS(SELECT 1 FROM outbox) AND NOT EXISTS(SELECT 1 FROM sync_versions) FROM replica WHERE singleton=1",[],|r|r.get(0))?;
    if !ok {
        return Err(BUSY_SYNC.into());
    }
    Ok(())
}
// Mirror hidden_tasks for a snapshot or the projection of a merge. Walk
// iteratively, including when a descendant also has its own trash marker.
fn hidden<'a>(
    tasks: impl Iterator<Item = &'a Card>,
    direct: impl Iterator<Item = &'a String>,
) -> BTreeSet<&'a str> {
    let mut children = BTreeMap::<&str, Vec<&str>>::new();
    for t in tasks {
        if let Some(parent) = t.parent_id.as_deref() {
            children.entry(parent).or_default().push(&t.id);
        }
    }
    let mut stack = direct.map(String::as_str).collect::<Vec<_>>();
    let mut result = BTreeSet::new();
    while let Some(id) = stack.pop() {
        if result.insert(id) {
            if let Some(ids) = children.get(id) {
                stack.extend_from_slice(ids);
            }
        }
    }
    result
}
fn captions(data: &Data, trash: &BTreeSet<&str>) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for c in &data.tasks {
        let state = if trash.contains(c.id.as_str()) {
            "В корзине"
        } else if c.done {
            "Выполнено"
        } else {
            "Открыто"
        };
        result.insert(
            c.id.clone(),
            format!(
                "{state} · {}",
                c.title.chars().take(100).collect::<String>()
            ),
        );
    }
    for n in &data.knowledge {
        let kind = if n.archived { "Архив" } else { "База" };
        result.insert(
            format!("note:{}", n.id),
            format!("{kind} · {}", n.content.title),
        );
    }
    result
}
// Render conflicts by actual differing fields. Two tasks can have the same
// caption even when the note, hierarchy, checklist or time has changed.
type Fields = BTreeMap<&'static str, String>;
fn describe(data: &Data, extra: &Extra, ids: &[String]) -> BTreeMap<String, Fields> {
    use std::fmt::Write;
    let mut out = ids
        .iter()
        .cloned()
        .map(|id| (id, Fields::new()))
        .collect::<BTreeMap<_, _>>();
    let date = |s: i64| {
        chrono::DateTime::from_timestamp(s, 0)
            .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default()
    };
    let parents = data
        .tasks
        .iter()
        .map(|t| (&t.id, &t.title))
        .collect::<BTreeMap<_, _>>();
    for t in &data.tasks {
        let Some(f) = out.get_mut(&t.id) else {
            continue;
        };
        f.insert("Название", t.title.clone());
        f.insert("Заметка", t.body_md.clone());
        f.insert("Проект", t.project.clone());
        f.insert("Теги", t.tags.clone());
        if let Some(d) = t.deadline_utc {
            f.insert("Срок", date(d));
        }
        if let Some(p) = &t.parent_id {
            if let Some(title) = parents.get(p) {
                f.insert(
                    "Родитель",
                    format!("{title} · {}", p.chars().take(8).collect::<String>()),
                );
            }
        }
        if t.done {
            f.insert("Выполнено", "да".into());
        }
    }
    for b in &data.blocks {
        if let Some(f) = out.get_mut(&b.task_id) {
            let _ = writeln!(
                f.entry("Время").or_default(),
                "{} — {}",
                date(b.start_utc),
                date(b.end_utc)
            );
        }
    }
    for c in &data.checklist {
        if let Some(f) = out.get_mut(&c.task_id) {
            let _ = writeln!(
                f.entry("Чек-лист").or_default(),
                "{} {}",
                if c.done { "✓" } else { "○" },
                c.title
            );
        }
    }
    for (id, m) in &extra.reminders {
        if let Some(f) = out.get_mut(id) {
            f.insert(
                "Напомнить",
                if *m == 0 {
                    "в начале".into()
                } else {
                    format!("за {m} мин")
                },
            );
        }
    }
    for id in &extra.trash {
        if let Some(f) = out.get_mut(id) {
            f.insert("В корзине", "да".into());
        }
    }
    for n in &data.knowledge {
        if let Some(f) = out.get_mut(&format!("note:{}", n.id)) {
            f.insert("Название", n.content.title.clone());
            f.insert("Текст", n.content.body.clone());
            f.insert("Тип", n.content.kind.clone());
            if n.archived {
                f.insert("В архиве", "да".into());
            }
        }
    }
    out
}
fn difference(a: &str, b: &str) -> String {
    if a.is_empty() {
        return "—".into();
    }
    let same = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let start = if same > 160 { same - 52 } else { 0 };
    let mut chars = a.chars().skip(start);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars.by_ref().take(225));
    if chars.next().is_some() {
        out.push('…');
    }
    out
}
fn compare(a: &Fields, b: &Fields, caption: &str) -> String {
    // For a rename show the title once. Use the full strings for the diff
    // even if their truncated captions would be identical.
    let renamed = a.get("Название") != b.get("Название");
    let mut out = if renamed {
        caption
            .split_once(" · ")
            .map_or(caption, |(state, _)| state)
    } else {
        caption
    }
    .to_owned();
    for key in a.keys().chain(b.keys()).copied().collect::<BTreeSet<_>>() {
        let one = a.get(key).map(String::as_str).unwrap_or("");
        let two = b.get(key).map(String::as_str).unwrap_or("");
        if one != two {
            out.push_str(&format!("\n{key} · {}", difference(one, two)));
        }
    }
    if out == caption {
        out.push_str("\nРазличаются внутренние идентификаторы или порядок строк.");
    }
    out
}
impl Pack {
    fn decode(bytes: Vec<u8>, password: &str) -> StoreResult<Self> {
        let mut data = Zeroizing::new(bytes);
        let n = vault_crypto::open(&mut data, password)?;
        serde_json::from_slice(&data[..n]).map_err(|_| BAD_VAULT.into())
    }
    fn verify(&self) -> StoreResult<BTreeMap<String, Hash>> {
        if self.version != (if self.extra.imports.empty() { 1 } else { 2 })
            || (self.version == 2 && self.stamp.is_some())
            || !uuid(&self.sender)
            || !instant(self.created)
            || self.stamp.as_ref().is_some_and(|s| !s.valid(&self.sender))
        {
            return Err(BAD_VAULT.into());
        }
        self.data.validate_with(VAULT_TASKS, VAULT_ROWS)?;
        self.extra.imports.validate(&self.data)?;
        let h = hashes(&self.data, &self.extra)?;
        if self.clocks.len() != h.len() {
            return Err(BAD_VAULT.into());
        }
        for (id, c) in &self.clocks {
            if !h.contains_key(id)
                || c.is_empty()
                || c.len() > MAX_PEERS
                || c.iter()
                    .any(|(peer, n)| !uuid(peer) || *n == 0 || *n == u64::MAX)
            {
                return Err(BAD_VAULT.into());
            }
        }
        if self.extra.drafts.len() > 10000 {
            return Err(TOO_LARGE.into());
        }
        let mut slots = BTreeSet::new();
        for (slot, s) in &self.extra.drafts {
            if !slots.insert(slot)
                || slot.len() > 100
                || slot.is_empty()
                || slot.chars().any(char::is_control)
                || s.len() > 2 * 1024 * 1024
                || serde_json::from_str::<IgnoredAny>(s).is_err()
            {
                return Err(BAD_VAULT.into());
            }
        }
        Ok(h)
    }
}
impl Store {
    /// Create an immutable version. A failed upload can be retried without
    /// acknowledging changes on any other installation.
    pub fn export_vault(&mut self, password: &str, now: i64, backup: bool) -> StoreResult<Vec<u8>> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !backup {
            allow_merge(&tx)?
        }
        let device = identity(&tx)?.unwrap_or_else(|| Uuid::new_v4().to_string());
        let (mut data, extra) = read_local(&tx, backup)?;
        if !backup {
            data.values.clear();
            data.manifests.clear();
        }
        let heads = local_heads(&tx, &data, &extra, &device)?;
        record(&tx, &device, &heads)?;
        tx.commit()?;
        let pack = Pack {
            data,
            version: if extra.imports.empty() { 1 } else { 2 },
            extra,
            created: now,
            sender: device,
            stamp: None,
            clocks: heads.into_iter().map(|(id, h)| (id, h.clock)).collect(),
        };
        pack.verify()?;
        let payload = Zeroizing::new(serde_json::to_vec(&pack)?);
        Ok(vault_crypto::seal(payload, password)?)
    }
    /// Opening and comparing a document never changes the local store.
    pub fn preview_vault(
        &self,
        bytes: Vec<u8>,
        password: &str,
        merge: bool,
    ) -> StoreResult<VaultPreview> {
        self.preview_pack(Pack::decode(bytes, password)?, merge, None)
    }
    fn preview_pack(
        &self,
        pack: Pack,
        merge: bool,
        folder_device: Option<&str>,
    ) -> StoreResult<VaultPreview> {
        let incoming = pack.verify()?;
        let tx = self.0.unchecked_transaction()?;
        let device = identity(&tx)?
            .or_else(|| folder_device.map(str::to_owned))
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if folder_device.is_some_and(|v| v != device) {
            return Err(STALE.into());
        }
        let remote_hidden = hidden(pack.data.tasks.iter(), pack.extra.trash.iter());
        let mut report = VaultReport {
            created: pack.created,
            can_restore: !merge
                && is_fresh(&tx)?
                && !tx.query_row("SELECT EXISTS(SELECT 1 FROM editor_drafts)", [], |r| {
                    r.get::<_, bool>(0)
                })?,
            tasks: pack.data.tasks.len(),
            notes: pack.data.knowledge.len(),
            blocks: pack.data.blocks.len(),
            reminders: pack.extra.reminders.len(),
            trash: remote_hidden.len(),
            imports: if merge { 0 } else { pack.extra.imports.count() },
            drafts: pack.extra.drafts.len(),
            mod_values: pack.data.values.len(),
            ..Default::default()
        };
        let mut changes = BTreeSet::new();
        let mut conflicts = Vec::new();
        let remote = captions(&pack.data, &remote_hidden);
        let base = if merge {
            allow_merge(&tx)?;
            let (local, extra) = read_local(&tx, false)?;
            let local_hidden = hidden(local.tasks.iter(), extra.trash.iter());
            let captions = captions(&local, &local_hidden);
            let heads = local_heads(&tx, &local, &extra, &device)?;
            for (id, h) in &incoming {
                let clock = &pack.clocks[id];
                match heads.get(id) {
                    None => report.added += 1,
                    Some(old) if old.hash == *h => {
                        report.unchanged += 1;
                        continue;
                    }
                    Some(old) if dominates(&old.clock, clock) => {
                        report.kept += 1;
                        continue;
                    }
                    Some(old) if dominates(clock, &old.clock) => report.updated += 1,
                    Some(_) => {
                        conflicts.push(id.clone());
                        continue;
                    }
                }
                if report.examples.len() < 4 {
                    report.examples.push(remote[id].clone());
                }
                changes.insert(id.clone());
            }
            if !conflicts.is_empty() {
                let mine = describe(&local, &extra, &conflicts);
                let other = describe(&pack.data, &pack.extra, &conflicts);
                for id in &conflicts {
                    report.conflicts.push(Conflict {
                        local: compare(&mine[id], &other[id], &captions[id]),
                        incoming: compare(&other[id], &mine[id], &remote[id]),
                    });
                }
            }
            // A local-only child can be hidden by an incoming parent, or
            // an incoming child can land under a parent already in the trash.
            // Conflicts are always manual and not included in this estimate.
            let projected = hidden(
                local
                    .tasks
                    .iter()
                    .filter(|t| !changes.contains(&t.id))
                    .chain(pack.data.tasks.iter().filter(|t| changes.contains(&t.id))),
                extra
                    .trash
                    .iter()
                    .filter(|id| !changes.contains(*id))
                    .chain(pack.extra.trash.iter().filter(|id| changes.contains(*id))),
            );
            report.incoming_trash = projected.difference(&local_hidden).count();
            // A change that hides or restores a record always needs a manual review.
            report.changes_visibility = projected != local_hidden
                || pack.extra.trash.iter().any(|id| changes.contains(id))
                || extra.trash.iter().any(|id| changes.contains(id))
                || local
                    .knowledge
                    .iter()
                    .chain(&pack.data.knowledge)
                    .any(|note| note.archived && changes.contains(&format!("note:{}", note.id)));
            Some(heads)
        } else {
            report.examples.extend(remote.values().take(4).cloned());
            None
        };
        tx.commit()?;
        Ok(VaultPreview {
            pack,
            report,
            base,
            device,
            changes,
            conflicts,
        })
    }
}

impl Store {
    /// Apply only the bytes that were previewed. Each concurrent edit requires
    /// an explicit choice (true takes the incoming version, false keeps local).
    pub fn apply_vault(&mut self, preview: &VaultPreview, take: &[bool]) -> StoreResult<()> {
        self.apply_review(preview, take, None)?;
        Ok(())
    }
    fn apply_review(
        &mut self,
        preview: &VaultPreview,
        take: &[bool],
        publish: Option<folder::Publish<'_>>,
    ) -> StoreResult<Option<Vec<u8>>> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pack = &preview.pack;
        let device = &preview.device;
        if take.len() != preview.conflicts.len() {
            return Err("Выбери версию для каждого конфликта.".into());
        }
        if identity(&tx)?.is_some_and(|id| id != *device) {
            return Err(STALE.into());
        }
        let heads = if let Some(base) = &preview.base {
            allow_merge(&tx)?;
            let (current, extra) = read_local(&tx, false)?;
            let mut live = local_heads(&tx, &current, &extra, device)?;
            if live != *base {
                return Err(STALE.into());
            }
            drop(current);
            let mut changed = preview.changes.clone();
            for (key, &choose) in preview.conflicts.iter().zip(take) {
                if choose {
                    changed.insert(key.clone());
                }
            }
            let hashes = hashes(&pack.data, &pack.extra)?;
            for (key, hash) in hashes {
                let entry = live.entry(key.clone()).or_insert_with(|| Head {
                    hash,
                    clock: Clock::new(),
                });
                if changed.contains(&key) {
                    entry.hash = hash
                }
                merge_clock(&mut entry.clock, &pack.clocks[&key])?;
            }
            for key in &preview.conflicts {
                advance(&mut live.get_mut(key).ok_or(BAD_VAULT)?.clock, device)?;
            }
            write_changes(&tx, pack, &changed)?;
            live
        } else {
            let drafts: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM editor_drafts)", [], |r| {
                    r.get(0)
                })?;
            if drafts {
                return Err(
                    "Сначала сохрани текущие черновики или используй обмен изменениями.".into(),
                );
            }
            restore_data(&tx, &pack.data)?;
            for id in &pack.extra.trash {
                tx.execute("INSERT INTO local_trash VALUES(?)", [id])?;
            }
            for (id, minutes) in &pack.extra.reminders {
                tx.execute(
                    "INSERT INTO task_reminders VALUES(?,?)",
                    params![id, minutes],
                )?;
            }
            for (slot, payload) in &pack.extra.drafts {
                tx.execute(
                    "INSERT INTO editor_drafts VALUES(?,?)",
                    params![slot, payload],
                )?;
            }
            pack.extra.imports.restore(&tx)?;
            hashes(&pack.data, &pack.extra)?
                .into_iter()
                .map(|(id, hash)| {
                    let clock = pack.clocks[&id].clone();
                    (id, Head { hash, clock })
                })
                .collect::<Heads>()
        };
        // A merge can create a cycle even if both individual trees were valid.
        // Validate the full projection before committing and check that every
        // chosen object was actually reproduced (including FK relationships).
        let (written, extra) = read_local(&tx, false)?;
        let actual = hashes(&written, &extra)?;
        if actual.len() != heads.len()
            || actual
                .iter()
                .any(|(id, h)| heads.get(id).is_none_or(|v| v.hash != *h))
        {
            return Err(
                "Данные после переноса не совпали с просмотром. Изменения отменены.".into(),
            );
        }
        record(&tx, device, &heads)?;
        let bytes = match publish {
            Some(p) => p.encode(heads, written, extra)?,
            None => None,
        };
        tx.commit()?;
        Ok(bytes)
    }
}

fn write_changes(tx: &Connection, pack: &Pack, changed: &BTreeSet<String>) -> StoreResult<()> {
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    let blocked = tx
        .prepare("SELECT slot FROM editor_drafts")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for key in &blocked {
        let edited = if let Some(id) = key.strip_prefix("knowledge:") {
            changed.contains(&format!("note:{id}"))
        } else {
            key.strip_prefix("edit:")
                .or_else(|| key.strip_prefix("child:"))
                .is_some_and(|id| changed.contains(id))
        };
        if edited {
            return Err("У изменённой записи есть черновик. Сохрани его перед обменом.".into());
        }
    }
    for note in &pack.data.knowledge {
        if !changed.contains(&format!("note:{}", note.id)) {
            continue;
        }
        tx.execute("INSERT INTO knowledge(id,revision,kind,title,body,allowed,archived) VALUES(?,1,?,?,?,0,?)
            ON CONFLICT(id) DO UPDATE SET revision=knowledge.revision+1,kind=excluded.kind,title=excluded.title,body=excluded.body,allowed=0,archived=excluded.archived",
            params![note.id,note.content.kind,note.content.title,note.content.body,note.archived])?;
    }
    for t in &pack.data.tasks {
        if !changed.contains(&t.id) {
            continue;
        }
        tx.execute("INSERT INTO tasks(id,parent_id,title,body_md,done,deadline_utc) VALUES(?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET parent_id=excluded.parent_id,title=excluded.title,body_md=excluded.body_md,done=excluded.done,deadline_utc=excluded.deadline_utc",
            params![t.id,t.parent_id,t.title,t.body_md,t.done,t.deadline_utc])?;
        crate::Labels::parse(&t.project, &t.tags)?.write(tx, &t.id)?;
        for sql in [
            "DELETE FROM time_blocks WHERE task_id=?",
            "DELETE FROM checklist_items WHERE task_id=?",
            "DELETE FROM local_trash WHERE task_id=?",
            "DELETE FROM task_reminders WHERE task_id=?",
        ] {
            tx.prepare_cached(sql)?.execute([&t.id])?;
        }
    }
    for b in &pack.data.blocks {
        if changed.contains(&b.task_id) {
            tx.prepare_cached(
                "INSERT INTO time_blocks(id,task_id,start_utc,end_utc) VALUES(?,?,?,?)",
            )?
            .execute(params![b.id, b.task_id, b.start_utc, b.end_utc])?;
        }
    }
    for c in &pack.data.checklist {
        if changed.contains(&c.task_id) {
            tx.prepare_cached(
                "INSERT INTO checklist_items(id,task_id,title,done,position) VALUES(?,?,?,?,?)",
            )?
            .execute(params![c.id, c.task_id, c.title, c.done, c.position])?;
        }
    }
    for id in &pack.extra.trash {
        if changed.contains(id) {
            tx.prepare_cached("INSERT INTO local_trash VALUES(?)")?
                .execute([id])?;
        }
    }
    for (id, minutes) in &pack.extra.reminders {
        if changed.contains(id) {
            tx.prepare_cached("INSERT INTO task_reminders VALUES(?,?)")?
                .execute(params![id, minutes])?;
        }
    }
    Ok(())
}
