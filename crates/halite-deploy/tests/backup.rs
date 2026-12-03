//! Backups while serving, verification, restore onto a new server or over existing data,
//! refusal while the control plane runs, and retention.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use halite_deploy::backup::{self, BackupError, LockError};
use halite_deploy::config::Config;
use halite_deploy::{accounts, db, secrets};

async fn config_at(data: &Path) -> Config {
    let mut c = Config::parse(
        "[web]\nlisten = \"127.0.0.1:8080\"\npublic_url = \"https://halite.example.net\"\n\
         [agents]\nlisten = \"0.0.0.0:7443\"\naddress = \"halite.example.net:7443\"\n",
    )
    .unwrap();
    c.data_dir = data.to_owned();
    c.database_url = halite_db::testing::database_url().await;
    c
}

async fn plane() -> (tempfile::TempDir, Config, sqlx::PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let config = config_at(&dir.path().join("data")).await;
    let pool = db::open(&config.data_dir, &config.database_url).await.unwrap();
    halite_deploy::ca::Ca::load_or_create(&config.data_dir, "halite.test").unwrap();
    secrets::Sealer::load_or_create(&config.data_dir).unwrap();
    (dir, config, pool)
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_backup_restores_everything_including_sealed_secrets() {
    let (dir, config, pool) = plane().await;
    let data = config.data_dir.clone();
    accounts::add(&pool, "mario-f", accounts::Role::Admin).await.unwrap();
    let keys = secrets::Sealer::load_or_create(&data).unwrap();
    halite_deploy::versions::set_credentials(&pool, &keys, "ghcr.io", "bot", "token-123").await.unwrap();
    let serving = backup::lock(&data).unwrap();

    let into = dir.path().join("backups");
    let made = backup::create(&config, &into, 14).unwrap();
    assert_eq!(mode(&into), 0o700);
    assert_eq!(mode(&made), 0o700);
    for f in backup::FILES.iter().chain(&["database.dump"]) {
        assert_eq!(mode(&made.join(f)), 0o600, "{f}");
    }
    backup::verify(&config, &made).unwrap();
    // While the control plane holds the lock, restoring is refused.
    assert!(matches!(
        backup::restore(&config, &made, None),
        Err(BackupError::Lock(LockError::Running { .. }))
    ));
    drop(serving);

    // Restore onto a new server: an empty data directory and a new, empty database.
    let fresh = config_at(&dir.path().join("new-server")).await;
    backup::restore(&fresh, &made, None).unwrap();
    let restored = db::open(&fresh.data_dir, &fresh.database_url).await.unwrap();
    assert_eq!(accounts::find(&restored, "mario-f").await.unwrap().login, "mario-f");
    let keys2 = secrets::Sealer::load_or_create(&fresh.data_dir).unwrap();
    let row: (Vec<u8>,) =
        sqlx::query_as("SELECT secret FROM registry_credentials").fetch_one(&restored).await.unwrap();
    assert_eq!(keys2.open("registry:ghcr.io", &row.0).unwrap(), b"token-123", "secret.key came along");
    let ca = halite_deploy::ca::Ca::load_or_create(&fresh.data_dir, "halite.test").unwrap();
    let original = halite_deploy::ca::Ca::load_or_create(&data, "halite.test").unwrap();
    assert_eq!(ca.fingerprint, original.fingerprint, "the same CA, so enrolled agents keep working");

    // Restore over existing data: the replaced database and files are kept aside.
    accounts::add(&pool, "later-user", accounts::Role::Viewer).await.unwrap();
    pool.close().await;
    let aside: PathBuf = backup::restore(&config, &made, None).unwrap().aside;
    assert!(aside.join("database.dump").is_file() && aside.join("secret.key").is_file());
    let back = db::open(&data, &config.database_url).await.unwrap();
    assert!(accounts::find(&back, "later-user").await.is_err(), "the state from the backup");
    assert!(accounts::find(&back, "mario-f").await.is_ok());
}

#[tokio::test]
async fn damaged_or_foreign_backups_are_refused_before_touching_anything() {
    let (dir, config, _pool) = plane().await;
    let made = backup::create(&config, &dir.path().join("b"), 14).unwrap();
    std::fs::write(made.join("secret.key"), [0u8; 32]).unwrap();
    let target = config_at(&dir.path().join("target")).await;
    let err = backup::restore(&target, &made, None).unwrap_err();
    assert!(err.to_string().contains("secret.key doesn't match its checksum"), "{err}");
    assert!(!target.data_dir.join("secret.key").exists(), "nothing restored");

    let other = dir.path().join("not-a-backup");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("MANIFEST"), "something else\n").unwrap();
    assert!(
        backup::verify(&config, &other).unwrap_err().to_string().contains("isn't a halite-deploy backup")
    );
}

#[tokio::test]
async fn only_the_newest_backups_are_kept() {
    let (dir, config, _pool) = plane().await;
    let into = dir.path().join("b");
    let mut made = Vec::new();
    for _ in 0..4 {
        made.push(backup::create(&config, &into, 2).unwrap());
    }
    let left = backup::list(&into).unwrap();
    assert_eq!(left, made[2..].to_vec(), "the two newest");
    assert!(made.windows(2).all(|w| w[0] < w[1]), "names sort by time even within one second");
}
