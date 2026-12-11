//! SQLite persistence: identity, rooms, the signed event log and a message index for paging.

use std::path::Path;

use anyhow::{anyhow, bail, ensure, Context, Result};
use argon2::Argon2;
use chacha20poly1305::{aead::Aead, KeyInit, XChaCha20Poly1305};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use rusqlite::{params, Connection, OptionalExtension};

use crate::types::{
    from_hex, to_hex, BlobHash, ChannelId, ImageView, MessageView, RoomId, SignedEvent,
};

pub struct Store {
    db: Connection,
    /// The key the secret keys are stored under, while a password is set and has been given.
    vault: Option<[u8; 32]>,
}

/// What is kept of a password: enough to turn it back into the key that wraps the vault key.
/// The vault key itself never changes, so changing the password rewrites only this.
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

fn password_key(password: &str, row: &VaultRow) -> Result<[u8; 32]> {
    let params = argon2::Params::new(row.memory, row.passes, 1, Some(32))
        .map_err(|err| anyhow!("bad password settings: {err}"))?;
    let mut key = [0u8; 32];
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &row.salt, &mut key)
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

#[derive(Debug, Clone)]
pub struct RoomRow {
    pub id: RoomId,
    /// The room's secret key. Only the owner has it.
    pub secret: Option<[u8; 32]>,
    pub name: String,
    pub status: String,
    pub owner: Option<PublicKey>,
    pub my_admit: Option<SignedEvent>,
}

