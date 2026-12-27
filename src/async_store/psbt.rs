use super::{Store, StoreDatabase};
use bdk_chain::bitcoin;

use crate::Error;

impl Store {
    /// Store a PSBT under the txid of its unsigned transaction.
    ///
    /// Writing another PSBT with the same unsigned transaction ID replaces the previous one. The
    /// complete PSBT, including signing metadata, is serialized. Run [`Store::migrate`] first.
    ///
    /// PSBTs can contain partial signatures, so persistence requires a database opened with local
    /// at-rest encryption. Remote sync stores are an exception: their local cache is not encrypted
    /// by Turso Cloud settings, so PSBT persistence is permitted there without local encryption.
    /// Stores created without `Options::with_encryption`, stores created by
    /// [`Store::from_database`] whose opening options are unknown, and local stores without
    /// encryption return [`Error::PsbtRequiresEncryption`].
    #[cfg(feature = "psbt")]
    pub async fn write_psbt(&self, psbt: &bitcoin::Psbt) -> Result<bitcoin::Txid, Error> {
        self.require_encryption()?;
        let txid = psbt.unsigned_tx.compute_txid();
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        txn.execute(
            "INSERT INTO psbt(unsigned_txid, data) VALUES(?1, ?2) ON CONFLICT(unsigned_txid) DO UPDATE SET data = ?2",
            (txid.to_string(), psbt.serialize()),
        )
        .await?;
        txn.commit().await?;
        drop(conn);
        self.push().await?;
        Ok(txid)
    }

    /// Load the PSBT stored for an unsigned transaction ID.
    ///
    /// Returns `Ok(None)` when no PSBT is stored for `txid`. This method opens and commits its own
    /// read transaction. Run [`Store::migrate`] first. Like [`Store::write_psbt`], this requires a
    /// store opened with local at-rest encryption, except for remote sync stores whose local cache
    /// is not encrypted by Turso Cloud settings.
    #[cfg(feature = "psbt")]
    pub async fn read_psbt(&self, txid: bitcoin::Txid) -> Result<Option<bitcoin::Psbt>, Error> {
        self.require_encryption()?;
        let mut conn = self.connect().await?;
        let txn = conn.transaction().await?;
        let mut rows = txn
            .query(
                "SELECT data FROM psbt WHERE unsigned_txid = ?1",
                [txid.to_string()],
            )
            .await?;
        let data = rows
            .next()
            .await?
            .map(|row| row.get::<Vec<u8>>(0))
            .transpose()?;
        let psbt = data
            .map(|data| bitcoin::Psbt::deserialize(&data))
            .transpose()?;
        txn.commit().await?;
        Ok(psbt)
    }

    /// PSBT persistence requires local at-rest encryption, except for remote sync stores whose
    /// local cache is not encrypted by Turso Cloud settings.
    #[cfg(feature = "psbt")]
    fn require_encryption(&self) -> Result<(), Error> {
        #[cfg(feature = "remote")]
        {
            if matches!(&self.database, StoreDatabase::Remote(_)) {
                return Ok(());
            }
        }
        match self.options.as_ref() {
            Some(options) if options.encryption.is_some() => Ok(()),
            _ => Err(Error::PsbtRequiresEncryption),
        }
    }
}
