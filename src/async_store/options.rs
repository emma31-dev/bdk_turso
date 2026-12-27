use std::{fmt, time::Duration};

use super::{DEFAULT_BUSY_TIMEOUT, EncryptionOpts, TransactionBehavior};
#[cfg(feature = "remote")]
use super::{PartialSyncOpts, RemoteEncryptionCipher};
use bdk_chain::bitcoin::hex::DisplayHex;
#[cfg(feature = "remote")]
use std::sync::Arc;

/// Configuration applied when opening a [`crate::Store`].
///
/// Configure an `Options` value before opening the database; these settings cannot be changed on
/// an already-open database. Options cover the busy timeout, transaction behavior, local
/// encryption, and remote sync settings.
///
/// Turso engine capabilities that only affect application SQL, such as `ATTACH DATABASE`,
/// `VACUUM`, generated columns, `WITHOUT ROWID`, and alternative index methods, are deliberately
/// not exposed. Open your own Turso database or run the corresponding SQL if an application needs
/// them. Engine flags that follow from the transaction behavior are enabled automatically:
/// [`TransactionBehavior::Concurrent`] turns on MVCC passive checkpointing, and the other
/// behaviors turn on multi-process WAL for file-backed local databases.
#[derive(Clone, Default)]
pub struct Options {
    /// How long a connection waits for a contended database lock before returning an error.
    pub(super) busy_timeout: Option<Duration>,
    /// Transaction behavior applied to every connection opened by the store.
    pub(super) transaction_behavior: Option<TransactionBehavior>,
    /// Enables local at-rest encryption and supplies its cipher and key.
    pub(super) encryption: Option<EncryptionOpts>,
    #[cfg(feature = "remote")]
    /// Enables Turso Cloud encryption; this does not encrypt the local sync cache.
    pub(super) remote_encryption: Option<(String, RemoteEncryptionCipher)>,
    #[cfg(feature = "remote")]
    /// Overrides Turso's empty-database bootstrap behavior for remote caches.
    pub(super) bootstrap_if_empty: Option<bool>,
    #[cfg(feature = "remote")]
    /// Long-poll timeout used while waiting for remote changes.
    pub(super) long_poll_timeout: Option<Duration>,
    #[cfg(feature = "remote")]
    /// Client name reported to the Turso sync engine.
    pub(super) client_name: Option<String>,
    #[cfg(feature = "remote")]
    /// Async auth-token provider applied before every sync request.
    pub(super) auth_token_fn: Option<turso::sync::AuthTokenFn>,
    #[cfg(feature = "remote")]
    /// Experimental partial-sync configuration.
    pub(super) partial_sync_opts: Option<PartialSyncOpts>,
    #[cfg(feature = "remote")]
    /// Overrides the incremental pull protocol.
    pub(super) logical_mvcc_pull: Option<bool>,
}

impl Options {
    /// Create options with every optional setting disabled.
    ///
    /// Enable only the capabilities needed by the application by chaining the relevant `with_*`
    /// methods before passing the options to a store constructor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set how long a connection waits for a contended database lock before returning `Busy`.
    ///
    /// The default is 5 seconds, matching the default used by `sqlx`'s SQLite driver. A longer
    /// timeout lets a writer wait out a short-lived lock instead of failing immediately; a shorter
    /// timeout returns control to the caller sooner. Pass [`Duration::ZERO`] to fail as soon as the
    /// lock is contended rather than waiting.
    ///
    /// The timeout applies to every connection the store opens, including the local cache of a
    /// remote sync store.
    pub fn with_busy_timeout(mut self, timeout: Duration) -> Self {
        self.busy_timeout = Some(timeout);
        self
    }

    /// Set the behavior used by every transaction opened through this store.
    ///
    /// Turso stores one [`TransactionBehavior`] per connection, and a later call replaces the
    /// earlier value, so the four behaviors are mutually exclusive rather than composable. Calling
    /// this method more than once is allowed and the last call wins.
    ///
    /// | Behavior | Effect |
    /// | --- | --- |
    /// | [`TransactionBehavior::Deferred`] | Starts on first access (default). |
    /// | [`TransactionBehavior::Immediate`] | Acquires the write lock at `BEGIN`. |
    /// | [`TransactionBehavior::Exclusive`] | Prevents other connections from reading until commit. |
    /// | [`TransactionBehavior::Concurrent`] | Allows parallel writers and detects conflicts at commit. |
    ///
    /// Selecting `Concurrent` switches a local database to MVCC journal mode when the store is
    /// opened and enables Turso's MVCC passive-checkpoint behavior. Turso rejects DDL inside
    /// `BEGIN CONCURRENT`, so [`crate::Store::migrate`] uses a `Deferred` transaction and
    /// [`crate::Store::migrate_to`] uses `Deferred` for the source and `Immediate` for the destination.
    /// `Concurrent` is rejected by remote sync stores.
    /// The other behaviors enable Turso's multi-process WAL coordinator for file-backed local
    /// databases, so several operating-system processes can share the same database file. The
    /// crate's read and write queries otherwise run under the selected behavior.
    ///
    /// Network writes are the exception: [`crate::Store::write_network`] and network-bearing
    /// [`crate::Store::write_changeset`] calls upgrade `Deferred` and `Concurrent` to `Immediate` so the
    /// network check and insert happen under the write lock. A configured `Exclusive` behavior is
    /// preserved.
    pub fn with_transaction_behavior(mut self, behavior: TransactionBehavior) -> Self {
        self.transaction_behavior = Some(behavior);
        self
    }

