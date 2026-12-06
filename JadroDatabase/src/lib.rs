//! Owns the Core SQLite connection, migration ledger and shared audit writer.

use sqlx::{
    SqlitePool,
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
};
use std::{str::FromStr, time::Duration};

/// All shipped migrations, including every previously released version.
pub static MIGRATOR: Migrator = sqlx::migrate!("../migrations");

/// Opens the Core database with WAL, foreign-key enforcement and a busy timeout.
pub async fn connect(url: &str) -> Result<SqlitePool, sqlx::Error> {
    SqlitePool::connect_with(
        SqliteConnectOptions::from_str(url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5)),
    )
    .await
}

/// Appends an audit event using the caller's connection or transaction.
pub async fn audit(
    db: &mut sqlx::SqliteConnection,
    actor: &str,
    action: &str,
    target: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO audit(actor,action,target) VALUES(?,?,?)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .execute(db)
        .await?;
    Ok(())
}
