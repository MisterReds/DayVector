//! Separate, explicitly negotiated capability for creating and reading new subtasks.
use super::{check_cursor, transport, Commit, HttpsTrust, Page, Result, SyncApi, MAX_COMMAND};
use reqwest::StatusCode;
use serde_json::{json, Value};
use uuid::Uuid;

pub const CAPABILITY: &str = "subtask-create-read-v1";
pub const PLAN_CAPABILITY: &str = "subtask-plan-v1";

#[derive(Clone)]
pub struct Subtasks {
    api: SyncApi,
    generation: Uuid,
    scope: String,
    full: bool,
    updates: bool,
}

pub struct Event {
    pub op_id: Uuid,
    pub id: Uuid,
    pub parent_id: Uuid,
    pub title: String,
    pub body_md: String,
    pub cursor: String,
    pub snapshot: Value,
}

pub struct Batch {
    pub items: Vec<Event>,
    pub cursor: String,
    pub more: bool,
}

fn field(v: &Value, key: &str) -> Result<Uuid> {
    let id = Uuid::parse_str(v.get(key).and_then(Value::as_str).ok_or("missing UUID")?)?;
    if id.is_nil() { return Err("empty UUID".into()); }
    Ok(id)
}

fn cursor_seq(generation: Uuid, token: &str) -> Result<u64> {
    sequence(generation,token,false)
}

fn sequence(generation:Uuid,token:&str,updates:bool)->Result<u64>{
    check_cursor(token)?;
    let prefix = format!("{}:{generation}:",if updates {"u1"}else{"h1"});
    let tail = token.strip_prefix(&prefix).ok_or("unrelated subtask stream")?;
    let seq: u64 = tail.parse()?;
    if seq.to_string() != tail { return Err("noncanonical subtask cursor".into()); }
    Ok(seq)
}

fn event(raw: Commit, generation: Uuid, full: bool) -> Result<(Event, u64)> {
    parse_event(raw,generation,full,false)
}

fn parse_event(raw:Commit,generation:Uuid,full:bool,updates:bool)->Result<(Event,u64)>{
    let (id, revision) = raw.validate()?;
    let t = &raw.task;
    let parent_id = field(t, "parent_id")?;
    let seq = sequence(generation, &raw.cursor,updates)?;
    let checklist = t.get("checklist").and_then(Value::as_array).ok_or("missing checklist")?;
    let blocks = t.get("time_blocks").and_then(Value::as_array).ok_or("missing time blocks")?;
    let rich_valid = checklist.len() <= 48 && blocks.len() <= 16
        && checklist.iter().all(|x| x.get("id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).is_some_and(|u| !u.is_nil())
            && x.get("title").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && s.len() <= 512)
            && x.get("done").and_then(Value::as_bool).is_some())
        && blocks.iter().all(|x| x.get("id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).is_some_and(|u| !u.is_nil())
            && x.get("start_utc").and_then(Value::as_str).is_some_and(valid_utc_second)
            && x.get("end_utc").and_then(Value::as_str).is_some_and(valid_utc_second)
            && x.get("display_tzid").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && s.len() <= 80));
    let deadline_valid = t.get("deadline").is_some_and(|d| d.is_null() ||
        (d.get("kind").and_then(Value::as_str) == Some("date") && d.get("date").and_then(Value::as_str).is_some_and(valid_date)) ||
        (d.get("kind").and_then(Value::as_str) == Some("date_time")
            && d.get("at_utc").and_then(Value::as_str).is_some_and(valid_utc_second)
            && d.get("display_tzid").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && s.len() <= 80)));
    if parent_id == id || seq == 0 || (revision > 1) != updates || !deadline_valid || !rich_valid
        || (t["status"] != "open" && t["status"] != "done")
        || (!full && (t["status"] != "open" || !t["deadline"].is_null() || !checklist.is_empty() || !blocks.is_empty()))
    {
        return Err("unsupported subtask event".into());
    }
    let title = t["title"].as_str().filter(|x| x.len() <= 512).ok_or("invalid subtask title")?;
    let note = t["body_md"].as_str().filter(|x| x.len() <= 16384).ok_or("invalid subtask note")?;
    Ok((Event { op_id: raw.op_id, id, parent_id, title: title.into(),
        body_md: note.into(), cursor: raw.cursor, snapshot:t.clone() }, seq))
}

fn valid_date(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i,c)| [4,7].contains(&i) || c.is_ascii_digit()) { return false; }
    let year = value[0..4].parse::<u32>().unwrap_or(0);
    let month = value[5..7].parse::<u32>().unwrap_or(0);
    let day = value[8..10].parse::<u32>().unwrap_or(0);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max = match month { 1|3|5|7|8|10|12 => 31, 4|6|9|11 => 30, 2 if leap => 29, 2 => 28, _ => 0 };
    (1..=9999).contains(&year) && day > 0 && day <= max
}

