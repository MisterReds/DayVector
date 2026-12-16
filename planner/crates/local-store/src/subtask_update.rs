//! One immutable command per saved edit. An edit never becomes a second create.
//! The initial create feed and this update feed have independent checkpoints.
use super::{read_plan, sync::stamp, Store, StoreResult, SyncSummary};
use dayvector_sync_client::subtasks::{editable_plan, Subtasks};
use planner_domain::TaskPlan;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use uuid::Uuid;

pub(super) fn fields(db: &Connection, plan: &TaskPlan, prior: &Value) -> StoreResult<Value> {
    let mut query = db.prepare(
        "SELECT id,start_utc,end_utc FROM time_blocks WHERE task_id=? ORDER BY start_utc,id",
    )?;
    let entries = query.query_map([&plan.task.id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut blocks = Vec::new();
    for entry in entries {
        let (id, start, end) = entry?;
        let zone = prior["time_blocks"]
            .as_array()
            .and_then(|list| list.iter().find(|r| r["id"] == id))
            .and_then(|r| r["display_tzid"].as_str())
            .unwrap_or("Etc/UTC");
        blocks.push(
            json!({"id":id,"start_utc":stamp(start)?,"end_utc":stamp(end)?,"display_tzid":zone}),
        );
    }
    let old = &prior["deadline"];
    let deadline = match plan.deadline_utc {
        Some(at) => {
            json!({"kind":"date_time","at_utc":stamp(at)?,"display_tzid":old["display_tzid"].as_str().unwrap_or("Etc/UTC")})
        }
        None if old["kind"] == "date" => old.clone(),
        None => Value::Null,
    };
    let checklist: Vec<_> = plan
        .checklist
        .iter()
        .map(|x| json!({"id":x.id,"title":x.title,"done":x.done}))
        .collect();
    Ok(
        json!({"done":plan.task.done,"deadline":deadline,"time_blocks":blocks,"checklist":checklist}),
    )
}

pub(super) struct Base {
    version: i64,
    scope: String,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) plan: Value,
}

pub(super) fn base(db: &Connection, id: &str, parent: &str) -> StoreResult<Option<Base>> {
    let seen:Option<(String,String)>=db.query_row(
        "SELECT c.snapshot_json,r.scope FROM subtask_plan_checkpoint c JOIN subtask_plan_receive r ON r.singleton=1
         WHERE c.task_id=? AND c.parent_id=?",params![id,parent],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let (card, scope, plan, version) = if let Some((raw, scope)) = seen {
        let card: Value = serde_json::from_str(&raw)?;
        let version = card["version"].as_i64().ok_or("missing child version")?;
        let plan = editable_plan(&card)?;
        (card, scope, plan, version)
    } else {
        let sent:Option<(Vec<u8>,String)>=db.query_row(
            "SELECT d.request,d.scope FROM subtask_create_intents i JOIN subtask_create_dispatch d USING(op_id) WHERE i.task_id=?",
            [id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((wire, scope)) = sent else {
            return Ok(None);
        };
        if !scope.ends_with("/subtask-plan-v1") {
            return Ok(None);
        }
        let card: Value = serde_json::from_slice(&wire)?;
        let plan = card["initial"].clone();
        (card, scope, plan, 1)
    };
    if card["parent_id"] != parent
        || (card["id"] != id && card["task_id"] != id)
        || !plan.is_object()
    {
        return Err("unrelated subtask base".into());
    }
    Ok(Some(Base {
        version,
        scope,
        plan,
        title: super::sync::required_text(&card, "title")?.into(),
        body: super::sync::required_text(&card, "body_md")?.into(),
    }))
}

pub(super) fn enqueue(tx: &Transaction<'_>, saved: &TaskPlan) -> StoreResult<()> {
    enqueue_inner(tx, saved, None)
}

pub(super) fn enqueue_with_plan(
    tx: &Transaction<'_>,
    saved: &TaskPlan,
    plan: Value,
) -> StoreResult<()> {
    enqueue_inner(tx, saved, Some(plan))
}

fn enqueue_inner(tx: &Transaction<'_>, saved: &TaskPlan, chosen: Option<Value>) -> StoreResult<()> {
    let task = &saved.task;
    let held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM subtask_reviews WHERE task_id=?)",
        [&task.id],
        |r| r.get(0),
    )?;
    if held {
        return Ok(());
    }
    let parent = task.parent_id.as_deref().ok_or("missing parent")?;
    // Until the create freezes, its existing intent reads the latest live fields.
    let Some(mut prior) = base(tx, &task.id, parent)? else {
        tx.execute("INSERT OR IGNORE INTO subtask_local_edits(task_id)
             SELECT ?1 WHERE NOT EXISTS(SELECT 1 FROM subtask_create_intents i
             LEFT JOIN subtask_create_dispatch d USING(op_id) WHERE i.task_id=?1 AND d.request IS NULL)",
             [&task.id])?;
        return Ok(());
    };
    let latest:Option<(i64,Vec<u8>)>=tx.query_row(
        "SELECT expected,request FROM subtask_edits WHERE task_id=? AND expected>=? ORDER BY expected DESC LIMIT 1",
        params![task.id,prior.version],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((expected, wire)) = latest {
        let cmd: Value = serde_json::from_slice(&wire)?;
        prior.version = expected.checked_add(1).ok_or("invalid version")?;
        prior.plan = cmd["plan"].clone();
        prior.title = super::sync::required_text(&cmd, "title")?.into();
        prior.body = super::sync::required_text(&cmd, "body_md")?.into();
    }
    tx.execute(
        "DELETE FROM subtask_local_edits WHERE task_id=?",
        [&task.id],
    )?;
    let plan = match chosen {
        Some(plan) => plan,
        None => fields(tx, saved, &prior.plan)?,
    };
    if task.title == prior.title && task.body_md == prior.body && plan == prior.plan {
        return Ok(());
    }
    let op = Uuid::new_v4().to_string();
    let request = serde_json::to_vec(&json!({"op_id":op,"task_id":task.id,"parent_id":parent,
        "expected_version":prior.version,"title":task.title,"body_md":task.body_md,"plan":plan}))?;
    if request.len() > 32768 {
        return Err("Правка больше 32 КиБ. Уменьши размер карточки.".into());
    }
    tx.execute(
        "INSERT INTO subtask_edits(op_id,task_id,scope,expected,request) VALUES(?,?,?,?,?)",
        params![op, task.id, prior.scope, prior.version, request],
    )?;
    Ok(())
}

fn cursor(db: &Connection, api: &Subtasks) -> StoreResult<Option<String>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT scope,cursor FROM subtask_update_receive WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        None => Ok(None),
        Some((scope, s)) if scope == api.scope() => Ok(Some(s)),
        _ => Err("Изменилась история подзадач.".into()),
    }
}

