//! Backups while serving, verification, restore into an empty or existing data
//! directory, refusal while the control plane runs, and retention.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use halite_cicd::backup::{self, BackupError};
use halite_cicd::{accounts, db, secrets};

async fn data_dir() -> (tempfile::TempDir, std::path::PathBuf, sqlx::SqlitePool) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let pool = db::open(&data).await.unwrap();
    halite_cicd::ca::Ca::load_or_create(&data, "halite.test").unwrap();
    secrets::Sealer::load_or_create(&data).unwrap();
    (dir, data, pool)
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_backup_restores_everything_including_sealed_secrets() {
    let (dir, data, pool) = data_dir().await;
    accounts::add(&pool, "mario-f", accounts::Role::Admin).await.unwrap();
    let keys = secrets::Sealer::load_or_create(&data).unwrap();
    halite_cicd::versions::set_credentials(&pool, &keys, "ghcr.io", "bot", "token-123").await.unwrap();
    let serving = backup::lock(&data).unwrap();

    let into = dir.path().join("backups");
    let made = backup::create(&pool, &data, &into, 14).await.unwrap();
    assert_eq!(mode(&into), 0o700);
    assert_eq!(mode(&made), 0o700);
    for f in backup::FILES {
        assert_eq!(mode(&made.join(f)), 0o600, "{f}");
    }
    backup::verify(&made).await.unwrap();
    // While the control plane holds the lock, restoring is refused.
    assert!(matches!(backup::restore(&made, &data).await, Err(BackupError::Running(_))));
    drop(serving);

    // Restore into a fresh directory, as on a new server.
    let fresh = dir.path().join("new-server");
    assert_eq!(backup::restore(&made, &fresh).await.unwrap(), None, "nothing to move aside");
    let restored = db::open(&fresh).await.unwrap();
    assert_eq!(accounts::find(&restored, "mario-f").await.unwrap().login, "mario-f");
    let keys2 = secrets::Sealer::load_or_create(&fresh).unwrap();
    let row: (Vec<u8>,) =
        sqlx::query_as("SELECT secret FROM registry_credentials").fetch_one(&restored).await.unwrap();
    assert_eq!(keys2.open("registry:ghcr.io", &row.0).unwrap(), b"token-123", "secret.key came along");
    let ca = halite_cicd::ca::Ca::load_or_create(&fresh, "halite.test").unwrap();
    let original = halite_cicd::ca::Ca::load_or_create(&data, "halite.test").unwrap();
    assert_eq!(ca.fingerprint, original.fingerprint, "the same CA, so enrolled agents keep working");

    // Restore over existing data: the replaced files are kept aside.
    accounts::add(&pool, "later-user", accounts::Role::Viewer).await.unwrap();
    pool.close().await;
    let aside = backup::restore(&made, &data).await.unwrap().expect("old files moved aside");
    assert!(aside.join("halite.db").is_file() && aside.join("secret.key").is_file());
    let back = db::open(&data).await.unwrap();
    assert!(accounts::find(&back, "later-user").await.is_err(), "the state from the backup");
}

#[tokio::test]
async fn damaged_or_foreign_backups_are_refused_before_touching_anything() {
    let (dir, data, pool) = data_dir().await;
    let made = backup::create(&pool, &data, &dir.path().join("b"), 14).await.unwrap();
    let key = made.join("secret.key");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&key, [0u8; 32]).unwrap();
    let err = backup::restore(&made, &dir.path().join("target")).await.unwrap_err();
    assert!(err.to_string().contains("secret.key doesn't match its checksum"), "{err}");
    assert!(!dir.path().join("target").join("halite.db").exists(), "nothing restored");

    let other = dir.path().join("not-a-backup");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("MANIFEST"), "something else\n").unwrap();
    assert!(backup::verify(&other).await.unwrap_err().to_string().contains("isn't a halite-cicd backup"));
}

#[tokio::test]
async fn only_the_newest_backups_are_kept() {
    let (dir, data, pool) = data_dir().await;
    let into = dir.path().join("b");
    let mut made = Vec::new();
    for _ in 0..4 {
        made.push(backup::create(&pool, &data, &into, 2).await.unwrap());
    }
    let left = backup::list(&into).unwrap();
    assert_eq!(left, made[2..].to_vec(), "the two newest");
    assert!(made.windows(2).all(|w| w[0] < w[1]), "names sort by time even within one second");
}
