//! The optional password. With one set, the secret keys (this device's, the profile's and
//! the chatrooms') are stored encrypted under a random vault key, itself wrapped with a
//! key derived from the password. The rest of the database is not encrypted.
//!
//! Deriving a key from a password is slow on purpose, so the two functions that do it
//! ([`open_vault`], [`wrap_vault`]) take no `Store`: call them without holding its lock.

use anyhow::{anyhow, bail, ensure, Context, Result};
use argon2::Argon2;
use chacha20poly1305::{aead::Aead, KeyInit, XChaCha20Poly1305};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::{keys, Store};
use crate::{error::Code, ids::RoomId};

/// 32 bytes of secret key on their way to or from storage or another of our devices.
/// Wiped when dropped, and never printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretBytes(pub [u8; 32]);

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretBytes(..)")
    }
}

pub type VaultKey = Zeroizing<[u8; 32]>;

/// What is kept of a password: enough to turn it back into the key that wraps the vault key.
#[derive(Serialize, Deserialize)]
struct VaultRow {
    salt: [u8; 16],
    /// Argon2id cost: memory in KiB, and passes.
    memory: u32,
    passes: u32,
    nonce: [u8; 24],
    wrapped: Vec<u8>,
}

/// A sealed secret is this byte, a nonce and the ciphertext. One stored bare is 32 bytes.
const SEALED: u8 = 1;
const VAULT_MEMORY: u32 = 32 * 1024;
const VAULT_PASSES: u32 = 3;

fn password_key(password: &str, row: &VaultRow) -> Result<VaultKey> {
    let params = argon2::Params::new(row.memory, row.passes, 1, Some(32))
        .map_err(|err| anyhow!("bad password settings: {err}"))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &row.salt, &mut *key)
        .map_err(|err| anyhow!("could not use that password: {err}"))?;
    Ok(key)
}

fn encrypt(key: &[u8; 32], plain: &[u8]) -> Result<([u8; 24], Vec<u8>)> {
    let nonce: [u8; 24] = rand::random();
    let sealed = XChaCha20Poly1305::new(key.into())
        .encrypt((&nonce).into(), plain)
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok((nonce, sealed))
}

fn decrypt(key: &[u8; 32], nonce: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    XChaCha20Poly1305::new(key.into())
        .decrypt(nonce.into(), sealed)
        .ok()
}

/// A new vault key and the record that wraps it with a password, ready to be stored.
pub struct Wrapping {
    key: VaultKey,
    row: Vec<u8>,
}

/// Slow. The vault key under a stored password record, if `password` is the right one.
pub fn open_vault(row: &[u8], password: &str) -> Result<VaultKey> {
    let row: VaultRow = postcard::from_bytes(row).context("password record is corrupt")?;
    let key = password_key(password, &row)?;
    let mut plain = decrypt(&key, &row.nonce, &row.wrapped)
        .ok_or_else(|| Code::BadPassword.error("wrong password"))?;
    let vault = <[u8; 32]>::try_from(plain.as_slice()).map(Zeroizing::new);
    plain.zeroize();
    vault.map_err(|_| anyhow!("password record is corrupt"))
}

/// Slow. Makes a fresh vault key and wraps it with `password`. A fresh key every time,
/// so that an old copy of the database and the old password open nothing written since.
pub fn wrap_vault(password: &str) -> Result<Wrapping> {
    ensure!(!password.is_empty(), "the password is empty");
    let key: VaultKey = Zeroizing::new(rand::random());
    let mut row = VaultRow {
        salt: rand::random(),
        memory: VAULT_MEMORY,
        passes: VAULT_PASSES,
        nonce: [0; 24],
        wrapped: Vec::new(),
    };
    let wrap = password_key(password, &row)?;
    (row.nonce, row.wrapped) = encrypt(&wrap, &*key)?;
    Ok(Wrapping {
        key,
        row: postcard::to_stdvec(&row)?,
    })
}

fn seal_with(vault: Option<&VaultKey>, secret: &[u8; 32]) -> Result<Vec<u8>> {
    let Some(vault) = vault else {
        return Ok(secret.to_vec());
    };
    let (nonce, sealed) = encrypt(vault, secret)?;
    Ok([&[SEALED][..], &nonce, &sealed].concat())
}

impl Store {
    /// The stored password record, if a password is set. An error is an error: a database
    /// that cannot be read is not one without a password.
    pub fn vault_row(&self) -> Result<Option<Vec<u8>>> {
        self.kv_get(keys::VAULT)
    }

    pub fn has_password(&self) -> Result<bool> {
        Ok(self.vault_row()?.is_some())
    }

