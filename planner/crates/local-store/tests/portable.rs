use planner_domain::{CardDraft, ChecklistDraft, TimeSpan, Title};
use planner_local_store::{PortableCounts, PortableImport, Store, PORTABLE_LIMIT};
use planner_mod_contract::Permission;
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use uuid::Uuid;

fn temporary() -> PathBuf {
    std::env::temp_dir().join(format!("dayvector-portable-{}.sqlite", Uuid::new_v4()))
}
fn local() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}

fn task(parent_id: Option<String>) -> CardDraft {
    CardDraft {
        id: None,
        parent_id,
        title: Title::parse("Подготовить смету 📝").unwrap(),
        body_md: "Ссылка: [пример](https://example.org)\nВторая строка".into(),
        done: true,
        deadline_utc: Some(1800001000),
        block: Some(TimeSpan::new(1800000000, 1800000200).unwrap()),
        checklist: vec![
            ChecklistDraft {
                id: None,
                title: Title::parse("Второй шаг").unwrap(),
                done: false,
            },
            ChecklistDraft {
                id: None,
                title: Title::parse("Первый шаг").unwrap(),
                done: true,
            },
        ],
    }
}

#[test]
fn json_roundtrip_reopen_preserves_hierarchy_all_blocks_and_disabled_mod_not_sync_or_grants() {
    let src = temporary();
    let mut source = Store::open(&src).unwrap();
    let parent = source.save_card(task(None)).unwrap();
    let child = source
        .save_card(task(Some(parent.task.id.clone())))
        .unwrap();
    let id = &child.task.id;
    source
        .schedule(id, TimeSpan::new(1800000300, 1800000400).unwrap())
        .unwrap();
    let window = TimeSpan::new(1, 1900000000).unwrap();
    let blocks = source.blocks_between(window).unwrap();
    let package = include_bytes!("../../mod-contract/tests/fixtures/review.dvmod");
    let name = "org.example.review";
    source
        .add_local_mod_package(
            package,
            &BTreeSet::from([
                Permission::OwnWrite,
                Permission::TaskCard,
                Permission::OwnAction,
            ]),
        )
        .unwrap();
    source.apply_local_mod_action(id, name, "review").unwrap();
    source.set_local_mod_enabled(name, false).unwrap();
    source.enable_sync().unwrap();
    let old = Connection::open(&src).unwrap();
    let device: String = old
        .query_row("SELECT device_id FROM replica", [], |r| r.get(0))
        .unwrap();
    old.execute(
        "UPDATE replica SET cursor='Bearer CANARY',generation='GENERATION_CANARY'",
        [],
    )
    .unwrap();
    let archive = source.export_portable().unwrap();
    assert_eq!(Store::export_existing_portable(&src).unwrap(), archive);
    let s = std::str::from_utf8(&archive).unwrap();
    assert!(!s.contains(&device) && !s.contains("CANARY"));
    assert!(s.contains("Подготовить смету"));
    let p = PortableImport::preview(&archive).unwrap();
    let expected = PortableCounts {
        knowledge: 0,
        tasks: 2,
        children: 1,
        blocks: 3,
        deadlines: 2,
        checklist: 4,
        mod_values: 1,
        skipped_blank_lines: 0,
    };
    assert_eq!(p.counts(), expected);
    let dest = temporary();
    let mut restore = Store::open(&dest).unwrap();
    assert_eq!(restore.import_portable(&p).unwrap(), expected);
    assert!(restore.import_portable(&p).is_err());
    drop(restore);
    let mut check = Store::open(&dest).unwrap();
    assert_eq!(check.task_plan(id).unwrap(), child);
    assert_eq!(check.task_plan(&parent.task.id).unwrap(), parent);
    assert_eq!(check.blocks_between(window).unwrap(), blocks);
    assert!(!check.sync_enabled().unwrap());
    assert_eq!(check.queued_sync_operations().unwrap(), 0);
    assert_eq!(
        check.local_mod_value(id, name, "reviewed").unwrap(),
        Some(serde_json::json!(true))
    );
    let mods = check.local_mods().unwrap();
    assert!(!mods[0].enabled && mods[0].granted.is_empty());
    assert!(check.apply_local_mod_action(id, name, "review").is_err());
    assert_eq!(check.export_portable().unwrap(), archive);
    drop((source, old, check));
    std::fs::remove_file(src).unwrap();
    std::fs::remove_file(dest).unwrap();
}

