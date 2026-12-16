#[cfg(not(target_os = "android"))]
fn main() -> planner_local_store::StoreResult<()> {
    use dayvector_sync_client::{subtasks::Subtasks, sync, HttpsTrust, Replica, SyncApi};
    use planner_domain::{CardDraft, ChecklistDraft, TimeSpan, Title};
    use planner_local_store::Store;
    use rusqlite::Connection;
    use serde_json::json;
    use std::{fs, path::Path};
    use uuid::Uuid;

    let args: Vec<_> = std::env::args().collect();
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or("missing test argument");
    let command = arg(1)?;
    let path = Path::new(arg(2)?);
    let mut store = Store::open(path)?;
    let draft = |id, parent_id, title: &str| -> planner_local_store::StoreResult<CardDraft> {
        Ok(CardDraft { id, parent_id, title: Title::parse(title)?, done:false, body_md:"Заметка".into(),
                       deadline_utc:None, block:None, checklist:vec![] })
    };
    match command {
        "choice" => {
            let id=arg(3)?;
            let review=store.child_review(id)?;
            match arg(4)? {
                "show"=>println!("{}",json!({"resave":store.child_resave_needed(id)?,
                    "local":review.as_ref().map(|v|&v.local),"server":review.as_ref().map(|v|&v.server)})),
                which @ ("mine"|"server") => {
                    use planner_local_store::ConflictChoice::*;
                    store.resolve_child(&review.ok_or("no review")?,if which=="mine"{KeepLocalEdit}else{TakeServer})?;
                }
                _ => return Err("choice".into()),
            }
        }
        "resave" => {
            let current=store.task_plan(arg(3)?)?;
            let mut same=draft(Some(current.task.id.clone()), current.task.parent_id.clone(), &current.task.title)?;
            same.done=current.task.done;
            same.body_md=current.task.body_md.clone();
            same.deadline_utc=current.deadline_utc;
            same.block=current.block.as_ref().map(|b| b.span);
            for item in &current.checklist {
                same.checklist.push(ChecklistDraft {
                    id:Some(item.id.clone()), title:Title::parse(&item.title)?,done:item.done
                });
            }
            store.save_card_checked(same,Some(&current))?;
        }
        "revise" => {
            let current = store.task_plan(arg(3)?)?;
            let mut edit = draft(Some(current.task.id.clone()), current.task.parent_id.clone(), arg(4)?)?;
            edit.body_md = "https://example.org/changed".into();
            edit.done = true;
            edit.deadline_utc = Some(1_900_000_000);
            edit.block = Some(TimeSpan::new(1_899_996_000, 1_899_999_600)?);
            for i in &current.checklist {
                edit.checklist.push(ChecklistDraft {
                    id:Some(i.id.clone()), title: Title::parse(&i.title)?, done:!i.done
                });
            }
            edit.checklist.push(ChecklistDraft{id:None,title:Title::parse("Сдать")?,done:false});
            store.save_card_checked(edit, Some(&current))?;
        }
        "save-root" => {
            let root = store.save_card(draft(None, None, arg(3)?)?)?;
            println!("{}", json!({"id":root.task.id}));
        }
        "seed" => {
            store.enable_sync()?;
            let root = store.save_card(draft(None,None,"Корень")?)?;
            let child = store.save_card(draft(None,Some(root.task.id.clone()),"Первая версия")?)?;
            println!("{}", json!({"root":root.task.id,"child":child.task.id}));
        }
        "seed-rich" => {
            store.enable_sync()?;
            let root = store.save_card(draft(None,None,"Корень")?)?;
            let mut card = draft(None,Some(root.task.id.clone()),"Полная подзадача")?;
            card.done = true;
            card.deadline_utc = Some(1_797_559_800);
            card.block = Some(TimeSpan::new(1_797_552_600,1_797_555_000)?);
            card.checklist = vec![
                ChecklistDraft { id:None, title:Title::parse("Первый")?, done:true },
                ChecklistDraft { id:None, title:Title::parse("Второй")?, done:false },
            ];
            let child = store.save_card(card)?;
            Connection::open(path)?.execute("INSERT INTO time_blocks VALUES (?1,?2,?3,?4)",
                rusqlite::params![Uuid::new_v4().to_string(),&child.task.id,1_797_563_400,1_797_565_800])?;
            println!("{}", json!({"root":root.task.id,"child":child.task.id}));
        }
        "edit" => { store.save_card(draft(Some(arg(3)?.into()),Some(arg(4)?.into()),"Моя правка")?)?; }
        "init" => { store.enable_sync()?; }
        "legacy" | "cycle" | "send" | "receive" | "receive-full" => {
            let url = arg(3)?;
            if !url.starts_with("https://localhost:") && !url.starts_with("https://127.0.0.1:") {
                return Err("test driver uses loopback HTTPS only".into());
            }
            let pem = fs::read(arg(5)?)?;
            let token_path = arg(4)?;
            let credential = || Ok(fs::read_to_string(token_path)?);
            let trust = HttpsTrust::CustomCaOnly(&pem);
            if command == "legacy" {
                let mut legacy = Replica::open_embedded(path)?;
                sync(&mut legacy,&SyncApi::https(url,trust,credential)?)?;
                store.project_sync()?;
            } else if command == "cycle" {
                let summary = Store::sync_configured(path, &SyncApi::https(url,trust,credential)?)?;
                println!("{}",json!({"supported":summary.subtask_supported,
                    "sent":summary.subtask_sent,"received":summary.subtask_received,
                    "pending":summary.subtask_pending}));
            } else {
                let device: String = Connection::open(path)?.query_row(
                    "SELECT device_id FROM replica WHERE singleton=1", [], |r|r.get(0))?;
                let transport = SyncApi::https(url,trust,credential)?;
                let negotiated = if command == "receive-full" {
                    Subtasks::negotiate_full(&transport,Uuid::parse_str(&device)?)?
                } else {
                    Subtasks::negotiate(&transport,Uuid::parse_str(&device)?)?
                };
                let Some(api) = negotiated else { return Err("server did not negotiate requested subtask capability".into()); };
                if command == "send" {
                    let ack = store.send_subtask_create(&api,arg(6)?)?;
                    println!("{}",json!({"receipt":ack}));
                } else {
                    let (count,more) = store.receive_subtasks(&api)?;
                    println!("{}",json!({"count":count,"more":more}));
                }
            }
        }
        _ => return Err("unknown test command".into()),
    }
    Ok(())
}

#[cfg(target_os = "android")]
fn main() {}
