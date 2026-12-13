//! The `rooms` table: one row per chatroom this device knows, with what cannot be had
//! from the log (its key, our status, our admission).

use anyhow::{anyhow, Result};
use rusqlite::params;

use super::{key, keys, SecretBytes, Store};
use crate::{
    event::SignedEvent,
    ids::{BlobHash, DeviceId, RoomId},
    state::Status,
};

#[derive(Debug, Clone)]
pub struct RoomRow {
    pub id: RoomId,
    /// The room's secret key. Only the device the room was made on has it here.
    pub secret: Option<SecretBytes>,
    pub name: String,
    pub status: Status,
    /// The device the room was made on.
    pub owner: Option<DeviceId>,
    pub my_admit: Option<SignedEvent>,
}

impl Store {
    pub fn rooms(&self) -> Result<Vec<RoomRow>> {
        let mut stmt = self.db.prepare(
            "SELECT room_id, secret, name, status, owner, my_admit FROM rooms ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                RoomId::from_key(key(r.get(0)?)?),
                r.get::<_, Option<Vec<u8>>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<Vec<u8>>>(4)?
                    .map(key)
                    .transpose()?
                    .map(DeviceId::from_key),
                r.get::<_, Option<Vec<u8>>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, secret, name, status, owner, admit) = row?;
            out.push(RoomRow {
                id,
                // Never dropped quietly: saving the room again would lose its key for good.
                secret: secret.map(|s| self.unseal(&s)).transpose()?,
                name,
                status: Status::parse(&status).ok_or_else(|| {
                    anyhow!("room {} has an unknown status: {status}", id.fmt_short())
                })?,
                owner,
                my_admit: admit.and_then(|b| postcard::from_bytes(&b).ok()),
            });
        }
        Ok(out)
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
                self.seal_opt(row.secret.as_ref())?,
                row.name,
                row.status.as_str(),
                row.owner.as_ref().map(|o| o.as_bytes().as_slice()),
                admit,
                now as i64
            ],
        )?;
        Ok(())
    }

    /// Forgets a room, all of it or none. Returns the images nothing refers to any more.
    pub fn delete_room(&self, room: &RoomId) -> Result<Vec<BlobHash>> {
        self.atomic(|| {
            let hashes = self.room_hashes(room)?;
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
            for prefix in keys::PER_ROOM {
                self.kv_delete(&format!("{prefix}:{room}"))?;
            }
            self.orphans(hashes)
        })
    }
}
