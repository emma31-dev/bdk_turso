use bdk_chain::bitcoin;
use turso::{Builder, Connection, Database as LocalDatabase, Value};

use super::{Options, Store, StoreDatabase, TransactionBehavior};
use crate::Error;

/// A column as reported by `PRAGMA table_info`: name, declared type, not-null flag, default value,
/// and primary-key position.
type TableColumn = (String, String, i64, Value, i64);

/// Tables whose rows are deleted by [`Store::wipe`]. Feature-gated tables are still cleared when
/// they exist in the database, even if the current build does not create them.
pub(super) const MANAGED_TABLES: &[&str] = &[
    "anchor",
    "block",
    "keychain",
    "keychain_last_revealed",
    "keychain_script_pubkey",
    "locked_outpoint",
    "network",
    "psbt",
    "tx",
    "txout",
];

/// Switch a local database to MVCC journal mode.
///
/// `BEGIN CONCURRENT` is only accepted when MVCC is enabled. The setting is persisted in the
/// database header, so this is a no-op after the first call.
async fn enable_mvcc(database: &LocalDatabase) -> Result<(), Error> {
    let connection = database.connect()?;
    let mut rows = connection.query("PRAGMA journal_mode = 'mvcc'", ()).await?;
    while rows.next().await?.is_some() {}
    Ok(())
}

impl Store {
    /// Create an in-memory database with default options.
    ///
    /// The database exists for the lifetime of the returned store and is not persisted to a file.
    /// Use [`Store::new_memory_with_options`] when an in-memory database needs non-default
    /// options.
    pub async fn new_memory() -> Result<Self, Error> {
        Self::new_memory_with_options(Options::default()).await
    }

    /// Create an in-memory database using the supplied options.
    ///
    /// The options are applied while Turso opens the database. The database remains in memory for
    /// the lifetime of the store and is not persisted to disk.
    pub async fn new_memory_with_options(options: Options) -> Result<Self, Error> {
        Self::new_with_options(":memory:", options).await
    }

    /// Create or open a local database using default options.
    ///
    /// This constructor uses the default options. It does not create the BDK
    /// schema; call [`Store::migrate`] before using the persistence methods, unless the store is
    /// initialized through `AsyncWalletPersister`.
    pub async fn new(path: &str) -> Result<Self, Error> {
        Self::new_with_options(path, Options::default()).await
    }

    /// Create or open a local database with the supplied Turso options.
    ///
    /// The options are applied only while opening the database. Only the settings configured on
    /// `options` are enabled. This constructor does not run the BDK
    /// schema migration; call [`Store::migrate`] before using the persistence methods.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use bdk_turso::{Options, Store, TransactionBehavior};
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let options = Options::new().with_transaction_behavior(TransactionBehavior::Immediate);
    /// let store = Store::new_with_options("wallet.sqlite", options).await?;
    /// store.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn new_with_options(path: &str, options: Options) -> Result<Self, Error> {
        let concurrent = matches!(
            options.transaction_behavior,
            Some(TransactionBehavior::Concurrent)
        );
        // Turso rejects multi-process WAL for in-memory databases and for MVCC.
        let multiprocess_wal = !concurrent && path != ":memory:";

        #[cfg(feature = "remote")]
        if options.remote_encryption.is_some() {
            return Err(Error::UnsupportedOption(
                "remote encryption can only be used with Store::new_remote_with_options".into(),
            ));
        }

        #[cfg(feature = "remote")]
        if options.has_sync_cache_options() {
            return Err(Error::UnsupportedOption(
                "remote sync cache options can only be used with Store::new_remote_with_options"
                    .into(),
            ));
        }

        let mut builder = Builder::new_local(path)
            .experimental_multiprocess_wal(multiprocess_wal)
            .experimental_mvcc_passive_checkpoint(concurrent);

        if let Some(encryption) = &options.encryption {
            builder = builder
                .experimental_encryption(true)
                .with_encryption(encryption.clone());
        }

        let database = builder.build().await?;
        if concurrent {
            enable_mvcc(&database).await?;
        }
        Ok(Self {
            database: StoreDatabase::Local(database),
            options: Some(options),
            #[cfg(feature = "remote")]
            cache_path: None,
        })
    }

    /// Wrap an already-open local Turso database in a `Store`.
    ///
    /// This does not open a path or run the BDK schema migration. Call [`Store::migrate`] before
    /// using persistence methods. Because the database was created externally, its opening options
    /// are not inferred by the store.
    pub fn from_database(database: LocalDatabase) -> Self {
        Self {
            database: StoreDatabase::Local(database),
            options: None,
            #[cfg(feature = "remote")]
            cache_path: None,
        }
    }

    /// Return the options retained by this store, if they are known.
    ///
    /// Stores created with a constructor retain the configuration passed to Turso. Stores wrapped
    /// with [`Store::from_database`] return `None` because the database's original settings cannot
    /// be inferred.
    pub fn options(&self) -> Option<&Options> {
        self.options.as_ref()
    }
}

