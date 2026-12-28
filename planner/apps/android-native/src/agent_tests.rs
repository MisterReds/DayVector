use super::*;
use crate::conversation::{context_for, restore, snapshot_with, Meta, Scope, Turn};
use planner_domain::{PlanChange, TimeSpan};
use planner_local_store::{EntryText, PlanDecision};
use uuid::Uuid;

fn db() -> Store {
    Store::open(std::path::Path::new(":memory:")).unwrap()
}
fn session<'a>(db: &'a Store, stop: &'a AtomicBool) -> Session<'a> {
    Session {
        db,
        stop,
        access: false,
        receipt: None,
        doc: None,
        targets: Draft::default(),
        resumed: None,
    }
}
fn body() -> Value {
    json!({"input":[{"role":"user","content":[{"type":"input_text","text":"вопрос"}]}],"instructions":proposal::INSTRUCTIONS,"stream":true,"store":false})
}
fn call(index: usize, name: &str, args: Value) -> Completion {
    Completion {
        text: String::new(),
        output: vec![
            json!({"type":"reasoning","id":format!("rs{index}"),"encrypted_content":"opaque","summary":[]}),
            json!({"type":"function_call","name":name,"arguments":args.to_string(),"call_id":format!("call{index}"),"status":"completed"}),
        ],
    }
}
fn feedback(body: &Value) -> Value {
    let item = body["input"].as_array().unwrap().last().unwrap();
    assert_eq!(item["type"], "function_call_output");
    serde_json::from_str(item["output"].as_str().unwrap()).unwrap()
}
fn answer(s: &str) -> Completion {
    Completion {
        text: s.to_string(),
        output: vec![],
    }
}
fn at(s: &str) -> i64 {
    parse_time(&format!("2090-06-03 {s}")).unwrap()
}
fn create(db: &mut Store, title: &str, span: Option<(&str, &str)>) {
    db.confirm_plan(
        Uuid::new_v4(),
        &[PlanChange::Create {
            title: title.into(),
            deadline_utc: None,
            span: span.map(|(a, b)| TimeSpan::new(at(a), at(b)).unwrap()),
        }],
        0,
    )
    .unwrap();
}
#[test]
fn asks_for_access_without_reading_or_replaying_text() {
    let mut db = db();
    create(&mut db, "СЕКРЕТ", None);
    let stop = AtomicBool::new(false);
    let mut calls = 0;
    let reply = session(&db, &stop)
        .run(
            body(),
            |b, _| {
                calls += 1;
                assert!(!b.to_string().contains("СЕКРЕТ"));
                Ok(call(1, "read_planner", json!({"view":"open"})))
            },
            |_| {},
        )
        .unwrap();
    let Reply::Access(paused) = reply else {
        panic!()
    };
    assert_eq!(calls, 1);
    let mut granted = session(&db, &stop);
    granted.access = true;
    granted.resumed = Some(paused);
    let result = granted
        .run(
            body(),
            |b, _| {
                calls += 1;
                assert_eq!(feedback(b)["items"][0]["title"], "СЕКРЕТ");
                assert_eq!(b["input"][3]["call_id"], "call1");
                Ok(answer("готово"))
            },
            |_| {},
        )
        .unwrap();
    assert_eq!(calls, 2);
    assert!(
        matches!(result, Reply::Text(_,source) if source.label().as_deref()==Some("Источники · задачи"))
    );
}
#[test]
fn discovers_target_checks_whole_calendar_and_recovers_from_conflict_before_review() {
    let mut db = db();
    create(&mut db, "Встреча", Some(("10:00", "11:00")));
    create(&mut db, "Обед", Some(("12:00", "13:00")));
    create(&mut db, "Отчёт", None);
    let stop = AtomicBool::new(false);
    let mut s = session(&db, &stop);
    s.access = true;
    let task_id = db
        .tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.title == "Отчёт")
        .unwrap()
        .id;
    let mut n = 0;
    let propose = |i, clock: &str| {
        call(
            i,
            "propose_plan",
            json!({"actions":[
                {"op":"schedule","target":1,"start":format!("2090-06-03 {clock}"),"minutes":45},
                {"op":"deadline","target":1,"deadline":"2090-06-03 18:00"}
            ]}),
        )
    };
    let result=s.run(body(),|b,_|{
        n+=1;
        assert!(!b.to_string().contains(&task_id));
        assert_eq!(b["store"],false);
        assert_eq!(b["parallel_tool_calls"],false);
        Ok(match n{
            1=>call(n,"read_planner",json!({"view":"unscheduled","query":"отчет"})),
            2=>{
                let list=feedback(b);
                assert_eq!(list["total"],1);
                assert_eq!(list["items"][0]["title"],"Отчёт");
                assert_eq!(list["items"][0]["target"],1);
                assert_eq!(b["input"][1]["encrypted_content"],"opaque");
                assert_eq!(b["input"][3]["call_id"],"call1");
                call(n,"read_planner",json!({"view":"agenda","query":"Обед","limit":1,"from":"2090-06-03 09:00","until":"2090-06-03 14:00"}))
            }
            3=>{
                let day=feedback(b);
                assert_eq!(day["total"],1);
                assert_eq!(day["free"]["total"],3);
                assert!(!day.to_string().contains("Встреча"));
                propose(n,"10:00")
            }
            4=>{
                assert!(feedback(b)["error"].as_str().unwrap().contains("занято"));
                propose(n,"11:00")
            }
            _=>panic!()
        })
    },|_|{}).unwrap();
    let Reply::Plan(m, source) = result else {
        panic!()
    };
    assert_eq!(
        source.label().as_deref(),
        Some("Источники · задачи, расписание")
    );
    assert_eq!(n, 4);
    assert!(db.task_blocks(&task_id).unwrap().is_empty());
    assert!(db.task_plan(&task_id).unwrap().deadline_utc.is_none());
    assert_eq!(db.plan_decision(m.id()).unwrap(), PlanDecision::Pending);
    let ops = m.changes().unwrap();
    db.confirm_plan(m.id(), &ops, time::now()).unwrap();
    assert_eq!(
        db.task_blocks(&task_id).unwrap()[0].span.start_utc(),
        at("11:00")
    );
    assert_eq!(
        db.task_plan(&task_id).unwrap().deadline_utc,
        Some(at("18:00"))
    );
    assert!(db.confirm_plan(m.id(), &ops, time::now()).is_err());
    db.undo_plan(m.id(), 3).unwrap();
    assert!(db.task_blocks(&task_id).unwrap().is_empty());
    assert!(db.task_plan(&task_id).unwrap().deadline_utc.is_none());
}
#[test]
fn card_read_requires_current_target_and_search_does_not_send_the_body() {
    use planner_domain::{CardDraft, ChecklistDraft, Title};
    let mut store = db();
    let insert = |db: &mut Store, name: &str, parent_id: Option<String>| {
        db.save_card(CardDraft {
            id: None,
            title: Title::parse(name).unwrap(),
            body_md: "Синее досье. Условие доставки.".into(),
            done: false,
            deadline_utc: None,
            block: None,
            parent_id,
            checklist: vec![ChecklistDraft {
                id: None,
                title: Title::parse("Проверить накладную").unwrap(),
                done: true,
            }],
        })
        .unwrap()
        .task
        .id
    };
    let root = insert(&mut store, "Посылка", None);
    let child = insert(&mut store, "Забрать", Some(root.clone()));
    let mut targets = Draft::default();
    let query = |db: &Store, refs: &mut Draft, args: Value| planner::read(db, refs, args, 0, None);
    assert!(query(&store, &mut targets, json!({"view":"details","target":1})).is_err());
    let ordinary = query(&store, &mut targets, json!({"view":"open","query":"досье"})).unwrap();
    assert_eq!(ordinary["total"], 0);
    let list = query(
        &store,
        &mut targets,
        json!({"view":"open","query":"досье","include_text":true}),
    )
    .unwrap();
    assert_eq!(list["total"], 2);
    assert!(!list.to_string().contains("доставки") && !list.to_string().contains(&child));
    let item = |title: &str| {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["title"] == title)
            .unwrap()["target"]
            .clone()
    };
    let lookup = |title: &str| json!({"view":"details","target":item(title)});
    let top = query(&store, &mut targets, lookup("Посылка")).unwrap();
    assert_eq!(top["subtasks"]["total"], 1);
    assert_eq!(top["subtasks"]["items"][0]["title"], "Забрать");
    assert_eq!(top["checklist"]["items"][0]["done"], true);
    let info = query(&store, &mut targets, lookup("Забрать")).unwrap();
    assert_eq!(info["parent"], "Посылка");
    assert!(info["description"].as_str().unwrap().contains("доставки"));
    assert!(!info.to_string().contains(&root) && !info.to_string().contains(&child));
    store.trash_local(&child).unwrap();
    assert!(query(&store, &mut targets, lookup("Забрать")).is_err());
    assert_eq!(
        query(&store, &mut targets, lookup("Посылка")).unwrap()["subtasks"]["total"],
        0
    );
}

