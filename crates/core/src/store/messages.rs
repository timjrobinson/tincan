//! The `messages` table: what the log says, in the form the interface pages through. It
//! is derived from `events` (`state::Effect::Message`), except for `ts`: the time shown is
//! clamped to when the message was received, which only this table remembers.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;

use super::Store;
use crate::{
    ids::{to_hex, ChannelId, RoomId},
    image::thumb_url,
    state::{Message, MessageKind},
    view::{ImageView, MessageView},
};

impl Store {
    /// Records a message. One already there under the same ID is left as it is.
    pub fn insert_message(&self, room: &RoomId, msg: &Message) -> Result<()> {
        let image = msg.image.as_ref();
        self.db.execute(
            "INSERT OR IGNORE INTO messages
                 (room_id, id, channel, ts, author, seq, subject, kind, text,
                  img_hash, img_w, img_h, img_size, img_thumb)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                room.as_bytes(),
                msg.id(),
                msg.channel,
                msg.ts as i64,
                msg.author.as_bytes(),
                msg.seq as i64,
                msg.person.to_string(),
                msg.kind.as_str(),
                msg.text,
                image.map(|i| i.hash.to_vec()),
                image.map(|i| i.width),
                image.map(|i| i.height),
                image.map(|i| i.size),
                image.and_then(|i| thumb_url(&i.thumb))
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
            params![
                room.as_bytes(),
                channel,
                ts.min(i64::MAX as u64) as i64,
                id,
                limit as i64
            ],
            |r| {
                Ok(MessageView {
                    id: r.get(0)?,
                    channel: r.get(1)?,
                    author: r.get(2)?,
                    ts: r.get::<_, i64>(3)? as u64,
                    kind: match r.get::<_, String>(4)?.as_str() {
                        "system" => MessageKind::System,
                        _ => MessageKind::Text,
                    },
                    text: r.get(5)?,
                    image: match r.get::<_, Option<Vec<u8>>>(6)? {
                        Some(hash) => Some(ImageView {
                            hash: to_hex(&hash),
                            width: r.get::<_, Option<u32>>(7)?.unwrap_or(1).clamp(1, 16384),
                            height: r.get::<_, Option<u32>>(8)?.unwrap_or(1).clamp(1, 16384),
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

    /// The time of the newest message in each channel of a room that has any.
    pub fn latest_messages(&self, room: &RoomId) -> Result<HashMap<ChannelId, u64>> {
        let mut stmt = self
            .db
            .prepare("SELECT channel, MAX(ts) FROM messages WHERE room_id = ? GROUP BY channel")?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            Ok((r.get::<_, ChannelId>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
