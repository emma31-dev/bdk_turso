#![cfg(feature = "wallet")]

use std::{collections::BTreeMap, path::Path, sync::Arc};

use bdk_chain::{
    BlockId, ConfirmationBlockTime, DescriptorExt, Merge,
    bitcoin::{
        Amount, BlockHash, Network, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, Txid, absolute,
        hashes::Hash, transaction,
    },
    keychain_txout, local_chain,
    miniscript::descriptor::{Descriptor, DescriptorPublicKey},
    tx_graph,
};
use bdk_turso::{
    EncryptionOpts, Error, Options, Store, TransactionBehavior, generate_encryption_opts,
};
use bdk_wallet::{ChangeSet, KeychainKind, Wallet, locked_outpoints};

const EXTERNAL_DESCRIPTOR: &str = "wpkh([41f2aed0/84h/1h/0h]tpubDDFSdQWw75hk1ewbwnNpPp5DvXFRKt68ioPoyJDY752cNHKkFxPWqkqCyCf4hxrEfpuxh46QisehL3m8Bi6MsAv394QVLopwbtfvryFQNUH/0/*)#g0w0ymmw";
const INTERNAL_DESCRIPTOR: &str = "wpkh([41f2aed0/84h/1h/0h]tpubDDFSdQWw75hk1ewbwnNpPp5DvXFRKt68ioPoyJDY752cNHKkFxPWqkqCyCf4hxrEfpuxh46QisehL3m8Bi6MsAv394QVLopwbtfvryFQNUH/1/*)#emtwewtk";

#[cfg(feature = "blocking")]
fn open_store(path: &Path) -> anyhow::Result<Store> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(Store::new(
        path.to_str().expect("temporary path is valid UTF-8"),
    ))?)
}

#[cfg(feature = "blocking")]
#[test]
fn wallet_persister_persists_wallet_changeset() {
    bdk_wallet::persist_test_utils::persist_wallet_changeset("wallet.db", open_store);
}

#[cfg(feature = "blocking")]
#[test]
fn wallet_persister_persists_multiple_wallet_changesets() {
    // A `Store` holds one wallet, so each of the two stores gets its own database file.
    bdk_wallet::persist_test_utils::persist_multiple_wallet_changesets("wallet.db", |path| {
        let first = path.with_file_name("first.db");
        let second = path.with_file_name("second.db");
        Ok((open_store(&first)?, open_store(&second)?))
    });
}

#[cfg(feature = "blocking")]
#[test]
fn wallet_persister_persists_network() {
    bdk_wallet::persist_test_utils::persist_network("wallet.db", open_store);
}

#[cfg(feature = "blocking")]
#[test]
fn wallet_persister_persists_keychains() {
    bdk_wallet::persist_test_utils::persist_keychains("wallet.db", open_store);
}

#[cfg(feature = "blocking")]
#[test]
fn wallet_persister_persists_single_keychain() {
    bdk_wallet::persist_test_utils::persist_single_keychain("wallet.db", open_store);
}

#[tokio::test]
async fn store_opens_with_multiprocess_wal() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("options.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");

    // Non-concurrent transaction behavior enables multi-process WAL automatically.
    let store = Store::new_with_options(path, Options::new()).await?;
    store.migrate().await?;

    let expected = full_changeset(31);
    store.write_changeset(&expected).await?;
    assert_eq!(store.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn store_opens_with_concurrent_transactions() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("concurrent.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let options = Options::new().with_transaction_behavior(TransactionBehavior::Concurrent);

    let store = Store::new_with_options(path, options).await?;
    store.migrate().await?;

    let expected = full_changeset(32);
    store.write_changeset(&expected).await?;
    assert_eq!(store.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn store_opens_with_encryption_options() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("encrypted.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let options = Options::new().with_encryption(EncryptionOpts {
        cipher: "aes256gcm".to_owned(),
        hexkey: "00".repeat(32),
    });

    let store = Store::new_with_options(path, options).await?;
    store.migrate().await?;
    Ok(())
}

#[tokio::test]
async fn encrypted_file_is_not_readable_by_bdk_sqlite() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("encrypted.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let options = Options::new().with_encryption(EncryptionOpts {
        cipher: "aes256gcm".to_owned(),
        hexkey: "00".repeat(32),
    });
    let expected = full_changeset(21);

    let store = Store::new_with_options(path, options).await?;
    store.migrate().await?;
    store.write_changeset(&expected).await?;
    drop(store);

    if let Ok(sqlite_store) = bdk_sqlite::Store::new(path).await {
        assert!(
            sqlite_store.read_changeset().await.is_err(),
            "bdk_sqlite unexpectedly read an encrypted Turso database"
        );
    }
    Ok(())
}