    /// Takes a vault key that `open_vault` got out of this database's password record.
    pub fn adopt_vault(&mut self, key: VaultKey) {
        self.vault = Some(key);
    }

    /// Slow. Takes the password for a database that has one. Fails if it is wrong.
    #[cfg(test)]
    pub fn unlock(&mut self, password: &str) -> Result<()> {
        let row = self.vault_row()?.context("no password is set")?;
        self.vault = Some(open_vault(&row, password)?);
        Ok(())
    }

    /// Sets, changes or (with `None`) removes the password: stores every secret key under
    /// the new vault key, or bare. A database that has a password must have been unlocked.
    ///
    /// The key in memory changes only once the database has: if anything fails, both stay
    /// as they were.
    pub fn set_vault(&mut self, new: Option<Wrapping>) -> Result<()> {
        ensure!(
            !self.has_password()? || self.vault.is_some(),
            "locked: the current password is needed first"
        );
        let next = new.as_ref().map(|w| &w.key);
        self.atomic(|| {
            // Everything that is a secret key, read with the old key and written with the new.
            let mut kv: Vec<(String, SecretBytes)> = Vec::new();
            {
                let mut stmt = self.db.prepare(
                    "SELECT key, value FROM kv
                     WHERE key IN (?1, ?2) OR key LIKE ?3 || '%'",
                )?;
                let rows = stmt.query_map(
                    params![keys::SECRET, keys::PROFILE, keys::ROOM_KEY_PREFIX],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
                )?;
                for row in rows {
                    let (key, value) = row?;
                    kv.push((key, self.unseal(&value)?));
                }
            }
            let rooms: Vec<(RoomId, SecretBytes)> = self
                .rooms()?
                .into_iter()
                .filter_map(|r| Some((r.id, r.secret?)))
                .collect();
            match &new {
                Some(w) => self.kv_set(keys::VAULT, &w.row)?,
                None => self.kv_delete(keys::VAULT)?,
            }
            for (key, secret) in &kv {
                self.kv_set(key, &seal_with(next, &secret.0)?)?;
            }
            for (room, secret) in &rooms {
                self.db.execute(
                    "UPDATE rooms SET secret = ? WHERE room_id = ?",
                    params![seal_with(next, &secret.0)?, room.as_bytes()],
                )?;
            }
            Ok(())
        })?;
        self.vault = new.map(|w| w.key);
        // The pages that held the old form, in the file and in the write-ahead log. The
        // password has changed whether or not this works; it is tried again next time.
        if let Err(err) = self.scrub() {
            tracing::warn!("could not clear the old form of the keys from the file yet: {err:#}");
        }
        Ok(())
    }

    /// Rewrites the file so that freed pages hold nothing. Fails if the log could not be
    /// folded in completely (something else is reading).
    fn scrub(&self) -> Result<()> {
        let checkpoint = |db: &rusqlite::Connection| -> Result<()> {
            let busy: i64 = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            ensure!(busy == 0, "the write-ahead log is in use");
            Ok(())
        };
        checkpoint(&self.db)?;
        self.db.execute_batch("VACUUM")?;
        checkpoint(&self.db)
    }

    fn seal(&self, secret: &[u8; 32]) -> Result<Vec<u8>> {
        seal_with(self.vault.as_ref(), secret)
    }

    pub(super) fn unseal(&self, stored: &[u8]) -> Result<SecretBytes> {
        let Some(vault) = &self.vault else {
            if let Ok(bare) = <[u8; 32]>::try_from(stored) {
                return Ok(SecretBytes(bare));
            }
            return Err(Code::Locked.error("locked: the password is needed"));
        };
        // With a password set every key is sealed. One that is not was put there by
        // something else, and is not trusted.
        if stored.len() < 25 || stored[0] != SEALED {
            bail!("a stored key is corrupt");
        }
        let mut plain = decrypt(vault, &stored[1..25], &stored[25..])
            .context("a stored key could not be read")?;
        let out = <[u8; 32]>::try_from(plain.as_slice()).map(SecretBytes);
        plain.zeroize();
        out.map_err(|_| anyhow!("a stored key could not be read"))
    }

    pub(super) fn seal_opt(&self, secret: Option<&SecretBytes>) -> Result<Option<Vec<u8>>> {
        secret.map(|s| self.seal(&s.0)).transpose()
    }

    /// A secret key kept in the key-value table.
    pub fn secret_get(&self, k: &str) -> Result<Option<SecretBytes>> {
        self.kv_get(k)?.map(|v| self.unseal(&v)).transpose()
    }