#[test]
fn repeated_call_ids_and_wrong_model_after_permission_do_not_mutate() {
    let db = db();
    let stop = AtomicBool::new(false);
    let mut s = session(&db, &stop);
    s.access = true;
    let result = s.run(
        body(),
        |_, _| Ok(call(1, "read_planner", json!({"view":"open"}))),
        |_| {},
    );
    assert!(result.is_err());
    let pause = session(&db, &stop)
        .run(
            body(),
            |_, _| Ok(call(1, "read_planner", json!({"view":"open"}))),
            |_| {},
        )
        .unwrap();
    let Reply::Access(pause) = pause else {
        panic!()
    };
    let mut other = body();
    other["model"] = json!("other");
    let mut s = session(&db, &stop);
    s.access = true;
    s.resumed = Some(pause);
    assert!(s.run(other, |_, _| panic!(), |_| {}).is_err());
    assert!(db.tasks().unwrap().is_empty());
}

#[test]
fn hidden_tasks_archived_and_private_notes_never_enter_read_results() {
    let mut db = db();
    for (title, allowed, archived) in [
        ("PRIVATE", false, false),
        ("OLD", true, true),
        ("ALLOWED", true, false),
    ] {
        db.save_entry(
            None,
            &EntryText {
                kind: "note".into(),
                title: title.into(),
                body: format!("body-{title}"),
            },
            allowed,
            archived,
        )
        .unwrap();
    }
    create(&mut db, "TRASHED", None);
    db.trash_local(&db.tasks().unwrap()[0].id).unwrap();
    let stop = AtomicBool::new(false);
    let mut s = session(&db, &stop);
    s.access = true;
    let mut n = 0;
    let result = s
        .run(
            body(),
            |b, _| {
                n += 1;
                for blocked in ["PRIVATE", "OLD", "TRASHED"] {
                    assert!(!b.to_string().contains(blocked));
                }
                Ok(match n {
                    1 => call(n, "read_planner", json!({"view":"notes"})),
                    2 => {
                        assert_eq!(feedback(b)["items"][0]["text"], "body-ALLOWED");
                        call(n, "read_planner", json!({"view":"open"}))
                    }
                    _ => {
                        assert_eq!(feedback(b)["total"], 0);
                        answer("ok")
                    }
                })
            },
            |_| {},
        )
        .unwrap();
    assert!(matches!(result,Reply::Text(ref x,_) if x=="ok"));
}
#[test]
fn file_comparison_needs_permission_and_does_not_return_task_titles() {
    let sql = rusqlite::Connection::open_in_memory().unwrap();
    sql.execute_batch("CREATE TABLE tasks(id,title); INSERT INTO tasks VALUES(1,'Первая запись'),(2,'Вторая запись');").unwrap();
    let bytes = sql.serialize(rusqlite::MAIN_DB).unwrap().to_vec();
    let doc = Document::new("a.sqlite", "", bytes).unwrap();
    let stop = AtomicBool::new(false);
    let mut db = db();
    create(&mut db, "Первая запись", None);
    let mut s = session(&db, &stop);
    s.doc = Some(&doc);
    let p = s
        .run(
            body(),
            |_, _| Ok(call(1, "inspect_import", json!({"compare_with_plan":true}))),
            |_| {},
        )
        .unwrap();
    let Reply::Access(p) = p else { panic!() };
    let mut s = session(&db, &stop);
    s.access = true;
    s.doc = Some(&doc);
    s.resumed = Some(p);
    let result = s
        .run(
            body(),
            |b, _| {
                assert_eq!(feedback(b)["comparison"]["visible_matches"], 1);
                assert_eq!(feedback(b)["comparison"]["no_visible_match"], 1);
                assert!(
                    !b.to_string().contains("Первая запись")
                        && !b.to_string().contains("Вторая запись")
                );
                Ok(answer("ok"))
            },
            |_| {},
        )
        .unwrap();
    assert!(
        matches!(result,Reply::Text(_,s) if s.label().unwrap().contains("задачи, проверка импорта"))
    );
    assert_eq!(db.tasks().unwrap().len(), 1);
}

