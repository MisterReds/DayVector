use crate::{Store, StoreResult};
use planner_mod_contract::{Manifest, ModPackage, Permission, HOST_API};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::collections::BTreeSet;

impl Store {
    pub fn add_local_mod_package(
        &mut self,
        archive: &[u8],
        approved: &BTreeSet<Permission>,
    ) -> StoreResult<()> {
        let package = ModPackage::read(archive, &HOST_API)
            .map_err(|e| format!("Пакет мода отклонён: {e:?}"))?;
        self.add_local_mod(package.manifest_bytes(), approved)
    }

    /// Stages a verified local manifest. The caller has already presented its
    /// requested permissions and passes only the grants explicitly approved.
    /// Re-installing the same manifest does not reset revoked permissions.
    pub fn add_local_mod(
        &mut self,
        raw: &[u8],
        approved: &BTreeSet<Permission>,
    ) -> StoreResult<()> {
        let manifest = parse(raw)?;
        if !approved
            .iter()
            .all(|p| manifest.requested_permissions().contains(p))
        {
            return Err("Мод не запрашивал это право.".into());
        }

        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: Option<Vec<u8>> = tx
            .query_row(
                "SELECT manifest FROM local_mods WHERE id=?1",
                [manifest.id()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(old) = old {
            if old != raw {
                return Err("Обновление этого мода пока недоступно.".into());
            }
            tx.commit()?;
            return Ok(());
        }
        let count: i64 = tx.query_row("SELECT count(*) FROM local_mods", [], |r| r.get(0))?;
        if count >= 32 {
            return Err("Достигнут предел: 32 локальных мода.".into());
        }
        tx.execute(
            "INSERT INTO local_mods(id,version,manifest,enabled) VALUES (?1,?2,?3,1)",
            params![manifest.id(), manifest.version(), raw],
        )?;
        for p in approved {
            tx.execute(
                "INSERT INTO local_mod_grants(mod_id,permission) VALUES (?1,?2)",
                params![manifest.id(), p.name()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Returns a confirmed-compatible installed version, or None for a new ID.
    /// Does not change the database; update repeats the validation in a write transaction.
    pub fn preview_local_mod_import(&self, next: &Manifest) -> StoreResult<Option<String>> {
        let current: Option<Vec<u8>> = self
            .0
            .query_row(
                "SELECT manifest FROM local_mods WHERE id=?1",
                [next.id()],
                |r| r.get(0),
            )
            .optional()?;
        current
            .map(|raw| {
                let old = parse(&raw)?;
                check_replacement(&old, next)?;
                Ok(old.version().to_owned())
            })
            .transpose()
    }

    pub fn previous_local_mod_version(&self, id: &str) -> StoreResult<Option<String>> {
        let previous: Option<Vec<u8>> = self
            .0
            .query_row(
                "SELECT manifest FROM local_mod_previous WHERE mod_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        previous
            .map(|raw| Ok(parse(&raw)?.version().to_owned()))
            .transpose()
    }

    /// Called after the trusted host confirms a specific update for this installed version.
    /// Changes to permissions or field schemas require a different, explicit migration.
    pub fn update_local_mod_package(
        &mut self,
        id: &str,
        expected_version: &str,
        archive: &[u8],
    ) -> StoreResult<()> {
        let package = ModPackage::read(archive, &HOST_API)
            .map_err(|e| format!("Пакет мода отклонён: {e:?}"))?;
        self.update_local_mod_manifest(id, expected_version, package.manifest_bytes())
    }

    /// For the host after bounded package parsing and explicit preview confirmation.
    pub fn update_local_mod_manifest(
        &mut self,
        id: &str,
        expected_version: &str,
        raw: &[u8],
    ) -> StoreResult<()> {
        let next = parse(raw)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = current_manifest(&tx, id, expected_version)?;
        let old = parse(&current)?;
        check_replacement(&old, &next)?;
        tx.execute(
            "INSERT INTO local_mod_previous(mod_id, manifest) VALUES (?1,?2)
             ON CONFLICT(mod_id) DO UPDATE SET manifest=excluded.manifest",
            params![id, current],
        )?;
        tx.execute(
            "UPDATE local_mods SET version=?2, manifest=?3 WHERE id=?1",
            params![id, next.version(), raw],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Restores one prior manifest, keeping current enablement, grants and values.
    pub fn rollback_local_mod(&mut self, id: &str, expected_version: &str) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = current_manifest(&tx, id, expected_version)?;
        let previous: Vec<u8> = tx
            .query_row(
                "SELECT manifest FROM local_mod_previous WHERE mod_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or("Предыдущая версия мода не сохранена.")?;
        let prev = parse(&previous)?;
        if !parse(&current)?.can_replace_without_migration(&prev) {
            return Err("Предыдущая версия несовместима с текущими данными.".into());
        }
        tx.execute(
            "UPDATE local_mods SET version=?2, manifest=?3 WHERE id=?1",
            params![id, prev.version(), previous],
        )?;
        tx.execute("DELETE FROM local_mod_previous WHERE mod_id=?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn revoke_local_mod_grant(&self, id: &str, permission: Permission) -> StoreResult<()> {
        self.0.execute(
            "DELETE FROM local_mod_grants WHERE mod_id=?1 AND permission=?2",
            params![id, permission.name()],
        )?;
        Ok(())
    }

    pub fn set_local_mod_enabled(&self, id: &str, enabled: bool) -> StoreResult<()> {
        let n = self.0.execute(
            "UPDATE local_mods SET enabled=?2 WHERE id=?1",
            params![id, enabled],
        )?;
        if n == 0 {
            return Err("Мод не установлен.".into());
        }
        Ok(())
    }

    /// Execute the named action for the task selected by the trusted host UI.
    /// The manifest never supplies a task identifier or another package's
    /// namespace. Effective grants and the write use the same transaction.
    pub fn apply_local_mod_action(
        &mut self,
        task_id: &str,
        id: &str,
        action: &str,
    ) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (raw, enabled): (Vec<u8>, bool) = tx.query_row(
            "SELECT manifest,enabled FROM local_mods WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let manifest = parse(&raw)?;
        let mut grants = BTreeSet::new();
        let mut count = tx.prepare(
            "SELECT EXISTS(SELECT 1 FROM local_mod_grants WHERE mod_id=?1 AND permission=?2)",
        )?;
        for &p in manifest.requested_permissions() {
            if count.query_row(params![manifest.id(), p.name()], |r| r.get::<_, bool>(0))? {
                grants.insert(p);
            }
        }
        drop(count);
        let effect = manifest
            .authorize_own_action(enabled, &grants, action)
            .map_err(|e| format!("Действие мода отклонено: {e:?}"))?;
        tx.execute(
            "INSERT INTO local_mod_values(task_id,mod_id,field_key,value_json)
            VALUES (?1,?2,?3,?4)
            ON CONFLICT(task_id,mod_id,field_key) DO UPDATE SET value_json=excluded.value_json",
            params![
                task_id,
                effect.package,
                effect.key,
                serde_json::to_string(effect.value)?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn local_mod_value(
        &self,
        task_id: &str,
        id: &str,
        key: &str,
    ) -> StoreResult<Option<Value>> {
        let raw = self
            .0
            .query_row(
                "SELECT value_json FROM local_mod_values
            WHERE task_id=?1 AND mod_id=?2 AND field_key=?3",
                params![task_id, id, key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    }
}

fn check_replacement(old: &Manifest, next: &Manifest) -> StoreResult<()> {
    if !old.can_replace_without_migration(next) {
        return Err("Пакет меняет идентификатор, права или поля; нужна отдельная миграция.".into());
    }
    let previous_version = semver::Version::parse(old.version())?;
    let next_version = semver::Version::parse(next.version())?;
    if !next_version.cmp_precedence(&previous_version).is_gt() {
        return Err("Новая версия должна быть выше установленной.".into());
    }
    Ok(())
}

fn current_manifest(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    expected_version: &str,
) -> StoreResult<Vec<u8>> {
    let current: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT version, manifest FROM local_mods WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (version, raw) = current.ok_or("Мод не установлен.")?;
    if version != expected_version {
        return Err("Версия мода изменилась; повторите просмотр.".into());
    }
    Ok(raw)
}

fn parse(raw: &[u8]) -> StoreResult<Manifest> {
    Manifest::read(raw, &HOST_API).map_err(|e| format!("Манифест мода отклонён: {e:?}").into())
}

pub struct LocalModInfo {
    pub id: String,
    pub version: String,
    pub enabled: bool,
    pub requested: Vec<Permission>,
    pub granted: BTreeSet<Permission>,
}

pub struct LocalModButton {
    pub id: String,
    pub action: String,
    pub label: String,
    pub value: Option<Value>,
}

impl Store {
    pub fn local_mods(&self) -> StoreResult<Vec<LocalModInfo>> {
        Ok(self
            .mod_records()?
            .into_iter()
            .map(|(manifest, enabled, granted)| LocalModInfo {
                id: manifest.id().to_owned(),
                version: manifest.version().to_owned(),
                enabled,
                requested: manifest.requested_permissions().to_vec(),
                granted,
            })
            .collect())
    }

    pub fn local_mod_buttons(&self, task_id: &str) -> StoreResult<Vec<LocalModButton>> {
        let mut buttons = Vec::new();
        for (manifest, enabled, granted) in self.mod_records()? {
            if !enabled || !granted.contains(&Permission::TaskCard) {
                continue;
            }
            for (action, label) in manifest.owned_buttons() {
                if let Ok(effect) = manifest.authorize_own_action(enabled, &granted, action) {
                    buttons.push(LocalModButton {
                        id: manifest.id().into(),
                        action: action.into(),
                        label: label.into(),
                        value: self.local_mod_value(task_id, effect.package, effect.key)?,
                    });
                }
            }
        }
        Ok(buttons)
    }

    fn mod_records(&self) -> StoreResult<Vec<(Manifest, bool, BTreeSet<Permission>)>> {
        let mut records = self
            .0
            .prepare("SELECT manifest,enabled FROM local_mods ORDER BY id")?;
        let rows =
            records.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, bool>(1)?)))?;
        let mut result = Vec::new();
        let mut count = self.0.prepare(
            "SELECT EXISTS(SELECT 1 FROM local_mod_grants WHERE mod_id=?1 AND permission=?2)",
        )?;
        for row in rows {
            let (raw, enabled) = row?;
            let manifest = parse(&raw)?;
            let mut grants = BTreeSet::new();
            for &permission in manifest.requested_permissions() {
                if count.query_row(params![manifest.id(), permission.name()], |r| {
                    r.get::<_, bool>(0)
                })? {
                    grants.insert(permission);
                }
            }
            result.push((manifest, enabled, grants));
        }
        Ok(result)
    }
}
