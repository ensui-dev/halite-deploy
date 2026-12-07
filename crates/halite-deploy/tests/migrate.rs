//! The one-time move from SQLite: every table of the old schema copies into the new one.

use halite_deploy::config::Config;
use halite_deploy::{accounts, db, migrate};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[tokio::test]
async fn an_installation_from_before_the_owner_role_gets_one() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("halite.db");
    let lite = SqlitePoolOptions::new()
        .connect_with(SqliteConnectOptions::new().filename(&file).create_if_missing(true))
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("fixtures/sqlite-schema.sql")).execute(&lite).await.unwrap();
    // v0.2.0 had no owner column.
    sqlx::raw_sql(
        "DROP INDEX users_one_owner; ALTER TABLE users DROP COLUMN is_owner;
         INSERT INTO users (login, role, created_at, disabled_at) VALUES ('gone', 'admin', 50, 60), ('ensui', 'admin', 100, NULL), ('rui', 'admin', 101, NULL);",
    )
    .execute(&lite)
    .await
    .unwrap();
    lite.close().await;
    let mut config = Config::parse(
        "[web]\nlisten = \"127.0.0.1:8080\"\npublic_url = \"https://halite.example.net\"\n\
         [hosts]\nlisten = \"0.0.0.0:7443\"\naddress = \"halite.example.net:7443\"\n",
    )
    .unwrap();
    config.data_dir = dir.path().join("data");
    config.database_url = halite_db::testing::database_url().await;
    migrate::from_sqlite(&config, &file).await.unwrap();
    let pool = db::open(&config.data_dir, &config.database_url).await.unwrap();
    let owners: Vec<String> =
        accounts::list(&pool).await.unwrap().into_iter().filter(|u| u.owner).map(|u| u.login).collect();
    assert_eq!(owners, ["ensui"], "the oldest active admin");
}

#[tokio::test]
async fn an_old_installation_moves_across_with_everything() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("halite.db");
    let lite = SqlitePoolOptions::new()
        .connect_with(SqliteConnectOptions::new().filename(&file).create_if_missing(true).foreign_keys(true))
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("fixtures/sqlite-schema.sql")).execute(&lite).await.unwrap();
    // The SQLite file is from before the rename to hosts (D106): its old names.
    sqlx::raw_sql(
        "UPDATE settings SET value = '2026-11-28T10:00:00Z' WHERE key = 'created_at';
         INSERT INTO agents (id, name, created_at, projects) VALUES (1, 'vclubroom-prod', 100, '[\"vclubroom\"]');
         INSERT INTO users (id, login, role, created_at, is_owner, oidc_subject) VALUES (1, 'ensui', 'admin', 100, 1, 'sub-1'), (2, 'ruislayer', 'admin', 101, 0, NULL);
         INSERT INTO projects (id, name, agent_id, agent_project, created_at, webhook_secret) VALUES (1, 'vclubroom', 1, 'vclubroom', 102, x'00ff');
         INSERT INTO jobs (id, agent_id, project, action, version, major, requested_by, state, created_at) VALUES (7, 1, 'vclubroom', 'deploy', 'v1.1.0', 1, 'ensui', 'succeeded', 103);
         INSERT INTO job_logs VALUES (7, 1, 'stdout', 'pulled', 104);
         INSERT INTO audit_log (at, actor, action, outcome) VALUES (105, 'ensui', 'job.start', 'ok');",
    )
    .execute(&lite)
    .await
    .unwrap();
    lite.close().await;

    let mut config = Config::parse(
        "[web]\nlisten = \"127.0.0.1:8080\"\npublic_url = \"https://halite.example.net\"\n\
         [hosts]\nlisten = \"0.0.0.0:7443\"\naddress = \"halite.example.net:7443\"\n",
    )
    .unwrap();
    config.data_dir = dir.path().join("data");
    config.database_url = halite_db::testing::database_url().await;
    let counts = migrate::from_sqlite(&config, &file).await.unwrap();
    assert_eq!(counts.len(), migrate::TABLES.len());
    assert!(counts.contains(&("jobs".into(), 1)) && counts.contains(&("users".into(), 2)));

    let pool = db::open(&config.data_dir, &config.database_url).await.unwrap();
    let owner = accounts::find(&pool, "ensui").await.unwrap();
    assert!(owner.owner, "booleans come across");
    let (major, created): (bool, String) = sqlx::query_as(
        "SELECT j.major, s.value FROM jobs j, settings s WHERE j.id = 7 AND s.key = 'created_at'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(major);
    assert_eq!(created, "2026-11-28T10:00:00Z", "the old installation time is kept");
    let (next,): (i64,) = sqlx::query_as(
        "INSERT INTO jobs (host_id, project, action, requested_by, state, created_at) \
         VALUES (1, 'other', 'rollback', 'ensui', 'sent', 200) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(next, 8, "job ids continue, never reused");
    let (host, project): (String, String) = sqlx::query_as(
        "SELECT h.name, p.host_project FROM hosts h JOIN projects p ON p.host_id = h.id WHERE p.id = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (host.as_str(), project.as_str()),
        ("vclubroom-prod", "vclubroom"),
        "under the new names (D106)"
    );
    pool.close().await;

    let again = migrate::from_sqlite(&config, &file).await.unwrap_err();
    assert!(again.contains("already has data"), "{again}");
}