fn valid_utc_second(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 20 && b[10] == b'T' && b[13] == b':' && b[16] == b':' && b[19] == b'Z'
        && b.iter().enumerate().all(|(i,c)| matches!(i, 4 | 7 | 10 | 13 | 16 | 19) || c.is_ascii_digit())
        && valid_date(&value[..10])
        && value[11..13].parse::<u8>().is_ok_and(|n| n < 24)
        && value[14..16].parse::<u8>().is_ok_and(|n| n < 60)
        && value[17..19].parse::<u8>().is_ok_and(|n| n < 60)
}

pub fn encode_create(op: &str, id: &str, parent: &str, title: &str, note: &str) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(&json!({"op_id":op,"task_id":id,"parent_id":parent,
        "title":title,"body_md":note}))?;
    if body.len() > MAX_COMMAND { return Err("subtask request too large".into()); }
    Ok(body)
}

pub fn encode_full_create(op: &str, id: &str, parent: &str, title: &str, note: &str, initial: Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(&json!({"op_id":op,"task_id":id,"parent_id":parent,
        "title":title,"body_md":note,"initial":initial}))?;
    if body.len() > MAX_COMMAND { return Err("subtask request too large".into()); }
    Ok(body)
}

impl Subtasks {
    /// A verified private CA is optional; credential must belong to the trusted
    /// configured origin and replica. replica_id is a stable local non-secret UUID.
    pub fn connect(origin: &str, trust: HttpsTrust<'_>, replica_id: Uuid,
                   credential: impl FnOnce() -> Result<String>) -> Result<Option<Self>> {
        Self::negotiate(&SyncApi::https(origin, trust, credential)?, replica_id)
    }

    /// Keep the same verified transport and credentials for the new stream.
    pub fn negotiate(api: &SyncApi, replica_id: Uuid) -> Result<Option<Self>> {
        Self::negotiate_mode(api, replica_id, false)
    }

    pub fn negotiate_full(api: &SyncApi, replica_id: Uuid) -> Result<Option<Self>> {
        Self::negotiate_mode(api, replica_id, true)
    }

    fn negotiate_mode(api: &SyncApi, replica_id: Uuid, full: bool) -> Result<Option<Self>> {
        if replica_id.is_nil() { return Err("invalid replica identity".into()); }
        let origin = api.verified_origin()?;
        let meta = api.meta()?;
        if meta.generation.is_nil() || !meta.protocol_versions.contains(&1) || meta.scope != "replica" {
            return Err("invalid subtask replica metadata".into());
        }
        let wanted = if full { PLAN_CAPABILITY } else { CAPABILITY };
        if !meta.capabilities.iter().any(|cap| cap == wanted)
            || (full && !meta.capabilities.iter().any(|cap| cap == CAPABILITY)) {
            return Ok(None);
        }
        let scope = if full {
            format!("{origin}/{}/{replica_id}/{PLAN_CAPABILITY}", meta.generation)
        } else {
            format!("{origin}/{}/{replica_id}", meta.generation)
        };
        let updates = full && meta.capabilities.iter().any(|c| c=="subtask-update-v1");
        Ok(Some(Self { api:api.clone(), generation:meta.generation, scope, full, updates }))
    }

    pub fn scope(&self) -> &str { &self.scope }
    pub fn generation(&self) -> Uuid { self.generation }
    pub fn is_full(&self) -> bool { self.full }

    pub fn create(&self, wire: &[u8]) -> Result<Event> {
        if wire.len() > MAX_COMMAND { return Err("subtask request too large".into()); }
        let sent: Value = serde_json::from_slice(wire)?;
        let (op, task, parent) = (field(&sent,"op_id")?, field(&sent,"task_id")?, field(&sent,"parent_id")?);
        let reply = self.api.subtask_reply(None, Some(wire), self.full)?;
        if reply.status() != StatusCode::OK {
            return Err(format!("subtask create got {}; frozen command retained", reply.status()).into());
        }
        let (e, _) = event(transport::decode(reply)?, self.generation, self.full)?;
        if (e.op_id,e.id,e.parent_id) != (op,task,parent) {
            return Err("unrelated subtask receipt".into());
        }
        Ok(e)
    }

