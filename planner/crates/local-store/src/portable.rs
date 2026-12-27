//! Portable local snapshots: no database image, permissions, network state or drafts.
#[path="vault.rs"]
pub(crate) mod vault;
use crate::{Store, StoreResult};
use planner_domain::{TimeSpan, Title};
use planner_mod_contract::{Manifest, HOST_API};
use ring::digest::{digest, SHA256};
use rusqlite::{params, Connection, OpenFlags, Row, TransactionBehavior};
use serde::{
    de::{IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
};
use uuid::Uuid;

pub const PORTABLE_LIMIT: usize = 8 * 1024 * 1024;
const MAX_TASKS: usize = 10_000;
const VAULT_TASKS:usize=50_000;
const MAX_ROWS: usize = 50_000;
const VAULT_ROWS:usize=200_000;
const MAX_MODS: usize = 32;
const TOO_LARGE: &str = "Превышен лимит переносимого файла.";
const BAD: &str = "Некорректный архив DayVector.";
const VERSION: &str = "dayvector.local.v1";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    format: String,
    sha256: String,
    data: T,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Data {
    #[serde(deserialize_with = "bounded_vec::<_, _, VAULT_TASKS>")]
    tasks: Vec<Card>,
    #[serde(deserialize_with = "bounded_vec::<_, _, VAULT_ROWS>")]
    blocks: Vec<Block>,
    #[serde(deserialize_with = "bounded_vec::<_, _, VAULT_ROWS>")]
    checklist: Vec<Check>,
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_MODS>")]
    manifests: Vec<String>,
    #[serde(deserialize_with = "bounded_vec::<_, _, VAULT_ROWS>")]
    values: Vec<Field>,
    #[serde(default, skip_serializing_if="Vec::is_empty",deserialize_with="bounded_vec::<_, _, VAULT_TASKS>")]
    knowledge: Vec<Note>,
}

#[derive(Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Note {
    id: String,
    content: crate::EntryText,
    archived: bool,
}

// Bound allocations while parsing, not only after the 8 MiB input is decoded.
fn bounded_vec<'de, D, T, const CAP: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Bounded<T, const CAP: usize>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>, const CAP: usize> Visitor<'de> for Bounded<T, CAP> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "an array of at most {CAP} entries")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut all = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(CAP));
            while all.len() < CAP {
                match seq.next_element()? {
                    Some(row) => all.push(row),
                    None => return Ok(all),
                }
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::invalid_length(CAP + 1, &self));
            }
            Ok(all)
        }
    }

    deserializer.deserialize_seq(Bounded::<T, CAP>(PhantomData))
}