#[derive(Debug, Clone)]
pub struct JoinRequestRow {
    pub requester: PublicKey,
    /// Who the requesting device showed it belongs to.
    pub person: PublicKey,
    pub name: String,
    pub ts: u64,
}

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
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // So that a key stored bare does not linger in freed pages once it is sealed.
        db.pragma_update(None, "secure_delete", "ON")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS rooms (
                 room_id BLOB PRIMARY KEY, secret BLOB, name TEXT NOT NULL, status TEXT NOT NULL,
                 owner BLOB, my_admit BLOB, created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS events (
                 room_id BLOB NOT NULL, author BLOB NOT NULL, seq INTEGER NOT NULL,
                 bytes BLOB NOT NULL, PRIMARY KEY (room_id, author, seq)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS messages (
                 room_id BLOB NOT NULL, id TEXT NOT NULL, channel INTEGER NOT NULL,
                 ts INTEGER NOT NULL, author BLOB NOT NULL, seq INTEGER NOT NULL,
                 subject TEXT NOT NULL, kind TEXT NOT NULL, text TEXT NOT NULL,
                 PRIMARY KEY (room_id, id)) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS messages_by_time ON messages (room_id, channel, ts, id);
             CREATE TABLE IF NOT EXISTS join_requests (
                 room_id BLOB NOT NULL, requester BLOB NOT NULL, name TEXT NOT NULL,
                 ts INTEGER NOT NULL, PRIMARY KEY (room_id, requester)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS room_blobs (
                 room_id BLOB NOT NULL, hash BLOB NOT NULL, size INTEGER NOT NULL,
                 have INTEGER NOT NULL, PRIMARY KEY (room_id, hash)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS profile_rooms (
                 room_id BLOB PRIMARY KEY, joined INTEGER NOT NULL, ts INTEGER NOT NULL)
                 WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS siblings (device BLOB PRIMARY KEY) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS join_declined (
                 room_id BLOB NOT NULL, who BLOB NOT NULL, ts INTEGER NOT NULL,
                 PRIMARY KEY (room_id, who)) WITHOUT ROWID;",
        )?;
        let store = Self { db, vault: None };
        // Columns added after the first release.
        for (table, column, kind) in [
            ("messages", "img_hash", "BLOB"),
            ("messages", "img_w", "INTEGER"),
            ("messages", "img_h", "INTEGER"),
            ("messages", "img_size", "INTEGER"),
            ("join_requests", "person", "BLOB"),
            ("messages", "img_thumb", "TEXT"),
            ("room_blobs", "held", "INTEGER NOT NULL DEFAULT 0"),
            ("room_blobs", "added", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let exists: bool = store.db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?",
                [table, column],
                |r| r.get(0),
            )?;
            if !exists {
                store
                    .db
                    .execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"), [])?;
            }
        }
        Ok(store)
    }

    // The password. With one set, the secret keys (this device's, the profile's and the
    // chatrooms') are stored encrypted, and nothing can start until it is given. The rest
    // of the database is not encrypted.

    pub fn has_password(&self) -> Result<bool> {
        Ok(self.kv_get("vault")?.is_some())
    }

    /// Takes the password for a database that has one. Fails if it is wrong.
    pub fn unlock(&mut self, password: &str) -> Result<()> {
        let row = self.kv_get("vault")?.context("no password is set")?;
        let row: VaultRow = postcard::from_bytes(&row).context("password record is corrupt")?;
        let key = password_key(password, &row)?;
        let vault = decrypt(&key, &row.nonce, &row.wrapped)
            .and_then(|v| <[u8; 32]>::try_from(v).ok())
            .context("wrong password")?;
        self.vault = Some(vault);
        Ok(())
    }

    /// Sets, changes or (with `None`) removes the password, and stores every secret key
    /// accordingly. A database that has one must have been unlocked first.
    pub fn set_password(&mut self, password: Option<&str>) -> Result<()> {
        ensure!(
            !self.has_password()? || self.vault.is_some(),
            "locked: the current password is needed first"
        );
        // Everything that is a secret key, read while the old state can still read it.
        let mut kv: Vec<(String, [u8; 32])> = Vec::new();
        {
            let mut stmt = self.db.prepare(
                "SELECT key, value FROM kv
                 WHERE key IN ('secret', 'profile') OR key LIKE 'roomkey:%'",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
            for row in rows {
                let (key, value) = row?;
                kv.push((key, self.unseal(&value)?));
            }
        }
        let rooms: Vec<(RoomId, [u8; 32])> = self
            .rooms()?
            .into_iter()
            .filter_map(|r| Some((r.id, r.secret?)))
            .collect();

        let vault = match password {
            Some(password) => {
                ensure!(!password.is_empty(), "the password is empty");
                let vault = self.vault.unwrap_or_else(rand::random);
                let mut row = VaultRow {
                    salt: rand::random(),
                    memory: VAULT_MEMORY,
                    passes: VAULT_PASSES,
                    nonce: [0; 24],
                    wrapped: Vec::new(),
                };
                let key = password_key(password, &row)?;
                (row.nonce, row.wrapped) = encrypt(&key, &vault)?;
                Some((vault, postcard::to_stdvec(&row)?))
            }
            None => None,
        };
        let tx = self.db.unchecked_transaction()?;
        match &vault {
            Some((_, row)) => self.kv_set("vault", row)?,
            None => self.kv_delete("vault")?,
        }
        self.vault = vault.map(|(key, _)| key);
        for (key, secret) in &kv {
            self.kv_set(key, &self.seal(secret)?)?;
        }
        for (room, secret) in &rooms {
            self.db.execute(
                "UPDATE rooms SET secret = ? WHERE room_id = ?",
                params![self.seal(secret)?, room.as_bytes()],
            )?;
        }
        tx.commit()?;
        // The pages that held the old form, in the file and in the write-ahead log.
        let _ = self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM; PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    }

    fn seal(&self, secret: &[u8; 32]) -> Result<Vec<u8>> {
        let Some(vault) = &self.vault else {
            return Ok(secret.to_vec());
        };
        let (nonce, sealed) = encrypt(vault, secret)?;
        Ok([&[SEALED][..], &nonce, &sealed].concat())
    }

    fn unseal(&self, stored: &[u8]) -> Result<[u8; 32]> {
        if let Ok(bare) = <[u8; 32]>::try_from(stored) {
            return Ok(bare);
        }
        let vault = self.vault.as_ref().context("locked: the password is needed")?;
        if stored.len() < 25 || stored[0] != SEALED {
            bail!("a stored key is corrupt");
        }
        decrypt(vault, &stored[1..25], &stored[25..])
            .and_then(|v| <[u8; 32]>::try_from(v).ok())
            .context("a stored key could not be read")
    }

    /// A secret key kept in the key-value table.
    pub fn secret_get(&self, k: &str) -> Result<Option<[u8; 32]>> {
        self.kv_get(k)?.map(|v| self.unseal(&v)).transpose()
    }

    pub fn secret_set(&self, k: &str, secret: &[u8; 32]) -> Result<()> {
        self.kv_set(k, &self.seal(secret)?)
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

    pub fn rooms(&self) -> Result<Vec<RoomRow>> {
        let mut stmt = self.db.prepare(
            "SELECT room_id, secret, name, status, owner, my_admit FROM rooms ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            let secret: Option<Vec<u8>> = r.get(1)?;
            let owner: Option<Vec<u8>> = r.get(4)?;
            let admit: Option<Vec<u8>> = r.get(5)?;
            Ok(RoomRow {
                id: key(r.get(0)?)?,
                // Never dropped quietly: saving the room again would lose its key for good.
                secret: secret
                    .map(|s| self.unseal(&s))
                    .transpose()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                name: r.get(2)?,
                status: r.get(3)?,
                owner: owner.map(key).transpose()?,
                my_admit: admit.and_then(|b| postcard::from_bytes(&b).ok()),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_room(&self, row: &RoomRow, now: u64) -> Result<()> {
        let admit = row.my_admit.as_ref().map(postcard::to_stdvec).transpose()?;
        self.db.execute(
            "INSERT INTO rooms (room_id, secret, name, status, owner, my_admit, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (room_id) DO UPDATE SET secret = excluded.secret, name = excluded.name,
                 status = excluded.status, owner = excluded.owner, my_admit = excluded.my_admit",
            params![
                row.id.as_bytes(),
                row.secret.as_ref().map(|s| self.seal(s)).transpose()?,
                row.name,
                row.status,
                row.owner.as_ref().map(|o| o.as_bytes().as_slice()),
                admit,
                now as i64
            ],
        )?;
        Ok(())
    }

    /// Forgets a room. Returns the images nothing refers to any more.
    pub fn delete_room(&self, room: &RoomId) -> Result<Vec<BlobHash>> {
        let mut stmt = self
            .db
            .prepare("SELECT hash FROM room_blobs WHERE room_id = ?")?;
        let hashes: Vec<Vec<u8>> = stmt
            .query_map([room.as_bytes()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for table in [
            "rooms",
            "events",
            "messages",
            "join_requests",
            "room_blobs",
            "join_declined",
        ] {
            self.db.execute(
                &format!("DELETE FROM {table} WHERE room_id = ?"),
                [room.as_bytes()],
            )?;
        }
        for key in ["invite", "closed", "roomkey", "declined_cleared", "heal"] {
            self.kv_delete(&format!("{key}:{room}"))?;
        }
        self.orphans(hashes)
    }

    /// Which of these images no room refers to any more.
    fn orphans(&self, hashes: Vec<Vec<u8>>) -> Result<Vec<BlobHash>> {
        let mut orphans = Vec::new();
        for hash in hashes {
            let used: bool = self.db.query_row(
                "SELECT COUNT(*) FROM room_blobs WHERE hash = ?",
                [&hash],
                |r| r.get(0),
            )?;
            if let (false, Ok(hash)) = (used, BlobHash::try_from(hash)) {
                orphans.push(hash);
            }
        }
        Ok(orphans)
    }

    /// Forgets the images of a room that none of its messages show any more, after some
    /// were deleted. Returns the ones nothing at all refers to now.
    pub fn sweep_blobs(&self, room: &RoomId) -> Result<Vec<BlobHash>> {
        let mut stmt = self.db.prepare(
            "DELETE FROM room_blobs WHERE room_id = ?1 AND hash NOT IN
                 (SELECT img_hash FROM messages WHERE room_id = ?1 AND img_hash IS NOT NULL)
             RETURNING hash",
        )?;
        let hashes: Vec<Vec<u8>> = stmt
            .query_map([room.as_bytes()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        self.orphans(hashes)
    }

    pub fn insert_event(&self, room: &RoomId, ev: &SignedEvent) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO events (room_id, author, seq, bytes) VALUES (?, ?, ?, ?)",
            params![
                room.as_bytes(),
                ev.author.as_bytes(),
                ev.seq as i64,
                postcard::to_stdvec(ev)?
            ],
        )?;
        Ok(())
    }

    pub fn event_at(
        &self,
        room: &RoomId,
        author: &PublicKey,
        seq: u64,
    ) -> Result<Option<SignedEvent>> {
        Ok(self.events_from(room, author, seq, 1)?.into_iter().find(|ev| ev.seq == seq))
    }

    /// Puts an event in the place of the one stored under its number.
    pub fn replace_event(&self, room: &RoomId, ev: &SignedEvent) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO events (room_id, author, seq, bytes) VALUES (?, ?, ?, ?)",
            params![
                room.as_bytes(),
                ev.author.as_bytes(),
                ev.seq as i64,
                postcard::to_stdvec(ev)?
            ],
        )?;
        Ok(())
    }

    fn read_events(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<SignedEvent>> {
        let mut stmt = self.db.prepare(sql)?;
        let rows = stmt.query_map(params, |r| r.get::<_, Vec<u8>>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(postcard::from_bytes(&row?)?);
        }
        Ok(out)
    }

    /// The whole log, the room's own events first, then each member's in order.
    pub fn all_events(&self, room: &RoomId) -> Result<Vec<SignedEvent>> {
        self.read_events(
            "SELECT bytes FROM events WHERE room_id = ?1 ORDER BY author != ?1, author, seq",
            [room.as_bytes()],
        )
    }

    pub fn events_from(
        &self,
        room: &RoomId,
        author: &PublicKey,
        from: u64,
        limit: usize,
    ) -> Result<Vec<SignedEvent>> {
        self.read_events(
            "SELECT bytes FROM events WHERE room_id = ? AND author = ? AND seq >= ?
             ORDER BY seq LIMIT ?",
            params![room.as_bytes(), author.as_bytes(), from as i64, limit as i64],
        )
    }

    /// Drops everything `author` wrote at or after `from`.
    pub fn trim_author(&self, room: &RoomId, author: &PublicKey, from: u64) -> Result<()> {
        for table in ["events", "messages"] {
            self.db.execute(
                &format!("DELETE FROM {table} WHERE room_id = ? AND author = ? AND seq >= ?"),
                params![room.as_bytes(), author.as_bytes(), from as i64],
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_message(
        &self,
        room: &RoomId,
        author: &PublicKey,
        seq: u64,
        msg: &MessageView,
    ) -> Result<()> {
        let image = msg.image.as_ref();
        self.db.execute(
            "INSERT OR IGNORE INTO messages
                 (room_id, id, channel, ts, author, seq, subject, kind, text,
                  img_hash, img_w, img_h, img_size, img_thumb)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                room.as_bytes(),
                msg.id,
                msg.channel,
                msg.ts as i64,
                author.as_bytes(),
                seq as i64,
                msg.author,
                msg.kind,
                msg.text,
                image.and_then(|i| from_hex::<32>(&i.hash)).map(|h| h.to_vec()),
                image.map(|i| i.width),
                image.map(|i| i.height),
                image.map(|i| i.size),
                image.and_then(|i| i.thumb.as_deref())
            ],
        )?;
        Ok(())
    }

    /// Up to `limit` messages older than the `before` cursor (newest if none), oldest first.
    pub fn messages(
        &self,
        room: &RoomId,
        channel: ChannelId,
        before: Option<(u64, String)>,
        limit: usize,
    ) -> Result<Vec<MessageView>> {
        let (ts, id) = before.unwrap_or((i64::MAX as u64, String::new()));
        let mut stmt = self.db.prepare(
            "SELECT id, channel, subject, ts, kind, text, img_hash, img_w, img_h, img_size,
                 (SELECT have FROM room_blobs b
                  WHERE b.room_id = m.room_id AND b.hash = m.img_hash),
                 (SELECT held FROM room_blobs b
                  WHERE b.room_id = m.room_id AND b.hash = m.img_hash),
                 img_thumb
             FROM messages m
             WHERE room_id = ? AND channel = ? AND (ts, id) < (?, ?)
             ORDER BY ts DESC, id DESC LIMIT ?",
        )?;
        let rows = stmt.query_map(
            params![room.as_bytes(), channel, ts as i64, id, limit as i64],
            |r| {
                Ok(MessageView {
                    id: r.get(0)?,
                    channel: r.get(1)?,
                    author: r.get(2)?,
                    ts: r.get::<_, i64>(3)? as u64,
                    kind: r.get(4)?,
                    text: r.get(5)?,
                    image: match r.get::<_, Option<Vec<u8>>>(6)? {
                        Some(hash) => Some(ImageView {
                            hash: to_hex(&hash),
                            width: r.get::<_, Option<u32>>(7)?.unwrap_or(0),
                            height: r.get::<_, Option<u32>>(8)?.unwrap_or(0),
                            size: r.get::<_, Option<u32>>(9)?.unwrap_or(0),
                            available: r.get::<_, Option<bool>>(10)?.unwrap_or(false),
                            held: r.get::<_, Option<bool>>(11)?.unwrap_or(false),
                            thumb: r.get(12)?,
                        }),
                        None => None,
                    },
                })
            },
        )?;
        let mut out: Vec<_> = rows.collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    pub fn join_requests(&self, room: &RoomId) -> Result<Vec<JoinRequestRow>> {
        let mut stmt = self.db.prepare(
            "SELECT requester, name, ts, person FROM join_requests WHERE room_id = ? ORDER BY ts",
        )?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            let requester = key(r.get(0)?)?;
            let person: Option<Vec<u8>> = r.get(3)?;
            Ok(JoinRequestRow {
                requester,
                person: person.map(key).transpose()?.unwrap_or(requester),
                name: r.get(1)?,
                ts: r.get::<_, i64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_join_request(&self, room: &RoomId, req: &JoinRequestRow) -> Result<()> {
        self.db.execute(
            "INSERT INTO join_requests (room_id, requester, name, ts, person)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (room_id, requester) DO UPDATE
                 SET name = excluded.name, person = excluded.person, ts = excluded.ts",
            params![
                room.as_bytes(),
                req.requester.as_bytes(),
                req.name,
                req.ts as i64,
                req.person.as_bytes()
            ],
        )?;
        Ok(())
    }

    pub fn delete_join_request(&self, room: &RoomId, requester: &PublicKey) -> Result<()> {
        self.db.execute(
            "DELETE FROM join_requests WHERE room_id = ? AND requester = ?",
            params![room.as_bytes(), requester.as_bytes()],
        )?;
        Ok(())
    }

    // People the owner said no to. They are answered without the owner being asked again.

    pub fn declined(&self, room: &RoomId) -> Result<Vec<PublicKey>> {
        let mut stmt = self
            .db
            .prepare("SELECT who FROM join_declined WHERE room_id = ?")?;
        let rows = stmt.query_map([room.as_bytes()], |r| key(r.get(0)?))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_declined(&self, room: &RoomId, who: &PublicKey, now: u64) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO join_declined (room_id, who, ts) VALUES (?, ?, ?)",
            params![room.as_bytes(), who.as_bytes(), now as i64],
        )?;
        Ok(())
    }

    pub fn clear_declined(&self, room: &RoomId) -> Result<()> {
        self.db
            .execute("DELETE FROM join_declined WHERE room_id = ?", [room.as_bytes()])?;
        Ok(())
    }

    /// Everyone turned away from a room, with when.
    pub fn declined_since(&self, room: &RoomId) -> Result<Vec<(PublicKey, u64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT who, ts FROM join_declined WHERE room_id = ?")?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            Ok((key(r.get(0)?)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets those turned away at or before `upto`.
    pub fn clear_declined_upto(&self, room: &RoomId, upto: u64) -> Result<()> {
        self.db.execute(
            "DELETE FROM join_declined WHERE room_id = ? AND ts <= ?",
            params![room.as_bytes(), upto as i64],
        )?;
        Ok(())
    }

    // Images. The bytes are files in the data directory; this records which room refers to
    // which, and whether we have it yet.

    /// Records that a room shows an image. `held` (not to be fetched unasked) only counts
    /// the first time: asking for an image is not undone by it being posted again.
    pub fn put_blob_ref(
        &self,
        room: &RoomId,
        hash: &BlobHash,
        size: u32,
        have: bool,
        held: bool,
        now: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO room_blobs (room_id, hash, size, have, held, added)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (room_id, hash) DO UPDATE SET
                 added = CASE WHEN have < excluded.have THEN excluded.added ELSE added END,
                 have = MAX(have, excluded.have)",
            params![room.as_bytes(), hash, size, have, held && !have, now as i64],
        )?;
        Ok(())
    }

    /// Notes that an image has arrived, for every room that refers to it.
    pub fn set_blob_have(&self, hash: &BlobHash, now: u64) -> Result<Vec<RoomId>> {
        let mut stmt = self.db.prepare(
            "UPDATE room_blobs SET have = 1, held = 0, added = ? WHERE hash = ? RETURNING room_id",
        )?;
        let rooms = stmt.query_map(params![now as i64, hash], |r| key(r.get(0)?))?;
        Ok(rooms.collect::<rusqlite::Result<_>>()?)
    }

    /// The person asked for an image that was being held back.
    pub fn want_blob(&self, room: &RoomId, hash: &BlobHash) -> Result<bool> {
        let n = self.db.execute(
            "UPDATE room_blobs SET held = 0 WHERE room_id = ? AND hash = ?",
            params![room.as_bytes(), hash],
        )?;
        Ok(n > 0)
    }

    /// How many bytes of images are on disk.
    pub fn blob_bytes(&self) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM
                 (SELECT MAX(size) AS size FROM room_blobs WHERE have = 1 GROUP BY hash)",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    /// The images that have been here longest, oldest first, with their sizes.
    pub fn oldest_blobs(&self, limit: usize) -> Result<Vec<(BlobHash, u32)>> {
        let mut stmt = self.db.prepare(
            "SELECT hash, MAX(size), MAX(added) AS at FROM room_blobs WHERE have = 1
             GROUP BY hash ORDER BY at LIMIT ?",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u32>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, size) = row?;
            if let Ok(hash) = BlobHash::try_from(hash) {
                out.push((hash, size));
            }
        }
        Ok(out)
    }

    /// An image's file is being deleted to make room. It can be asked for again.
    pub fn drop_blob(&self, hash: &BlobHash) -> Result<()> {
        self.db.execute(
            "UPDATE room_blobs SET have = 0, held = 1 WHERE hash = ?",
            [hash],
        )?;
        Ok(())
    }

    /// The declared size of an image this room refers to, and whether we have it.
    pub fn blob_ref(&self, room: &RoomId, hash: &BlobHash) -> Result<Option<(u32, bool)>> {
        Ok(self
            .db
            .query_row(
                "SELECT size, have FROM room_blobs WHERE room_id = ? AND hash = ?",
                params![room.as_bytes(), hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn missing_blobs(&self, room: &RoomId) -> Result<Vec<(BlobHash, u32)>> {
        let mut stmt = self
            .db
            .prepare("SELECT hash, size FROM room_blobs WHERE room_id = ? AND have = 0 AND held = 0")?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u32>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, size) = row?;
            if let Ok(hash) = BlobHash::try_from(hash) {
                out.push((hash, size));
            }
        }
        Ok(out)
    }

    // What a person's devices keep in step: the rooms they want to be in, and each other.

    pub fn profile_rooms(&self) -> Result<Vec<(RoomId, bool, u64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT room_id, joined, ts FROM profile_rooms")?;
        let rows = stmt.query_map([], |r| {
            Ok((key(r.get(0)?)?, r.get(1)?, r.get::<_, i64>(2)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_profile_room(&self, room: &RoomId, joined: bool, ts: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO profile_rooms (room_id, joined, ts) VALUES (?, ?, ?)
             ON CONFLICT (room_id) DO UPDATE SET joined = excluded.joined, ts = excluded.ts",
            params![room.as_bytes(), joined, ts as i64],
        )?;
        Ok(())
    }

    pub fn clear_profile_rooms(&self) -> Result<()> {
        self.db.execute("DELETE FROM profile_rooms", [])?;
        Ok(())
    }

    pub fn siblings(&self) -> Result<Vec<PublicKey>> {
        let mut stmt = self.db.prepare("SELECT device FROM siblings")?;
        let rows = stmt.query_map([], |r| key(r.get(0)?))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_sibling(&self, device: &PublicKey) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO siblings (device) VALUES (?)",
            [device.as_bytes()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_seals_the_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let (device, room_key) = ([7u8; 32], [9u8; 32]);
        let room = iroh::SecretKey::from_bytes(&room_key).public();
        let row = RoomRow {
            id: room,
            secret: Some(room_key),
            name: "r".into(),
            status: "joined".into(),
            owner: None,
            my_admit: None,
        };
        {
            let mut store = Store::open(&path).unwrap();
            store.secret_set("secret", &device).unwrap();
            store.put_room(&row, 1).unwrap();
            assert_eq!(store.kv_get("secret").unwrap().unwrap(), device);
            store.set_password(Some("first")).unwrap();
            // Stored in another form now, and read back as before.
            assert_ne!(store.kv_get("secret").unwrap().unwrap().len(), 32);
            assert_eq!(store.secret_get("secret").unwrap(), Some(device));
            // Written under the password from here on.
            store.secret_set("roomkey:x", &room_key).unwrap();
            assert_ne!(store.kv_get("roomkey:x").unwrap().unwrap().len(), 32);
        }
        // The bare keys are nowhere in the file.
        let file = std::fs::read(&path).unwrap();
        assert!(!file.windows(32).any(|w| w == device || w == room_key));
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.has_password().unwrap());
            assert!(store.secret_get("secret").is_err());
            assert!(store.rooms().is_err());
            assert!(store.unlock("wrong").is_err());
            assert!(store.set_password(Some("second")).is_err());
            store.unlock("first").unwrap();
            assert_eq!(store.rooms().unwrap()[0].secret, Some(room_key));
            store.set_password(Some("second")).unwrap();
        }
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.unlock("first").is_err());
            store.unlock("second").unwrap();
            assert_eq!(store.secret_get("secret").unwrap(), Some(device));
            store.set_password(None).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert!(!store.has_password().unwrap());
        assert_eq!(store.kv_get("secret").unwrap().unwrap(), device);
        assert_eq!(store.secret_get("roomkey:x").unwrap(), Some(room_key));
        assert_eq!(store.rooms().unwrap()[0].secret, Some(room_key));
    }
}
