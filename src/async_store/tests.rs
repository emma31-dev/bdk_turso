use super::core::MANAGED_TABLES;
use super::*;
use bdk_chain::bitcoin::hashes::Hash;
use bdk_chain::{bitcoin::BlockHash, local_chain};
use turso::Builder;

#[test]
fn options_default_to_disabled() {
    let options = Options::new();

    assert!(options.busy_timeout.is_none());
    assert!(options.transaction_behavior.is_none());
    assert!(options.encryption.is_none());
    #[cfg(feature = "remote")]
    {
        assert!(options.remote_encryption.is_none());
        assert!(options.bootstrap_if_empty.is_none());
        assert!(options.long_poll_timeout.is_none());
        assert!(options.client_name.is_none());
        assert!(options.auth_token_fn.is_none());
        assert!(options.partial_sync_opts.is_none());
        assert!(options.logical_mvcc_pull.is_none());
    }
}

#[test]
fn busy_timeout_records_the_configured_value() {
    let default = Options::new();
    assert_eq!(default.busy_timeout, None);

    let configured = Options::new().with_busy_timeout(Duration::from_millis(250));
    assert_eq!(configured.busy_timeout, Some(Duration::from_millis(250)));
}

#[tokio::test]
async fn store_defaults_to_a_five_second_busy_timeout() -> anyhow::Result<()> {
    assert_eq!(DEFAULT_BUSY_TIMEOUT, Duration::from_secs(5));

    let store = Store::new_memory().await?;
    assert_eq!(store.configured_busy_timeout(), Duration::from_secs(5));

    let store = Store::new_with_options(
        ":memory:",
        Options::new().with_busy_timeout(Duration::from_millis(250)),
    )
    .await?;
    assert_eq!(store.configured_busy_timeout(), Duration::from_millis(250));
    Ok(())
}

#[test]
fn generated_encryption_opts_use_a_random_aes256gcm_key() {
    let first = generate_encryption_opts();
    let second = generate_encryption_opts();

    assert_eq!(first.cipher, "aes256gcm");
    assert_eq!(first.hexkey.len(), 64);
    assert!(first.hexkey.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(first.hexkey, second.hexkey);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn unsupported_remote_options_return_actionable_errors() -> anyhow::Result<()> {
    let local_encryption = Options::new().with_encryption(EncryptionOpts {
        cipher: "aes256gcm".to_owned(),
        hexkey: "00".repeat(32),
    });
    let error = Store::new_remote_with_options(
        ":memory:",
        "libsql://unused.turso.io",
        "unused-token",
        local_encryption,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, Error::UnsupportedOption(message) if message.contains("local at-rest encryption"))
    );

    let error = Store::new_remote_with_options(
        ":memory:",
        "libsql://unused.turso.io",
        "unused-token",
        Options::new().with_transaction_behavior(TransactionBehavior::Concurrent),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, Error::UnsupportedOption(message) if message.contains("Concurrent transaction behavior"))
    );

    let remote_encryption = Options::new()
        .with_remote_encryption("unused-key", turso::sync::RemoteEncryptionCipher::Aes256Gcm);
    let error = Store::new_with_options(":memory:", remote_encryption)
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::UnsupportedOption(message) if message.contains("remote encryption"))
    );
    Ok(())
}

