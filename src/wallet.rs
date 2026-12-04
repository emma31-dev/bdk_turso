//! [`AsyncWalletPersister`] and [`WalletPersister`] implementations for [`Store`], plus helpers for
//! reading and writing the individual wallet changeset components.

use std::{collections::BTreeMap, future::Future, pin::Pin, str::FromStr};

use bdk_chain::bitcoin;
use bdk_chain::miniscript;
use bdk_wallet::{AsyncWalletPersister, ChangeSet, KeychainKind, locked_outpoints};
use bitcoin::{Network, OutPoint};
use miniscript::descriptor::{Descriptor, DescriptorPublicKey};
use turso::transaction::{Transaction as DatabaseTransaction, TransactionBehavior};

#[cfg(feature = "blocking")]
use bdk_wallet::WalletPersister;

use crate::{Error, Store};

impl Store {
    /// Persist every component of a wallet changeset in one transaction.
    ///
    /// Network, descriptors, local-chain blocks, transaction-graph data, keychain scripts, and
    /// locked outpoints are committed together. Run [`Store::migrate`] first, or initialize the
    /// store through the async wallet persister, which migrates automatically.
    ///
    /// The wallet network cannot change after it is first persisted. If [`ChangeSet::network`]
    /// differs from the stored network, the write is rejected with [`Error::NetworkMismatch`]
    /// before the transaction commits. To switch networks, use a new database.
    ///
    /// When the changeset carries a network, the transaction uses at least
    /// [`TransactionBehavior::Immediate`] so concurrent first-time writes cannot both observe an
    /// empty network table. A configured [`TransactionBehavior::Exclusive`] is preserved.
    pub async fn write_changeset(&self, changeset: &ChangeSet) -> Result<(), Error> {
        let mut conn = self.connect().await?;
        if changeset.network.is_some() {
            conn.set_transaction_behavior(Self::network_write_behavior(
                self.configured_transaction_behavior(),
            ));
        }
        let txn = conn.transaction().await?;

        if let Some(network) = changeset.network {
            Self::write_network_in_transaction(&txn, network).await?;
        }

        let mut descriptors = BTreeMap::new();
        if let Some(ref descriptor) = changeset.descriptor {
            descriptors.insert(KeychainKind::External, descriptor.clone());
        }
        if let Some(ref change_descriptor) = changeset.change_descriptor {
            descriptors.insert(KeychainKind::Internal, change_descriptor.clone());
        }
        Self::write_keychain_descriptors_in_transaction(&txn, &descriptors).await?;

        Self::write_local_chain_in_transaction(&txn, &changeset.local_chain).await?;
        Self::write_tx_graph_in_transaction(&txn, &changeset.tx_graph).await?;
        Self::write_keychain_txout_in_transaction(&txn, &changeset.indexer).await?;
        Self::write_locked_outpoints_in_transaction(&txn, &changeset.locked_outpoints).await?;

        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(())
    }

    /// Persist the wallet network, if none is stored yet.
    ///
    /// The first write inserts the network. Writing the same network again is idempotent, but a
    /// different network is rejected with [`Error::NetworkMismatch`] and leaves the stored value
    /// unchanged. A wallet's network is immutable after it is first persisted; to switch networks,
    /// use a new database.
    ///
    /// This method opens and commits its own transaction; use wallet changeset persistence when
    /// several state components must be written atomically.
    ///
    /// The transaction uses at least [`TransactionBehavior::Immediate`] so concurrent first-time
    /// writes cannot both observe an empty network table. A configured
    /// [`TransactionBehavior::Exclusive`] is preserved.
    pub async fn write_network(&self, network: Network) -> Result<(), Error> {
        let mut conn = self.connect().await?;
        conn.set_transaction_behavior(Self::network_write_behavior(
            self.configured_transaction_behavior(),
        ));
        let txn = conn.transaction().await?;
        Self::write_network_in_transaction(&txn, network).await?;
        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(())
    }

