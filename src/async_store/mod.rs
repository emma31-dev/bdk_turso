//! Async Turso storage for BDK wallet and chain changesets.
//!
//! [`Store`] owns a Turso database connection pool and exposes methods to migrate the schema and
//! read or write persisted changesets.

use std::{fmt, time::Duration};
use turso::{Connection, Database as LocalDatabase};

use crate::Error;

mod chain;
mod core;
mod options;
#[cfg(feature = "psbt")]
mod psbt;
// These lifecycle methods also define no-op results for local stores.
mod sync;
#[cfg(test)]
mod tests;

pub use options::{CacheStats, Options, generate_encryption_opts};
pub use turso::EncryptionOpts;
#[cfg(feature = "remote")]
pub use turso::sync::{PartialBootstrapStrategy, PartialSyncOpts, RemoteEncryptionCipher};
pub use turso::transaction::TransactionBehavior;

/// How long a connection waits for a contended database lock before returning an error.
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// An asynchronous store for BDK wallet changesets backed by Turso.
///
/// Local stores use Turso in process. With the `remote` feature, remote stores keep a local sync
/// cache and synchronize changes with Turso Cloud. Call [`Store::migrate`] before using low-level
/// read/write methods; `AsyncWalletPersister` initialization performs migration automatically.
///
/// Do not run `bdk_sqlite::Store::migrate()` on this database. Since it has no SQLx migration
/// history, `bdk_sqlite` will run migrations containing `DROP TABLE IF EXISTS` statements and
/// erase the existing wallet state.
#[derive(Clone)]
pub struct Store {
    pub(crate) database: StoreDatabase,
    pub(in crate::async_store) options: Option<Options>,
    pub(in crate::async_store) cache_path: Option<String>,
}

#[derive(Clone)]
pub(crate) enum StoreDatabase {
    Local(LocalDatabase),
    #[cfg(feature = "remote")]
    Remote(turso::sync::Database),
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field(
                "backend",
                &match &self.database {
                    StoreDatabase::Local(_) => "local",
                    #[cfg(feature = "remote")]
                    StoreDatabase::Remote(_) => "remote",
                },
            )
            .field("options", &self.options)
            .finish()
    }
}

impl Store {
    pub(crate) async fn connect(&self) -> Result<Connection, Error> {
        self.connect_with_behavior(self.configured_transaction_behavior())
            .await
    }

    pub(crate) fn configured_transaction_behavior(&self) -> TransactionBehavior {
        self.options
            .as_ref()
            .and_then(|options| options.transaction_behavior)
            .unwrap_or(TransactionBehavior::Deferred)
    }

    fn configured_busy_timeout(&self) -> Duration {
        self.options
            .as_ref()
            .and_then(|options| options.busy_timeout)
            .unwrap_or(DEFAULT_BUSY_TIMEOUT)
    }

    pub(in crate::async_store) async fn connect_with_behavior(
        &self,
        transaction_behavior: TransactionBehavior,
    ) -> Result<Connection, Error> {
        let busy_timeout = self.configured_busy_timeout();
        match &self.database {
            StoreDatabase::Local(database) => {
                let mut connection = database.connect()?;
                connection.busy_timeout(busy_timeout)?;
                connection.set_transaction_behavior(transaction_behavior);
                Ok(connection)
            }
            #[cfg(feature = "remote")]
            StoreDatabase::Remote(database) => {
                database.pull().await?;
                let mut connection = database.connect().await?;
                connection.busy_timeout(busy_timeout)?;
                connection.set_transaction_behavior(transaction_behavior);
                Ok(connection)
            }
        }
    }
}