#[tokio::test]
async fn encrypted_file_round_trips_changeset() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("encrypted.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let options = Options::new().with_encryption(generate_encryption_opts());
    let expected = full_changeset(23);

    let store = Store::new_with_options(path, options.clone()).await?;
    store.migrate().await?;
    store.write_changeset(&expected).await?;
    drop(store);

    let store = Store::new_with_options(path, options).await?;
    assert_eq!(store.read_changeset().await?, expected);
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
#[ignore = "requires a disposable Turso sync endpoint and credentials"]
async fn remote_store_syncs_changesets_between_local_caches() -> anyhow::Result<()> {
    let remote_url = std::env::var("BDK_TURSO_REMOTE_URL")?;
    let auth_token = std::env::var("BDK_TURSO_AUTH_TOKEN")?;
    let expected = full_changeset(22);

    let first_dir = tempfile::tempdir()?;
    let first_path = first_dir.path().join("first-cache.db");
    let first_path = first_path.to_str().expect("temporary path is valid UTF-8");
    let first = Store::new_remote(first_path, &remote_url, &auth_token).await?;
    first.migrate().await?;

    // Create the second cache after the schema exists but before any wallet data is written, so
    // its bootstrap does not already include the changeset.
    let second_dir = tempfile::tempdir()?;
    let second_path = second_dir.path().join("second-cache.db");
    let second_path = second_path.to_str().expect("temporary path is valid UTF-8");
    let second = Store::new_remote(second_path, &remote_url, &auth_token).await?;

    // A newly bootstrapped cache has no pending remote changes.
    assert!(!second.pull().await?);

    first.write_changeset(&expected).await?;
    assert!(second.pull().await?, "pull should apply the new changeset");
    assert!(!second.pull().await?, "a second pull should be a no-op");
    assert_eq!(second.read_changeset().await?, expected);

    // Cache lifecycle methods are available for remote stores.
    assert!(second.cache_path().is_some());
    assert!(second.cache_stats().await?.is_some());
    second.flush_cache().await?;

    drop(first);
    drop(second);
    Ok(())
}

#[cfg(feature = "remote")]
#[tokio::test]
#[ignore = "requires a disposable Turso sync endpoint and credentials"]
async fn remote_store_wipe_propagates_to_other_caches() -> anyhow::Result<()> {
    let remote_url = std::env::var("BDK_TURSO_REMOTE_URL")?;
    let auth_token = std::env::var("BDK_TURSO_AUTH_TOKEN")?;
    let expected = full_changeset(43);

    let first_dir = tempfile::tempdir()?;
    let first_path = first_dir.path().join("first-cache.db");
    let first_path = first_path.to_str().expect("temporary path is valid UTF-8");
    let first = Store::new_remote(first_path, &remote_url, &auth_token).await?;
    first.migrate().await?;

    let second_dir = tempfile::tempdir()?;
    let second_path = second_dir.path().join("second-cache.db");
    let second_path = second_path.to_str().expect("temporary path is valid UTF-8");
    let second = Store::new_remote(second_path, &remote_url, &auth_token).await?;

    first.write_changeset(&expected).await?;
    assert!(second.pull().await?);
    assert_eq!(second.read_changeset().await?, expected);

    first.wipe().await?;
    assert_eq!(first.read_changeset().await?, ChangeSet::default());

    assert!(second.pull().await?, "pull should apply the remote wipe");
    assert_eq!(second.read_changeset().await?, ChangeSet::default());

    drop(first);
    drop(second);
    Ok(())
}

#[tokio::test]
async fn wipe_clears_populated_store_and_store_remains_usable() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;
    let first = full_changeset(41);
    store.write_changeset(&first).await?;
    assert_eq!(store.read_changeset().await?, first);

    store.wipe().await?;
    assert_eq!(store.read_changeset().await?, ChangeSet::default());

    // The schema, indexes, and connection are unchanged, so writes can resume immediately.
    store.migrate().await?;
    let second = full_changeset(42);
    store.write_changeset(&second).await?;
    assert_eq!(store.read_changeset().await?, second);
    Ok(())
}

