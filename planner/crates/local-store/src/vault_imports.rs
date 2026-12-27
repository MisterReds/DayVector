//! Import receipts belong only to a full backup. A changed card must still
//! fail group undo after restore, so always retain the *original* digest.
use super::*;

#[derive(Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct History {
    #[serde(deserialize_with = "bounded_vec::<_,_,VAULT_TASKS>")]
    runs: Vec<Run>,
    #[serde(deserialize_with = "bounded_vec::<_,_,VAULT_TASKS>")]
    members: Vec<Member>,
}

#[derive(Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    id: i64,
    created: i64,
    source: String,
    fingerprint: Hash,
    added: usize,
    existing: usize,
    skipped: usize,
    in_trash: bool,
}

#[derive(Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    task: String,
    run: i64,
    initial: Hash,
    root: bool,
}

impl History {
    pub(super) fn read(db: &Connection, limit: &mut usize) -> StoreResult<Self> {
        let runs = rows(
            db,
            "SELECT id,created,source,fingerprint,added,existing,skipped,in_trash
             FROM task_import_runs ORDER BY id",
            limit,
            |r| {
                Ok(Run {
                    id: r.get(0)?,
                    created: r.get(1)?,
                    source: r.get(2)?,
                    fingerprint: r.get(3)?,
                    added: r.get(4)?,
                    existing: r.get(5)?,
                    skipped: r.get(6)?,
                    in_trash: r.get(7)?,
                })
            },
        )?;
        let members = rows(
            db,
            "SELECT task_id,run,initial,root FROM task_import_members ORDER BY task_id",
            limit,
            |r| {
                Ok(Member {
                    task: r.get(0)?,
                    run: r.get(1)?,
                    initial: r.get(2)?,
                    root: r.get(3)?,
                })
            },
        )?;
        Ok(Self { runs, members })
    }

    pub(super) fn empty(&self) -> bool {
        self.runs.is_empty() && self.members.is_empty()
    }

    pub(super) fn count(&self) -> usize {
        self.runs.len()
    }

    pub(super) fn validate(&self, data: &Data) -> StoreResult<()> {
        if self.empty() {
            return Ok(());
        }
        if self.members.len() > data.tasks.len()
            || self.runs.len() > self.members.len()
            || !self.runs.windows(2).all(|p| p[0].id < p[1].id)
            || !self.members.windows(2).all(|p| p[0].task < p[1].task)
        {
            return Err(BAD_VAULT.into());
        }
        let ids: BTreeSet<_> = data.tasks.iter().map(|t| &t.id).collect();
        let mut groups = BTreeMap::new();
        for r in &self.runs {
            if !(1..i64::MAX).contains(&r.id)
                || !instant(r.created)
                || r.source.len() > 160
                || r.source.chars().any(|c| {
                    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                })
                || !(1..=VAULT_TASKS).contains(&r.added)
                || r.existing > i32::MAX as usize
                || r.skipped > i32::MAX as usize
            {
                return Err(BAD_VAULT.into());
            }
            groups.insert(r.id, (r.added, false));
        }
        for m in &self.members {
            if !ids.contains(&m.task) {
                return Err(BAD_VAULT.into());
            }
            let (left, root) = groups.get_mut(&m.run).ok_or(BAD_VAULT)?;
            *left = left.checked_sub(1).ok_or(BAD_VAULT)?;
            *root |= m.root;
        }
        // The current tree/trash can differ from the imported state. The
        // normal set_import_trash checks guard it again on any later action.
        if groups.values().any(|&(left, root)| left != 0 || !root) {
            return Err(BAD_VAULT.into());
        }
        Ok(())
    }

    pub(super) fn restore(&self, db: &Connection) -> StoreResult<()> {
        if self.empty() {
            return Ok(());
        }
        let mut run = db.prepare("INSERT INTO task_import_runs
            (id,created,source,fingerprint,added,existing,skipped,in_trash) VALUES(?,?,?,?,?,?,?,?)")?;
        for r in &self.runs {
            run.execute(params![
                r.id,
                r.created,
                r.source,
                r.fingerprint,
                r.added,
                r.existing,
                r.skipped,
                r.in_trash
            ])?;
        }
        let mut member = db.prepare(
            "INSERT INTO task_import_members
            (task_id,run,initial,root) VALUES(?,?,?,?)",
        )?;
        for m in &self.members {
            member.execute(params![m.task, m.run, m.initial, m.root])?;
        }
        let mut limit = VAULT_LIMIT;
        if *self != Self::read(db, &mut limit)? {
            return Err(
                "Не удалось точно восстановить историю импорта. Изменения отменены.".into(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{task_import::Batch, PortableImport};
    use std::path::Path;

    #[test]
    fn legacy_exchange_omits_receipts_and_invalid_backups_fail_before_restore() {
        let pass = "Проверочный пароль";
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let list = PortableImport::preview_lines("Билеты\nДокументы".as_bytes()).unwrap();
        Batch::from_list(&list).unwrap().apply(&mut store).unwrap();
        let exchange = Pack::decode(store.export_vault(pass, 100, false).unwrap(), pass).unwrap();
        assert_eq!(exchange.version, 1);
        assert!(exchange.extra.imports.empty());
        assert!(serde_json::to_value(&exchange).unwrap()["extra"]
            .get("imports")
            .is_none());
        exchange.verify().unwrap();
        let backup = Pack::decode(store.export_vault(pass, 100, true).unwrap(), pass).unwrap();
        backup.verify().unwrap();
        assert_eq!(backup.version, 2);
        let invalid = |break_it: fn(&mut Pack)| {
            let mut changed: Pack =
                serde_json::from_value(serde_json::to_value(&backup).unwrap()).unwrap();
            break_it(&mut changed);
            assert!(changed.verify().is_err());
        };
        invalid(|p| p.version = 1);
        invalid(|p| p.extra.imports.runs[0].added = 1);
        invalid(|p| p.extra.imports.runs[0].created = i64::MAX);
        invalid(|p| p.extra.imports.runs[0].source.push('\n'));
        invalid(|p| p.extra.imports.members[0].task = Uuid::new_v4().to_string());
        invalid(|p| p.extra.imports.members[0].run = 0);
        invalid(|p| p.extra.imports.members[0].task = p.extra.imports.members[1].task.clone());
        invalid(|p| {
            p.extra
                .imports
                .members
                .iter_mut()
                .for_each(|m| m.root = false)
        });
        invalid(|p| p.extra.imports.members.clear());
    }
}
