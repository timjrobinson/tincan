//! The `room_blobs` table: which room's log refers to which image, and what this device
//! has of it. The bytes themselves are files in `images/` (`node/blobs.rs`).
//!
//! Per (room, image): `have` (the file is here), `held` (not here and not to be fetched
//! unasked), `servable` (the bytes came to us through this room, so its members may have
//! them from us), `mine` (we posted it), `added` (when it arrived, for trimming).

use anyhow::Result;
use rusqlite::{params, OptionalExtension};

use super::{key, Store};
use crate::ids::{BlobHash, RoomId};

/// What a room's log says of an image, and what we have of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlobRef {
    pub size: u32,
    pub have: bool,
    pub held: bool,
    pub servable: bool,
}

/// An image a room's log has just been seen to refer to.
pub struct NewBlob {
    pub hash: BlobHash,
    pub size: u32,
    /// The file is on disk already.
    pub have: bool,
    /// Not to be fetched unasked. Only counts the first time: asking for an image is
    /// not undone by it being posted again.
    pub held: bool,
    /// By this device, here.
    pub posted: bool,
    pub now: u64,
}

fn hashes(
    rows: impl Iterator<Item = rusqlite::Result<(Vec<u8>, u32)>>,
) -> Result<Vec<(BlobHash, u32)>> {
    let mut out = Vec::new();
    for row in rows {
        let (hash, size) = row?;
        if let Ok(hash) = BlobHash::try_from(hash) {
            out.push((hash, size));
        }
    }
    Ok(out)
}

impl Store {
    /// Records that a room shows an image, and returns how things now stand for it.
    pub fn put_blob_ref(&self, room: &RoomId, new: NewBlob) -> Result<BlobRef> {
        let NewBlob {
            hash,
            size,
            have,
            held,
            posted,
            now,
        } = new;
        self.db.execute(
            "INSERT INTO room_blobs (room_id, hash, size, have, held, added, servable, mine)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (room_id, hash) DO UPDATE SET
                 added = CASE WHEN have < excluded.have THEN excluded.added ELSE added END,
                 held = CASE WHEN excluded.have THEN 0 ELSE held END,
                 have = MAX(have, excluded.have),
                 servable = MAX(servable, excluded.servable),
                 mine = MAX(mine, excluded.mine)",
            params![
                room.as_bytes(),
                hash,
                size,
                have,
                held && !have,
                now as i64,
                posted,
                posted
            ],
        )?;
        Ok(self.blob_ref(room, &hash)?.unwrap_or(BlobRef {
            size,
            have,
            held,
            servable: posted,
        }))
    }

