use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

#[derive(Debug)]
pub(super) enum HierarchyError {
    MissingTask,
    MissingParent,
    SelfParent,
    Cycle,
    InvalidVersion,
    StaleVersion { current: i64 },
    Sql(sqlx::Error),
}

impl From<sqlx::Error> for HierarchyError {
    fn from(error: sqlx::Error) -> Self { Self::Sql(error) }
}

/// Validate the parent and compare-and-swap the task version in one transaction.
/// Not exposed over HTTP until child changes can be projected per replica capability.
pub(super) async fn set_parent(
    tx: &mut Transaction<'_, Sqlite>,
    task_id: Uuid,
    expected_version: i64,
    parent_id: Option<Uuid>,
) -> Result<i64, HierarchyError> {
    if expected_version < 1 {
        return Err(HierarchyError::InvalidVersion);
    }
    let task_id = task_id.to_string();
    let current: i64 = sqlx::query_scalar("SELECT version FROM tasks WHERE id = ?")
        .bind(&task_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(HierarchyError::MissingTask)?;
    if current != expected_version {
        return Err(HierarchyError::StaleVersion { current });
    }
    let next = current.checked_add(1).ok_or(HierarchyError::InvalidVersion)?;
    if let Some(parent_id) = parent_id {
        let parent_id = parent_id.to_string();
        if parent_id == task_id {
            return Err(HierarchyError::SelfParent);
        }
        if sqlx::query_scalar::<_, i64>("SELECT 1 FROM tasks WHERE id = ?")
            .bind(&parent_id)
            .fetch_optional(&mut **tx)
            .await?
            .is_none()
        {
            return Err(HierarchyError::MissingParent);
        }
        let cycle: i64 = sqlx::query_scalar(
            "WITH RECURSIVE ancestors(id) AS (
                 SELECT parent_id FROM tasks WHERE id = ? AND parent_id IS NOT NULL
                 UNION
                 SELECT t.parent_id FROM tasks t JOIN ancestors a ON t.id = a.id
                 WHERE t.parent_id IS NOT NULL
             ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id = ?)",
        )
        .bind(&parent_id)
        .bind(&task_id)
        .fetch_one(&mut **tx)
        .await?;
        if cycle != 0 {
            return Err(HierarchyError::Cycle);
        }
    }
    let result = sqlx::query(
        "UPDATE tasks SET parent_id = ?, version = ? WHERE id = ? AND version = ?",
    )
    .bind(parent_id.map(|id| id.to_string()))
    .bind(next)
    .bind(&task_id)
    .bind(expected_version)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        let current = sqlx::query_scalar("SELECT version FROM tasks WHERE id = ?")
            .bind(&task_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(HierarchyError::MissingTask)?;
        return Err(HierarchyError::StaleVersion { current });
    }
    Ok(next)
}

pub(super) async fn saved_parent(
    tx: &mut Transaction<'_, Sqlite>,
    task_id: Uuid,
) -> Result<Option<Uuid>, HierarchyError> {
    let value: Option<String> = sqlx::query_scalar("SELECT parent_id FROM tasks WHERE id = ?")
        .bind(task_id.to_string())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(HierarchyError::MissingTask)?;
    value
        .map(|s| {
            Uuid::parse_str(&s).map_err(|_| {
                HierarchyError::Sql(sqlx::Error::Protocol("invalid parent UUID".into()))
            })
        })
        .transpose()
}

