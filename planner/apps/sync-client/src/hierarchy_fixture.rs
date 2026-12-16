//! Debug-only host replica harness. Separate tables keep the existing replica
//! protocol, receipts, and cursor untouched; no Android or HTTPS changes.
use super::{transport, Commit, Page, Replica, Result, SyncApi, SyncHalt, MAX_COMMAND};
use reqwest::StatusCode;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{net::SocketAddr, path::Path};
use uuid::Uuid;
use zeroize::Zeroizing;

fn prepare(replica: &mut Replica) -> Result<()> {
    let tx = replica.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS fixture_cursor(singleton INTEGER PRIMARY KEY CHECK(singleton=1), cursor TEXT) STRICT;
         INSERT OR IGNORE INTO fixture_cursor(singleton) VALUES(1);
         CREATE TABLE IF NOT EXISTS fixture_pending(
           seq INTEGER PRIMARY KEY, op_id TEXT UNIQUE NOT NULL, request TEXT NOT NULL, receipt TEXT
         ) STRICT;
         CREATE TABLE IF NOT EXISTS fixture_observed(
           op_id TEXT PRIMARY KEY, cursor TEXT UNIQUE NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS fixture_cards(
           id TEXT PRIMARY KEY, version INTEGER NOT NULL, task TEXT NOT NULL
         ) STRICT;"
    )?;
    tx.commit()?;
    Ok(())
}

pub fn enqueue(replica: &mut Replica, mut task: Value) -> Result<Uuid> {
    prepare(replica)?;
    let fields = task.as_object_mut().ok_or("expected fixture card")?;
    let id = uuid_field(fields.get("task_id"))?;
    let parent = uuid_field(fields.get("parent_id"))?;
    if id == parent || fields.contains_key("op_id")
        || !fields.get("title").is_some_and(Value::is_string)
    {
        return Err("invalid fixture card".into());
    }
    let op = Uuid::new_v4();
    fields.insert("op_id".into(), json!(op));
    let frozen = serde_json::to_string(&task)?;
    if frozen.len() > MAX_COMMAND { return Err("fixture card too large".into()); }
    replica.0.execute("INSERT INTO fixture_pending(op_id,request) VALUES (?,?)",
        params![op.to_string(), frozen])?;
    Ok(op)
}

fn uuid_field(value: Option<&Value>) -> Result<Uuid> {
    let value = Uuid::parse_str(value.and_then(Value::as_str).ok_or("missing UUID")?)?;
    if value.is_nil() { return Err("empty UUID".into()); }
    Ok(value)
}

fn parse_cursor(g: Uuid, cursor: &str) -> Result<u64> {
    super::check_cursor(cursor)?;
    let expected = format!("h1:{g}:");
    let tail = cursor.strip_prefix(&expected).ok_or("wrong cursor stream or generation")?;
    let seq: u64 = tail.parse()?;
    if seq.to_string() != tail { return Err("noncanonical cursor".into()); }
    Ok(seq)
}

fn commit_fields(commit: &Commit, g: Uuid) -> Result<(Uuid, i64, Uuid, u64)> {
    let (id, version) = commit.validate()?;
    let parent = uuid_field(commit.task.get("parent_id"))?;
    let seq = parse_cursor(g, &commit.cursor)?;
    if parent == id || seq == 0 { return Err("invalid fixture event".into()); }
    Ok((id, version, parent, seq))
}

fn cursor(replica: &Replica) -> Result<Option<String>> {
    Ok(replica.0.query_row("SELECT cursor FROM fixture_cursor WHERE singleton=1", [], |r| r.get(0))?)
}