    /// Notes that an image's file is here now, for every room that refers to it; and that
    /// it came through `via`, whose members may therefore have it from us. Returns the
    /// rooms that show it.
    ///
    /// Without `via` the file was here already, from another room: no room's members get
    /// it from us on the strength of that. Whoever only knows its hash must not be able
    /// to have the picture by posting the hash somewhere we both are.
    pub fn set_blob_have(
        &self,
        hash: &BlobHash,
        via: Option<&RoomId>,
        now: u64,
    ) -> Result<Vec<RoomId>> {
        self.atomic(|| {
            if let Some(via) = via {
                self.db.execute(
                    "UPDATE room_blobs SET servable = 1 WHERE room_id = ? AND hash = ?",
                    params![via.as_bytes(), hash],
                )?;
            }
            let mut stmt = self.db.prepare(
                "UPDATE room_blobs SET have = 1, held = 0, added = ? WHERE hash = ? RETURNING room_id",
            )?;
            let rooms = stmt.query_map(params![now as i64, hash], |r| key(r.get(0)?).map(RoomId::from_key))?;
            Ok(rooms.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The person asked for an image that was being held back. False if the room does not
    /// refer to it.
    pub fn want_blob(&self, room: &RoomId, hash: &BlobHash) -> Result<bool> {
        let n = self.db.execute(
            "UPDATE room_blobs SET held = 0 WHERE room_id = ? AND hash = ?",
            params![room.as_bytes(), hash],
        )?;
        Ok(n > 0)
    }

    /// An image turned out not to be one we can use: it is not fetched again unasked.
    pub fn hold_blob(&self, room: &RoomId, hash: &BlobHash) -> Result<()> {
        self.db.execute(
            "UPDATE room_blobs SET held = 1 WHERE room_id = ? AND hash = ? AND have = 0",
            params![room.as_bytes(), hash],
        )?;
        Ok(())
    }

    /// An image's file is gone, whatever this table said: deleted to make room (`held`,
    /// to be asked for) or simply missing (not `held`: fetched again where a member has it).
    pub fn drop_blob(&self, hash: &BlobHash, held: bool) -> Result<()> {
        self.db.execute(
            "UPDATE room_blobs SET have = 0, held = ?, servable = 0 WHERE hash = ?",
            params![held, hash],
        )?;
        Ok(())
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

    /// The images to delete first when there are too many: the ones others posted before
    /// our own (nobody else may have those), and of each the longest here, with their sizes.
    pub fn oldest_blobs(&self, limit: usize) -> Result<Vec<(BlobHash, u32)>> {
        let mut stmt = self.db.prepare(
            "SELECT hash, MAX(size), MAX(added) AS at, MAX(mine) AS ours FROM room_blobs
             WHERE have = 1 GROUP BY hash ORDER BY ours, at LIMIT ?",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u32>(1)?))
        })?;
        hashes(rows)
    }

    /// Every image the table says is here, once each.
    pub fn present_blobs(&self) -> Result<Vec<BlobHash>> {
        let mut stmt = self
            .db
            .prepare("SELECT DISTINCT hash, 0 FROM room_blobs WHERE have = 1")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u32>(1)?)))?;
        Ok(hashes(rows)?.into_iter().map(|(hash, _)| hash).collect())
    }

    pub fn blob_ref(&self, room: &RoomId, hash: &BlobHash) -> Result<Option<BlobRef>> {
        Ok(self
            .db
            .query_row(
                "SELECT size, have, held, servable FROM room_blobs WHERE room_id = ? AND hash = ?",
                params![room.as_bytes(), hash],
                |r| {
                    Ok(BlobRef {
                        size: r.get(0)?,
                        have: r.get(1)?,
                        held: r.get(2)?,
                        servable: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// The images a room refers to that are neither here nor being held back.
    pub fn missing_blobs(&self, room: &RoomId) -> Result<Vec<(BlobHash, u32)>> {
        let mut stmt = self.db.prepare(
            "SELECT hash, size FROM room_blobs WHERE room_id = ? AND have = 0 AND held = 0",
        )?;
        let rows = stmt.query_map([room.as_bytes()], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, u32>(1)?))
        })?;
        hashes(rows)
    }

    pub(super) fn room_hashes(&self, room: &RoomId) -> Result<Vec<Vec<u8>>> {
        let mut stmt = self
            .db
            .prepare("SELECT hash FROM room_blobs WHERE room_id = ?")?;
        let rows = stmt.query_map([room.as_bytes()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Which of these images no room refers to any more.
    pub(super) fn orphans(&self, hashes: Vec<Vec<u8>>) -> Result<Vec<BlobHash>> {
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
        let hashes: Vec<Vec<u8>> = {
            let mut stmt = self.db.prepare(
                "DELETE FROM room_blobs WHERE room_id = ?1 AND hash NOT IN
                     (SELECT img_hash FROM messages WHERE room_id = ?1 AND img_hash IS NOT NULL)
                 RETURNING hash",
            )?;
            let rows = stmt.query_map([room.as_bytes()], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        self.orphans(hashes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image on disk because one room has it is shown in another room that refers to
    /// it, but is not handed to that room's members: they could be asking for something
    /// they were never sent.
    #[test]
    fn an_image_is_served_only_where_it_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.db")).unwrap();
        let (a, b) = (
            RoomId::from_key(iroh::SecretKey::generate().public()),
            RoomId::from_key(iroh::SecretKey::generate().public()),
        );
        let hash = [3u8; 32];
        let blob = |hash, have, posted, now| NewBlob {
            hash,
            size: 10,
            have,
            held: false,
            posted,
            now,
        };
        store.put_blob_ref(&a, blob(hash, false, false, 1)).unwrap();
        assert_eq!(store.set_blob_have(&hash, Some(&a), 2).unwrap(), [a]);
        // Found on disk from elsewhere, with no room it came through: shown, not served.
        let other = [7u8; 32];
        store
            .put_blob_ref(
                &a,
                NewBlob {
                    hash: other,
                    size: 3,
                    have: false,
                    held: false,
                    posted: false,
                    now: 1,
                },
            )
            .unwrap();
        store.set_blob_have(&other, None, 2).unwrap();
        let kept = store.blob_ref(&a, &other).unwrap().unwrap();
        assert!(kept.have && !kept.servable);
        // Room B's log now names the same image. The file exists, so it shows...
        let seen = store.put_blob_ref(&b, blob(hash, true, false, 3)).unwrap();
        assert!(seen.have && !seen.servable);
        assert!(store.blob_ref(&a, &hash).unwrap().unwrap().servable);
        // ...and once the file is found missing, both rooms want it again.
        store.drop_blob(&hash, false).unwrap();
        assert_eq!(store.missing_blobs(&a).unwrap(), [(hash, 10)]);
        assert_eq!(store.missing_blobs(&b).unwrap(), [(hash, 10)]);
        // Our own pictures go last when room is made.
        let (theirs, ours) = ([4u8; 32], [5u8; 32]);
        store.put_blob_ref(&a, blob(ours, true, true, 1)).unwrap();
        store
            .put_blob_ref(&a, blob(theirs, true, false, 9))
            .unwrap();
        assert_eq!(store.oldest_blobs(2).unwrap(), [(other, 3), (theirs, 10)]);
    }
}