    /// Configure local at-rest encryption using Turso's cipher name and hexadecimal key.
    ///
    /// Keep the key secret and use the same settings whenever reopening the database. Encrypted
    /// local files cannot be opened by SQLite-compatible backends. Remote sync stores cannot use
    /// local at-rest encryption; use `with_remote_encryption` for Turso Cloud encryption instead.
    /// Cloud encryption does not encrypt the local sync cache.
    pub fn with_encryption(mut self, encryption: EncryptionOpts) -> Self {
        self.encryption = Some(encryption);
        self
    }

    /// Configure Turso Cloud encryption with a base64-encoded key and cipher.
    ///
    /// This setting is available with the `remote` feature and only applies to remote stores. It
    /// enables Turso Cloud database encryption; the local sync cache remains unencrypted.
    #[cfg(feature = "remote")]
    pub fn with_remote_encryption(
        mut self,
        base64_key: impl Into<String>,
        cipher: RemoteEncryptionCipher,
    ) -> Self {
        self.remote_encryption = Some((base64_key.into(), cipher));
        self
    }

    /// Control whether an empty local cache downloads the remote schema and data.
    ///
    /// Turso bootstraps an empty cache by default. Pass `false` for a deferred bootstrap, for
    /// example when the application wants to inspect or pre-seed the cache before the first sync.
    /// This setting is available with the `remote` feature and is rejected by local stores.
    #[cfg(feature = "remote")]
    pub fn with_bootstrap_if_empty(mut self, enable: bool) -> Self {
        self.bootstrap_if_empty = Some(enable);
        self
    }

    /// Set how long the sync engine long-polls for remote changes.
    ///
    /// A longer timeout reduces request frequency while waiting for changes; a shorter timeout
    /// returns control to the caller sooner. This setting is available with the `remote` feature,
    /// only applies to remote stores, and is rejected by local stores.
    #[cfg(feature = "remote")]
    pub fn with_long_poll_timeout(mut self, timeout: Duration) -> Self {
        self.long_poll_timeout = Some(timeout);
        self
    }

    /// Set the client name reported to the Turso sync engine.
    ///
    /// Turso defaults to `turso-sync-rust`. Use a stable application-specific name so server-side
    /// telemetry and tracing can distinguish clients. This setting is available with the `remote`
    /// feature, only applies to remote stores, and is rejected by local stores.
    #[cfg(feature = "remote")]
    pub fn with_client_name(mut self, name: impl Into<String>) -> Self {
        self.client_name = Some(name.into());
        self
    }

    /// Provide an async callback that returns a fresh auth token for every sync request.
    ///
    /// Use this for rotating credentials instead of passing a static token to
    /// [`crate::Store::new_remote`]. The callback is invoked before each HTTP request, and an error it
    /// returns fails the in-flight sync operation. Calling this overrides the static token supplied
    /// to [`crate::Store::new_remote_with_options`]. This setting is available with the `remote` feature,
    /// only applies to remote stores, and is rejected by local stores.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # #[cfg(feature = "remote")]
    /// # fn example() {
    /// use bdk_turso::Options;
    ///
    /// let options = Options::new().with_auth_token_fn(|| async {
    ///     Ok::<_, turso::Error>("fresh-token".to_owned())
    /// });
    /// # }
    /// ```
    #[cfg(feature = "remote")]
    pub fn with_auth_token_fn<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<String, turso::Error>> + Send + 'static,
    {
        self.auth_token_fn = Some(Arc::new(move || -> turso::sync::AuthTokenFut {
            Box::pin(f())
        }));
        self
    }

    /// Configure experimental partial synchronization for the local cache.
    ///
    /// Partial sync downloads only a segment of the remote database, which bounds cache size for
    /// large databases. This is a Turso experimental feature; [`PartialSyncOpts`] and
    /// [`crate::PartialBootstrapStrategy`] are re-exported from Turso. This setting is available with the
    /// `remote` feature, only applies to remote stores, and is rejected by local stores.
    #[cfg(feature = "remote")]
    pub fn with_partial_sync_opts_experimental(mut self, opts: PartialSyncOpts) -> Self {
        self.partial_sync_opts = Some(opts);
        self
    }