fn pull(replica: &mut Replica, api: &SyncApi, g: Uuid) -> Result<bool> {
    for _ in 0..super::MAX_PAGES {
        let old = cursor(replica)?;
        let response = api.hierarchy_reply(old.as_deref(), None)?;
        if response.status() == StatusCode::GONE { return Err(SyncHalt::CursorExpired.into()); }
        if !response.status().is_success() { return Err("fixture read failed; local state retained".into()); }
        let page: Page = transport::decode(response)?;
        if page.items.len() > 50 || (page.has_more && page.items.is_empty()) {
            return Err("invalid fixture page".into());
        }
        let mut after = old.as_deref().map(|s| parse_cursor(g, s)).transpose()?.unwrap_or(0);
        let tx = replica.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actual: Option<String> = tx.query_row("SELECT cursor FROM fixture_cursor WHERE singleton=1", [], |r|r.get(0))?;
        if actual != old { return Err("fixture cursor changed concurrently".into()); }
        for commit in &page.items {
            let (id, version, _, seq) = commit_fields(commit, g)?;
            if seq <= after { return Err("fixture page out of order".into()); }
            let op = commit.op_id.to_string();
            let ack: Option<String> = tx.query_row(
                "SELECT receipt FROM fixture_pending WHERE op_id = ?", [&op], |r|r.get::<_,Option<String>>(0),
            ).optional()?.flatten();
            if ack.as_ref().is_some_and(|s| *s != commit.cursor) {
                return Err("fixture receipt disagrees with journal".into());
            }
            tx.execute("INSERT INTO fixture_observed(op_id,cursor) VALUES (?,?)", params![op,commit.cursor])?;
            if tx.execute("INSERT INTO fixture_cards(id,version,task) VALUES (?,?,?)
             ON CONFLICT(id) DO UPDATE SET version=excluded.version,task=excluded.task
             WHERE excluded.version > fixture_cards.version",
                params![id.to_string(),version,serde_json::to_string(&commit.task)?])? != 1 {
                return Err("fixture task revision did not advance".into());
            }
            after = seq;
        }
        if parse_cursor(g, &page.next_cursor)? != after {
            return Err("fixture page did not advance coherently".into());
        }
        tx.execute("UPDATE fixture_cursor SET cursor=? WHERE singleton=1", [&page.next_cursor])?;
        tx.commit()?;
        if !page.has_more { return Ok(true); }
    }
    Ok(false)
}

pub fn run(replica: &mut Replica, address: SocketAddr, token: &Path) -> Result<Value> {
    let token = Zeroizing::new(transport::read_token_file(token)?);
    let api = SyncApi::fixture_loopback(address, &token)?;
    run_negotiated(replica, &api)
}

pub fn run_https(replica: &mut Replica, origin: &str, token: &Path, ca: &Path) -> Result<Value> {
    let api = super::verified_api(origin, token, Some(ca))?;
    run_negotiated(replica, &api)
}

fn run_negotiated(replica: &mut Replica, api: &SyncApi) -> Result<Value> {
    let meta = api.meta()?;
    if meta.generation.is_nil() || !meta.protocol_versions.contains(&1) || meta.scope != "replica" {
        return Err("fixture requires valid replica metadata".into());
    }
    if !meta.fixture_capabilities.iter().any(|cap| cap == "subtask-create-read-v1") {
        return Err("server did not negotiate subtask-create-read-v1; local state retained".into());
    }
    prepare(replica)?;
    replica.pin_generation(meta.generation)?;
    if !pull(replica,api,meta.generation)? {
        return Ok(json!({"acknowledged":0,"more_pages":true}));
    }
    let mut acknowledged = 0;
    for _ in 0..super::MAX_PUSHES {
        let row: Option<(String,String)> = replica.0.query_row(
            "SELECT op_id,request FROM fixture_pending WHERE receipt IS NULL ORDER BY seq LIMIT 1",
            [], |r|Ok((r.get(0)?,r.get(1)?)),
        ).optional()?;
        let Some((op,wire)) = row else { break; };
        let response = api.hierarchy_reply(None, Some(&wire))?;
        if !response.status().is_success() {
            return Err(format!("fixture command got {}; frozen command retained",response.status()).into());
        }
        let commit: Commit = transport::decode(response)?;
        let expected: Value = serde_json::from_str(&wire)?;
        let (id,_,parent,_) = commit_fields(&commit,meta.generation)?;
        if op != commit.op_id.to_string() || id != uuid_field(expected.get("task_id"))?
            || parent != uuid_field(expected.get("parent_id"))? {
            return Err("unrelated receipt; frozen command retained".into());
        }
        let tx = replica.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let observed: Option<String> = tx.query_row("SELECT cursor FROM fixture_observed WHERE op_id=?", [&op], |r|r.get(0)).optional()?;
        if observed.as_ref().is_some_and(|s| *s != commit.cursor) {
            return Err("fixture receipt disagrees with previously observed event".into());
        }
        tx.execute("UPDATE fixture_pending SET receipt=? WHERE op_id=? AND receipt IS NULL",
                   params![commit.cursor,op])?;
        tx.commit()?;
        acknowledged += 1;
    }
    let more = !pull(replica,api,meta.generation)?;
    Ok(json!({"acknowledged":acknowledged,"more_pages":more}))
}