#[tokio::test]
async fn wipe_clears_multiple_written_changesets() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;

    let mut expected = ChangeSet::default();
    for changeset in [
        full_changeset(45),
        ChangeSet {
            tx_graph: graph_changeset(46),
            ..ChangeSet::default()
        },
        ChangeSet {
            tx_graph: graph_changeset(47),
            ..ChangeSet::default()
        },
    ] {
        store.write_changeset(&changeset).await?;
        expected.merge(changeset);
        assert_eq!(store.read_changeset().await?, expected);
    }

    store.wipe().await?;
    assert_eq!(store.read_changeset().await?, ChangeSet::default());
    Ok(())
}

#[tokio::test]
async fn store_accepts_new_changesets_after_wipe() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("wipe-reuse.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");

    let store = Store::new(path).await?;
    store.migrate().await?;
    store.write_changeset(&full_changeset(48)).await?;

    store.wipe().await?;
    assert_eq!(store.read_changeset().await?, ChangeSet::default());

    let replacement = full_changeset(49);
    store.write_changeset(&replacement).await?;
    assert_eq!(store.read_changeset().await?, replacement);
    drop(store);

    let reopened = Store::new(path).await?;
    reopened.migrate().await?;
    assert_eq!(reopened.read_changeset().await?, replacement);
    Ok(())
}

#[tokio::test]
async fn wipe_before_migrate_is_a_noop() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;

    store.wipe().await?;
    store.migrate().await?;
    assert_eq!(store.read_changeset().await?, ChangeSet::default());
    Ok(())
}

#[cfg(feature = "psbt")]
#[tokio::test]
async fn wipe_clears_psbt_rows() -> anyhow::Result<()> {
    let store = Store::new_memory_with_options(encrypted_options()).await?;
    store.migrate().await?;
    let psbt = bdk_wallet::bitcoin::Psbt::from_unsigned_tx((*transaction(44)).clone())?;
    let txid = store.write_psbt(&psbt).await?;
    assert_eq!(store.read_psbt(txid).await?, Some(psbt));

    store.wipe().await?;
    assert_eq!(store.read_psbt(txid).await?, None);
    Ok(())
}

fn descriptors() -> (
    Descriptor<DescriptorPublicKey>,
    Descriptor<DescriptorPublicKey>,
) {
    (
        EXTERNAL_DESCRIPTOR.parse().unwrap(),
        INTERNAL_DESCRIPTOR.parse().unwrap(),
    )
}

fn transaction(seed: u8) -> Arc<Transaction> {
    Arc::new(Transaction {
        version: transaction::Version::ONE,
        lock_time: absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([seed; 32]), 0),
            ..TxIn::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(50_000 + u64::from(seed)),
            script_pubkey: ScriptBuf::from_bytes(vec![0x51, seed]),
        }],
    })
}

fn graph_changeset(seed: u8) -> tx_graph::ChangeSet<ConfirmationBlockTime> {
    let tx = transaction(seed);
    let txid = tx.compute_txid();
    let hash = BlockHash::from_byte_array([seed.wrapping_add(1); 32]);
    let anchor = ConfirmationBlockTime {
        block_id: BlockId {
            height: 100 + u32::from(seed),
            hash,
        },
        confirmation_time: 1_700_000_000 + u64::from(seed),
    };

    tx_graph::ChangeSet {
        txs: [tx.clone()].into(),
        txouts: [(OutPoint::new(txid, 0), tx.output[0].clone())].into(),
        anchors: [(anchor, txid)].into(),
        first_seen: [(txid, 1_000 + u64::from(seed))].into(),
        last_seen: [(txid, 2_000 + u64::from(seed))].into(),
        last_evicted: [(txid, 3_000 + u64::from(seed))].into(),
    }
}

