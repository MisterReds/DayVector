#[cfg(all(debug_assertions, not(target_os = "android")))]
fn main() -> planner_local_store::StoreResult<()> {
    use dayvector_sync_client::hierarchy_fixture::NegotiatedCreate;
    use planner_domain::{CardDraft, Title};
    use planner_local_store::Store;
    use serde_json::json;
    use std::path::Path;

    let args: Vec<_> = std::env::args().collect();
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or("missing fixture argument");
    let command = arg(1)?;
    let path = Path::new(arg(2)?);
    if !matches!(command, "seed" | "edit" | "send") { return Err("unknown fixture action".into()); }
    // Negotiate before even opening (and potentially migrating) the local database.
    let network = if command == "send" {
        let origin = arg(3)?;
        if !origin.starts_with("https://localhost:") && !origin.starts_with("https://127.0.0.1:") {
            return Err("fixture requires a loopback HTTPS origin".into());
        }
        Some(NegotiatedCreate::https(origin, Path::new(arg(4)?), Path::new(arg(5)?))?)
    } else { None };
    let mut store = Store::open(path)?;
    let draft = |id, parent_id, title: &str| -> planner_local_store::StoreResult<CardDraft> {
        Ok(CardDraft { id, parent_id, title: Title::parse(title)?, done: false,
            body_md: "Тестовая заметка".into(), deadline_utc: None, block: None, checklist: vec![] })
    };
    if command == "seed" {
        store.enable_sync()?;
        let root = store.save_card(draft(None, None, "Корень")?)?;
        let child = store.save_card(draft(None, Some(root.task.id.clone()), "Первая версия")?)?;
        println!("{}", json!({"root":root.task.id,"child":child.task.id}));
    } else if command == "edit" {
        store.save_card(draft(Some(arg(3)?.into()), Some(arg(4)?.into()), "Локальная правка")?)?;
    } else if let Some(network) = network {
        let op = arg(6)?;
        // Port is stable for the two send attempts. Replica label is a synthetic non-secret.
        let scope = format!("{}/{}:fixture-replica-a", arg(3)?, network.generation());
        if let Some(wire) = store.freeze_subtask_create(op, &scope, |plan| {
            let body = serde_json::to_vec(&json!({"op_id":op, "task_id":plan.task.id,
                "parent_id":plan.task.parent_id, "title":plan.task.title, "body_md":plan.task.body_md}))?;
            if body.len() > 32 * 1024 { return Err("fixture command too large".into()); }
            Ok(body)
        })? {
            let receipt = network.submit(&wire)?;
            store.complete_subtask_create(op, &scope, &wire, &receipt)?;
            println!("{}", json!({"receipt":receipt}));
        } else {
            println!("{}", json!({"complete":true}));
        }
    }
    Ok(())
}

#[cfg(not(all(debug_assertions, not(target_os = "android"))))]
fn main() {
    eprintln!("Host debug fixture only.");
    std::process::exit(1);
}