#[cfg(not(feature = "remote"))]
impl Store {
    /// Do nothing for local stores; remote stores upload pending changes with this method.
    pub async fn push(&self) -> Result<(), Error> {
        Ok(())
    }

    /// Return `false` for local stores; remote stores pull pending changes.
    pub async fn pull(&self) -> Result<bool, Error> {
        Ok(false)
    }

    /// Do nothing for local stores; remote stores checkpoint their sync cache.
    pub async fn checkpoint(&self) -> Result<(), Error> {
        Ok(())
    }

    /// Do nothing for local stores; remote stores upload and compact their sync cache.
    pub async fn flush_cache(&self) -> Result<(), Error> {
        Ok(())
    }

    /// Return `None` for local stores, which have no remote sync cache.
    pub async fn cache_stats(&self) -> Result<Option<super::CacheStats>, Error> {
        Ok(None)
    }

    /// Return `None` for local stores, which have no remote sync cache.
    pub fn cache_path(&self) -> Option<&str> {
        None
    }
}

impl Store {
    /// Apply the default schema and schemas for enabled features in a transaction.
    ///
    /// Core chain and transaction tables are always created. Wallet-specific tables are created
    /// only with the `wallet` feature, and the PSBT table only with `psbt`. This migration is safe
    /// to run repeatedly; `AsyncWalletPersister::initialize` runs it for you when enabled.
    ///
    /// DDL runs in a `Deferred` transaction even when the store uses another transaction behavior,
    /// because Turso rejects DDL inside `BEGIN CONCURRENT`.
    pub async fn migrate(&self) -> Result<(), Error> {
        let mut conn = self
            .connect_with_behavior(TransactionBehavior::Deferred)
            .await?;
        let txn = conn.transaction().await?;
        txn.execute_batch(include_str!("../../migrations/0001_default_schema.up.sql"))
            .await?;
        #[cfg(feature = "wallet")]
        txn.execute_batch(include_str!("../../migrations/0002_wallet_schema.up.sql"))
            .await?;
        #[cfg(feature = "psbt")]
        txn.execute_batch(include_str!("../../migrations/0003_psbt.up.sql"))
            .await?;
        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(())
    }

    /// Delete all rows from the tables managed by this crate.
    ///
    /// **At a glance:** Clear managed application data atomically while preserving the schema and connection.
    ///
    /// **Behavior**
    ///
    /// - Core tables: `block`, `tx`, `txout`, `anchor`, and `network`.
    /// - Wallet tables: `keychain`, `keychain_last_revealed`, `keychain_script_pubkey`, and
    ///   `locked_outpoint`.
    /// - PSBT table: `psbt`.
    ///
    /// Tables are discovered from the database, so wallet or PSBT tables created by an earlier
    /// build are cleared even when the current build does not enable those features.
    ///
    /// **Errors**
    ///
    /// All deletes run in one transaction. A failure before the commit leaves the previous data
    /// intact. On a remote store, an upload failure returns [`Error::RemotePush`].
    ///
    /// **Notes**
    ///
    /// The schema, indexes, connection, and options are unchanged, so the store can be used
    /// immediately after a successful wipe. Wiping a store that has not been migrated is a no-op.
    /// This is a logical wipe, not a secure erase. SQLite and Turso may retain old bytes in WAL
    /// files, free pages, filesystem snapshots, or SSD wear-leveling. Destroy the encryption key
    /// or securely erase the database files when cryptographic erasure is required.
    ///
    /// Remote stores pull before wiping, commit locally, and then push the deletion to Turso
    /// Cloud. If the upload fails, the local cache is already wiped and the returned
    /// [`Error::RemotePush`] can be retried with [`Store::push`].
    pub async fn wipe(&self) -> Result<(), Error> {
        let mut conn = self
            .connect_with_behavior(TransactionBehavior::Deferred)
            .await?;
        let txn = conn.transaction().await?;
        for table in Self::existing_managed_tables(&txn).await? {
            txn.execute(format!("DELETE FROM {}", Self::quote_identifier(table)), ())
                .await?;
        }
        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(())
    }

