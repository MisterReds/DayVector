use dayvector_sync_client::{sync_fixture, sync_https, Replica, Result};
use serde_json::{json, Value};
use std::{io::Read, path::Path};
use uuid::Uuid;

fn action_file(path: &str) -> Result<Value> {
    let stream: Box<dyn Read> = if path == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(path)?)
    };
    let mut bytes = Vec::new();
    stream.take(32 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 32 * 1024 {
        return Err("command input exceeds 32 KiB".into());
    }
    let value = serde_json::from_slice(&bytes).map_err(|_| "action input is not valid JSON")?;
    Ok(value)
}

fn run() -> Result<Value> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, db, path] if cmd == "enqueue" => {
            let action = action_file(path)?;
            let op_id = Replica::open(Path::new(db))?.enqueue(action)?;
            Ok(json!({ "op_id": op_id, "state": "pending" }))
        }
        [cmd, db, op_id, path] if cmd == "replace-conflict" => {
            let action = action_file(path)?;
            let replacement = Replica::open(Path::new(db))?.resolve(Uuid::parse_str(op_id)?, action)?;
            Ok(json!({ "op_id": replacement, "state": "pending" }))
        }
        [cmd, db] if cmd == "show" => {
            let replica = Replica::open(Path::new(db))?;
            Ok(json!({ "cards": replica.cards()?, "cursor": replica.cursor()?, "outbox": replica.outbox()? }))
        }
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        [cmd, db, path] if cmd == "enqueue-hierarchy-fixture" => {
            let op = dayvector_sync_client::hierarchy_fixture::enqueue(
                &mut Replica::open(Path::new(db))?, action_file(path)?)?;
            Ok(json!({"op_id":op}))
        }
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        [cmd, db] if cmd == "show-hierarchy-fixture" => {
            dayvector_sync_client::hierarchy_fixture::show(&mut Replica::open(Path::new(db))?)
        }
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        [cmd, db, addr, token] if cmd == "sync-hierarchy-fixture" => {
            dayvector_sync_client::hierarchy_fixture::run(
                &mut Replica::open(Path::new(db))?, addr.parse()?, Path::new(token))
        }
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        [cmd, db, origin, token, ca] if cmd == "sync-hierarchy-https-fixture" => {
            dayvector_sync_client::hierarchy_fixture::run_https(
                &mut Replica::open(Path::new(db))?, origin, Path::new(token), Path::new(ca))
        }
        [cmd, db, addr, token_file] if cmd == "sync-fixture" => {
            let report = sync_fixture(Path::new(db), addr.parse()?, Path::new(token_file))?;
            Ok(serde_json::to_value(report)?)
        }
        [cmd, db, origin, token_file] if cmd == "sync-https" => {
            let report = sync_https(Path::new(db), origin, Path::new(token_file), None)?;
            Ok(serde_json::to_value(report)?)
        }
        [cmd, db, origin, token_file, ca_file] if cmd == "sync-https" => {
            let report = sync_https(Path::new(db), origin, Path::new(token_file), Some(Path::new(ca_file)))?;
            Ok(serde_json::to_value(report)?)
        }
        _ => Err("usage: dayvector-sync-client {enqueue DB ACTION-FILE|- | show DB | sync-fixture DB LOOPBACK:PORT TOKEN-FILE | sync-https DB HTTPS-ORIGIN TOKEN-FILE [CA-PEM] | replace-conflict DB OP_ID ACTION-FILE|-}".into()),
    }
}

fn main() {
    match run() {
        Ok(report) => println!("{report}"),
        Err(err) => {
            eprintln!("DayVector sync: {err}");
            std::process::exit(1);
        }
    }
}
