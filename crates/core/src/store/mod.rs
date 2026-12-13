//! SQLite persistence (`tincan.db` in the data dir): identity, rooms, the signed event log,
//! and what is derived from the log for the interface to page through.
//!
//! One connection, used behind `Inner.store`'s mutex. Anything that writes more than one
//! row goes through [`Store::atomic`], so a crash leaves either all of it or none.
//!
//! - `schema.rs`: the tables, and how an older database is brought up to date.
//! - `keys.rs`: the names used in the key-value table, each written once.
//! - `vault.rs`: the password, and sealing secret keys under it.
//! - `rooms.rs`, `events.rs`, `messages.rs`, `blobs.rs`, `requests.rs`, `profile.rs`: one
//!   group of tables each.

mod blobs;
mod events;
pub mod keys;
mod messages;
mod profile;
mod requests;
mod rooms;
mod schema;
mod vault;

use std::path::Path;

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{params, Connection, OptionalExtension};

pub use blobs::{BlobRef, NewBlob};
pub use rooms::RoomRow;
pub use vault::{open_vault, wrap_vault, SecretBytes, VaultKey};

pub struct Store {
    db: Connection,
    /// The key the secret keys are stored under, while a password is set and has been given.
    vault: Option<VaultKey>,
}

/// A key as a column holds it. Which kind of ID it is, the column says: the caller wraps
/// it (`RoomId::from_key` and the like).
fn key(bytes: Vec<u8>) -> rusqlite::Result<PublicKey> {
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    PublicKey::from_bytes(&arr).map_err(|_| rusqlite::Error::InvalidQuery)
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // FULL, not NORMAL: an event we signed and sent must not be lost to a power cut,
        // or the next one we sign takes its number and peers hold two under it.
        db.pragma_update(None, "synchronous", "FULL")?;
        // So that a key stored bare does not linger in freed pages once it is sealed.
        db.pragma_update(None, "secure_delete", "ON")?;
        schema::migrate(&db)?;
        Ok(Self { db, vault: None })
    }

    /// Runs `f` as one transaction: all of its writes are kept, or none. Inside another
    /// `atomic` it simply joins that one.
    pub fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.db.is_autocommit() {
            return f();
        }
        let tx = self.db.unchecked_transaction()?;
        // Dropping `tx` on the way out of an error rolls back.
        let out = f()?;
        tx.commit()?;
        Ok(out)
    }

    pub fn kv_get(&self, k: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row("SELECT value FROM kv WHERE key = ?", [k], |r| r.get(0))
            .optional()?)
    }

    pub fn kv_set(&self, k: &str, v: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT INTO kv (key, value) VALUES (?, ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![k, v],
        )?;
        Ok(())
    }

    pub fn kv_delete(&self, k: &str) -> Result<()> {
        self.db.execute("DELETE FROM kv WHERE key = ?", [k])?;
        Ok(())
    }

    /// A number kept in the key-value table, 0 if it is not there.
    pub fn kv_u64(&self, k: &str) -> Result<u64> {
        Ok(self
            .kv_get(k)?
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map_or(0, u64::from_le_bytes))
    }

    pub fn kv_set_u64(&self, k: &str, v: u64) -> Result<()> {
        self.kv_set(k, &v.to_le_bytes())
    }

    /// Makes the next statement fail, to test that a failed write leaves nothing behind.
    #[cfg(test)]
    pub(crate) fn break_table(&self, table: &str) {
        self.db
            .execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}_broken"))
            .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn mend_table(&self, table: &str) {
        self.db
            .execute_batch(&format!("ALTER TABLE {table}_broken RENAME TO {table}"))
            .unwrap();
    }
}
