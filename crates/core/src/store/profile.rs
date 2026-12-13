//! What a person's devices keep in step: the rooms they want to be in (`profile_rooms`,
//! last writer wins) and each other (`siblings`).

use anyhow::Result;
use rusqlite::params;

use super::{key, Store};
use crate::ids::{DeviceId, RoomId};

impl Store {
    /// Room, whether the person wants to be in it, and when that was decided.
    pub fn profile_rooms(&self) -> Result<Vec<(RoomId, bool, u64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT room_id, joined, ts FROM profile_rooms")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                RoomId::from_key(key(r.get(0)?)?),
                r.get(1)?,
                r.get::<_, i64>(2)? as u64,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_profile_room(&self, room: &RoomId, joined: bool, ts: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO profile_rooms (room_id, joined, ts) VALUES (?, ?, ?)
             ON CONFLICT (room_id) DO UPDATE SET joined = excluded.joined, ts = excluded.ts",
            params![room.as_bytes(), joined, ts.min(i64::MAX as u64) as i64],
        )?;
        Ok(())
    }

    pub fn clear_profile_rooms(&self) -> Result<()> {
        self.db.execute("DELETE FROM profile_rooms", [])?;
        Ok(())
    }

    pub fn siblings(&self) -> Result<Vec<DeviceId>> {
        let mut stmt = self.db.prepare("SELECT device FROM siblings")?;
        let rows = stmt.query_map([], |r| key(r.get(0)?).map(DeviceId::from_key))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_sibling(&self, device: &DeviceId) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO siblings (device) VALUES (?)",
            [device.as_bytes()],
        )?;
        Ok(())
    }
}