#[tokio::test]
async fn local_stores_have_no_remote_cache_surface() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    assert!(!store.pull().await?);
    store.checkpoint().await?;
    store.flush_cache().await?;
    assert!(store.cache_stats().await?.is_none());
    assert!(store.cache_path().is_none());
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_cache_options_are_recorded() {
    let partial = PartialSyncOpts {
        bootstrap_strategy: None,
        segment_size: 4096,
        prefetch: true,
    };
    let options = Options::new()
        .with_bootstrap_if_empty(false)
        .with_long_poll_timeout(Duration::from_secs(5))
        .with_client_name("bdk-turso-test")
        .with_partial_sync_opts_experimental(partial)
        .with_logical_mvcc_pull(true);

    assert_eq!(options.bootstrap_if_empty, Some(false));
    assert_eq!(options.long_poll_timeout, Some(Duration::from_secs(5)));
    assert_eq!(options.client_name.as_deref(), Some("bdk-turso-test"));
    assert!(options.partial_sync_opts.is_some());
    assert_eq!(options.logical_mvcc_pull, Some(true));
    assert!(options.has_sync_cache_options());
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn auth_token_fn_is_recorded_and_callable() {
    let options = Options::new()
        .with_auth_token_fn(|| async { Ok::<_, turso::Error>("rotated-token".to_owned()) });
    let token_fn = options
        .auth_token_fn
        .as_ref()
        .expect("auth token callback is recorded");
    assert_eq!(
        token_fn().await.expect("token callback succeeds"),
        "rotated-token"
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_cache_options_are_rejected_by_local_stores() -> anyhow::Result<()> {
    let error = Store::new_with_options(":memory:", Options::new().with_client_name("local"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::UnsupportedOption(message) if message.contains("remote sync cache options"))
    );
    Ok(())
}

#[tokio::test]
async fn wrapped_database_options_are_unknown() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    assert!(store.options().is_some());

    let database = Builder::new_local(":memory:").build().await?;
    let wrapped = Store::from_database(database);
    assert!(wrapped.options().is_none());
    Ok(())
}

#[tokio::test]
async fn migrate_creates_default_and_feature_enabled_schemas() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;

    let conn = store.connect().await?;
    let mut rows = conn
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'block'",
            (),
        )
        .await?;
    assert!(rows.next().await?.is_some());

    let mut rows = conn
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'network'",
            (),
        )
        .await?;
    assert_eq!(rows.next().await?.is_some(), cfg!(feature = "wallet"));

    let mut rows = conn
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'psbt'",
            (),
        )
        .await?;
    assert_eq!(rows.next().await?.is_some(), cfg!(feature = "psbt"));
    Ok(())
}

#[tokio::test]
async fn migrate_creates_lookup_indexes() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;

    let names = index_names(&store).await?;
    for expected in [
        "anchor_block_hash_idx",
        "anchor_txid_idx",
        "block_hash_idx",
        "txout_script_idx",
    ] {
        assert!(
            names.contains(&expected.to_owned()),
            "missing index `{expected}`; found {names:?}"
        );
    }
    #[cfg(feature = "wallet")]
    assert!(
        names.contains(&"keychain_script_pubkey_script_idx".to_owned()),
        "missing wallet script index; found {names:?}"
    );
    Ok(())
}

#[tokio::test]
async fn migrate_to_copies_indexes() -> anyhow::Result<()> {
    let source = Store::new_memory().await?;
    source.migrate().await?;

    let destination = Store::new_memory().await?;
    source.migrate_to(&destination).await?;

    assert_eq!(
        index_names(&source).await?,
        index_names(&destination).await?
    );
    Ok(())
}