    pub fn secret_set(&self, k: &str, secret: &[u8; 32]) -> Result<()> {
        self.kv_set(k, &self.seal(secret)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{state::Status, store::RoomRow};

    fn set(store: &mut Store, password: Option<&str>) -> Result<()> {
        store.set_vault(password.map(wrap_vault).transpose()?)
    }

    #[test]
    fn a_password_seals_the_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let (device, room_key) = ([7u8; 32], [9u8; 32]);
        let room = RoomId::from_key(iroh::SecretKey::from_bytes(&room_key).public());
        let row = RoomRow {
            id: room,
            secret: Some(SecretBytes(room_key)),
            name: "r".into(),
            status: Status::Joined,
            owner: None,
            my_admit: None,
        };
        let other = keys::room_key(&RoomId::from_key(iroh::SecretKey::generate().public()));
        {
            let mut store = Store::open(&path).unwrap();
            store.secret_set(keys::SECRET, &device).unwrap();
            store.put_room(&row, 1).unwrap();
            assert_eq!(store.kv_get(keys::SECRET).unwrap().unwrap(), device);
            set(&mut store, Some("first")).unwrap();
            // Stored in another form now, and read back as before.
            assert_ne!(store.kv_get(keys::SECRET).unwrap().unwrap().len(), 32);
            assert_eq!(store.secret_get(keys::SECRET).unwrap().unwrap().0, device);
            // Written under the password from here on.
            store.secret_set(&other, &room_key).unwrap();
            assert_ne!(store.kv_get(&other).unwrap().unwrap().len(), 32);
        }
        // The bare keys are nowhere in the file.
        let file = std::fs::read(&path).unwrap();
        assert!(!file.windows(32).any(|w| w == device || w == room_key));
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.has_password().unwrap());
            assert!(store.secret_get(keys::SECRET).is_err());
            assert!(store.rooms().is_err());
            assert!(store.unlock("wrong").is_err());
            assert!(set(&mut store, Some("second")).is_err());
            store.unlock("first").unwrap();
            assert_eq!(
                store.rooms().unwrap()[0].secret.as_ref().unwrap().0,
                room_key
            );
            set(&mut store, Some("second")).unwrap();
        }
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.unlock("first").is_err());
            store.unlock("second").unwrap();
            assert_eq!(store.secret_get(keys::SECRET).unwrap().unwrap().0, device);
            set(&mut store, None).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert!(!store.has_password().unwrap());
        assert_eq!(store.kv_get(keys::SECRET).unwrap().unwrap(), device);
        assert_eq!(store.secret_get(&other).unwrap().unwrap().0, room_key);
        assert_eq!(
            store.rooms().unwrap()[0].secret.as_ref().unwrap().0,
            room_key
        );
    }

    /// A change that fails part way leaves the database and the running store as they
    /// were, for setting a first password, changing it and removing it: keys written
    /// afterwards can be read after a restart with the password that was last in force.
    #[test]
    fn a_failed_password_change_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let later = keys::room_key(&RoomId::from_key(iroh::SecretKey::generate().public()));
        let mut store = Store::open(&path).unwrap();
        store.secret_set(keys::SECRET, &[7; 32]).unwrap();

        // The rooms table is read after the vault row would have been written.
        let attempt = |store: &mut Store, password: Option<&str>| {
            store.break_table("rooms");
            let failed = set(store, password).is_err();
            store.mend_table("rooms");
            assert!(failed);
        };
        attempt(&mut store, Some("first"));
        assert!(!store.has_password().unwrap());
        store.secret_set(&later, &[1; 32]).unwrap();
        assert_eq!(
            store.kv_get(&later).unwrap().unwrap(),
            [1; 32],
            "stored bare"
        );

        set(&mut store, Some("first")).unwrap();
        attempt(&mut store, Some("second"));
        attempt(&mut store, None);
        store.secret_set(&later, &[2; 32]).unwrap();
        drop(store);

        let mut store = Store::open(&path).unwrap();
        assert!(store.unlock("second").is_err());
        store.unlock("first").unwrap();
        assert_eq!(store.secret_get(keys::SECRET).unwrap().unwrap().0, [7; 32]);
        assert_eq!(store.secret_get(&later).unwrap().unwrap().0, [2; 32]);
    }

    #[test]
    fn a_bare_key_is_refused_once_there_is_a_password() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("t.db")).unwrap();
        set(&mut store, Some("pw")).unwrap();
        store.kv_set(keys::SECRET, &[5; 32]).unwrap();
        assert!(store.secret_get(keys::SECRET).is_err());
    }
}