#[test]
fn plain_text_explicit_utf8_preview_is_the_confirmed_snapshot() {
    let mut b = "\u{feff}  Выучить Rust \r\n\n 03/04/05: оставить как текст  "
        .as_bytes()
        .to_vec();
    let p = PortableImport::preview_lines(&b).unwrap();
    b.fill(0);
    assert_eq!(
        p.titles().collect::<Vec<_>>(),
        ["Выучить Rust", "03/04/05: оставить как текст"]
    );
    assert_eq!(p.counts().skipped_blank_lines, 1);
    let mut dest = local();
    dest.import_portable(&p).unwrap();
    let rows = dest.tasks().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(dest.task_plan(&rows[1].id).unwrap().deadline_utc, None);
    assert!(dest.import_portable(&p).is_err());
    assert!(PortableImport::preview_lines(&[0xff]).is_err());
    assert!(PortableImport::preview_lines(b"\n \n").is_err());
    assert!(PortableImport::preview_lines(b"test\0unsafe").is_err());
}

#[test]
fn malformed_oversized_corrupt_or_wrong_version_refused() {
    let mut src = local();
    src.save_card(task(None)).unwrap();
    let s = String::from_utf8(src.export_portable().unwrap()).unwrap();
    for bad in [
        s.replace("смету", "схему"),
        s.replace("dayvector.local.v1", "dayvector.local.v2"),
        s.replacen('{', r#"{"token":"unknown","#, 1),
        s[..s.len() - 1].to_owned(),
    ] {
        assert!(PortableImport::preview(bad.as_bytes()).is_err());
    }
    assert!(PortableImport::preview(&vec![b' '; PORTABLE_LIMIT + 1]).is_err());
}

#[test]
fn failure_while_inserting_checklist_rolls_back_every_row_and_reopen() {
    let mut src = local();
    src.save_card(task(None)).unwrap();
    let p = PortableImport::preview(&src.export_portable().unwrap()).unwrap();
    let path = temporary();
    let mut dest = Store::open(&path).unwrap();
    Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER fail_check BEFORE INSERT ON checklist_items BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert!(dest.import_portable(&p).is_err());
    drop(dest);
    let mut dest = Store::open(&path).unwrap();
    assert!(dest.tasks().unwrap().is_empty());
    assert!(dest
        .blocks_between(TimeSpan::new(1, 1900000000).unwrap())
        .unwrap()
        .is_empty());
    dest.enable_sync().unwrap();
    assert!(dest
        .import_portable(&p)
        .unwrap_err()
        .to_string()
        .contains("пустую"));
    drop(dest);
    std::fs::remove_file(path).unwrap();
}

fn rehash(payload: &str) -> Vec<u8> {
    let hash: String = ring::digest::digest(&ring::digest::SHA256, payload.as_bytes())
        .as_ref()
        .iter()
        .map(|a| format!("{a:02x}"))
        .collect();
    format!(r#"{{"format":"dayvector.local.v1","sha256":"{hash}","data":{payload}}}"#).into_bytes()
}

#[test]
fn valid_checksum_does_not_authorize_missing_duplicate_or_cyclic_entities() {
    let mut local = local();
    let parent = local.save_card(task(None)).unwrap().task.id;
    let child = local.save_card(task(Some(parent.clone()))).unwrap().task.id;
    let archive = String::from_utf8(local.export_portable().unwrap()).unwrap();
    let (_, data) = archive.split_once(",\"data\":").unwrap();
    let data = data.strip_suffix('}').unwrap();
    let cycle = data.replacen(
        r#""parent_id":null"#,
        &format!(r#""parent_id":"{child}""#),
        1,
    );
    assert!(PortableImport::preview(&rehash(&cycle))
        .err()
        .unwrap()
        .to_string()
        .contains("Цикл"));

    for broken in [
        data.replacen(
            &format!(r#""parent_id":"{parent}""#),
            &format!(r#""parent_id":"{}""#, Uuid::new_v4()),
            1,
        ),
        data.replace(
            &format!(r#""id":"{child}""#),
            &format!(r#""id":"{parent}""#),
        ),
        data.replacen(r#","deadline_utc":1800001000"#, "", 1),
        data.replace(
            r#""manifests":[]"#,
            &format!(r#""manifests":[{}]"#, [r#""""#; 33].join(",")),
        ),
    ] {
        assert_ne!(data, &broken);
        assert!(PortableImport::preview(&rehash(&broken)).is_err());
    }
}

#[test]
fn new_card_between_preview_and_confirm_is_never_changed() {
    let preview = PortableImport::preview_lines("Восстановить".as_bytes()).unwrap();
    let mut dest = local();
    let keep = dest.save_card(task(None)).unwrap();
    assert!(dest.import_portable(&preview).is_err());
    assert_eq!(dest.tasks().unwrap(), std::slice::from_ref(&keep.task));
    assert_eq!(dest.task_plan(&keep.task.id).unwrap(), keep);
}