    /// Choose the transaction behavior for a network write.
    ///
    /// `Deferred` and `Concurrent` do not hold the write lock when the transaction starts, which
    /// lets two first-time writers read an empty network table and then race on the insert. Both
    /// are upgraded to `Immediate`. `Exclusive` already holds a stronger lock and is preserved.
    fn network_write_behavior(configured: TransactionBehavior) -> TransactionBehavior {
        match configured {
            TransactionBehavior::Deferred | TransactionBehavior::Concurrent => {
                TransactionBehavior::Immediate
            }
            behavior => behavior,
        }
    }

    async fn write_network_in_transaction(
        conn: &DatabaseTransaction<'_>,
        network: Network,
    ) -> Result<(), Error> {
        if let Some(stored) = Self::read_network_in_transaction(conn).await? {
            if stored != network {
                return Err(Error::NetworkMismatch {
                    stored,
                    attempted: network,
                });
            }
            return Ok(());
        }

        conn.execute(
            "INSERT INTO network(id, network) VALUES(0, ?1)",
            [network.to_string()],
        )
        .await?;
        Ok(())
    }

    /// Persist external and internal keychain descriptors, replacing rows for matching keychains.
    ///
    /// This method opens and commits its own transaction; use wallet changeset persistence to
    /// update multiple state components atomically.
    pub async fn write_keychain_descriptors(
        &self,
        descriptors: &BTreeMap<KeychainKind, Descriptor<DescriptorPublicKey>>,
    ) -> Result<(), Error> {
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        Self::write_keychain_descriptors_in_transaction(&txn, descriptors).await?;
        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(())
    }

    async fn write_keychain_descriptors_in_transaction(
        conn: &DatabaseTransaction<'_>,
        descriptors: &BTreeMap<KeychainKind, Descriptor<DescriptorPublicKey>>,
    ) -> Result<(), Error> {
        for (keychain, descriptor) in descriptors {
            let keychain = match keychain {
                KeychainKind::External => 0i64,
                KeychainKind::Internal => 1,
            };
            conn.execute(
                "INSERT INTO keychain(keychain, descriptor) VALUES(?1, ?2) ON CONFLICT(keychain) DO UPDATE SET descriptor = ?2",
                (keychain, descriptor.to_string()),
            )
            .await?;
        }
        Ok(())
    }

    /// Read the complete persisted wallet state as a `ChangeSet`.
    ///
    /// The read is performed in a transaction so its components are read from a consistent
    /// database view. Empty tables produce empty changeset components; the schema must already be
    /// migrated.
    pub async fn read_changeset(&self) -> Result<ChangeSet, Error> {
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;

        let network = Self::read_network_in_transaction(&txn).await?;
        let descriptors = Self::read_keychain_descriptors_in_transaction(&txn).await?;
        let descriptor = descriptors.get(&KeychainKind::External).cloned();
        let change_descriptor = descriptors.get(&KeychainKind::Internal).cloned();
        let tx_graph = Self::read_tx_graph_in_transaction(&txn).await?;
        let local_chain = Self::read_local_chain_in_transaction(&txn).await?;
        let indexer = Self::read_keychain_txout_in_transaction(&txn).await?;
        let locked_outpoints = Self::read_locked_outpoints_in_transaction(&txn).await?;

        txn.commit().await?;
        Ok(ChangeSet {
            network,
            descriptor,
            change_descriptor,
            tx_graph,
            local_chain,
            indexer,
            locked_outpoints,
        })
    }

    /// Read the stored wallet network, if one has been persisted.
    ///
    /// Returns `Ok(None)` when the network table is empty. This method opens and commits a read
    /// transaction on the store.
    pub async fn read_network(&self) -> Result<Option<Network>, Error> {
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        let network = Self::read_network_in_transaction(&txn).await?;
        txn.commit().await?;
        Ok(network)
    }

    async fn read_network_in_transaction(
        conn: &DatabaseTransaction<'_>,
    ) -> Result<Option<Network>, Error> {
        let mut rows = conn.query("SELECT network FROM network", ()).await?;
        rows.next()
            .await?
            .map(|row| row.get::<String>(0)?.parse().map_err(Error::ParseNetwork))
            .transpose()
    }