    /// Copy tables, indexes, and rows present in this store to `destination` without running schema
    /// migrations.
    ///
    /// **At a glance:** Merge compatible table rows into a destination atomically.
    ///
    /// **Behavior**
    ///
    /// Existing tables must have compatible column definitions. Source rows replace destination
    /// rows on key conflicts, while destination-only rows and tables remain. Indexes are copied
    /// after rows are transferred; an index that already exists in the destination must have the
    /// same definition. The destination is expected to be empty, though merging into an existing
    /// store is supported. The transfer is atomic on the destination; the source is unchanged.
    /// Feature-gated tables are discovered from the database itself, so this also works when the
    /// stores were opened with different features or wrapped with [`Store::from_database`].
    /// Internal SQLite and Turso tables are not copied. Both the source and destination are read
    /// through their own transactions, and remote stores pull before access. The destination is
    /// pushed after the local transaction commits; a failed remote push may leave the destination's
    /// local cache updated.
    ///
    /// **Errors**
    ///
    /// A network mismatch returns [`Error::NetworkMismatch`] and leaves the destination unchanged.
    /// Incompatible tables or indexes return their corresponding [`Error`] variant.
    ///
    /// **Notes**
    ///
    /// Both connections use a transaction behavior that supports DDL. The source is read-only and
    /// uses `Deferred`; the destination uses `Immediate` so the network check and the copied rows
    /// run under the write lock, which prevents a concurrent writer from changing the destination
    /// between the check and the insert. Turso rejects DDL inside `BEGIN CONCURRENT`, so
    /// `Immediate` is used instead.
    pub async fn migrate_to(&self, destination: &Store) -> Result<(), Error> {
        let mut source_conn = self
            .connect_with_behavior(TransactionBehavior::Deferred)
            .await?;
        let mut destination_conn = destination
            .connect_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let (source_tables, source_columns, source_indexes) = {
            let source_txn = source_conn.transaction().await?;
            let source_tables = Self::user_tables(&source_txn).await?;
            let source_table_names = source_tables
                .iter()
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect::<std::collections::HashSet<_>>();
            let mut source_columns: std::collections::HashMap<String, Vec<TableColumn>> =
                std::collections::HashMap::new();
            for (name, _) in &source_tables {
                let columns = Self::table_columns(&source_txn, name).await?;
                source_columns.insert(name.to_ascii_lowercase(), columns);
            }
            let source_indexes = Self::user_indexes(&source_txn)
                .await?
                .into_iter()
                .filter(|(_, table, _)| source_table_names.contains(&table.to_ascii_lowercase()))
                .collect::<Vec<_>>();
            source_txn.commit().await?;
            (source_tables, source_columns, source_indexes)
        };
        let destination_tables = Self::user_tables(&destination_conn).await?;
        let destination_names = destination_tables
            .iter()
            .map(|(name, _)| name.to_ascii_lowercase())
            .collect::<std::collections::HashSet<_>>();
        let mut destination_columns: std::collections::HashMap<String, Vec<TableColumn>> =
            std::collections::HashMap::new();
        for (name, _) in &destination_tables {
            let columns = Self::table_columns(&destination_conn, name).await?;
            destination_columns.insert(name.to_ascii_lowercase(), columns);
        }
        let destination_indexes = Self::user_indexes(&destination_conn)
            .await?
            .into_iter()
            .map(|(name, _, sql)| (name.to_ascii_lowercase(), sql))
            .collect::<std::collections::HashMap<_, _>>();

        let source_txn = source_conn.transaction().await?;
        let destination_txn = destination_conn.transaction().await?;
        let source_network_column = source_columns.get("network").and_then(|columns| {
            columns
                .iter()
                .position(|(name, _, _, _, _)| name.eq_ignore_ascii_case("network"))
        });
        let destination_network =
            if source_network_column.is_some() && destination_names.contains("network") {
                let mut rows = destination_txn
                    .query("SELECT network FROM network LIMIT 1", ())
                    .await?;
                match rows.next().await? {
                    Some(row) => Some(row.get::<String>(0)?.parse::<bitcoin::Network>()?),
                    None => None,
                }
            } else {
                None
            };
        for (table, create_sql) in source_tables {
            if create_sql
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("create virtual table")
            {
                return Err(Error::Migration(format!(
                    "virtual table `{table}` is outside the supported SQLite-compatible subset"
                )));
            }

            let columns = source_columns
                .get(&table.to_ascii_lowercase())
                .cloned()
                .ok_or_else(|| {
                    Error::Migration(format!("missing column metadata for `{table}`"))
                })?;
            if columns.is_empty() {
                return Err(Error::Migration(format!(
                    "table `{table}` has no transferable columns"
                )));
            }

            if destination_names.contains(&table.to_ascii_lowercase()) {
                if let Some(destination_columns) =
                    destination_columns.get(&table.to_ascii_lowercase())
                    && columns != *destination_columns
                {
                    return Err(Error::Migration(format!(
                        "table `{table}` has incompatible column definitions in the destination"
                    )));
                }
            } else {
                destination_txn.execute_batch(&create_sql).await?;
            }

            let quoted_table = Self::quote_identifier(&table);
            let quoted_columns = columns
                .iter()
                .map(|(name, _, _, _, _)| Self::quote_identifier(name))
                .collect::<Vec<_>>();
            let select_sql = format!("SELECT {} FROM {quoted_table}", quoted_columns.join(", "));
            let network_column = table
                .eq_ignore_ascii_case("network")
                .then(|| {
                    columns
                        .iter()
                        .position(|(name, _, _, _, _)| name.eq_ignore_ascii_case("network"))
                })
                .flatten();
            let insert_sql = format!(
                "INSERT OR REPLACE INTO {quoted_table} ({}) VALUES ({})",
                quoted_columns.join(", "),
                (1..=columns.len())
                    .map(|index| format!("?{index}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let mut rows = source_txn.query(select_sql, ()).await?;
            while let Some(row) = rows.next().await? {
                if let (Some(stored), Some(column)) = (destination_network, network_column) {
                    let attempted = row.get::<String>(column)?.parse::<bitcoin::Network>()?;
                    if stored != attempted {
                        return Err(Error::NetworkMismatch { stored, attempted });
                    }
                }
                let values = (0..columns.len())
                    .map(|index| row.get_value(index))
                    .collect::<turso::Result<Vec<_>>>()?;
                destination_txn.execute(&insert_sql, values).await?;
            }
        }

        for (index, table, create_sql) in source_indexes {
            match destination_indexes.get(&index.to_ascii_lowercase()) {
                Some(existing) if existing != &create_sql => {
                    return Err(Error::Migration(format!(
                        "index `{index}` on `{table}` has an incompatible definition in the destination"
                    )));
                }
                Some(_) => {}
                None => destination_txn.execute_batch(&create_sql).await?,
            }
        }

        destination_txn.commit().await?;
        source_txn.commit().await?;
        drop(destination_conn);
        destination.push().await?;
        Ok(())
    }

    async fn user_tables(conn: &Connection) -> Result<Vec<(String, String)>, Error> {
        let mut rows = conn
            .query(
                "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND sql IS NOT NULL AND lower(substr(name, 1, 7)) != 'sqlite_' AND lower(substr(name, 1, 6)) != 'turso_' AND lower(substr(name, 1, 8)) != '__turso_' ORDER BY name",
                (),
            )
            .await?;
        let mut tables = Vec::new();
        while let Some(row) = rows.next().await? {
            tables.push((row.get(0)?, row.get(1)?));
        }
        Ok(tables)
    }

    /// Return the managed tables that exist in the database, in a stable order.
    async fn existing_managed_tables(conn: &Connection) -> Result<Vec<&'static str>, Error> {
        let mut rows = conn
            .query(
                "SELECT lower(name) FROM sqlite_master WHERE type = 'table' AND sql IS NOT NULL",
                (),
            )
            .await?;
        let mut present = std::collections::HashSet::new();
        while let Some(row) = rows.next().await? {
            present.insert(row.get::<String>(0)?);
        }
        Ok(MANAGED_TABLES
            .iter()
            .copied()
            .filter(|table| present.contains(*table))
            .collect())
    }

    async fn user_indexes(conn: &Connection) -> Result<Vec<(String, String, String)>, Error> {
        let mut rows = conn
            .query(
                "SELECT name, tbl_name, sql FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL ORDER BY name",
                (),
            )
            .await?;
        let mut indexes = Vec::new();
        while let Some(row) = rows.next().await? {
            indexes.push((row.get(0)?, row.get(1)?, row.get(2)?));
        }
        Ok(indexes)
    }

    async fn table_columns(conn: &Connection, table: &str) -> Result<Vec<TableColumn>, Error> {
        let mut rows = conn
            .query(
                format!("PRAGMA table_info({})", Self::quote_identifier(table)),
                (),
            )
            .await?;
        let mut columns = Vec::new();
        while let Some(row) = rows.next().await? {
            columns.push((
                row.get(1)?,
                row.get(2)?,
                row.get::<i64>(3)?,
                row.get_value(4)?,
                row.get::<i64>(5)?,
            ));
        }
        Ok(columns)
    }

    pub(super) fn quote_identifier(identifier: &str) -> String {
        format!("\"{}\"", identifier.replace('"', "\"\""))
    }
}