/// Root-only selector reserved for the future filtered endpoint; not wired to handlers.
pub(super) async fn root_tasks(tx: &mut Transaction<'_, Sqlite>) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM tasks WHERE parent_id IS NULL ORDER BY id")
        .fetch_all(&mut **tx)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn db() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::query("CREATE TABLE tasks (id TEXT PRIMARY KEY, version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), parent_id TEXT REFERENCES tasks(id))").execute(&pool).await.unwrap();
        pool
    }

    async fn insert(pool: &sqlx::SqlitePool, id: Uuid, parent: Option<Uuid>) {
        sqlx::query("INSERT INTO tasks(id, parent_id) VALUES (?, ?)").bind(id.to_string()).bind(parent.map(|v| v.to_string())).execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn legacy_roots_and_child_are_separated_and_parent_round_trips() {
        let pool = db().await;
        let root = Uuid::new_v4();
        let child = Uuid::new_v4();
        insert(&pool, root, None).await;
        insert(&pool, child, None).await;
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(saved_parent(&mut tx, root).await.unwrap(), None);
        assert_eq!(set_parent(&mut tx, child, 1, Some(root)).await.unwrap(), 2);
        assert_eq!(saved_parent(&mut tx, child).await.unwrap(), Some(root));
        let roots = root_tasks(&mut tx).await.unwrap();
        assert!(roots.contains(&root.to_string()));
        assert!(!roots.contains(&child.to_string()));
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn rejected_parent_assignments_leave_existing_parent_unchanged() {
        let pool = db().await;
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let other = Uuid::new_v4();
        insert(&pool, a, None).await;
        insert(&pool, b, Some(a)).await;
        insert(&pool, other, None).await;
        for (target, proposed) in [(a, Some(a)), (a, Some(Uuid::new_v4())), (a, Some(b))] {
            let mut tx = pool.begin().await.unwrap();
            assert!(set_parent(&mut tx, target, 1, proposed).await.is_err());
            tx.rollback().await.unwrap();
            let mut check = pool.begin().await.unwrap();
            assert_eq!(saved_parent(&mut check, a).await.unwrap(), None);
            assert_eq!(saved_parent(&mut check, b).await.unwrap(), Some(a));
            check.rollback().await.unwrap();
        }
        // Also reject a deeper cycle: a <- b <- other, then making a child of other.
        let mut tx = pool.begin().await.unwrap();
        set_parent(&mut tx, other, 1, Some(b)).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        assert!(matches!(set_parent(&mut tx, a, 1, Some(other)).await, Err(HierarchyError::Cycle)));
        tx.rollback().await.unwrap();
        let mut check = pool.begin().await.unwrap();
        assert_eq!(saved_parent(&mut check, a).await.unwrap(), None);
        assert_eq!(saved_parent(&mut check, b).await.unwrap(), Some(a));
        assert_eq!(saved_parent(&mut check, other).await.unwrap(), Some(b));
        check.rollback().await.unwrap();
    }

    async fn version(tx: &mut Transaction<'_, Sqlite>, id: Uuid) -> i64 {
        sqlx::query_scalar("SELECT version FROM tasks WHERE id = ?")
            .bind(id.to_string())
            .fetch_one(&mut **tx)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn versioned_parent_changes_preserve_state_on_rejection_and_rollback() {
        let pool = db().await;
        let root = Uuid::new_v4();
        let child = Uuid::new_v4();
        insert(&pool, root, None).await;
        insert(&pool, child, None).await;
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(set_parent(&mut tx, child, 1, Some(root)).await.unwrap(), 2);
        tx.commit().await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        assert!(matches!(
            set_parent(&mut tx, child, 1, None).await,
            Err(HierarchyError::StaleVersion { current: 2 })
        ));
        assert!(matches!(
            set_parent(&mut tx, root, 1, Some(child)).await,
            Err(HierarchyError::Cycle)
        ));
        assert_eq!(saved_parent(&mut tx, child).await.unwrap(), Some(root));
        assert_eq!(saved_parent(&mut tx, root).await.unwrap(), None);
        assert_eq!(version(&mut tx, child).await, 2);
        assert_eq!(version(&mut tx, root).await, 1);
        tx.commit().await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        assert_eq!(set_parent(&mut tx, child, 2, None).await.unwrap(), 3);
        assert_eq!(saved_parent(&mut tx, child).await.unwrap(), None);
        tx.rollback().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(saved_parent(&mut tx, child).await.unwrap(), Some(root));
        assert_eq!(version(&mut tx, child).await, 2);
        assert_eq!(set_parent(&mut tx, child, 2, None).await.unwrap(), 3);
        tx.commit().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(saved_parent(&mut tx, child).await.unwrap(), None);
        assert_eq!(version(&mut tx, child).await, 3);
        tx.commit().await.unwrap();
    }

}
