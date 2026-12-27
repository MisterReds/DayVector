use planner_domain::{CardDraft, TimeSpan, Title};
use planner_local_store::Store;
use std::path::Path;

const BASE: i64 = 1_800_000_000;
fn span(a: i64, b: i64) -> TimeSpan {
    TimeSpan::new(BASE + 60 * a, BASE + 60 * b).unwrap()
}
fn task(s: &mut Store, name: &str, block: Option<TimeSpan>, due: Option<i64>) -> String {
    s.save_card(CardDraft {
        id: None,
        parent_id: None,
        title: Title::parse(name).unwrap(),
        body_md: String::new(),
        done: false,
        block,
        deadline_utc: due.map(|t| BASE + 60 * t),
        checklist: vec![],
    })
    .unwrap()
    .task
    .id
}
#[test]
fn today_uses_local_day_and_respects_overlap_completion_and_trash() {
    let mut s = Store::open(Path::new(":memory:")).unwrap();
    let day = span(0, 1380); // a short day, with a block that started yesterday
    task(&mut s, "За полночь", Some(span(-30, 50)), None);
    let shorter = task(&mut s, "Звонок", Some(span(5, 15)), None);
    let d = task(&mut s, "Срок", None, Some(65));
    task(&mut s, "После", Some(span(80, 90)), None);
    task(&mut s, "Завтра", Some(span(1380, 1440)), Some(1380));
    let next = |s: &Store, t: i64| s.day_item(day, BASE + 60 * t).unwrap().map(|v| v.title);
    assert_eq!(next(&s, -1), None);
    assert_eq!(next(&s, 0).as_deref(), Some("За полночь"));
    assert_eq!(next(&s, 5).as_deref(), Some("Звонок"));
    assert_eq!(next(&s, 15).as_deref(), Some("За полночь"));
    s.set_completed(&shorter, true).unwrap();
    assert_eq!(next(&s, 5).as_deref(), Some("За полночь"));
    assert_eq!(next(&s, 50).as_deref(), Some("Срок"));
    assert!(s
        .day_item(day, BASE + 60 * 65)
        .unwrap()
        .unwrap()
        .ends
        .is_none());
    s.trash_local(&d).unwrap();
    assert_eq!(next(&s, 55).as_deref(), Some("После"));
    s.restore_local(&d).unwrap();
    assert_eq!(next(&s, 55).as_deref(), Some("Срок"));
    assert_eq!(next(&s, 66).as_deref(), Some("После"));
    assert_eq!(next(&s, 90), None);
    assert_eq!(next(&s, 1380), None);
}
#[test]
fn next_action_is_independent_of_lists_pages_and_carries_the_correct_id() {
    let mut s = Store::open(Path::new(":memory:")).unwrap();
    for n in 0..60 {
        task(&mut s, "Серия", Some(span(n * 6, n * 6 + 5)), None);
    }
    let event = task(&mut s, "Серия", Some(span(400, 450)), Some(380));
    let choose = |t: i64| s.day_item(span(0, 1440), BASE + 60 * t).unwrap().unwrap();
    let due = choose(359);
    assert_eq!(due.id, event);
    assert_eq!(due.ends, None);
    let next = choose(381);
    assert_eq!(next.id, event);
    assert_eq!(next.ends, Some(BASE + 60 * 450));
}
