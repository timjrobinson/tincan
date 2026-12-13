//! The `events` table: the signed log, exactly as it was received.

use anyhow::Result;
use rusqlite::params;

use super::Store;
use crate::{
    event::SignedEvent,
    ids::{Author, DeviceId, RoomId},
};

impl Store {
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
        author: &Author,
        seq: u64,
    ) -> Result<Option<SignedEvent>> {
        Ok(self
            .events_from(room, author, seq, 1)?
            .into_iter()
            .find(|ev| ev.seq == seq))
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

    /// Hands `f` the whole log one event at a time, the room's own events first, then
    /// each member's in order: the order a room's state is rebuilt in.
    pub fn each_event(&self, room: &RoomId, mut f: impl FnMut(SignedEvent)) -> Result<()> {
        let mut stmt = self.db.prepare(
            "SELECT bytes FROM events WHERE room_id = ?1 ORDER BY author != ?1, author, seq",
        )?;
        let mut rows = stmt.query([room.as_bytes()])?;
        while let Some(row) = rows.next()? {
            f(postcard::from_bytes(&row.get::<_, Vec<u8>>(0)?)?);
        }
        Ok(())
    }

    pub fn events_from(
        &self,
        room: &RoomId,
        author: &Author,
        from: u64,
        limit: usize,
    ) -> Result<Vec<SignedEvent>> {
        let mut stmt = self.db.prepare(
            "SELECT bytes FROM events WHERE room_id = ? AND author = ? AND seq >= ?
             ORDER BY seq LIMIT ?",
        )?;
        let rows = stmt.query_map(
            params![
                room.as_bytes(),
                author.as_bytes(),
                from as i64,
                limit as i64
            ],
            |r| r.get::<_, Vec<u8>>(0),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(postcard::from_bytes(&row?)?);
        }
        Ok(out)
    }

    /// Hands `f` the room-key events numbered `from..upto`, however many there are.
    pub fn each_room_event(
        &self,
        room: &RoomId,
        from: u64,
        upto: u64,
        mut f: impl FnMut(SignedEvent),
    ) -> Result<()> {
        const PAGE: usize = 512;
        let mut next = from;
        while next < upto {
            let page = self.events_from(room, &room.as_author(), next, PAGE)?;
            let Some(last) = page.last() else { break };
            next = last.seq.saturating_add(1);
            for ev in page.into_iter().filter(|ev| ev.seq < upto) {
                f(ev);
            }
        }
        Ok(())
    }

    /// Drops everything a device wrote at or after `from`: the events and what they showed.
    pub fn trim_author(&self, room: &RoomId, device: &DeviceId, from: u64) -> Result<()> {
        let author = device.as_author();
        self.atomic(|| {
            for table in ["events", "messages"] {
                self.db.execute(
                    &format!("DELETE FROM {table} WHERE room_id = ? AND author = ? AND seq >= ?"),
                    params![room.as_bytes(), author.as_bytes(), from as i64],
                )?;
            }
            Ok(())
        })
    }
}