// An omitted nullable field is malformed, not an implicit data deletion.
fn present_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Card {
    id: String,
    #[serde(deserialize_with = "present_nullable")]
    parent_id: Option<String>,
    title: String,
    body_md: String,
    done: bool,
    #[serde(deserialize_with = "present_nullable")]
    deadline_utc: Option<i64>,
    #[serde(default,skip_serializing_if="String::is_empty")]
    project: String,
    #[serde(default,skip_serializing_if="String::is_empty")]
    tags: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Block {
    id: String,
    task_id: String,
    start_utc: i64,
    end_utc: i64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Check {
    id: String,
    task_id: String,
    title: String,
    done: bool,
    position: i64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Field {
    task_id: String,
    mod_id: String,
    field_key: String,
    value_json: String,
}

/// Immutable approved bytes in memory: do not reopen a possibly replaced source file.
pub struct PortableImport {
    data: Data,
    skipped: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PortableCounts {
    pub tasks: usize,
    pub knowledge: usize,
    pub children: usize,
    pub deadlines: usize,
    pub blocks: usize,
    pub checklist: usize,
    pub mod_values: usize,
    pub skipped_blank_lines: usize,
}

fn checksum(data: &Data) -> StoreResult<String> {
    let raw = serde_json::to_vec(data)?;
    if raw.len() > PORTABLE_LIMIT {
        return Err(TOO_LARGE.into());
    }
    Ok(digest(&SHA256, &raw)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn manifest(raw: &str) -> StoreResult<Manifest> {
    Manifest::read(raw.as_bytes(), &HOST_API).map_err(|_| BAD.into())
}

fn uuid(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && id == v.to_string())
}

fn title(s: &str) -> bool {
    s.len() <= 4096 && Title::parse(s).is_ok_and(|t| t.as_str() == s)
}

fn instant(t: i64) -> bool {
    // 0001-01-01 through 9999-12-31 UTC, not milliseconds or overflow.
    (-62_135_596_800..=253_402_300_799).contains(&t)
}

impl Data {
    fn validate(&self) -> StoreResult<()> {self.validate_with(MAX_TASKS,MAX_ROWS)}
    fn validate_with(&self,task_limit:usize,row_limit:usize)->StoreResult<()>{
        if self.tasks.len() > task_limit
            || self.manifests.len() > MAX_MODS
            || self.tasks.len() + self.blocks.len() + self.checklist.len() + self.values.len()
                > row_limit
        {
            return Err(TOO_LARGE.into());
        }
        if self.knowledge.len()>MAX_TASKS {return Err(TOO_LARGE.into());}
        let mut note_ids=BTreeSet::new();
        for n in &self.knowledge {
            if !uuid(&n.id) || !note_ids.insert(&n.id) || n.content.validate().is_err(){return Err(BAD.into());}
        }
        let mut parents = BTreeMap::new();
        for t in &self.tasks {
            super::Labels::parse(&t.project,&t.tags)?;
            if !uuid(&t.id)
                || !title(&t.title)
                || t.body_md.contains('\0')
                || t.deadline_utc.is_some_and(|d| !instant(d))
                || parents
                    .insert(t.id.as_str(), t.parent_id.as_deref())
                    .is_some()
            {
                return Err(BAD.into());
            }
        }
        // No recursion or quadratic parent walks on untrusted deep trees.
        let mut complete = BTreeSet::new();
        for id in parents.keys() {
            let mut path = BTreeSet::new();
            let mut current = Some(*id);
            while let Some(node) = current {
                if complete.contains(node) {
                    break;
                }
                if !path.insert(node) {
                    return Err("Цикл в дереве задач.".into());
                }
                current = *parents.get(node).ok_or(BAD)?;
            }
            complete.extend(path);
        }
        let mut block_ids = BTreeSet::new();
        for b in &self.blocks {
            if !uuid(&b.id)
                || !block_ids.insert(&b.id)
                || !parents.contains_key(b.task_id.as_str())
                || !instant(b.start_utc)
                || !instant(b.end_utc)
            {
                return Err(BAD.into());
            }
            TimeSpan::new(b.start_utc, b.end_utc)?;
        }
        let mut ids = BTreeSet::new();
        let mut slots = BTreeSet::new();
        for c in &self.checklist {
            if !uuid(&c.id)
                || !title(&c.title)
                || c.position < 0
                || !ids.insert(&c.id)
                || !slots.insert((&c.task_id, c.position))
                || !parents.contains_key(c.task_id.as_str())
            {
                return Err(BAD.into());
            }
        }
        let mut mods = BTreeMap::new();
        for raw in &self.manifests {
            let m = manifest(raw)?;
            if mods.insert(m.id().to_owned(), m).is_some() {
                return Err(BAD.into());
            }
        }
        let mut fields = BTreeSet::new();
        let mut used_mods = BTreeSet::new();
        for v in &self.values {
            let m = mods.get(&v.mod_id).ok_or(BAD)?;
            if !parents.contains_key(v.task_id.as_str())
                || !fields.insert((&v.task_id, &v.mod_id, &v.field_key))
                || v.value_json.len() > 8192
                || !m.accepts_field(&v.field_key, &serde_json::from_str(&v.value_json)?)
            {
                return Err(BAD.into());
            }
            used_mods.insert(v.mod_id.as_str());
        }
        if mods.len() != used_mods.len() {
            return Err(BAD.into());
        }
        Ok(())
    }
}

impl PortableImport {
    pub fn preview(raw: &[u8]) -> StoreResult<Self> {
        if raw.len() > PORTABLE_LIMIT {
            return Err(TOO_LARGE.into());
        }
        let a: Envelope<Data> = serde_json::from_slice(raw).map_err(|_| BAD)?;
        if a.format != VERSION || checksum(&a.data)? != a.sha256 {
            return Err(BAD.into());
        }
        a.data.validate()?;
        Ok(Self {
            data: a.data,
            skipped: 0,
        })
    }

    /// Explicit text mode only. Never interpret damaged JSON as a to-do list.
    pub fn preview_lines(raw: &[u8]) -> StoreResult<Self> {
        if raw.len() > PORTABLE_LIMIT {
            return Err(TOO_LARGE.into());
        }
        let text = std::str::from_utf8(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw))?;
        let mut data = Data::default();
        let mut skipped = 0;
        for line in text.lines() {
            let s = line.trim();
            if s.is_empty() {
                skipped += 1;
                continue;
            }
            if data.tasks.len() >= MAX_TASKS {
                return Err(TOO_LARGE.into());
            }
            if !title(s) {
                return Err(BAD.into());
            }
            data.tasks.push(Card {
                project:String::new(),tags:String::new(),
                id: Uuid::new_v4().to_string(),
                parent_id: None,
                title: s.into(),
                body_md: String::new(),
                done: false,
                deadline_utc: None,
            });
        }
        if data.tasks.is_empty() {
            return Err("Список пуст.".into());
        }
        // Ensure the imported list can itself be exported.
        encode(&data)?;
        Ok(Self { data, skipped })
    }

    pub fn counts(&self) -> PortableCounts {
        let d = &self.data;
        PortableCounts {
            tasks: d.tasks.len(),
            knowledge: d.knowledge.len(),
            children: d.tasks.iter().filter(|c| c.parent_id.is_some()).count(),
            deadlines: d.tasks.iter().filter(|c| c.deadline_utc.is_some()).count(),
            blocks: d.blocks.len(),
            checklist: d.checklist.len(),
            mod_values: d.values.len(),
            skipped_blank_lines: self.skipped,
        }
    }

    pub fn titles(&self) -> impl Iterator<Item = &str> {
        self.data.tasks.iter().map(|t| t.title.as_str())
    }
}

fn encode(data: &Data) -> StoreResult<Vec<u8>> {
    data.validate()?;
    // Serialize the same strongly typed payload used for checksum verification.
    let result = serde_json::to_vec(&Envelope {
        format: VERSION.to_owned(),
        sha256: checksum(data)?,
        data,
    })?;
    if result.len() > PORTABLE_LIMIT {
        return Err(TOO_LARGE.into());
    }
    Ok(result)
}

fn rows<T: Serialize>(
    db: &Connection,
    sql: &str,
    budget: &mut usize,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> StoreResult<Vec<T>> {
    let mut q = db.prepare(sql)?;
    let mut items = Vec::new();
    for row in q.query_map([], read)? {
        let row = row?;
        *budget = budget
            .checked_sub(serde_json::to_vec(&row)?.len())
            .ok_or(TOO_LARGE)?;
        if items.len() >= VAULT_ROWS {
            return Err(TOO_LARGE.into());
        }
        items.push(row);
    }
    Ok(items)
}

impl Store {
    /// Transactional snapshot of the visible local projection, not a sync journal.
    pub fn export_portable(&self) -> StoreResult<Vec<u8>> {
        let tx = self.0.unchecked_transaction()?;
        let data=read_data(&tx,PORTABLE_LIMIT)?;
        tx.commit()?;
        encode(&data)
    }
}
fn read_data(tx:&Connection,mut remaining:usize)->StoreResult<Data>{
        let data=Data{
            knowledge: rows(&tx,"SELECT id,kind,title,body,archived FROM knowledge ORDER BY rowid",&mut remaining,|r|Ok(Note{
                id:r.get(0)?,content:crate::EntryText{kind:r.get(1)?,title:r.get(2)?,body:r.get(3)?},archived:r.get(4)?
            }))?,
            tasks: rows(&tx,"SELECT id,parent_id,title,body_md,done,deadline_utc,coalesce(project,''),coalesce(tags,'') FROM tasks t LEFT JOIN task_labels l ON l.task_id=t.id ORDER BY t.rowid",&mut remaining,|r|Ok(Card{id:r.get(0)?,parent_id:r.get(1)?,title:r.get(2)?,body_md:r.get(3)?,done:r.get(4)?,deadline_utc:r.get(5)?,project:r.get(6)?,tags:r.get(7)?}))?,
            blocks: rows(&tx,"SELECT id,task_id,start_utc,end_utc FROM time_blocks ORDER BY rowid",&mut remaining,|r|Ok(Block{id:r.get(0)?,task_id:r.get(1)?,start_utc:r.get(2)?,end_utc:r.get(3)?}))?,
            checklist: rows(&tx,"SELECT id,task_id,title,done,position FROM checklist_items ORDER BY task_id,position",&mut remaining,|r|Ok(Check{id:r.get(0)?,task_id:r.get(1)?,title:r.get(2)?,done:r.get(3)?,position:r.get(4)?}))?,
            manifests: rows(&tx,"SELECT CAST(manifest AS TEXT) FROM local_mods WHERE id IN (SELECT mod_id FROM local_mod_values) ORDER BY id",&mut remaining,|r|r.get(0))?,
            values: rows(&tx,"SELECT task_id,mod_id,field_key,value_json FROM local_mod_values ORDER BY task_id,mod_id,field_key",&mut remaining,|r|Ok(Field{task_id:r.get(0)?,mod_id:r.get(1)?,field_key:r.get(2)?,value_json:r.get(3)?}))?,
        };
        Ok(data)
}
impl Store {
    /// Read an already migrated store without opening it for writes or creating files.
    /// For trusted app-private paths only, never paths supplied by another app.
    pub fn export_existing_portable(path: &std::path::Path) -> StoreResult<Vec<u8>> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        Store(db).export_portable()
    }

    /// UI availability only. Restore checks the condition again inside its transaction.
    pub fn can_restore_portable(&self)->StoreResult<bool>{ is_fresh(&self.0) }

    /// Restoring is explicit and offline-only. Never merge over a live replica.
    pub fn import_portable(&mut self, preview: &PortableImport) -> StoreResult<PortableCounts> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        restore_data(&tx,&preview.data)?;
        tx.commit()?;
        Ok(preview.counts())
    }
}
fn is_fresh(tx:&Connection)->StoreResult<bool> {
        let fresh: bool = tx.query_row(
            "SELECT generation IS NULL AND cursor IS NULL
            AND NOT EXISTS(SELECT 1 FROM tasks)
            AND NOT EXISTS(SELECT 1 FROM knowledge)
            AND NOT EXISTS(SELECT 1 FROM local_mods)
            AND NOT EXISTS(SELECT 1 FROM local_sync WHERE enabled)
            AND NOT EXISTS(SELECT 1 FROM observed)
            AND NOT EXISTS(SELECT 1 FROM cards)
            AND NOT EXISTS(SELECT 1 FROM outbox)
            AND NOT EXISTS(SELECT 1 FROM sync_versions)
            AND NOT EXISTS(SELECT 1 FROM subtask_plan_checkpoint)
            AND NOT EXISTS(SELECT 1 FROM subtask_receive)
            AND NOT EXISTS(SELECT 1 FROM subtask_plan_receive)
            AND NOT EXISTS(SELECT 1 FROM subtask_update_receive)
            AND NOT EXISTS(SELECT 1 FROM subtask_decisions)
            AND NOT EXISTS(SELECT 1 FROM sync_recovery WHERE reason IS NOT NULL)
           FROM replica WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        Ok(fresh)
}
fn restore_data(tx:&Connection,data:&Data)->StoreResult<()> {
        if !is_fresh(tx)? {
            return Err("Импорт доступен только в пустую локальную базу без синхронизации.".into());
        }
        // Preserve SQLite presentation order even if a child precedes its parent.
        tx.pragma_update(None, "defer_foreign_keys", true)?;
        for n in &data.knowledge {
            tx.execute("INSERT INTO knowledge(id,revision,kind,title,body,allowed,archived) VALUES(?,1,?,?,?,0,?)",
                params![n.id,n.content.kind,n.content.title,n.content.body,n.archived])?;
        }
        for t in &data.tasks {
            tx.execute("INSERT INTO tasks(id,parent_id,title,body_md,done,deadline_utc) VALUES(?,?,?,?,?,?)",
                params![t.id,t.parent_id,t.title,t.body_md,t.done,t.deadline_utc])?;
            super::Labels::parse(&t.project,&t.tags)?.write(&tx,&t.id)?;
        }
        // A restored remote child is not proof of a locally-created child.
        // Never synthesize sync outbox entries, scopes, receipts or grants.
        for b in &data.blocks {
            tx.execute(
                "INSERT INTO time_blocks(id,task_id,start_utc,end_utc) VALUES(?,?,?,?)",
                params![b.id, b.task_id, b.start_utc, b.end_utc],
            )?;
        }
        for c in &data.checklist {
            tx.execute(
                "INSERT INTO checklist_items(id,task_id,title,done,position) VALUES(?,?,?,?,?)",
                params![c.id, c.task_id, c.title, c.done, c.position],
            )?;
        }
        for raw in &data.manifests {
            let m = manifest(raw)?;
            tx.execute(
                "INSERT INTO local_mods(id,version,manifest,enabled) VALUES(?,?,?,0)",
                params![m.id(), m.version(), raw.as_bytes()],
            )?;
        }
        for v in &data.values {
            tx.execute(
                "INSERT INTO local_mod_values(task_id,mod_id,field_key,value_json) VALUES(?,?,?,?)",
                params![v.task_id, v.mod_id, v.field_key, v.value_json],
            )?;
        }
        Ok(())
}