impl Store {
    pub(super) fn update_children(
        &mut self,
        api: &Subtasks,
        out: &mut SyncSummary,
    ) -> StoreResult<()> {
        let from = cursor(&self.0, api)?;
        for _ in 0..8 {
            let pending:Option<(String,String,Vec<u8>)>=self.0.query_row(
                "SELECT e.op_id,e.scope,e.request FROM subtask_edits e WHERE e.receipt IS NULL AND NOT e.conflict
                 AND NOT EXISTS(SELECT 1 FROM subtask_edits p WHERE p.task_id=e.task_id AND p.seq<e.seq AND p.receipt IS NULL)
                 ORDER BY e.seq LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let Some((op, scope, request)) = pending else {
                break;
            };
            if scope != api.scope() {
                return Err("Другой сервер или история подзадач.".into());
            }
            let reply = api.update(&request)?;
            let receipt = reply.as_ref().map(|e| &e.cursor);
            let changed = self.0.execute(
                "UPDATE subtask_edits SET receipt=?,conflict=?
                 WHERE op_id=? AND request=? AND scope=? AND receipt IS NULL AND conflict=0",
                params![receipt, receipt.is_none(), op, request, scope],
            )?;
            if changed != 1 {
                return Err("Очередь изменилась.".into());
            }
            if receipt.is_some() {
                out.subtask_sent += 1;
            }
        }
        out.subtask_pending = self.unsent_subtask_count()?;
        let page = api.updates(from.as_deref())?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if cursor(&tx, api)? != from {
            return Err("Курсор обновлений изменился.".into());
        }
        for event in &page.items {
            let id = event.id.to_string();
            let parent = event.parent_id.to_string();
            let op = event.op_id.to_string();
            let item = &event.snapshot;
            let Some(prior) = base(&tx, &id, &parent)? else {
                // A basic v14 reader can have the child without a full v1 plan.
                // Only stage the first authenticated replacement for explicit review.
                let legacy: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM subtask_local_edits l
                    JOIN tasks t ON t.id=l.task_id WHERE t.id=?1 AND t.parent_id=?2
                    AND NOT EXISTS(SELECT 1 FROM subtask_edits WHERE task_id=?1)
                    AND NOT EXISTS(SELECT 1 FROM subtask_plan_checkpoint WHERE task_id=?1)
                    AND EXISTS(SELECT 1 FROM subtask_plan_receive WHERE scope=?3))",
                    params![id, parent, api.scope()],
                    |r| r.get(0),
                )?;
                if !legacy || item["version"] != 2 {
                    return Err("Сначала получи полную подзадачу.".into());
                }
                let local_plan = fields(&tx, &read_plan(&tx, &id)?, &Value::Null)?;
                tx.execute(
                    "INSERT INTO subtask_reviews VALUES(?,?)",
                    params![id, local_plan.to_string()],
                )?;
                tx.execute("DELETE FROM subtask_local_edits WHERE task_id=?", [&id])?;
                tx.execute("INSERT INTO subtask_plan_checkpoint(task_id,parent_id,op_id,cursor,snapshot_json)
                    VALUES(?,?,?,?,?)",params![id,parent,op,event.cursor,item.to_string()])?;
                continue;
            };
            if prior.scope != api.scope()
                || prior.version.checked_add(1) != item["version"].as_i64()
            {
                return Err("Пропущена версия подзадачи.".into());
            }
            let local = read_plan(&tx, &id)?;
            if local.task.parent_id.as_deref() != Some(&parent) {
                return Err("Изменился родитель.".into());
            }
            let own:Option<Vec<u8>>=tx.query_row(
                "SELECT request FROM subtask_edits WHERE op_id=? AND task_id=? AND expected=? AND receipt=? AND scope=?",
                params![op,id,prior.version,event.cursor,api.scope()],|r|r.get(0)).optional()?;
            if let Some(raw) = own {
                let cmd: Value = serde_json::from_slice(&raw)?;
                if cmd["title"] != event.title
                    || cmd["body_md"] != event.body_md
                    || cmd["plan"] != editable_plan(item)?
                    || cmd["parent_id"] != parent
                    || cmd["task_id"] != id
                    || cmd["op_id"] != op
                {
                    return Err("Подтверждение не совпадает с правкой.".into());
                }
            } else {
                let unknown: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM subtask_edits WHERE op_id=?1)
                    OR (EXISTS(SELECT 1 FROM subtask_edits WHERE task_id=?2 AND receipt IS NULL)
                    AND NOT EXISTS(SELECT 1 FROM subtask_edits WHERE task_id=?2 AND conflict=1))",
                    params![op, id],
                    |r| r.get(0),
                )?;
                if unknown {
                    return Err("Дождись подтверждения отправленных правок.".into());
                }
                let held: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM subtask_edits WHERE task_id=?1 AND conflict=1)
                    OR EXISTS(SELECT 1 FROM subtask_reviews WHERE task_id=?1)
                    OR EXISTS(SELECT 1 FROM subtask_local_edits WHERE task_id=?1)",
                    [&id],
                    |r| r.get(0),
                )?;
                let local_plan = fields(&tx, &local, &prior.plan)?;
                if held
                    || local.task.title != prior.title
                    || local.task.body_md != prior.body
                    || local_plan != prior.plan
                {
                    tx.execute(
                        "INSERT OR IGNORE INTO subtask_reviews VALUES(?,?)",
                        params![id, local_plan.to_string()],
                    )?;
                    tx.execute("DELETE FROM subtask_local_edits WHERE task_id=?", [&id])?;
                } else {
                    apply_server(&tx, &id, &parent, item)?;
                }
            }
            tx.execute("INSERT INTO subtask_plan_checkpoint(task_id,parent_id,op_id,cursor,snapshot_json) VALUES(?,?,?,?,?)
                ON CONFLICT(task_id) DO UPDATE SET op_id=excluded.op_id,cursor=excluded.cursor,snapshot_json=excluded.snapshot_json",
                params![id,parent,op,event.cursor,item.to_string()])?;
        }
        tx.execute("INSERT INTO subtask_update_receive VALUES(1,?,?) ON CONFLICT(singleton) DO UPDATE SET cursor=excluded.cursor",
            params![api.scope(),page.cursor])?;
        out.subtask_conflicts=tx.query_row("SELECT count(*) FROM (SELECT task_id FROM subtask_reviews UNION SELECT task_id FROM subtask_edits WHERE conflict=1)",[],|r|r.get(0))?;
        out.subtask_local =
            tx.query_row("SELECT count(*) FROM subtask_local_edits", [], |r| r.get(0))?;
        tx.commit()?;
        out.subtask_received += page.items.len();
        out.more |= page.more || out.subtask_pending > 0;
        Ok(())
    }
}

pub(super) fn apply_server(
    tx: &Transaction<'_>,
    id: &str,
    parent: &str,
    item: &Value,
) -> StoreResult<()> {
    if tx.execute(
        "UPDATE tasks SET title=?,body_md=?,done=?,deadline_utc=NULL WHERE id=? AND parent_id=?",
        params![
            super::sync::required_text(item, "title")?,
            super::sync::required_text(item, "body_md")?,
            item["status"] == "done",
            id,
            parent
        ],
    )? != 1
    {
        return Err("Изменился родитель.".into());
    }
    super::sync::initial_child_calendar(tx, id, item)
}