    pub fn changes(&self, after: Option<&str>) -> Result<Batch> {
        let mut last = after.map(|v|cursor_seq(self.generation,v)).transpose()?.unwrap_or(0);
        let reply = self.api.subtask_reply(after, None, self.full)?;
        if reply.status() != StatusCode::OK {
            return Err(format!("subtask changes got {}; local state retained", reply.status()).into());
        }
        let page: Page = transport::decode(reply)?;
        if page.items.len() > 50 || (page.has_more && page.items.is_empty()) {
            return Err("invalid subtask page".into());
        }
        let mut items = Vec::with_capacity(page.items.len());
        for raw in page.items {
            let (item, seq) = event(raw, self.generation, self.full)?;
            if seq <= last { return Err("subtask stream did not advance".into()); }
            last = seq;
            items.push(item);
        }
        if cursor_seq(self.generation, &page.next_cursor)? != last {
            return Err("subtask page cursor does not match events".into());
        }
        Ok(Batch { items, cursor:page.next_cursor, more:page.has_more })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(generation: Uuid, task: Value) -> Commit {
        Commit { op_id: Uuid::new_v4(), cursor: format!("h1:{generation}:1"), task }
    }

    #[test]
    fn accepts_complete_snapshot_only_in_full_mode() {
        let generation = Uuid::new_v4();
        let task = json!({"id":Uuid::new_v4(),"parent_id":Uuid::new_v4(),"version":1,"title":"Снимок",
            "body_md":"заметка","status":"done","done":true,
            "deadline":{"kind":"date_time","at_utc":"2026-12-12T02:30:00Z","display_tzid":"Asia/Sakhalin"},
            "time_blocks":[{"id":Uuid::new_v4(),"start_utc":"2026-12-12T01:00:00Z","end_utc":"2026-12-12T01:40:00Z","display_tzid":"Asia/Sakhalin"}],
            "checklist":[{"id":Uuid::new_v4(),"title":"готово","done":true}]});
        assert!(event(commit(generation,task.clone()),generation,true).is_ok());
        assert!(event(commit(generation,task),generation,false).is_err());
    }

    #[test]
    fn rejects_invalid_snapshot_date() {
        assert!(!valid_utc_second("2026-12-12T+1:00:00Z"));
        assert!(!valid_utc_second("2026-12-12T1é00:00Z"));
        let generation = Uuid::new_v4();
        let mut task = json!({"id":Uuid::new_v4(),"parent_id":Uuid::new_v4(),"version":1,
            "title":"Снимок","body_md":"","status":"open","done":false,"deadline":null,
            "time_blocks":[],"checklist":[]});
        assert!(event(commit(generation,task.clone()),generation,true).is_ok());
        task["deadline"] = json!({"kind":"date","date":"2026-02-30"});
        assert!(event(commit(generation,task),generation,true).is_err());
    }
}

impl Subtasks {
    pub fn supports_updates(&self) -> bool { self.updates }

    /// None means the server explicitly rejected the base version.
    /// Unknown outcomes (including malformed receipts) never close a command.
    pub fn update(&self, wire: &[u8]) -> Result<Option<Event>> {
        if !self.updates || wire.len()>MAX_COMMAND {return Err("subtask update not admitted".into());}
        let sent:Value=serde_json::from_slice(wire)?;
        let reply=self.api.child_request(None,Some(wire),true,Some(self.generation))?;
        if reply.status()==StatusCode::CONFLICT {
            if transport::problem(reply)?["code"]=="version_conflict" {return Ok(None);}
            return Err("subtask update refused; command retained".into());
        }
        if reply.status()!=StatusCode::OK {return Err(format!("update {}; command retained",reply.status()).into());}
        let (event,_)=parse_event(transport::decode(reply)?,self.generation,true,true)?;
        if event.op_id!=field(&sent,"op_id")? || event.id!=field(&sent,"task_id")?
            || event.parent_id!=field(&sent,"parent_id")?
            || sent["expected_version"].as_i64().and_then(|v| v.checked_add(1))!=event.snapshot["version"].as_i64()
            || sent["title"]!=event.snapshot["title"] || sent["body_md"]!=event.snapshot["body_md"]
            || sent["plan"]!=editable_plan(&event.snapshot)? {
            return Err("unrelated update receipt; command retained".into());
        }
        Ok(Some(event))
    }

    pub fn updates(&self,after:Option<&str>)->Result<Batch>{
        if !self.updates {return Err("subtask updates not negotiated".into());}
        let mut last=after.map(|s|sequence(self.generation,s,true)).transpose()?.unwrap_or(0);
        let reply=self.api.child_request(after,None,true,Some(self.generation))?;
        if reply.status()!=StatusCode::OK {return Err("update stream refused".into());}
        let page:Page=transport::decode(reply)?;
        if page.items.len()>16 || (page.has_more && page.items.is_empty()){return Err("invalid update page".into());}
        let mut items=Vec::new();
        for entry in page.items{
            let (e,n)=parse_event(entry,self.generation,true,true)?;
            if last.checked_add(1)!=Some(n){return Err("update gap".into());}
            editable_plan(&e.snapshot)?;
            items.push(e);
            last=n;
        }
        if sequence(self.generation,&page.next_cursor,true)?!=last{return Err("invalid update cursor".into());}
        Ok(Batch{items,cursor:page.next_cursor,more:page.has_more})
    }
}

/// Strip only server-owned metadata. The input is a validated full child event.
pub fn editable_plan(task:&Value)->Result<Value>{
    let mut plan=json!({"done":task["status"]=="done","deadline":task["deadline"],
        "time_blocks":task["time_blocks"],"checklist":task["checklist"]});
    for key in ["time_blocks","checklist"] {
        for (pos,row) in plan[key].as_array_mut().ok_or("missing child fields")?.iter_mut().enumerate(){
            let obj=row.as_object_mut().ok_or("invalid child field")?;
            if obj.remove("task_id").as_ref()!=Some(&task["id"])
              || !obj.remove("version").is_some_and(|v| v.as_i64().is_some_and(|n|n>0))
              || (key=="checklist" && obj.remove("position")!=Some(json!(pos))) {
                return Err("invalid nested identity".into());
            }
        }
    }
    Ok(plan)
}