fn full_changeset(seed: u8) -> ChangeSet {
    let (external, internal) = descriptors();
    let external_id = external.descriptor_id();
    let internal_id = internal.descriptor_id();
    let tx = transaction(seed);
    let txid = tx.compute_txid();
    let block_hash = BlockHash::from_byte_array([seed.wrapping_add(1); 32]);
    let height = 100 + u32::from(seed);

    ChangeSet {
        descriptor: Some(external),
        change_descriptor: Some(internal),
        network: Some(Network::Signet),
        local_chain: local_chain::ChangeSet {
            blocks: [(height, Some(block_hash))].into(),
        },
        tx_graph: graph_changeset(seed),
        indexer: keychain_txout::ChangeSet {
            last_revealed: [(external_id, 5 + u32::from(seed)), (internal_id, 3)].into(),
            spk_cache: [
                (
                    external_id,
                    [(0, ScriptBuf::from_bytes(vec![0x51, seed]))].into(),
                ),
                (
                    internal_id,
                    [(1, ScriptBuf::from_bytes(vec![0x52, seed]))].into(),
                ),
            ]
            .into(),
        },
        locked_outpoints: locked_outpoints::ChangeSet {
            outpoints: [(OutPoint::new(txid, 0), true)].into(),
        },
    }
}

async fn assert_persist_changesets(store: &Store, changesets: &[ChangeSet]) -> anyhow::Result<()> {
    store.migrate().await?;

    let mut expected = ChangeSet::default();
    assert_eq!(store.read_changeset().await?, expected);
    for changeset in changesets {
        store.write_changeset(changeset).await?;
        expected.merge(changeset.clone());
        assert_eq!(store.read_changeset().await?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn full_changeset_round_trips() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;

    assert_persist_changesets(&store, &[full_changeset(1)]).await
}

#[tokio::test]
async fn network_changeset_round_trips() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    let changeset = ChangeSet {
        network: Some(Network::Bitcoin),
        ..ChangeSet::default()
    };

    assert_persist_changesets(&store, &[changeset]).await
}

#[tokio::test]
async fn keychain_changeset_round_trips() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    let (descriptor, change_descriptor) = descriptors();
    let changeset = ChangeSet {
        descriptor: Some(descriptor),
        change_descriptor: Some(change_descriptor),
        ..ChangeSet::default()
    };

    assert_persist_changesets(&store, &[changeset]).await
}

#[tokio::test]
async fn wallet_component_writes_rebase_existing_values() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;

    let (external, internal) = descriptors();
    let mut descriptors = BTreeMap::from([(KeychainKind::External, external.clone())]);
    store.write_keychain_descriptors(&descriptors).await?;
    descriptors.insert(KeychainKind::External, internal.clone());
    store.write_keychain_descriptors(&descriptors).await?;
    assert_eq!(
        store
            .read_keychain_descriptors()
            .await?
            .get(&KeychainKind::External),
        Some(&internal)
    );

    let descriptor_id = external.descriptor_id();
    let old_script = ScriptBuf::from_bytes(vec![0x51]);
    let new_script = ScriptBuf::from_bytes(vec![0x52]);
    let mut indexer = keychain_txout::ChangeSet::default();
    indexer
        .spk_cache
        .entry(descriptor_id)
        .or_default()
        .insert(0, old_script);
    store.write_keychain_txout(&indexer).await?;
    indexer
        .spk_cache
        .get_mut(&descriptor_id)
        .expect("script cache was inserted")
        .insert(0, new_script.clone());
    store.write_keychain_txout(&indexer).await?;
    assert_eq!(
        store
            .read_keychain_txout()
            .await?
            .spk_cache
            .get(&descriptor_id)
            .and_then(|scripts| scripts.get(&0)),
        Some(&new_script)
    );

    let outpoint = OutPoint::new(Txid::from_byte_array([42; 32]), 1);
    let mut locked = locked_outpoints::ChangeSet::default();
    locked.outpoints.insert(outpoint, true);
    store.write_locked_outpoints(&locked).await?;
    store.write_locked_outpoints(&locked).await?;
    assert_eq!(
        store
            .read_locked_outpoints()
            .await?
            .outpoints
            .get(&outpoint),
        Some(&true)
    );
    Ok(())
}