#[tokio::test]
async fn wipe_clears_managed_tables_created_by_other_builds() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    let conn = store.connect().await?;
    conn.execute_batch(
        "CREATE TABLE block (height INTEGER PRIMARY KEY NOT NULL, hash TEXT NOT NULL);
         CREATE TABLE tx (txid TEXT NOT NULL PRIMARY KEY);
         CREATE TABLE txout (
             txid TEXT NOT NULL,
             vout INTEGER NOT NULL,
             PRIMARY KEY (txid, vout)
         );
         CREATE TABLE anchor (
             block_height INTEGER NOT NULL,
             block_hash TEXT NOT NULL,
             txid TEXT NOT NULL,
             confirmation_time INTEGER NOT NULL,
             PRIMARY KEY (block_height, block_hash, txid)
         );
         CREATE TABLE keychain (keychain INTEGER NOT NULL PRIMARY KEY, descriptor TEXT NOT NULL);
         CREATE TABLE keychain_last_revealed (
             descriptor_id TEXT NOT NULL PRIMARY KEY,
             last_revealed INTEGER
         );
         CREATE TABLE keychain_script_pubkey (
             descriptor_id TEXT NOT NULL,
             derivation_index INTEGER,
             script BLOB,
             PRIMARY KEY (descriptor_id, derivation_index)
         );
         CREATE TABLE network (
             id INTEGER NOT NULL DEFAULT 0 CHECK (id = 0),
             network TEXT NOT NULL,
             PRIMARY KEY (id)
         );
         CREATE TABLE locked_outpoint (
             txid TEXT NOT NULL,
             vout INTEGER NOT NULL,
             PRIMARY KEY (txid, vout)
         );
         CREATE TABLE psbt (unsigned_txid TEXT NOT NULL PRIMARY KEY, data BLOB NOT NULL);
         INSERT INTO block VALUES (1, 'hash');
         INSERT INTO tx (txid) VALUES ('tx');
         INSERT INTO txout (txid, vout) VALUES ('tx', 0);
         INSERT INTO anchor (block_height, block_hash, txid, confirmation_time)
             VALUES (1, 'hash', 'tx', 0);
         INSERT INTO keychain VALUES (0, 'descriptor');
         INSERT INTO keychain_last_revealed VALUES ('descriptor', 0);
         INSERT INTO keychain_script_pubkey (descriptor_id, derivation_index, script)
             VALUES ('descriptor', 0, x'00');
         INSERT INTO network (id, network) VALUES (0, 'signet');
         INSERT INTO locked_outpoint VALUES ('tx', 0);
         INSERT INTO psbt VALUES ('txid', x'00');",
    )
    .await?;
    drop(conn);

    store.wipe().await?;

    let conn = store.connect().await?;
    for table in MANAGED_TABLES {
        let mut rows = conn
            .query(
                format!("SELECT COUNT(*) FROM {}", Store::quote_identifier(table)),
                (),
            )
            .await?;
        let row = rows.next().await?.expect("COUNT returns one row");
        assert_eq!(row.get::<i64>(0)?, 0, "table `{table}` was not wiped");
    }
    Ok(())
}

#[tokio::test]
async fn wipe_leaves_unmanaged_tables_untouched() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    let conn = store.connect().await?;
    conn.execute_batch(
        "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO app_settings VALUES ('theme', 'dark');
         CREATE TABLE block (height INTEGER PRIMARY KEY NOT NULL, hash TEXT NOT NULL);
         INSERT INTO block VALUES (1, 'hash');",
    )
    .await?;
    drop(conn);

    store.wipe().await?;

    let conn = store.connect().await?;
    let mut rows = conn.query("SELECT COUNT(*) FROM app_settings", ()).await?;
    let row = rows.next().await?.expect("COUNT returns one row");
    assert_eq!(row.get::<i64>(0)?, 1, "unmanaged rows were deleted");
    Ok(())
}

async fn index_names(store: &Store) -> anyhow::Result<Vec<String>> {
    let conn = store.connect().await?;
    let mut rows = conn
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL ORDER BY name",
            (),
        )
        .await?;
    let mut names = Vec::new();
    while let Some(row) = rows.next().await? {
        names.push(row.get::<String>(0)?);
    }
    Ok(names)
}

#[test]
fn transaction_behavior_last_call_wins() {
    let options = Options::new()
        .with_transaction_behavior(TransactionBehavior::Immediate)
        .with_transaction_behavior(TransactionBehavior::Exclusive);

    assert!(matches!(
        options.transaction_behavior,
        Some(TransactionBehavior::Exclusive)
    ));
}

#[tokio::test]
async fn concurrent_transaction_behavior_enables_mvcc() -> anyhow::Result<()> {
    let store = Store::new_memory_with_options(
        Options::new().with_transaction_behavior(TransactionBehavior::Concurrent),
    )
    .await?;
    store.migrate().await?;

    let conn = store.connect().await?;
    let mut rows = conn.query("PRAGMA journal_mode", ()).await?;
    let row = rows
        .next()
        .await?
        .expect("journal_mode should return a row");
    assert_eq!(row.get::<String>(0)?, "mvcc");

    let mut changeset = local_chain::ChangeSet::default();
    changeset.blocks.insert(7, Some(Hash::hash(b"concurrent")));
    store.write_local_chain(&changeset).await?;
    assert_eq!(store.read_local_chain().await?, changeset);
    Ok(())
}

