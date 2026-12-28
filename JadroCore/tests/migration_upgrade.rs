use std::borrow::Cow;

use sqlx::{migrate::Migrator, sqlite::SqlitePoolOptions};

#[tokio::test]
async fn upgrades_phase_one_and_phase_two_without_losing_existing_records() {
    let combined = &jadro_database::MIGRATOR;
    for applied_versions in [
        &[1][..],
        &[1, 2, 3, 5][..],
        &[1, 2, 3, 4, 5, 6, 7, 8, 9][..],
        &(1..=18).collect::<Vec<_>>()[..],
        &(1..=19).collect::<Vec<_>>()[..],
        &(1..=20).collect::<Vec<_>>()[..],
        &(1..=21).collect::<Vec<_>>()[..],
    ] {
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
        if applied_versions.contains(&9) {
            sqlx::raw_sql(
                "INSERT INTO operators(id,username,role,password_hash) VALUES('legacy','legacy','member','existing-password-hash');
                 INSERT INTO sessions(token_hash,operator_id,expires_at) VALUES('existing-session-hash','legacy',2000000000);",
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
        if applied_versions.contains(&9) {
            let legacy: (String, i64, Option<String>) = sqlx::query_as(
                "SELECT password_hash,expires_at,device_id FROM sessions JOIN operators
                 ON operators.id=sessions.operator_id WHERE token_hash='existing-session-hash'",
            )
            .fetch_one(&db)
            .await
            .unwrap();
            assert_eq!(
                legacy,
                ("existing-password-hash".into(), 2_000_000_000, None)
            );
        }
        let versions: Vec<i64> = sqlx::query_scalar(
            "SELECT version FROM _sqlx_migrations WHERE success ORDER BY version",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(
            versions,
            [
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
                24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36
            ]
        );
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
    }
}