#[tokio::test]
async fn reorged_block_round_trips_after_reopen() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("reorg.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let old_hash = BlockHash::hash(b"old block");
    let new_hash = BlockHash::hash(b"replacement block");

    {
        let store = Store::new(path).await?;
        store.migrate().await?;
        store
            .write_local_chain(&local_chain::ChangeSet {
                blocks: [(100, Some(old_hash))].into(),
            })
            .await?;
        store
            .write_local_chain(&local_chain::ChangeSet {
                blocks: [(100, Some(new_hash))].into(),
            })
            .await?;
    }

    let store = Store::new(path).await?;
    store.migrate().await?;
    let changeset = store.read_local_chain().await?;
    assert_eq!(changeset.blocks.get(&100), Some(&Some(new_hash)));
    Ok(())
}

#[tokio::test]
async fn single_keychain_changeset_round_trips() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    let (descriptor, _) = descriptors();
    let changeset = ChangeSet {
        descriptor: Some(descriptor),
        ..ChangeSet::default()
    };

    assert_persist_changesets(&store, &[changeset]).await
}

#[cfg(feature = "psbt")]
fn encrypted_options() -> Options {
    Options::new().with_encryption(EncryptionOpts {
        cipher: "aes256gcm".to_owned(),
        hexkey: "00".repeat(32),
    })
}

#[cfg(feature = "psbt")]
#[tokio::test]
async fn psbt_round_trips_by_unsigned_txid() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("psbt.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let store = Store::new_with_options(path, encrypted_options()).await?;
    store.migrate().await?;
    let psbt = bdk_wallet::bitcoin::Psbt::from_unsigned_tx((*transaction(30)).clone())?;
    let txid = store.write_psbt(&psbt).await?;

    assert_eq!(txid, psbt.unsigned_tx.compute_txid());
    assert_eq!(store.read_psbt(txid).await?, Some(psbt));
    assert!(
        store
            .read_psbt(Txid::from_byte_array([31; 32]))
            .await?
            .is_none()
    );
    Ok(())
}

#[cfg(feature = "psbt")]
#[tokio::test]
async fn psbt_persistence_requires_encryption() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;
    let psbt = bdk_wallet::bitcoin::Psbt::from_unsigned_tx((*transaction(32)).clone())?;

    assert!(matches!(
        store.write_psbt(&psbt).await,
        Err(bdk_turso::Error::PsbtRequiresEncryption)
    ));
    assert!(matches!(
        store.read_psbt(psbt.unsigned_tx.compute_txid()).await,
        Err(bdk_turso::Error::PsbtRequiresEncryption)
    ));
    Ok(())
}

#[tokio::test]
async fn incremental_changesets_merge_without_losing_entries() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    let initial = full_changeset(2);
    let (external, _) = descriptors();
    let external_id = external.descriptor_id();
    let new_tx = transaction(3);
    let new_txid = new_tx.compute_txid();
    let mut next = ChangeSet {
        network: Some(Network::Signet),
        tx_graph: graph_changeset(3),
        ..ChangeSet::default()
    };
    next.local_chain
        .blocks
        .insert(200, Some(BlockHash::from_byte_array([200; 32])));
    next.indexer.last_revealed.insert(external_id, 99);
    next.indexer
        .spk_cache
        .entry(external_id)
        .or_default()
        .insert(99, ScriptBuf::from_bytes(vec![0x53, 0x54]));
    next.locked_outpoints
        .outpoints
        .insert(OutPoint::new(new_txid, 0), true);

    assert_persist_changesets(&store, &[initial, next]).await
}