#[test]
fn inspect_then_prepare_5201_rows_no_raw_upload_without_confirm() {
    let sql = rusqlite::Connection::open_in_memory().unwrap();
    sql.execute_batch("CREATE TABLE tasks(id,title,parent_id,done,token);WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<5201) INSERT INTO tasks SELECT i,'TaskSECRET'||i,CASE WHEN i%5=0 THEN i-1 END,i%4=0,'NEVER' FROM n;").unwrap();
    let bytes = sql.serialize(rusqlite::MAIN_DB).unwrap().to_vec();
    let doc = Document::new("source-private.sqlite", "", bytes).unwrap();
    let stop = AtomicBool::new(false);
    let mut db = db();
    let mut s = session(&db, &stop);
    s.doc = Some(&doc);
    let mut n = 0;
    let reply = s
        .run(
            body(),
            |b, _| {
                n += 1;
                let wire = b["input"].to_string();
                for secret in ["TaskSECRET", "NEVER", "source-private", "file_data"] {
                    assert!(!wire.contains(secret));
                }
                Ok(match n {
                    1 => {
                        assert!(wire.contains("tasks"));
                        call(
                            n,
                            "read_tables",
                            json!({"queries":[{"table":1,"op":"count"}]}),
                        )
                    }
                    2 => {
                        assert_eq!(feedback(b)["results"][0]["rows"][0][0], 5201);
                        call(n, "inspect_import", json!({}))
                    }
                    3 => {
                        let total = feedback(b);
                        assert_eq!(total["tasks"], 5201);
                        assert_eq!(total["children"], 1040);
                        assert_eq!(total["done"], 1300);
                        call(n, "prepare_import", json!({}))
                    }
                    _ => panic!(),
                })
            },
            |_| {},
        )
        .unwrap();
    let Reply::Import(batch, false) = reply else {
        panic!()
    };
    assert_eq!(batch.to_add(), 5201);
    assert!(db.tasks().unwrap().is_empty());
    assert_eq!(batch.apply(&mut db).unwrap(), (5201, 0));
    let r = batch.receipt(&db).unwrap().unwrap();
    assert_eq!(db.imported_ids(r.id).unwrap().len(), 5201);
    assert_eq!(preview(&doc, &stop, &db).unwrap().to_add(), 0);
    let mut t = Turn::transfer(
        "разбери".into(),
        doc.label.clone(),
        Scope::default(),
        &r,
        true,
        false,
    );
    let mut prior = Turn::transfer(
        "распланируй".into(),
        doc.label.clone(),
        Scope::default(),
        &r,
        true,
        true,
    );
    prior.refresh(&db);
    assert!(prior.answer.contains("Добавлено ранее") && prior.can_continue(Scope::default()));
    assert_eq!(batch.compare_visible(&db).unwrap()["visible_matches"], 5201);
    assert!(t.answer.contains("5201"));
    assert!(t.can_continue(Scope::default()));
    create(&mut db, "Внешняя встреча", Some(("11:00", "12:00")));
    let mut targets = Draft::default();
    let group = t.meta.receipt;
    let shown = planner::read(
        &db,
        &mut targets,
        json!({"view":"open","from_import":true,"limit":2}),
        time::now(),
        group,
    )
    .unwrap();
    assert_eq!(shown["total"], 3901);
    assert_eq!(shown["more"], true);
    let schedule=planner::read(&db,&mut targets,json!({"view":"agenda","from_import":true,"from":"2090-06-03 10:00","until":"2090-06-03 13:00"}),time::now(),group).unwrap();
    assert_eq!(schedule["total"], 0);
    assert_eq!(schedule["free"]["total"], 2);
    assert!(!schedule.to_string().contains("Внешняя встреча"));
    db.set_import_trash(&r).unwrap();
    prior.refresh(&db);
    assert!(!prior.can_continue(Scope::default()));
    assert_eq!(batch.compare_visible(&db).unwrap()["visible_matches"], 0);
    assert!(planner::read(
        &db,
        &mut targets,
        json!({"view":"open","from_import":true}),
        time::now(),
        group
    )
    .is_err());
    t.refresh(&db);
    assert!(t.answer.contains("отменён"));
    assert!(!t.can_continue(Scope::default()));
    assert!(!t.answer.contains("завершён"));
}
#[test]
fn disabled_sources_dont_leak_from_history_or_unlock_on_restart() {
    let scope = Scope {
        file: Scope::fresh(),
        planner: Scope::fresh(),
    };
    let bytes = snapshot_with(
        "a",
        &[],
        "question",
        "secret file",
        "PRIVATE",
        None,
        Meta {scope,..Meta::default()},
    )
    .unwrap();
    let saved = std::str::from_utf8(&bytes).unwrap();
    assert!(restore("b", saved).is_none());
    let history = restore("a", saved).unwrap();
    assert_eq!(context_for(&history, scope)[0].1, "PRIVATE");
    for new in [
        Scope::default(),
        Scope {
            file: None,
            ..scope
        },
        Scope {
            planner: None,
            ..scope
        },
        Scope {
            planner: Scope::fresh(),
            ..scope
        },
        Scope {
            file: Scope::fresh(),
            ..scope
        },
    ] {
        assert!(context_for(&history, new).is_empty());
    }
}

