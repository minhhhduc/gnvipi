//! golang-migrate compatible migration runner.
//!
//! The `schema_migrations` table matches golang-migrate's Postgres driver
//! (`version bigint`, `dirty boolean`). One advisory lock serialises runners;
//! each pending `*.up.sql` file is applied inside its own transaction.

use std::fmt;

use postgres::Client;

include!(concat!(env!("OUT_DIR"), "/migrations_generated.rs"));

/// Advisory-lock key: ASCII "gnvi" + "pi", split into the two-int form so the
/// value cannot overflow the bigint variant on any platform.
const LOCK_NAMESPACE: i32 = 0x676e_7669;
const LOCK_KEY: i32 = 0x7069;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub up: &'static str,
}

#[derive(Debug)]
pub enum MigrationError {
    Postgres(postgres::Error),
    /// A previous run crashed mid-migration; the version must be fixed by an
    /// operator before any further migration runs.
    Dirty(i64),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres(error) => write!(f, "migration: {error}"),
            Self::Dirty(version) => {
                write!(
                    f,
                    "migration: version {version} is dirty; repair before migrating"
                )
            }
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<postgres::Error> for MigrationError {
    fn from(error: postgres::Error) -> Self {
        Self::Postgres(error)
    }
}

/// Applies every migration newer than the recorded version. Returns how many
/// files were applied. Idempotent; concurrent callers serialise on the lock.
pub fn run_migrations(client: &mut Client) -> Result<usize, MigrationError> {
    client.batch_execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version bigint PRIMARY KEY,
             dirty boolean NOT NULL DEFAULT false
         )",
    )?;
    client.execute(
        "SELECT pg_advisory_lock($1, $2)",
        &[&LOCK_NAMESPACE, &LOCK_KEY],
    )?;
    let result = apply_locked(client);
    let _ = client.execute(
        "SELECT pg_advisory_unlock($1, $2)",
        &[&LOCK_NAMESPACE, &LOCK_KEY],
    );
    result
}

fn apply_locked(client: &mut Client) -> Result<usize, MigrationError> {
    let rows = client.query("SELECT version, dirty FROM schema_migrations", &[])?;
    let mut dirty_version = 0i64;
    for row in &rows {
        let version: i64 = row.get(0);
        if row.get::<_, bool>(1) {
            dirty_version = version;
        }
    }
    if dirty_version > 0 {
        return Err(MigrationError::Dirty(dirty_version));
    }
    let current: i64 = rows
        .iter()
        .map(|row| row.get::<_, i64>(0))
        .max()
        .unwrap_or(0);

    let mut count = 0;
    for migration in MIGRATIONS {
        if migration.version <= current {
            continue;
        }
        let mut tx = client.transaction()?;
        tx.batch_execute(migration.up)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, dirty) VALUES ($1, false)
             ON CONFLICT (version) DO UPDATE SET dirty = false",
            &[&migration.version],
        )?;
        tx.commit()?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_migrations_are_ordered_and_unique() {
        assert!(!MIGRATIONS.is_empty());
        let mut previous = 0;
        for migration in MIGRATIONS {
            assert!(
                migration.version > previous,
                "{} out of order",
                migration.name
            );
            previous = migration.version;
            assert!(
                !migration.up.trim().is_empty(),
                "{} is empty",
                migration.name
            );
        }
        assert!(MIGRATIONS.iter().any(|m| m.name == "init"));
    }
}