#[tokio::test]
async fn wallet_async_persister_flow_reloads_revealed_address() -> anyhow::Result<()> {
    let mut store = Store::new_memory().await?;
    let mut wallet = Wallet::create(EXTERNAL_DESCRIPTOR, INTERNAL_DESCRIPTOR)
        .network(Network::Signet)
        .create_wallet_async(&mut store)
        .await?;

    let expected_address = wallet
        .reveal_next_address(KeychainKind::External)
        .to_string();
    wallet.persist_async(&mut store).await?;

    let mut loaded = Wallet::load()
        .descriptor(KeychainKind::External, Some(EXTERNAL_DESCRIPTOR))
        .descriptor(KeychainKind::Internal, Some(INTERNAL_DESCRIPTOR))
        .check_network(Network::Signet)
        .load_wallet_async(&mut store)
        .await?
        .expect("wallet should reload from Turso");

    assert_eq!(
        loaded
            .next_unused_address(KeychainKind::External)
            .to_string(),
        expected_address
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_writes_preserve_both_changesets() -> anyhow::Result<()> {
    let store = Store::new_memory().await?;
    store.migrate().await?;

    let first = ChangeSet {
        tx_graph: graph_changeset(11),
        ..Default::default()
    };
    let second = ChangeSet {
        tx_graph: graph_changeset(12),
        ..Default::default()
    };

    let (first_result, second_result) = tokio::join!(
        store.write_changeset(&first),
        store.write_changeset(&second),
    );
    first_result?;
    second_result?;

    let mut expected = first;
    expected.merge(second);
    assert_eq!(store.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn concurrent_file_writes_wait_for_the_write_lock() -> anyhow::Result<()> {
    const WRITERS: u8 = 8;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("concurrent-file.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let store = Store::new(path).await?;
    store.migrate().await?;

    let changesets: Vec<_> = (0..WRITERS)
        .map(|seed| ChangeSet {
            tx_graph: graph_changeset(seed),
            ..Default::default()
        })
        .collect();
    let mut tasks = Vec::with_capacity(usize::from(WRITERS));
    for changeset in changesets.clone() {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            store.write_changeset(&changeset).await
        }));
    }

    let mut expected = ChangeSet::default();
    for (task, changeset) in tasks.into_iter().zip(changesets) {
        task.await??;
        expected.merge(changeset);
    }
    assert_eq!(store.read_changeset().await?, expected);
    Ok(())
}

#[cfg(feature = "psbt")]
#[tokio::test]
async fn concurrent_file_wallet_and_psbt_writes_succeed() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("concurrent.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let store = Store::new_with_options(path, encrypted_options()).await?;
    store.migrate().await?;

    let changeset = full_changeset(50);
    let psbt = bdk_wallet::bitcoin::Psbt::from_unsigned_tx((*transaction(51)).clone())?;
    let (wallet_result, psbt_result) =
        tokio::join!(store.write_changeset(&changeset), store.write_psbt(&psbt),);
    wallet_result?;
    let psbt_txid = psbt_result?;

    assert_eq!(store.read_changeset().await?, changeset);
    assert_eq!(store.read_psbt(psbt_txid).await?, Some(psbt));
    Ok(())
}

#[tokio::test]
async fn file_reopens_and_is_readable_by_bdk_sqlite() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("wallet.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let expected = full_changeset(20);

    let store = Store::new(path).await?;
    store.migrate().await?;
    store.write_changeset(&expected).await?;
    drop(store);

    let store = Store::new(path).await?;
    store.migrate().await?;
    assert_eq!(store.read_changeset().await?, expected);
    drop(store);

    let sqlite_store = bdk_sqlite::Store::new(path).await?;
    assert_eq!(sqlite_store.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn migrate_to_file_to_memory_transfers_changeset() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let expected = full_changeset(21);

    let source = Store::new(path).await?;
    source.migrate().await?;
    source.write_changeset(&expected).await?;

    let destination = Store::new_memory().await?;
    source.migrate_to(&destination).await?;

    assert_eq!(destination.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn migrate_to_memory_to_file_transfers_changeset() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("destination.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let expected = full_changeset(22);

    let source = Store::new_memory().await?;
    source.migrate().await?;
    source.write_changeset(&expected).await?;

    let destination = Store::new(path).await?;
    source.migrate_to(&destination).await?;

    let reloaded = Store::new(path).await?;
    reloaded.migrate().await?;
    assert_eq!(reloaded.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn migrate_to_source_remains_usable_after_transfer() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");
    let expected = full_changeset(25);

    let source = Store::new(path).await?;
    source.migrate().await?;
    source.write_changeset(&expected).await?;

    let destination = Store::new_memory().await?;
    source.migrate_to(&destination).await?;

    source.migrate().await?;
    assert_eq!(source.read_changeset().await?, expected);
    Ok(())
}

#[tokio::test]
async fn migrate_to_source_wins_on_conflict() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("destination.db");
    let path = path.to_str().expect("temporary path is valid UTF-8");

    let source = Store::new_memory().await?;
    source.migrate().await?;
    source.write_changeset(&full_changeset(26)).await?;

    let destination = Store::new(path).await?;
    destination.migrate().await?;
    destination.write_changeset(&full_changeset(27)).await?;

    source.migrate_to(&destination).await?;

    let result = destination.read_changeset().await?;
    // Destination-only rows remain, while source rows replace conflicting destination rows.
    assert_eq!(
        result.local_chain.blocks.get(&127),
        Some(&Some(BlockHash::from_byte_array([28; 32])))
    );
    assert_eq!(
        result.local_chain.blocks.get(&126),
        Some(&Some(BlockHash::from_byte_array([27; 32])))
    );

    let (external, _) = descriptors();
    let external_id = external.descriptor_id();
    assert_eq!(
        result.indexer.last_revealed.get(&external_id),
        Some(&(5 + 26)),
        "source reveal index should win over the destination value"
    );
    assert_eq!(
        result
            .indexer
            .spk_cache
            .get(&external_id)
            .and_then(|cache| cache.get(&0)),
        Some(&ScriptBuf::from_bytes(vec![0x51, 26])),
        "source cached script should win over the destination value"
    );
    Ok(())
}

#[tokio::test]
async fn migrate_to_rejects_network_mismatch() -> anyhow::Result<()> {
    let source = Store::new_memory().await?;
    source.migrate().await?;
    let mut source_changeset = full_changeset(28);
    source_changeset.network = Some(Network::Bitcoin);
    source.write_changeset(&source_changeset).await?;

    let destination = Store::new_memory().await?;
    destination.migrate().await?;
    let destination_changeset = full_changeset(29);
    destination.write_changeset(&destination_changeset).await?;

    let error = source
        .migrate_to(&destination)
        .await
        .expect_err("migration between different wallet networks must fail");

    assert!(matches!(
        error,
        Error::NetworkMismatch {
            stored: Network::Signet,
            attempted: Network::Bitcoin,
        }
    ));
    assert_eq!(
        destination.read_changeset().await?,
        destination_changeset,
        "a rejected migration must leave the destination unchanged"
    );
    Ok(())
}

#[tokio::test]
async fn migrate_to_migrated_but_empty_destination_inserts_network() -> anyhow::Result<()> {
    let source = Store::new_memory().await?;
    source.migrate().await?;
    source.write_network(Network::Signet).await?;

    let destination = Store::new_memory().await?;
    destination.migrate().await?;
    assert_eq!(
        destination.read_network().await?,
        None,
        "the destination network table must start empty"
    );

    source.migrate_to(&destination).await?;

    assert_eq!(destination.read_network().await?, Some(Network::Signet));
    Ok(())
}

#[tokio::test]
async fn migrate_to_accepts_concurrent_destination() -> anyhow::Result<()> {
    let source = Store::new_memory().await?;
    source.migrate().await?;
    source.write_network(Network::Signet).await?;

    let destination = Store::new_memory_with_options(
        Options::new().with_transaction_behavior(TransactionBehavior::Concurrent),
    )
    .await?;
    destination.migrate().await?;

    source.migrate_to(&destination).await?;

    assert_eq!(destination.read_network().await?, Some(Network::Signet));
    Ok(())
}
