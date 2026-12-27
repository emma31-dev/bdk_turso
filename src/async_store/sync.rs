use super::{CacheStats, Store, StoreDatabase};
#[cfg(feature = "remote")]
use super::{Options, TransactionBehavior};
use crate::Error;

impl Store {
    /// Connect to a Turso Cloud database using a local sync cache.
    ///
    /// This constructor requires the `remote` feature. `local_path` is the on-device cache file,
    /// while `remote_url` and `auth_token` are supplied by the caller. Reads pull remote changes
    /// before accessing the cache, and committed writes are pushed to Turso Cloud. If a push fails
    /// after a local commit, the cache retains the write and the method returns
    /// [`Error::RemotePush`]. Call [`Store::push`] to retry the pending upload without reapplying
    /// the changeset. Use a disposable remote database for integration testing.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # #[cfg(feature = "remote")]
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// use bdk_turso::Store;
    ///
    /// let store = Store::new_remote(
    ///     "wallet-cache.db",
    ///     "libsql://your-database.turso.io",
    ///     "your-auth-token",
    /// ).await?;
    /// store.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "remote")]
    pub async fn new_remote(
        local_path: &str,
        remote_url: &str,
        auth_token: &str,
    ) -> Result<Self, Error> {
        Self::new_remote_with_options(local_path, remote_url, auth_token, Options::default()).await
    }

    /// Connect to Turso Cloud using a local cache and the supplied database options.
    ///
    /// Local at-rest encryption is unsupported in sync mode and returns an error. Use
    /// [`Options::with_remote_encryption`] for Turso Cloud encryption; this does not encrypt the
    /// local cache. Multi-process WAL is enabled for the local sync cache.
    #[cfg(feature = "remote")]
    pub async fn new_remote_with_options(
        local_path: &str,
        remote_url: &str,
        auth_token: &str,
        options: Options,
    ) -> Result<Self, Error> {
        if options.encryption.is_some() {
            return Err(Error::UnsupportedOption(
                "local at-rest encryption is unsupported in remote sync mode; use `with_remote_encryption` for Turso Cloud encryption (the local cache remains unencrypted)".into(),
            ));
        }
        if matches!(
            options.transaction_behavior,
            Some(TransactionBehavior::Concurrent)
        ) {
            return Err(Error::UnsupportedOption(
                "Concurrent transaction behavior requires MVCC and is not supported by Turso's remote sync builder".into(),
            ));
        }

        let mut builder = turso::sync::Builder::new_remote(local_path)
            .with_remote_url(remote_url)
            .with_auth_token(auth_token)
            .experimental_multiprocess_wal(true);

        if let Some(bootstrap_if_empty) = options.bootstrap_if_empty {
            builder = builder.bootstrap_if_empty(bootstrap_if_empty);
        }
        if let Some(timeout) = options.long_poll_timeout {
            builder = builder.with_long_poll_timeout(timeout);
        }
        if let Some(client_name) = &options.client_name {
            builder = builder.with_client_name(client_name.clone());
        }
        if let Some(auth_token_fn) = options.auth_token_fn.clone() {
            builder = builder.with_auth_token_fn(move || auth_token_fn());
        }
        if let Some(partial_sync_opts) = &options.partial_sync_opts {
            builder = builder.with_partial_sync_opts_experimental(partial_sync_opts.clone());
        }
        if let Some(logical_mvcc_pull) = options.logical_mvcc_pull {
            builder = builder.with_logical_mvcc_pull(logical_mvcc_pull);
        }
        if let Some((key, cipher)) = &options.remote_encryption {
            builder = builder.with_remote_encryption(key.clone(), *cipher);
        }

        let database = builder.build().await?;
        Ok(Self {
            database: StoreDatabase::Remote(database),
            options: Some(options),
            cache_path: Some(local_path.to_owned()),
        })
    }

