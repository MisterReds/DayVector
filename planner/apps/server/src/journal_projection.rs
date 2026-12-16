use crate::{Commit, Task};
use uuid::Uuid;

/// Visibility immediately before this event, captured while writing the event.
/// Do not reconstruct it from a later version of the task.
#[derive(Clone, Copy)]
pub(super) enum Before {
    Absent,
    Root,
    Child,
}

pub(super) enum After {
    Snapshot(Task),
    Deleted { task_id: Uuid, version: i64 },
}

pub(super) struct Event {
    pub(super) op_id: Uuid,
    pub(super) before: Before,
    pub(super) after: After,
}

pub(super) enum LegacyEvent {
    Upsert(Commit),
    Skip,
    // V1 Commit has no task-removal verb. The ID is for internal planning only:
    // never put this result on the legacy wire or advance a legacy client past it
    // until it has a verified recovery path, or explicitly prohibit the transition.
    RequiresReplicaRecovery { task_id: Uuid, version: i64 },
}

pub(super) enum HierarchyEvent<'a> {
    Upsert(&'a Task),
    Deleted { task_id: Uuid, version: i64 },
}

impl Event {
    pub(super) fn legacy(&self, legacy_cursor: String) -> LegacyEvent {
        match (&self.before, &self.after) {
            (_, After::Snapshot(task)) if task.parent_id.is_none() => LegacyEvent::Upsert(Commit {
                op_id: self.op_id,
                cursor: legacy_cursor,
                task: task.clone(),
            }),
            (Before::Root, After::Snapshot(task)) => LegacyEvent::RequiresReplicaRecovery {
                task_id: task.id,
                version: task.version,
            },
            (Before::Root, After::Deleted { task_id, version }) => {
                LegacyEvent::RequiresReplicaRecovery { task_id: *task_id, version: *version }
            }
            _ => LegacyEvent::Skip,
        }
    }

    pub(super) fn hierarchy(&self) -> HierarchyEvent<'_> {
        match &self.after {
            After::Snapshot(task) => HierarchyEvent::Upsert(task),
            After::Deleted { task_id, version } => HierarchyEvent::Deleted {
                task_id: *task_id,
                version: *version,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    fn task(task_id: Uuid, version: i64, parent_id: Option<Uuid>) -> Task {
        let mut value = json!({
            "id": task_id, "version": version, "title": "Подзадача", "body_md": "[Заметка](https://example.invalid)",
            "status": "open", "deadline": null, "time_blocks": [], "checklist": []
        });
        if let Some(parent_id) = parent_id {
            value["parent_id"] = json!(parent_id);
        }
        serde_json::from_value(value).unwrap()
    }

    fn snapshot(before: Before, task: Task) -> Event {
        Event { op_id: Uuid::new_v4(), before, after: After::Snapshot(task) }
    }

    #[test]
    fn child_only_creation_and_edits_never_enter_legacy_wire_format() {
        let id = Uuid::new_v4();
        let parent = Uuid::new_v4();
        for (before, version) in [(Before::Absent, 1), (Before::Child, 2)] {
            let event = snapshot(before, task(id, version, Some(parent)));
            assert!(matches!(event.legacy("unused".into()), LegacyEvent::Skip));
            assert!(matches!(
                event.hierarchy(),
                HierarchyEvent::Upsert(t) if t.parent_id == Some(parent) && t.version == version
            ));
        }
    }

    #[test]
    fn visibility_is_replayed_in_order_and_legacy_rejects_unsupported_removal() {
        let id = Uuid::new_v4();
        let parent = Uuid::new_v4();
        let events = [
            snapshot(Before::Absent, task(id, 1, None)),
            snapshot(Before::Root, task(id, 2, Some(parent))),
            snapshot(Before::Child, task(id, 3, None)),
        ];
        for i in [0, 2] {
            let event = &events[i];
            let cursor = format!("generation:{}", i + 1);
            let LegacyEvent::Upsert(commit) = event.legacy(cursor.clone()) else {
                panic!("root snapshot must be full legacy upsert");
            };
            assert_eq!(
                to_value(commit).unwrap(),
                json!({"op_id":event.op_id,"cursor":cursor,"task":{
                    "id":id,"version":i+1,"title":"Подзадача","body_md":"[Заметка](https://example.invalid)",
                    "status":"open","deadline":null,"time_blocks":[],"checklist":[]
                }})
            );
        }
        assert!(matches!(
            events[1].legacy("generation:2".into()),
            LegacyEvent::RequiresReplicaRecovery { task_id, version: 2 } if task_id == id
        ));
        assert!(matches!(
            events[1].hierarchy(),
            HierarchyEvent::Upsert(t) if t.parent_id == Some(parent)
        ));
    }

    #[test]
    fn real_delete_is_a_tombstone_for_hierarchy_and_never_a_legacy_upsert() {
        let id = Uuid::new_v4();
        for before in [Before::Root, Before::Child] {
            let event = Event {
                op_id: Uuid::new_v4(),
                before,
                after: After::Deleted { task_id: id, version: 4 },
            };
            assert!(matches!(
                event.hierarchy(),
                HierarchyEvent::Deleted { task_id, version: 4 } if task_id == id
            ));
            let projection = event.legacy("unused".into());
            assert!(match before {
                Before::Root => matches!(
                    projection, LegacyEvent::RequiresReplicaRecovery { task_id, version: 4 } if task_id == id
                ),
                _ => matches!(projection, LegacyEvent::Skip),
            });
        }
    }
}