    /// Force the incremental pull protocol instead of letting Turso auto-detect it.
    ///
    /// `true` forces MVCC logical-log pulls and `false` forces page-stream pulls. Turso normally
    /// detects the remote protocol on the first pull and persists the result, so this is only an
    /// escape hatch for tests or unusual deployments. This setting is available with the `remote`
    /// feature, only applies to remote stores, and is rejected by local stores.
    #[cfg(feature = "remote")]
    pub fn with_logical_mvcc_pull(mut self, enable: bool) -> Self {
        self.logical_mvcc_pull = Some(enable);
        self
    }

    /// Return whether any remote-sync cache option was configured.
    #[cfg(feature = "remote")]
    pub(super) fn has_sync_cache_options(&self) -> bool {
        self.bootstrap_if_empty.is_some()
            || self.long_poll_timeout.is_some()
            || self.client_name.is_some()
            || self.auth_token_fn.is_some()
            || self.partial_sync_opts.is_some()
            || self.logical_mvcc_pull.is_some()
    }
}

/// Generate local encryption options with a random 32-byte key and the `aes256gcm` cipher.
///
/// Save the returned `hexkey` in a secret manager before opening the database, and reuse these
/// options to reopen it; losing the key makes the data inaccessible.
///
/// ```
/// use bdk_turso::{Options, generate_encryption_opts};
///
/// let encryption = generate_encryption_opts();
/// assert_eq!(encryption.cipher, "aes256gcm");
/// assert_eq!(encryption.hexkey.len(), 64);
/// let options = Options::new().with_encryption(encryption);
/// ```
pub fn generate_encryption_opts() -> EncryptionOpts {
    let key: [u8; 32] = rand::random();
    EncryptionOpts {
        cipher: "aes256gcm".to_owned(),
        hexkey: key.as_slice().to_lower_hex_string(),
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field(
                "busy_timeout",
                &self.busy_timeout.unwrap_or(DEFAULT_BUSY_TIMEOUT),
            )
            .field(
                "transaction_behavior",
                &match self.transaction_behavior {
                    None | Some(TransactionBehavior::Deferred) => "deferred",
                    Some(TransactionBehavior::Immediate) => "immediate",
                    Some(TransactionBehavior::Exclusive) => "exclusive",
                    Some(TransactionBehavior::Concurrent) => "concurrent",
                    Some(_) => "unknown",
                },
            )
            .field("encryption_enabled", &self.encryption.is_some())
            .field("remote_encryption_enabled", &{
                #[cfg(feature = "remote")]
                {
                    self.remote_encryption.is_some()
                }
                #[cfg(not(feature = "remote"))]
                {
                    false
                }
            })
            .field("remote_cache_configured", &{
                #[cfg(feature = "remote")]
                {
                    self.has_sync_cache_options()
                }
                #[cfg(not(feature = "remote"))]
                {
                    false
                }
            })
            .finish()
    }
}

/// Statistics for a remote store's local Turso sync cache.
///
/// Returned by [`crate::Store::cache_stats`]. Local stores do not have a sync cache, so `cache_stats`
/// returns `None` for them. Sizes are in bytes and times are Unix timestamps in seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of change-data-capture operations recorded in the cache.
    pub cdc_operations: i64,
    /// Size of the main write-ahead log in bytes.
    pub main_wal_size: u64,
    /// Size of the revert write-ahead log in bytes.
    pub revert_wal_size: u64,
    /// Unix time of the last successful pull, if the cache has ever pulled.
    pub last_pull_unix_time: Option<i64>,
    /// Unix time of the last successful push, if the cache has ever pushed.
    pub last_push_unix_time: Option<i64>,
    /// Remote revision last applied to the cache, if known.
    pub revision: Option<String>,
    /// Bytes sent to Turso Cloud over the sync protocol.
    pub network_sent_bytes: usize,
    /// Bytes received from Turso Cloud over the sync protocol.
    pub network_received_bytes: usize,
}

#[cfg(feature = "remote")]
impl From<turso::sync::DatabaseSyncStats> for CacheStats {
    fn from(stats: turso::sync::DatabaseSyncStats) -> Self {
        Self {
            cdc_operations: stats.cdc_operations,
            main_wal_size: stats.main_wal_size,
            revert_wal_size: stats.revert_wal_size,
            last_pull_unix_time: stats.last_pull_unix_time,
            last_push_unix_time: stats.last_push_unix_time,
            revision: stats.revision,
            network_sent_bytes: stats.network_sent_bytes,
            network_received_bytes: stats.network_received_bytes,
        }
    }
}