pub fn show(replica: &mut Replica) -> Result<Value> {
    prepare(replica)?;
    let mut stmt = replica.0.prepare("SELECT task FROM fixture_cards ORDER BY id")?;
    let mut cards = Vec::<Value>::new();
    for raw in stmt.query_map([], |r|r.get::<_,String>(0))? {
        cards.push(serde_json::from_str(&raw?)?);
    }
    let mut stmt = replica.0.prepare("SELECT p.op_id,p.request,p.receipt,o.cursor FROM fixture_pending p LEFT JOIN fixture_observed o USING(op_id) ORDER BY p.seq")?;
    let mut outbox = Vec::<Value>::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?)))? {
        let (op,frozen,receipt,observed) = row?;
        let draft: Value = serde_json::from_str(&frozen)?;
        let state = match (&receipt, &observed) {
            (Some(a), Some(b)) if a == b => "applied",
            (Some(_), _) => "acked",
            _ => "pending",
        };
        outbox.push(json!({"op_id":op,"draft":draft,"state":state,"receipt":receipt}));
    }
    Ok(json!({"cursor":cursor(replica)?,"cards":cards,"outbox":outbox}))
}

/// Host-only adapter used by the native Store integration fixture. Never an Android API.
pub struct NegotiatedCreate {
    api: SyncApi,
    generation: Uuid,
}

impl NegotiatedCreate {
    pub fn https(origin: &str, token_file: &Path, ca: &Path) -> Result<Self> {
        let api = super::verified_api(origin, token_file, Some(ca))?;
        let meta = api.meta()?;
        if meta.generation.is_nil() || !meta.protocol_versions.contains(&1) || meta.scope != "replica" {
            return Err("fixture requires valid replica metadata".into());
        }
        if !meta.fixture_capabilities.iter().any(|cap| cap == "subtask-create-read-v1") {
            return Err("server did not negotiate subtask-create-read-v1".into());
        }
        Ok(Self { api, generation: meta.generation })
    }

    pub fn generation(&self) -> Uuid { self.generation }

    pub fn submit(&self, wire: &[u8]) -> Result<String> {
        if wire.len() > MAX_COMMAND { return Err("fixture command too large".into()); }
        let wire = std::str::from_utf8(wire)?;
        let expected: Value = serde_json::from_str(wire)?;
        let op = uuid_field(expected.get("op_id"))?;
        let task = uuid_field(expected.get("task_id"))?;
        let expected_parent = uuid_field(expected.get("parent_id"))?;
        let response = self.api.hierarchy_reply(None, Some(wire))?;
        if response.status() != StatusCode::OK {
            return Err(format!("fixture command got {}; frozen command retained", response.status()).into());
        }
        let commit: Commit = transport::decode(response)?;
        let (id, _, parent, _) = commit_fields(&commit, self.generation)?;
        if commit.op_id != op || id != task || parent != expected_parent {
            return Err("unrelated receipt; frozen command retained".into());
        }
        Ok(commit.cursor)
    }
}
