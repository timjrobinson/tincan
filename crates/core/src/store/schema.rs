//! The tables, and bringing an older database up to date. `PRAGMA user_version` says how
//! far a database has come; each step below runs once, in order, in a transaction.

use anyhow::{bail, Result};
use rusqlite::Connection;

/// Add a step by appending to this list. Never change one that has shipped.
const STEPS: &[fn(&Connection) -> Result<()>] = &[first_releases, servable_and_indexes];

pub fn migrate(db: &Connection) -> Result<()> {
    let at: usize = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as usize;
    if at > STEPS.len() {
        bail!("this data was written by a newer version of Tincan. Update Tincan to open it");
    }
    for (i, step) in STEPS.iter().enumerate().skip(at) {
        let tx = db.unchecked_transaction()?;
        step(db)?;
        db.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

fn add_column(db: &Connection, table: &str, column: &str, kind: &str) -> Result<()> {
    let exists: bool = db.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?",
        [table, column],
        |r| r.get(0),
    )?;
    if !exists {
        db.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
            [],
        )?;
    }
    Ok(())
}

/// Everything up to 0.4, which kept no version: tables are made if missing and columns
/// added if missing, whichever release the database is from.
fn first_releases(db: &Connection) -> Result<()> {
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
        add_column(db, table, column, kind)?;
    }
    Ok(())
}

/// 0.5. `servable`: the image's bytes came to us through this room (we posted it here or
/// fetched it from one of its members), so its members may have them from us. An image
/// that is merely on disk because another room has it is shown but not served. `mine`:
/// we posted it, so it is the last to go when the image store is trimmed. Images already
/// here are taken to have come the proper way. And the indexes that deleting someone's
/// messages and looking an image up by hash were scanning for.
fn servable_and_indexes(db: &Connection) -> Result<()> {
    add_column(db, "room_blobs", "servable", "INTEGER NOT NULL DEFAULT 0")?;
    add_column(db, "room_blobs", "mine", "INTEGER NOT NULL DEFAULT 0")?;
    db.execute_batch(
        "UPDATE room_blobs SET servable = have;
         CREATE INDEX IF NOT EXISTS room_blobs_by_hash ON room_blobs (hash);
         CREATE INDEX IF NOT EXISTS messages_by_author ON messages (room_id, author, seq);",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_from_0_1_is_brought_up_to_date() {
        let db = Connection::open_in_memory().unwrap();
        // The first release's tables, without the columns added since.
        db.execute_batch(
            "CREATE TABLE messages (
                 room_id BLOB NOT NULL, id TEXT NOT NULL, channel INTEGER NOT NULL,
                 ts INTEGER NOT NULL, author BLOB NOT NULL, seq INTEGER NOT NULL,
                 subject TEXT NOT NULL, kind TEXT NOT NULL, text TEXT NOT NULL,
                 PRIMARY KEY (room_id, id)) WITHOUT ROWID;
             CREATE TABLE join_requests (
                 room_id BLOB NOT NULL, requester BLOB NOT NULL, name TEXT NOT NULL,
                 ts INTEGER NOT NULL, PRIMARY KEY (room_id, requester)) WITHOUT ROWID;
             CREATE TABLE room_blobs (
                 room_id BLOB NOT NULL, hash BLOB NOT NULL, size INTEGER NOT NULL,
                 have INTEGER NOT NULL, PRIMARY KEY (room_id, hash)) WITHOUT ROWID;
             INSERT INTO room_blobs VALUES (x'01', x'02', 3, 1), (x'01', x'03', 3, 0);",
        )
        .unwrap();
        migrate(&db).unwrap();
        let servable: Vec<bool> = db
            .prepare("SELECT servable FROM room_blobs ORDER BY hash")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(servable, [true, false]);
        // Doing it again changes nothing, and a database from the future is refused.
        migrate(&db).unwrap();
        db.pragma_update(None, "user_version", 99).unwrap();
        assert!(migrate(&db).is_err());
    }
}
