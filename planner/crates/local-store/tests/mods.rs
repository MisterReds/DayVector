use planner_domain::{Command, Title};
use planner_local_store::Store;
use planner_mod_contract::Permission;
use serde_json::json;
use std::collections::BTreeSet;

const REVIEW: &[u8] = include_bytes!("../../mod-contract/tests/fixtures/review.dvmod");
const ID: &str = "org.example.review";

#[test]
fn revoked_permissions_survive_reactivation_and_restart_without_clearing_data() {
    let file = std::env::temp_dir().join(format!("planner-mod-{}.sqlite", uuid::Uuid::new_v4()));
    let mut store = Store::open(&file).unwrap();
    let first = store
        .apply(Command::Add(Title::parse("Первая").unwrap()))
        .unwrap()[0]
        .id
        .clone();
    let second = store
        .apply(Command::Add(Title::parse("Вторая").unwrap()))
        .unwrap()[1]
        .id
        .clone();
    let approved = BTreeSet::from([
        Permission::TaskCard,
        Permission::OwnAction,
        Permission::OwnWrite,
    ]);
    store.add_local_mod_package(REVIEW, &approved).unwrap();
    store.apply_local_mod_action(&first, ID, "review").unwrap();
    assert_eq!(
        store.local_mod_value(&first, ID, "reviewed").unwrap(),
        Some(json!(true))
    );
    assert_eq!(
        store.local_mod_value(&second, ID, "reviewed").unwrap(),
        None
    );
    assert!(store
        .apply_local_mod_action("another-task", ID, "review")
        .is_err());
    store.set_local_mod_enabled(ID, false).unwrap();
    assert!(store.apply_local_mod_action(&second, ID, "review").is_err());
    store.set_local_mod_enabled(ID, true).unwrap();
    store
        .revoke_local_mod_grant(ID, Permission::OwnWrite)
        .unwrap();
    drop(store);
    let mut store = Store::open(&file).unwrap();
    store.add_local_mod_package(REVIEW, &approved).unwrap();
    assert!(store.apply_local_mod_action(&second, ID, "review").is_err());
    assert_eq!(
        store.local_mod_value(&first, ID, "reviewed").unwrap(),
        Some(json!(true))
    );
    assert_eq!(
        store.local_mod_value(&second, ID, "reviewed").unwrap(),
        None
    );
    drop(store);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn mod_updates_and_one_step_rollback_preserve_latest_grants_and_values() {
    const NEXT: &[u8] = include_bytes!("fixtures/mod-upgrade/compatible.dvmod");
    const REJECTED: [&[u8]; 5] = [
        include_bytes!("fixtures/mod-upgrade/same.dvmod"),
        include_bytes!("fixtures/mod-upgrade/foreign.dvmod"),
        include_bytes!("fixtures/mod-upgrade/host.dvmod"),
        include_bytes!("fixtures/mod-upgrade/field.dvmod"),
        include_bytes!("fixtures/mod-upgrade/grant.dvmod"),
    ];
    let file = std::env::temp_dir().join(format!(
        "planner-mod-update-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let mut store = Store::open(&file).unwrap();
    let first = store
        .apply(Command::Add(Title::parse("Первая").unwrap()))
        .unwrap()[0]
        .id
        .clone();
    let second = store
        .apply(Command::Add(Title::parse("Другая").unwrap()))
        .unwrap()[1]
        .id
        .clone();
    let approved = BTreeSet::from([
        Permission::TaskCard,
        Permission::OwnAction,
        Permission::OwnWrite,
    ]);
    let next =
        planner_mod_contract::ModPackage::read(NEXT, &planner_mod_contract::HOST_API).unwrap();
    assert_eq!(
        store.preview_local_mod_import(next.manifest()).unwrap(),
        None
    );
    store.add_local_mod_package(REVIEW, &approved).unwrap();
    assert_eq!(
        store
            .preview_local_mod_import(next.manifest())
            .unwrap()
            .as_deref(),
        Some("1.0.0")
    );
    assert_eq!(store.previous_local_mod_version(ID).unwrap(), None);
    store.apply_local_mod_action(&first, ID, "review").unwrap();
    for bad in REJECTED {
        assert!(store.update_local_mod_package(ID, "1.0.0", bad).is_err());
    }
    assert!(store.update_local_mod_package(ID, "0.9.0", NEXT).is_err());
    assert!(store.rollback_local_mod(ID, "1.0.0").is_err());
    assert_eq!(store.local_mods().unwrap()[0].version, "1.0.0");
    assert_eq!(
        store.local_mod_buttons(&first).unwrap()[0].label,
        "Проверено"
    );

    // Simulate upgrading a v13 database containing live data.
    drop(store);
    let old = rusqlite::Connection::open(&file).unwrap();
    old.execute_batch("DROP TABLE subtask_superseded; DROP TABLE subtask_decisions; DROP TABLE subtask_reviews; DROP TABLE subtask_local_edits; DROP TABLE subtask_edits; DROP TABLE subtask_update_receive; DROP TABLE local_mod_previous; PRAGMA user_version=13;")
        .unwrap();
    drop(old);
    let mut store = Store::open(&file).unwrap();
    assert_eq!(
        store.local_mod_value(&first, ID, "reviewed").unwrap(),
        Some(json!(true))
    );
    let injector = rusqlite::Connection::open(&file).unwrap();
    injector
        .execute_batch(
            "CREATE TRIGGER fixture_reject_activation BEFORE UPDATE OF manifest ON local_mods
         BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
        )
        .unwrap();
    assert!(store.update_local_mod_package(ID, "1.0.0", NEXT).is_err());
    assert_eq!(store.local_mods().unwrap()[0].version, "1.0.0");
    assert!(store.rollback_local_mod(ID, "1.0.0").is_err());
    injector
        .execute_batch("DROP TRIGGER fixture_reject_activation;")
        .unwrap();
    drop(injector);
    store.update_local_mod_package(ID, "1.0.0", NEXT).unwrap();
    assert_eq!(
        store.previous_local_mod_version(ID).unwrap().as_deref(),
        Some("1.0.0")
    );
    assert!(store.preview_local_mod_import(next.manifest()).is_err());
    assert_eq!(
        store.local_mod_buttons(&first).unwrap()[0].label,
        "Review v2"
    );
    // Rejected updates must not replace the saved rollback record.
    assert!(store
        .update_local_mod_package(ID, "1.1.0", REJECTED[3])
        .is_err());
    assert!(store.rollback_local_mod(ID, "1.0.0").is_err());
    store
        .revoke_local_mod_grant(ID, Permission::OwnWrite)
        .unwrap();
    store.set_local_mod_enabled(ID, false).unwrap();
    drop(store);
    let mut store = Store::open(&file).unwrap();
    store.rollback_local_mod(ID, "1.1.0").unwrap();
    let info = store.local_mods().unwrap().pop().unwrap();
    assert_eq!(info.version, "1.0.0");
    assert!(!info.enabled);
    assert!(!info.granted.contains(&Permission::OwnWrite));
    assert!(store.rollback_local_mod(ID, "1.0.0").is_err());
    store.set_local_mod_enabled(ID, true).unwrap();
    assert!(store.apply_local_mod_action(&second, ID, "review").is_err());
    assert_eq!(
        store.local_mod_value(&first, ID, "reviewed").unwrap(),
        Some(json!(true))
    );
    assert_eq!(
        store.local_mod_value(&second, ID, "reviewed").unwrap(),
        None
    );
    drop(store);
    std::fs::remove_file(file).unwrap();
}
