//! Who has asked to join a room we own (`join_requests`), and who was told no
//! (`join_declined`): they are answered without the owner being asked again.

use anyhow::Result;
use rusqlite::params;

use super::{key, Store};
use crate::{
    ids::{Asker, DeviceId, PersonId, RoomId},
    wire::JoinAsk,
};

impl Store {
    pub fn join_requests(&self, room: &RoomId) -> Result<Vec<JoinAsk>> {
        let mut stmt = self.db.prepare(
            "SELECT requester, name, ts, person FROM join_requests WHERE room_id = ? ORDER BY ts",
        )?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            let requester = DeviceId::from_key(key(r.get(0)?)?);
            let person: Option<Vec<u8>> = r.get(3)?;
            Ok(JoinAsk {
                requester,
                // Rows from before devices could be linked name nobody: the device was
                // the person.
                person: person
                    .map(key)
                    .transpose()?
                    .map_or(PersonId::of_first_device(requester), PersonId::from_key),
                name: r.get(1)?,
                ts: r.get::<_, i64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_join_request(&self, room: &RoomId, req: &JoinAsk) -> Result<()> {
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

    pub fn delete_join_request(&self, room: &RoomId, requester: &DeviceId) -> Result<()> {
        self.db.execute(
            "DELETE FROM join_requests WHERE room_id = ? AND requester = ?",
            params![room.as_bytes(), requester.as_bytes()],
        )?;
        Ok(())
    }

    pub fn declined(&self, room: &RoomId) -> Result<Vec<Asker>> {
        Ok(self
            .declined_since(room)?
            .into_iter()
            .map(|(who, _)| who)
            .collect())
    }

    pub fn add_declined(&self, room: &RoomId, who: &Asker, now: u64) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO join_declined (room_id, who, ts) VALUES (?, ?, ?)",
            params![room.as_bytes(), who.as_bytes(), now as i64],
        )?;
        Ok(())
    }

    pub fn clear_declined(&self, room: &RoomId) -> Result<()> {
        self.db.execute(
            "DELETE FROM join_declined WHERE room_id = ?",
            [room.as_bytes()],
        )?;
        Ok(())
    }

    /// Everyone turned away from a room, with when.
    pub fn declined_since(&self, room: &RoomId) -> Result<Vec<(Asker, u64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT who, ts FROM join_declined WHERE room_id = ?")?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            Ok((Asker::from_key(key(r.get(0)?)?), r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets those turned away at or before `upto`.
    pub fn clear_declined_upto(&self, room: &RoomId, upto: u64) -> Result<()> {
        self.db.execute(
            "DELETE FROM join_declined WHERE room_id = ? AND ts <= ?",
            params![room.as_bytes(), upto.min(i64::MAX as u64) as i64],
        )?;
        Ok(())
    }
}