#[tokio::test]
async fn each_transaction_behavior_can_write() -> anyhow::Result<()> {
    for behavior in [
        TransactionBehavior::Deferred,
        TransactionBehavior::Immediate,
        TransactionBehavior::Exclusive,
    ] {
        let store =
            Store::new_memory_with_options(Options::new().with_transaction_behavior(behavior))
                .await?;
        store.migrate().await?;

        let mut changeset = local_chain::ChangeSet::default();
        changeset.blocks.insert(1, Some(Hash::hash(b"behavior")));
        store.write_local_chain(&changeset).await?;
        assert_eq!(store.read_local_chain().await?, changeset);
    }
    Ok(())
}

#[tokio::test]
async fn lookup_queries_use_default_indexes() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;
    let conn = store.connect().await?;

    let mut lookups = vec![
        (
            "EXPLAIN QUERY PLAN SELECT height FROM block WHERE hash = 'x'",
            "block_hash_idx",
        ),
        (
            "EXPLAIN QUERY PLAN SELECT txid FROM txout WHERE script = x'00'",
            "txout_script_idx",
        ),
        (
            "EXPLAIN QUERY PLAN SELECT block_height FROM anchor WHERE txid = 'x'",
            "anchor_txid_idx",
        ),
        (
            "EXPLAIN QUERY PLAN SELECT txid FROM anchor WHERE block_hash = 'x'",
            "anchor_block_hash_idx",
        ),
    ];
    #[cfg(feature = "wallet")]
    lookups.push((
        "EXPLAIN QUERY PLAN SELECT descriptor_id FROM keychain_script_pubkey WHERE script = x'00'",
        "keychain_script_pubkey_script_idx",
    ));

    for (sql, index) in lookups {
        let mut rows = conn.query(sql, ()).await?;
        let mut plan = String::new();
        while let Some(row) = rows.next().await? {
            plan.push_str(&row.get::<String>(3)?);
            plan.push('\n');
        }
        assert!(
            plan.contains(index),
            "`{sql}` did not use `{index}`:\n{plan}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn block_table_height_rebases_reorgs() -> anyhow::Result<()> {
    let mut changeset = local_chain::ChangeSet::default();
    changeset.blocks.insert(0, Some(Hash::hash(b"0")));
    changeset.blocks.insert(1, Some(Hash::hash(b"1")));

    let store = Store::new_memory().await?;
    store.migrate().await?;
    store.write_local_chain(&changeset).await?;

    changeset.blocks.insert(1, Some(Hash::hash(b"1a")));
    store.write_local_chain(&changeset).await?;

    let conn = store.connect().await?;
    let mut rows = conn
        .query("SELECT height, hash FROM block WHERE height = 1", ())
        .await?;
    let row = rows.next().await?.expect("expected block row");
    let row_hash: String = row.get(1)?;
    let expected_hash = BlockHash::hash(b"1a").to_string();
    assert_eq!(row_hash, expected_hash);

    let mut changeset = local_chain::ChangeSet::default();
    changeset.blocks.insert(1, None);
    store.write_local_chain(&changeset).await?;

    changeset.blocks.insert(1, Some(Hash::hash(b"1a")));
    store.write_local_chain(&changeset).await?;

    let conn = store.connect().await?;
    let mut rows = conn
        .query("SELECT height, hash FROM block WHERE height = 1", ())
        .await?;
    let row = rows.next().await?.expect("expected block row");
    let row_hash: String = row.get(1)?;
    let expected_hash = BlockHash::hash(b"1a").to_string();
    assert_eq!(row_hash, expected_hash);

    Ok(())
}
