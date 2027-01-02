//! `uniwrt reset-admin [USERNAME]` (features/security.md, Users; D-153): a forgotten admin
//! password replaced by a random one, printed once. It opens the controller's database beside
//! the running controller, so no restart is needed; [`uniwrt_api::reset_admin`] does the work.

use std::sync::Arc;

use anyhow::{Context as _, bail};
use uniwrt_core::{Clock as _, SystemClock};
use uniwrt_store::{Store, Vault, controller_backup::DATABASE};

use crate::{cli::ResetAdminArgs, master_key};

pub(crate) fn run(args: &ResetAdminArgs) -> anyhow::Result<()> {
    let data_dir = std::path::absolute(&args.data_dir)?;
    let database = data_dir.join(DATABASE);
    // Opening would create an empty database: a wrong directory should fail instead.
    if !database.is_file() {
        bail!(
            "no controller database at {}: point --data-dir (UNIWRT_DATA_DIR) at the controller's data directory",
            database.display()
        );
    }
    let key_path = args
        .master_key_file
        .clone()
        .unwrap_or_else(|| data_dir.join("master.key"));
    // Resetting users needs only the database: a missing, malformed or wrong master key must
    // not block the documented recovery path. Open the vault when the key is valid so legacy
    // plaintext rows are still resealed and cleaned on a reset-admin-only open; otherwise skip
    // that cleanup with a warning.
    let key = match master_key::existing_key(&key_path) {
        Ok(key) => key,
        Err(err) => {
            eprintln!(
                "uniwrt: warning: cannot read the master key {}; skipping the vault cleanup: {err:#}",
                key_path.display()
            );
            None
        }
    };
    if key.is_none() && !key_path.is_file() {
        eprintln!(
            "uniwrt: warning: no master key at {}; skipping the vault cleanup",
            key_path.display()
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let reset = runtime.block_on(async {
        let store = Store::open(&database, Arc::new(SystemClock))
            .await
            .with_context(|| format!("cannot open {}", database.display()))?;
        if let Some(key) = &key
            && let Err(err) = Vault::open(&store, key).await
        {
            eprintln!(
                "uniwrt: warning: cannot open the vault with the master key; skipping the vault cleanup: {err:#}"
            );
        }
        let reset =
            uniwrt_api::reset_admin(&store, args.username.as_deref(), SystemClock.now()).await;
        store.close().await;
        anyhow::Ok(reset?)
    })?;
    println!(
        "The new password of {}:\n\n    {}\n\nSign in with it, then change it from your account menu. Their sessions ended.\nIf the sign-in page asks you to wait, earlier failed attempts are still counted: wait as it says.",
        reset.username,
        reset.password.as_str()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use uniwrt_core::SystemClock;
    use uniwrt_store::{MasterKey, Store, UserRepo as _, Vault, VaultRepo as _};
    use zeroize::Zeroizing;

    use crate::cli::ResetAdminArgs;

    fn seed(dir: &tempfile::TempDir, key: Option<&MasterKey>) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let database = dir.path().join("uniwrt.db");
            let store = Store::open(&database, Arc::new(SystemClock)).await.unwrap();
            store
                .create_first_user("admin", uniwrt_model::user::Role::Admin, "old hash")
                .await
                .unwrap();
            if let Some(key) = key {
                let vault = Vault::open(&store, key).await.unwrap();
                vault
                    .put_secret("s", Zeroizing::new(b"sealed".to_vec()))
                    .await
                    .unwrap();
            }
            store.close().await;
        });
    }

    fn reset(dir: &tempfile::TempDir) -> anyhow::Result<()> {
        super::run(&ResetAdminArgs {
            username: None,
            data_dir: dir.path().to_path_buf(),
            master_key_file: None,
        })
    }

    fn hash(dir: &tempfile::TempDir) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let store = Store::open(dir.path().join("uniwrt.db"), Arc::new(SystemClock))
                .await
                .unwrap();
            let hash = store.credentials("admin").await.unwrap().unwrap().1;
            store.close().await;
            hash
        })
    }

    #[test]
    fn a_malformed_master_key_does_not_block_resetting_the_admin() {
        let dir = tempfile::tempdir().unwrap();
        seed(&dir, None);
        fs::write(dir.path().join("master.key"), "not a key\n").unwrap();
        reset(&dir).expect("reset-admin works with a malformed key");
        assert_ne!(hash(&dir), "old hash");
    }

    #[test]
    fn a_wrong_or_unknown_master_key_does_not_block_resetting_the_admin() {
        let dir = tempfile::tempdir().unwrap();
        let key = MasterKey::generate().unwrap();
        seed(&dir, Some(&key));
        let wrong = MasterKey::generate().unwrap();
        fs::write(
            dir.path().join("master.key"),
            format!("{}\n", wrong.to_text().as_str()),
        )
        .unwrap();
        reset(&dir).expect("reset-admin works with a wrong key");
        assert_ne!(hash(&dir), "old hash");

        // A named key source beside a stale default file is honored.
        let named = dir.path().join("named.key");
        fs::write(&named, format!("{}\n", key.to_text().as_str())).unwrap();
        super::run(&ResetAdminArgs {
            username: Some("admin".to_owned()),
            data_dir: dir.path().to_path_buf(),
            master_key_file: Some(named),
        })
        .expect("reset-admin honors --master-key-file");
    }
}