    /// Read the persisted external and internal descriptors into a keychain-indexed map.
    ///
    /// An empty table produces an empty map. This method opens and commits a read transaction on
    /// the store.
    pub async fn read_keychain_descriptors(
        &self,
    ) -> Result<BTreeMap<KeychainKind, Descriptor<DescriptorPublicKey>>, Error> {
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        let descriptors = Self::read_keychain_descriptors_in_transaction(&txn).await?;
        txn.commit().await?;
        Ok(descriptors)
    }

    async fn read_keychain_descriptors_in_transaction(
        conn: &DatabaseTransaction<'_>,
    ) -> Result<BTreeMap<KeychainKind, Descriptor<DescriptorPublicKey>>, Error> {
        let mut descriptors = BTreeMap::new();
        let mut rows = conn
            .query("SELECT keychain, descriptor FROM keychain", ())
            .await?;
        while let Some(row) = rows.next().await? {
            let keychain = match row.get::<i64>(0)? {
                0 => KeychainKind::External,
                1 => KeychainKind::Internal,
                _ => {
                    debug_assert!(false, "keychain must map to a value of 0 or 1");
                    continue;
                }
            };
            let descriptor = Descriptor::from_str(&row.get::<String>(1)?)?;
            descriptors.insert(keychain, descriptor);
        }
        Ok(descriptors)
    }

    /// Apply locked-outpoint changes in a transaction owned by this store.
    ///
    /// Entries marked `true` are inserted; entries marked `false` are removed. Use wallet changeset
    /// persistence when this update must be atomic with other wallet state.
    pub async fn write_locked_outpoints(
        &self,
        locked_outpoints: &locked_outpoints::ChangeSet,
    ) -> Result<(), Error> {
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        Self::write_locked_outpoints_in_transaction(&txn, locked_outpoints).await?;
        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(())
    }

    async fn write_locked_outpoints_in_transaction(
        conn: &DatabaseTransaction<'_>,
        locked_outpoints: &locked_outpoints::ChangeSet,
    ) -> Result<(), Error> {
        for (&outpoint, &is_locked) in &locked_outpoints.outpoints {
            let OutPoint { txid, vout } = outpoint;
            if is_locked {
                conn.execute(
                    "INSERT INTO locked_outpoint(txid, vout) VALUES(?1, ?2) ON CONFLICT(txid, vout) DO UPDATE SET txid = ?1, vout = ?2",
                    (txid.to_string(), i64::from(vout)),
                )
                .await?;
            } else {
                conn.execute(
                    "DELETE FROM locked_outpoint WHERE txid = ?1 AND vout = ?2",
                    (txid.to_string(), i64::from(vout)),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Read the outpoints currently recorded as locked.
    ///
    /// The returned changeset contains each stored outpoint with its value set to `true`; unlocked
    /// outpoints are represented by their absence. This method opens and commits a read transaction.
    pub async fn read_locked_outpoints(&self) -> Result<locked_outpoints::ChangeSet, Error> {
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        let locked_outpoints = Self::read_locked_outpoints_in_transaction(&txn).await?;
        txn.commit().await?;
        Ok(locked_outpoints)
    }

    async fn read_locked_outpoints_in_transaction(
        conn: &DatabaseTransaction<'_>,
    ) -> Result<locked_outpoints::ChangeSet, Error> {
        let mut changeset = locked_outpoints::ChangeSet::default();
        let mut rows = conn
            .query("SELECT txid, vout FROM locked_outpoint", ())
            .await?;
        while let Some(row) = rows.next().await? {
            let txid: bitcoin::Txid = row.get::<String>(0)?.parse()?;
            let vout = u32::try_from(row.get::<i64>(1)?)?;
            changeset.outpoints.insert(OutPoint { txid, vout }, true);
        }
        Ok(changeset)
    }
}

type FutureResult<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// Drive `future` to completion on a dedicated thread with its own Tokio runtime.
///
/// Blocking on the calling thread would deadlock or panic when that thread is already running an
/// async runtime, so the wait happens on a scoped helper thread instead. A failure to build the
/// helper runtime is returned as [`Error::BlockingRuntime`] rather than panicking.
#[cfg(feature = "blocking")]
fn block_on<F, T>(future: F) -> Result<T, Error>
where
    F: Future<Output = Result<T, Error>> + Send,
    T: Send,
{
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(Error::BlockingRuntime)?;
                runtime.block_on(future)
            })
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

impl AsyncWalletPersister for Store {
    type Error = Error;

    fn initialize<'a>(persister: &'a mut Self) -> FutureResult<'a, ChangeSet, Self::Error>
    where
        Self: 'a,
    {
        Box::pin(async {
            persister.migrate().await?;
            persister.read_changeset().await
        })
    }

    fn persist<'a>(
        persister: &'a mut Self,
        changeset: &'a ChangeSet,
    ) -> FutureResult<'a, (), Self::Error>
    where
        Self: 'a,
    {
        Box::pin(persister.write_changeset(changeset))
    }
}

#[cfg(feature = "blocking")]
impl WalletPersister for Store {
    type Error = Error;

