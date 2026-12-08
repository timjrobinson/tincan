//! SQLite persistence: identity, rooms, the signed event log and a message index for paging.

use std::path::Path;

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{params, Connection, OptionalExtension};

use crate::types::{ChannelId, MessageView, RoomId, SignedEvent};

pub struct Store {
    db: Connection,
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
                 ts INTEGER NOT NULL, PRIMARY KEY (room_id, requester)) WITHOUT ROWID;",
        )?;
        Ok(Self { db })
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
                secret: secret.and_then(|s| s.try_into().ok()),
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
                row.secret.as_ref().map(|s| s.as_slice()),
                row.name,
                row.status,
                row.owner.as_ref().map(|o| o.as_bytes().as_slice()),
                admit,
                now as i64
            ],
        )?;
        Ok(())
    }

    pub fn delete_room(&self, room: &RoomId) -> Result<()> {
        for table in ["rooms", "events", "messages", "join_requests"] {
            self.db.execute(
                &format!("DELETE FROM {table} WHERE room_id = ?"),
                [room.as_bytes()],
            )?;
        }
        Ok(())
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
        self.db.execute(
            "INSERT OR IGNORE INTO messages
                 (room_id, id, channel, ts, author, seq, subject, kind, text)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                room.as_bytes(),
                msg.id,
                msg.channel,
                msg.ts as i64,
                author.as_bytes(),
                seq as i64,
                msg.author,
                msg.kind,
                msg.text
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
            "SELECT id, channel, subject, ts, kind, text FROM messages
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
                })
            },
        )?;
        let mut out: Vec<_> = rows.collect::<rusqlite::Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    pub fn join_requests(&self, room: &RoomId) -> Result<Vec<JoinRequestRow>> {
        let mut stmt = self.db.prepare(
            "SELECT requester, name, ts FROM join_requests WHERE room_id = ? ORDER BY ts",
        )?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            Ok(JoinRequestRow {
                requester: key(r.get(0)?)?,
                name: r.get(1)?,
                ts: r.get::<_, i64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_join_request(&self, room: &RoomId, req: &JoinRequestRow) -> Result<()> {
        self.db.execute(
            "INSERT INTO join_requests (room_id, requester, name, ts) VALUES (?, ?, ?, ?)
             ON CONFLICT (room_id, requester) DO UPDATE SET name = excluded.name",
            params![
                room.as_bytes(),
                req.requester.as_bytes(),
                req.name,
                req.ts as i64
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
}
