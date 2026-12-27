use planner_domain::{CardDraft, ChecklistDraft, TimeSpan, Title};
use planner_local_store::{reminders::Edit, EntryText, Labels, PlanningEdit, Store};
use std::path::Path;
fn mem() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}
const PASS: &str = "Длинная тестовая фраза";
const UTC: i64 = 1_800_000_000;
fn task(title: &str) -> CardDraft {
    CardDraft {
        id: None,
        title: Title::parse(title).unwrap(),
        done: false,
        body_md: "Заметка к делу".into(),
        parent_id: None,
        deadline_utc: Some(UTC + 4000),
        block: None,
        checklist: vec![],
    }
}
fn outgoing(db: &mut Store) -> Vec<u8> {
    db.export_vault(PASS, UTC, false).unwrap()
}
fn pull(local: &mut Store, other: &mut Store) {
    let plan = local.preview_vault(outgoing(other), PASS, true).unwrap();
    assert!(plan.report().conflicts.is_empty());
    local.apply_vault(&plan, &[]).unwrap();
}
#[test]
fn full_backup_guarded_roundtrip() {
    let mut a = mem();
    let mut t = task("Звонок");
    t.block = Some(TimeSpan::new(UTC, UTC + 600).unwrap());
    t.checklist = vec![ChecklistDraft {
        id: None,
        title: Title::parse("План").unwrap(),
        done: true,
    }];
    let p = PlanningEdit {
        expected: &[],
        additional: vec![Some(TimeSpan::new(UTC + 700, UTC + 1000).unwrap())],
        labels: Labels::parse("Дом", "утро, отпуск").unwrap(),
    };
    let head = a
        .commit_series_with_reminder(
            t,
            None,
            None,
            p,
            &[false],
            Some(Edit {
                before: None,
                after: Some(10),
            }),
        )
        .unwrap();
    let mut sub = task("Собрать документы");
    sub.parent_id = Some(head.task.id.clone());
    let child = a.save_card(sub).unwrap().task.id;
    a.trash_local(&child).unwrap();
    a.put_draft("new", r#"{"test":"черновик"}"#).unwrap();
    let id = a
        .save_entry(
            None,
            &EntryText {
                kind: "note".into(),
                title: "Дом".into(),
                body: "Личный текст".into(),
            },
            true,
            false,
        )
        .unwrap();
    let bytes = a.export_vault(PASS, UTC, true).unwrap();
    assert!(!bytes
        .windows("Звонок".len())
        .any(|w| w == "Звонок".as_bytes()));
    let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let mut b = Store::open(&path).unwrap();
    assert!(b
        .preview_vault(bytes.clone(), "Неправильный пароль", false)
        .is_err());
    let plan = b.preview_vault(bytes, PASS, false).unwrap();
    let r = plan.report();
    assert!(r.can_restore);
    assert_eq!(
        (r.tasks, r.notes, r.reminders, r.blocks, r.drafts, r.trash),
        (2, 1, 1, 2, 1, 1)
    );
    assert!(b.tasks().unwrap().is_empty());
    b.apply_vault(&plan, &[]).unwrap();
    drop(b);
    let mut b = Store::open(&path).unwrap();
    assert_eq!(a.export_portable().unwrap(), b.export_portable().unwrap());
    assert_eq!(b.drafts().unwrap(), a.drafts().unwrap());
    assert!(b.hidden_tasks().unwrap().contains(&child));
    assert_eq!(b.reminder(&head.task.id).unwrap(), Some(10));
    assert!(!b.entry(&id).unwrap().allowed);
    assert!(
        !b.preview_vault(a.export_vault(PASS, UTC, true).unwrap(), PASS, false)
            .unwrap()
            .report()
            .can_restore
    );
    assert!(b.apply_vault(&plan, &[]).is_err());
    assert_eq!(b.tasks().unwrap().len(), 2);
    drop(b);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn parallel_changes_same_object_and_replay() {
    let (mut a, mut b) = (mem(), mem());
    let id = a.save_card(task("Дело")).unwrap().task.id;
    let first = outgoing(&mut a);
    pull(&mut b, &mut a);
    a.set_completed(&id, true).unwrap();
    let mut edited = task("Изменение на телефоне Б");
    edited.id = Some(id.clone());
    b.save_card(edited).unwrap();
    let b_file = outgoing(&mut b);
    let preview = a.preview_vault(b_file.clone(), PASS, true).unwrap();
    assert_eq!(preview.report().conflicts.len(), 1);
    let conflict = &preview.report().conflicts[0];
    assert_eq!(
        conflict.incoming.matches("Изменение на телефоне Б").count(),
        1
    );
    assert!(conflict.local.contains("Выполнено"));
    assert!(a.apply_vault(&preview, &[]).is_err());
    a.apply_vault(&preview, &[true]).unwrap();
    assert_eq!(a.tasks().unwrap(), b.tasks().unwrap());
    pull(&mut b, &mut a);
    let stale = b.preview_vault(first, PASS, true).unwrap();
    assert_eq!(stale.report().kept, 1);
    b.apply_vault(&stale, &[]).unwrap();
    assert_eq!(a.tasks().unwrap(), b.tasks().unwrap());
    let replay = a.preview_vault(b_file, PASS, true).unwrap();
    assert_eq!(replay.report().unchanged, 1);
    a.apply_vault(&replay, &[]).unwrap();
}
#[test]
fn edit_against_trash_does_not_disappear() {
    let (mut a, mut b) = (mem(), mem());
    let id = a.save_card(task("Созвон")).unwrap().task.id;
    pull(&mut b, &mut a);
    a.trash_local(&id).unwrap();
    b.set_completed(&id, true).unwrap();
    let preview = b.preview_vault(outgoing(&mut a), PASS, true).unwrap();
    assert_eq!(preview.report().conflicts.len(), 1);
    b.apply_vault(&preview, &[false]).unwrap();
    pull(&mut a, &mut b);
    assert!(a.hidden_tasks().unwrap().is_empty());
    assert!(a.task_plan(&id).unwrap().task.done);
    b.trash_local(&id).unwrap();
    pull(&mut a, &mut b);
    assert!(a.hidden_tasks().unwrap().contains(&id));
    b.restore_local(&id).unwrap();
    pull(&mut a, &mut b);
    assert!(a.hidden_tasks().unwrap().is_empty());
}
#[test]
fn prevent_lost_updates_during_review_and_server_replication() {
    let (mut a, mut b) = (mem(), mem());
    let id = a.save_card(task("Задача")).unwrap().task.id;
    pull(&mut b, &mut a);
    a.set_completed(&id, true).unwrap();
    let p = b.preview_vault(outgoing(&mut a), PASS, true).unwrap();
    let mut edit = task("Черновик уже сохранён");
    edit.id = Some(id.clone());
    b.save_card(edit).unwrap();
    assert!(b.apply_vault(&p, &[]).is_err());
    assert!(!b.task_plan(&id).unwrap().task.done);
    b.enable_sync().unwrap();
    assert!(b.export_vault(PASS, UTC, false).is_err());
    assert!(b.preview_vault(outgoing(&mut a), PASS, true).is_err());
    assert!(b.export_vault(PASS, UTC, true).is_ok());
}
#[test]
fn independent_work_and_note_permissions() {
    let (mut a, mut b) = (mem(), mem());
    let id = a
        .save_entry(
            None,
            &EntryText {
                kind: "goal".into(),
                title: "План".into(),
                body: "Начало".into(),
            },
            true,
            false,
        )
        .unwrap();
    a.put_draft("new", "{}").unwrap();
    pull(&mut b, &mut a);
    assert!(b.drafts().unwrap().is_empty());
    assert!(!b.entry(&id).unwrap().allowed);
    let mut content = b.entry(&id).unwrap().content;
    content.body = "Другая версия".into();
    b.save_entry(Some(&b.entry(&id).unwrap()), &content, true, false)
        .unwrap();
    a.save_card(task("А")).unwrap();
    b.save_card(task("Б")).unwrap();
    pull(&mut a, &mut b);
    assert!(!a.entry(&id).unwrap().allowed);
    assert_eq!(a.entry(&id).unwrap().content, content);
    pull(&mut b, &mut a);
    assert_eq!(b.tasks().unwrap().len(), 2);
}
#[test]
fn same_caption_shows_late_edit_and_new_deadline() {
    let (mut a, mut b) = (mem(), mem());
    let id = a.save_card(task("Поездка")).unwrap().task.id;
    pull(&mut b, &mut a);
    for (db, tail, delta) in [(&mut a, "остров", 100), (&mut b, "поезд", 40000)] {
        let mut d = task("Поездка");
        d.id = Some(id.clone());
        d.body_md = format!("{} {tail}", "Одинаково. ".repeat(40));
        d.deadline_utc = Some(UTC + delta);
        db.save_card(d).unwrap();
    }
    let review = a.preview_vault(outgoing(&mut b), PASS, true).unwrap();
    let c = &review.report().conflicts[0];
    assert!(c.local.contains("остров") && c.incoming.contains("поезд"));
    assert!(c.local.contains("Срок") && c.incoming.contains("Срок"));
    assert!(!c.local.contains("поезд") && !c.incoming.contains("остров"));
}
mod shared_folder {
    use super::*;
    use planner_local_store::{FolderMark, FolderPlan, StoreResult};
    use std::collections::BTreeMap;
    type Folder = BTreeMap<String, Vec<u8>>;
    fn check(
        db: &Store,
        docs: &Folder,
        mark: Option<&FolderMark>,
        pass: &str,
    ) -> StoreResult<FolderPlan> {
        let index = db.folder_catalog(docs.keys().map(String::as_str), mark)?;
        db.preview_folder(index, pass, UTC, |name| Ok(docs.get(name).unwrap().clone()))
    }
    fn apply(db: &mut Store, docs: &mut Folder, plan: &FolderPlan, choices: &[bool]) -> FolderMark {
        assert!(plan.catalog().matches(docs.keys().map(String::as_str)));
        let update = db.apply_folder(plan, choices, UTC).unwrap();
        if let Some((name, data)) = update.output {
            assert!(docs.insert(name, data).is_none());
        }
        update.mark
    }
    #[test]
    fn two_parties_converge_without_writing_unchanged_versions() {
        let (mut a, mut b, mut docs) = (mem(), mem(), Folder::new());
        let id = a.save_card(task("Работа")).unwrap().task.id;
        let start = check(&a, &docs, None, PASS).unwrap();
        assert_eq!(start.local_count(), 1);
        let am = apply(&mut a, &mut docs, &start, &[]);
        assert_eq!(docs.len(), 1);
        let b1 = check(&b, &docs, None, PASS).unwrap();
        assert!(b.tasks().unwrap().is_empty());
        assert_eq!(b1.review().report().added, 1);
        let bm = apply(&mut b, &mut docs, &b1, &[]);
        assert_eq!(docs.len(), 2);
        let again = check(&a, &docs, Some(&am), PASS).unwrap();
        let am = apply(&mut a, &mut docs, &again, &[]);
        assert_eq!(docs.len(), 2);
        let mut c = mem();
        assert!(check(&c, &docs, None, PASS).is_err());
        a.set_completed(&id, true).unwrap();
        let mut new = task("Мой вариант");
        new.id = Some(id);
        b.save_card(new).unwrap();
        let ap = check(&a, &docs, Some(&am), PASS).unwrap();
        let bp = check(&b, &docs, Some(&bm), PASS).unwrap();
        let bm = apply(&mut b, &mut docs, &bp, &[]);
        assert!(!ap.catalog().matches(docs.keys().map(String::as_str)));
        let fix = check(&a, &docs, Some(&am), PASS).unwrap();
        assert_eq!(fix.review().report().conflicts.len(), 1);
        assert!(!fix.automatic_allowed());
        let _ = apply(&mut a, &mut docs, &fix, &[true]);
        let accept = check(&b, &docs, Some(&bm), PASS).unwrap();
        let _ = apply(&mut b, &mut docs, &accept, &[]);
        assert_eq!(a.tasks().unwrap(), b.tasks().unwrap());
        assert_eq!(a.tasks().unwrap()[0].title, "Мой вариант");
        c.save_card(task("Другое устройство")).unwrap();
        let new_space = check(&c, &Folder::new(), None, PASS).unwrap();
        assert!(!new_space.catalog().matches(docs.keys().map(String::as_str)));
    }
    #[test]
    fn automatic_exchange_holds_trash_restore_and_drafts_for_review() {
        let (mut a, mut b, mut docs) = (mem(), mem(), Folder::new());
        let id = a.save_card(task("Проект")).unwrap().task.id;
        let p = check(&a, &docs, None, PASS).unwrap();
        let am = apply(&mut a, &mut docs, &p, &[]);
        let p = check(&b, &docs, None, PASS).unwrap();
        let bm = apply(&mut b, &mut docs, &p, &[]);
        a.trash_local(&id).unwrap();
        let p = check(&a, &docs, Some(&am), PASS).unwrap();
        let am = apply(&mut a, &mut docs, &p, &[]);
        let p = check(&b, &docs, Some(&bm), PASS).unwrap();
        assert!(!p.automatic_allowed());
        assert!(b.hidden_tasks().unwrap().is_empty());
        let bm = apply(&mut b, &mut docs, &p, &[]);
        a.restore_local(&id).unwrap();
        let p = check(&a, &docs, Some(&am), PASS).unwrap();
        let am = apply(&mut a, &mut docs, &p, &[]);
        let p = check(&b, &docs, Some(&bm), PASS).unwrap();
        assert!(!p.automatic_allowed());
        let bm = apply(&mut b, &mut docs, &p, &[]);
        a.set_completed(&id, true).unwrap();
        let p = check(&a, &docs, Some(&am), PASS).unwrap();
        let _ = apply(&mut a, &mut docs, &p, &[]);
        let p = check(&b, &docs, Some(&bm), PASS).unwrap();
        assert!(p.automatic_allowed());
        b.put_draft(&format!("child:{id}"), "{}").unwrap();
        assert!(b.apply_folder(&p, &[], UTC).is_err());
        assert!(!b.tasks().unwrap()[0].done);
    }
    #[test]
    fn wrong_password_replay_rename_and_retry_after_failed_delivery() {
        let (mut a, mut b, mut docs) = (mem(), mem(), Folder::new());
        a.save_card(task("Письмо")).unwrap();
        let p = check(&a, &docs, None, PASS).unwrap();
        let am = apply(&mut a, &mut docs, &p, &[]);
        let old = docs.clone();
        assert!(check(&b, &docs, None, "не тот пароль").is_err());
        a.save_card(task("Встреча")).unwrap();
        let p = check(&a, &docs, Some(&am), PASS).unwrap();
        let lost = a.apply_folder(&p, &[], UTC).unwrap();
        assert!(lost.output.is_some());
        assert!(check(&a, &docs, Some(&lost.mark), PASS).is_err());
        let retry = check(&a, &docs, Some(&am), PASS).unwrap();
        let current = apply(&mut a, &mut docs, &retry, &[]);
        assert_eq!(current, lost.mark);
        assert!(check(&a, &old, Some(&current), PASS).is_err());
        let newest = docs.keys().last().unwrap().clone();
        let mut mislabeled = docs.clone();
        mislabeled.insert(newest, old.values().next().unwrap().clone());
        assert!(check(&b, &mislabeled, None, PASS).is_err());
        assert!(b.tasks().unwrap().is_empty());
        let p = check(&b, &docs, None, PASS).unwrap();
        b.save_card(task("Локальное изменение")).unwrap();
        assert!(b.apply_folder(&p, &[], UTC).is_err());
        assert_eq!(b.tasks().unwrap().len(), 1);
    }
}

#[test]
fn hidden_branches_are_counted_once_even_across_peers() {
    let mut a = mem();
    let mut b = mem();
    let root = a.save_card(task("Поездка")).unwrap().task.id;
    pull(&mut b, &mut a);
    let mut child = task("Билеты");
    child.parent_id = Some(root.clone());
    let sub = b.save_card(child).unwrap().task.id;
    let mut deeper = task("Маршрут");
    deeper.parent_id = Some(sub.clone());
    let leaf = b.save_card(deeper).unwrap().task.id;
    // A peer cannot see the two local children. Hiding its parent would
    // hide them too, and must require review.
    a.trash_local(&root).unwrap();
    let review = b.preview_vault(outgoing(&mut a), PASS, true).unwrap();
    assert!(review.report().changes_visibility);
    assert_eq!(review.report().incoming_trash, 3);
    b.apply_vault(&review, &[]).unwrap();
    assert_eq!(b.hidden_tasks().unwrap().len(), 3);
    // A new child also requires review when its parent is hidden locally.
    let review = a.preview_vault(outgoing(&mut b), PASS, true).unwrap();
    assert!(review.report().changes_visibility);
    assert_eq!(review.report().incoming_trash, 2);
    a.apply_vault(&review, &[]).unwrap();
    assert_eq!(a.hidden_tasks().unwrap().len(), 3);
    a.trash_local(&sub).unwrap();
    let mut c = mem();
    let restore = c
        .preview_vault(a.export_vault(PASS, UTC, true).unwrap(), PASS, false)
        .unwrap();
    assert_eq!(restore.report().trash, 3);
    assert!(restore
        .report()
        .examples
        .iter()
        .all(|e| e.starts_with("В корзине")));
    c.apply_vault(&restore, &[]).unwrap();
    c.restore_local(&root).unwrap();
    assert_eq!(c.hidden_tasks().unwrap(), [sub, leaf].into_iter().collect());
}