    fn initialize(persister: &mut Self) -> Result<ChangeSet, Self::Error> {
        block_on(async {
            persister.migrate().await?;
            persister.read_changeset().await
        })
    }

    fn persist(persister: &mut Self, changeset: &ChangeSet) -> Result<(), Self::Error> {
        block_on(persister.write_changeset(changeset))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[tokio::test]
    async fn network_table_has_at_most_one_row() -> anyhow::Result<()> {
        let store = Store::new_memory().await?;
        store.migrate().await?;

        store.write_network(Network::Bitcoin).await?;
        let err = store
            .write_network(Network::Signet)
            .await
            .expect_err("changing the stored network must fail");

        assert!(matches!(
            err,
            Error::NetworkMismatch {
                stored: Network::Bitcoin,
                attempted: Network::Signet,
            }
        ));
        assert_eq!(store.read_network().await?, Some(Network::Bitcoin));
        assert_eq!(network_row_count(&store).await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn writing_the_same_network_is_idempotent() -> anyhow::Result<()> {
        let store = Store::new_memory().await?;
        store.migrate().await?;

        store.write_network(Network::Bitcoin).await?;
        store.write_network(Network::Bitcoin).await?;
        store.write_network(Network::Bitcoin).await?;

        assert_eq!(store.read_network().await?, Some(Network::Bitcoin));
        assert_eq!(network_row_count(&store).await?, 1);
        Ok(())
    }

    #[test]
    fn network_writes_upgrade_deferred_and_concurrent_only() {
        assert!(matches!(
            Store::network_write_behavior(TransactionBehavior::Deferred),
            TransactionBehavior::Immediate
        ));
        assert!(matches!(
            Store::network_write_behavior(TransactionBehavior::Concurrent),
            TransactionBehavior::Immediate
        ));
        assert!(matches!(
            Store::network_write_behavior(TransactionBehavior::Immediate),
            TransactionBehavior::Immediate
        ));
        assert!(matches!(
            Store::network_write_behavior(TransactionBehavior::Exclusive),
            TransactionBehavior::Exclusive
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_first_network_writes_are_serialized() -> anyhow::Result<()> {
        let (store, mut blocker_conn) = blocked_concurrent_store().await?;
        let blocker_txn = blocker_conn.transaction().await?;

        let first = tokio::spawn({
            let store = store.clone();
            async move { store.write_network(Network::Bitcoin).await }
        });
        let second = tokio::spawn({
            let store = store.clone();
            async move { store.write_network(Network::Bitcoin).await }
        });

        // Both writers have started and are waiting for the blocker's write lock, so on the old
        // deferred behavior they both read an empty network table. Releasing the lock lets them
        // race; only an immediate transaction serializes the read and the insert.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        blocker_txn.commit().await?;
        drop(blocker_conn);

        first.await??;
        second.await??;
        assert_eq!(store.read_network().await?, Some(Network::Bitcoin));
        assert_eq!(network_row_count(&store).await?, 1);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_different_network_writes_store_exactly_one() -> anyhow::Result<()> {
        let (store, mut blocker_conn) = blocked_concurrent_store().await?;
        let blocker_txn = blocker_conn.transaction().await?;

        let bitcoin_changeset = ChangeSet {
            network: Some(Network::Bitcoin),
            ..Default::default()
        };
        let signet_changeset = ChangeSet {
            network: Some(Network::Signet),
            ..Default::default()
        };
        let first = tokio::spawn({
            let store = store.clone();
            async move { store.write_changeset(&bitcoin_changeset).await }
        });
        let second = tokio::spawn({
            let store = store.clone();
            async move { store.write_changeset(&signet_changeset).await }
        });

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        blocker_txn.commit().await?;
        drop(blocker_conn);

        let first = first.await?;
        let second = second.await?;
        assert!(
            matches!(
                (&first, &second),
                (Ok(()), Err(Error::NetworkMismatch { .. }))
                    | (Err(Error::NetworkMismatch { .. }), Ok(()))
            ),
            "expected one successful write and one mismatch, got {first:?} and {second:?}"
        );
        assert!(matches!(
            store.read_network().await?,
            Some(Network::Bitcoin | Network::Signet)
        ));
        assert_eq!(network_row_count(&store).await?, 1);
        Ok(())
    }

    /// Open a file-backed concurrent store and a connection that holds its write lock.
    ///
    /// The blocker keeps both writers from inserting until the test releases it, which makes the
    /// read-before-insert interleaving deterministic instead of timing-dependent.
    async fn blocked_concurrent_store() -> anyhow::Result<(Store, turso::Connection)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("network-race.db");
        let path = path
            .to_str()
            .expect("temporary path is valid UTF-8")
            .to_owned();
        // The store keeps the file open, so retain the directory until the test ends.
        std::mem::forget(dir);

        let store = Store::new_with_options(
            &path,
            crate::Options::new().with_transaction_behavior(TransactionBehavior::Concurrent),
        )
        .await?;
        store.migrate().await?;

        // Use the same database handle so the file is not reopened with a different journal mode,
        // then take the write lock on a separate connection.
        let mut blocker_conn = store.connect().await?;
        blocker_conn.set_transaction_behavior(TransactionBehavior::Immediate);
        Ok((store, blocker_conn))
    }

    #[tokio::test]
    async fn changeset_write_rejects_network_mismatch() -> anyhow::Result<()> {
        let store = Store::new_memory().await?;
        store.migrate().await?;

        store.write_network(Network::Bitcoin).await?;
        let changeset = ChangeSet {
            network: Some(Network::Signet),
            ..Default::default()
        };
        let err = store
            .write_changeset(&changeset)
            .await
            .expect_err("a changeset that changes the network must fail");

        assert!(matches!(
            err,
            Error::NetworkMismatch {
                stored: Network::Bitcoin,
                attempted: Network::Signet,
            }
        ));
        assert_eq!(store.read_network().await?, Some(Network::Bitcoin));
        assert_eq!(network_row_count(&store).await?, 1);
        Ok(())
    }

    async fn network_row_count(store: &Store) -> anyhow::Result<i64> {
        let conn = store.connect().await?;
        let mut rows = conn.query("SELECT COUNT(*) FROM network", ()).await?;
        let row = rows.next().await?.expect("expected count row");
        Ok(row.get(0)?)
    }

    #[cfg(feature = "blocking")]
    #[tokio::test]
    async fn blocking_persister_round_trips_inside_async_context() -> anyhow::Result<()> {
        let mut store = Store::new_memory().await?;
        assert_eq!(
            WalletPersister::initialize(&mut store)?,
            ChangeSet::default()
        );

        let changeset = ChangeSet {
            network: Some(Network::Regtest),
            ..Default::default()
        };
        WalletPersister::persist(&mut store, &changeset)?;

        assert_eq!(store.read_changeset().await?, changeset);
        Ok(())
    }
}