    /// Push locally committed changes from the cache to Turso Cloud.
    ///
    /// Remote persistence methods call this after committing local changes. If an upload fails,
    /// call `push` to retry it without reapplying the changeset. This is a no-op for local stores
    /// and does not pull remote changes.
    pub async fn push(&self) -> Result<(), Error> {
        match &self.database {
            StoreDatabase::Local(_) => Ok(()),
            #[cfg(feature = "remote")]
            StoreDatabase::Remote(database) => database.push().await.map_err(Error::RemotePush),
        }
    }

    /// Pull remote changes into the local sync cache.
    ///
    /// Returns `true` when remote changes were applied and `false` when the cache was already
    /// current. This is a no-op that returns `Ok(false)` for local stores, matching [`Store::push`].
    ///
    /// This only pulls; it does not upload local changes. Remote persistence methods already pull
    /// implicitly before every operation, so call this when you need an explicit refresh, for
    /// example before going offline or before a read-heavy phase.
    ///
    /// # Errors
    ///
    /// A failed pull returns [`Error::RemotePull`].
    pub async fn pull(&self) -> Result<bool, Error> {
        match &self.database {
            StoreDatabase::Local(_) => Ok(false),
            #[cfg(feature = "remote")]
            StoreDatabase::Remote(database) => database.pull().await.map_err(Error::RemotePull),
        }
    }

    /// Force a write-ahead-log checkpoint of the local sync cache.
    ///
    /// Large changesets can leave the cache's WAL files large after the data is committed. A
    /// checkpoint folds the WAL back into the main database file and reclaims that space. This is a
    /// no-op for local stores, which do not use a sync cache.
    ///
    /// Turso retries a busy checkpoint internally (up to 100 attempts at 10 ms) before returning an
    /// error. This only affects the local cache; it does not contact Turso Cloud.
    ///
    /// # Errors
    ///
    /// A failed checkpoint returns [`Error::RemoteCheckpoint`].
    pub async fn checkpoint(&self) -> Result<(), Error> {
        match &self.database {
            StoreDatabase::Local(_) => Ok(()),
            #[cfg(feature = "remote")]
            StoreDatabase::Remote(database) => {
                database.checkpoint().await.map_err(Error::RemoteCheckpoint)
            }
        }
    }

    /// Leave the local sync cache fully uploaded and compacted.
    ///
    /// This calls [`Store::push`] to upload pending local changes and then [`Store::checkpoint`] to
    /// fold and reclaim the cache WAL. It does not pull remote changes. For local stores both steps
    /// are no-ops, so this returns `Ok(())`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RemotePush`] if the upload fails, or [`Error::RemoteCheckpoint`] if the
    /// checkpoint fails. A failed push leaves the local changes in the cache for a later retry.
    pub async fn flush_cache(&self) -> Result<(), Error> {
        self.push().await?;
        self.checkpoint().await
    }

    /// Return statistics for the local sync cache, or `None` for local stores.
    ///
    /// The returned [`CacheStats`] is owned by this crate, so `turso` types do not leak into the
    /// public API. It reports WAL sizes, last pull and push times, the last applied revision, sync
    /// network bytes, and change-data-capture operations.
    ///
    /// # Errors
    ///
    /// A failed stats read returns [`Error::RemoteStats`].
    pub async fn cache_stats(&self) -> Result<Option<CacheStats>, Error> {
        match &self.database {
            StoreDatabase::Local(_) => Ok(None),
            #[cfg(feature = "remote")]
            StoreDatabase::Remote(database) => database
                .stats()
                .await
                .map(|stats| Some(CacheStats::from(stats)))
                .map_err(Error::RemoteStats),
        }
    }

    /// Return the path of the local sync cache file, or `None` for local stores.
    ///
    /// Use this to locate the cache for disk-usage checks or to move it with the application's data
    /// directory. The path is the `local_path` passed to [`Store::new_remote`] or
    /// [`Store::new_remote_with_options`].
    pub fn cache_path(&self) -> Option<&str> {
        self.cache_path.as_deref()
    }
}