#[test]
fn unfamiliar_schema_recovered_without_allowing_unknown_or_hidden_columns() {
    let sql = rusqlite::Connection::open_in_memory().unwrap();
    sql.execute_batch("CREATE TABLE slips(seq,subject,belongs,memo_text,finished_flag,dead,is_deleted,secret);INSERT INTO slips VALUES (1,'Корень',NULL,'Подробности',1,'2090-06-03',0,'SECRET'),(2,'Потомок',1,NULL,0,NULL,0,NULL),(3,'Удалено',NULL,NULL,NULL,NULL,1,NULL);").unwrap();
    let bytes = sql.serialize(rusqlite::MAIN_DB).unwrap().to_vec();
    let doc = Document::new("private.sqlite", "", bytes).unwrap();
    let stop = AtomicBool::new(false);
    let mut db = db();
    let mut s = session(&db, &stop);
    s.doc = Some(&doc);
    let mut n = 0;
    let reply=s.run(body(),|b,_|{
        n+=1;
        assert!(!b["input"].to_string().contains("SECRET"));
        Ok(match n{
            1=>call(n,"prepare_import",json!({})),
            2=>{assert!(feedback(b)["error"].is_string());call(n,"inspect_import",json!({"mapping":{"table":1,"title":"secret"}}))},
            3=>{assert!(feedback(b)["error"].is_string());call(n,"inspect_import",json!({"mapping":{"table":1,"id":"seq","title":"subject","body":"memo_text","parent":"belongs","done":"finished_flag","deadline":"dead"}}))},
            4=>{let stats=feedback(b);assert_eq!(stats["tasks"],2);assert_eq!(stats["children"],1);assert_eq!(stats["skipped"],1);assert_eq!(stats["deadlines"],1);call(n,"prepare_import",json!({}))},
            _=>panic!()
        })
    },|_|{}).unwrap();
    let Reply::Import(batch, false) = reply else {
        panic!()
    };
    assert!(batch.preview.contains("Поля выбрал агент"));
    assert!(batch.preview.contains("subject"));
    assert!(db.tasks().unwrap().is_empty());
    assert_eq!(batch.apply(&mut db).unwrap(), (2, 0));
    let tasks = db.tasks().unwrap();
    assert_eq!(tasks[0].body_md, "Подробности");
    assert_eq!(tasks[1].parent_id.as_ref(), Some(&tasks[0].id));
    assert!(tasks[0].done);
}
#[test]
fn refused_calls_cancel_and_budget_never_open_review_or_mutate() {
    let db = db();
    let stop = AtomicBool::new(false);
    let goal = json!({"actions":[{"op":"create","title":"нет"}]});
    let ask = |c: Completion| {
        let mut c = Some(c);
        session(&db, &stop).run(body(), |_, _| Ok(c.take().unwrap()), |_| {})
    };
    for name in [
        "run_shell",
        "execute_sql",
        "prepare_import",
        "read_tables",
        "inspect_import",
    ] {
        assert!(ask(call(0, name, json!({}))).is_err());
    }
    let mut incomplete = call(0, "propose_plan", goal.clone());
    incomplete.output[1]["status"] = json!("incomplete");
    assert!(ask(incomplete).is_err());
    let mut many = call(0, "propose_plan", goal.clone());
    many.output.push(many.output[1].clone());
    assert!(ask(many).is_err());
    assert!(ask(answer("ok<dayvector>[{}]</dayvector>")).is_err());
    let mut n = 0;
    let mut s = session(&db, &stop);
    s.access = true;
    let err = s.run(
        body(),
        |b, _| {
            n += 1;
            if n > MAX_STEPS {
                assert_eq!(b["tool_choice"], "none");
            }
            Ok(call(n, "read_planner", json!({"view":"open"})))
        },
        |_| {},
    );
    assert!(err.is_err());
    assert_eq!(n, MAX_STEPS + 1);
    let cancelled = session(&db, &stop).run(
        body(),
        |_, _| {
            stop.store(true, Ordering::Release);
            Ok(call(1, "propose_plan", goal.clone()))
        },
        |_| {},
    );
    assert!(matches!(cancelled, Err(STOPPED)));
    assert!(db.tasks().unwrap().is_empty());
}
