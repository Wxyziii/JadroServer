use std::borrow::Cow;

use sqlx::{migrate::Migrator, sqlite::SqlitePoolOptions};

#[tokio::test]
async fn upgrades_phase_one_and_phase_two_without_losing_existing_records() {
    let combined = &jadro_database::MIGRATOR;
    for applied_versions in [&[1][..], &[1, 2, 3, 5][..]] {
        let previous = Migrator {
            migrations: Cow::Owned(
                combined
                    .iter()
                    .filter(|migration| applied_versions.contains(&migration.version))
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        };
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        previous.run(&db).await.unwrap();

        sqlx::query(
            "INSERT INTO machines(id,name,platform,cpu_model,logical_cores,memory_bytes,credential_hash)
             VALUES ('fixture','existing-agent','linux','test',2,1024,'existing-credential-hash')",
        )
        .execute(&db)
        .await
        .unwrap();
        if applied_versions.contains(&5) {
            sqlx::query(
                "INSERT INTO notifications(machine_id,kind,target)
                 VALUES ('fixture','service.failed','existing.service')",
            )
            .execute(&db)
            .await
            .unwrap();
        }
        combined.run(&db).await.unwrap();
        combined.run(&db).await.unwrap();

        let machine: (String, String, String) = sqlx::query_as(
            "SELECT name,credential_hash,docker_templates FROM machines WHERE id='fixture'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(
            machine,
            (
                "existing-agent".into(),
                "existing-credential-hash".into(),
                "[]".into()
            )
        );
        if applied_versions.contains(&5) {
            let target: String = sqlx::query_scalar("SELECT target FROM notifications WHERE id=1")
                .fetch_one(&db)
                .await
                .unwrap();
            assert_eq!(target, "existing.service");
        }
        let versions: Vec<i64> = sqlx::query_scalar(
            "SELECT version FROM _sqlx_migrations WHERE success ORDER BY version",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(versions, [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
    }
}
