//! Paginated forks seek into the uncompressed JSONL at persisted record boundaries.
//! Cleanup retains Codex's ordinals, including gaps where reasoning was removed.
use crate::mycodex_host::{session_provider, Result};
use rusqlite::{params, Connection, OpenFlags, Transaction, TransactionBehavior};
use std::{fs::File, io::ErrorKind, path::Path, time::Duration};

pub(super) type Offsets = Vec<(usize, usize)>;

// `rust-version` in Cargo.toml is stale; the pinned toolchain has `File::try_lock`.
#[allow(clippy::incompatible_msrv)]
pub(super) fn lock_writer(home: &Path, id: &str) -> Result<Option<File>> {
    let path = home.join("thread-writer-locks").join(format!("{id}.lock"));
    session_provider::ensure_safe(&path)?;
    let file = match File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("session_changed"),
    };
    file.try_lock().map_err(|_| "session_changed")?;
    Ok(Some(file))
}

pub(super) fn open(home: &Path, id: &str, original: &str) -> Result<Option<Connection>> {
    let config =
        crate::codex_config::read_codex_config_text().map_err(|_| "invalid_live_config")?;
    let mut owner = None;
    for path in session_provider::index_paths(home, &config, "thread_history_1.sqlite")? {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| "provider_index_unavailable")?;
        db.busy_timeout(Duration::from_millis(500))
            .map_err(|_| "provider_index_unavailable")?;
        let indexed: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_history_projection_state WHERE thread_id=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(|_| "provider_index_unavailable")?;
        if indexed {
            let header: serde_json::Value =
                serde_json::from_str(original.lines().next().unwrap_or_default())
                    .map_err(|_| "session_changed")?;
            if owner.is_some() || header["type"] != "session_meta" || header["payload"]["id"] != id
            {
                return Err("session_changed");
            }
            owner = Some(db);
        }
    }
    Ok(owner)
}

pub(super) fn rebase<'a>(
    db: &'a mut Connection,
    id: &str,
    offsets: &[(usize, usize)],
) -> Result<Transaction<'a>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "session_changed")?;
    let translate = |byte: usize| {
        offsets
            .binary_search_by_key(&byte, |&(old, _)| old)
            .map(|i| offsets[i].1)
            .map_err(|_| "session_changed")
    };
    let cursor: usize = tx
        .query_row(
            "SELECT next_rollout_byte_offset FROM thread_history_projection_state WHERE thread_id=?1",
            [id],
            |row| row.get(0),
        )
        .map_err(|_| "session_changed")?;
    // A partially projected file must still replay its unread tail.
    let next = translate(cursor)?;
    let turns = {
        let mut stmt = tx
            .prepare(
                "SELECT rollout_ordinal, rollout_byte_offset, rollout_end_byte_offset
                 FROM thread_turns WHERE thread_id=?1",
            )
            .map_err(|_| "provider_index_unavailable")?;
        let rows = stmt
            .query_map([id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<usize>>(1)?,
                    r.get::<_, Option<usize>>(2)?,
                ))
            })
            .map_err(|_| "provider_index_unavailable")?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| "provider_index_unavailable")?
    };
    for (ordinal, start, end) in turns {
        let bounds = (
            start.map(translate).transpose()?,
            end.map(translate).transpose()?,
        );
        if bounds != (start, end) {
            tx.execute(
                "UPDATE thread_turns SET rollout_byte_offset=?1, rollout_end_byte_offset=?2
                WHERE thread_id=?3 AND rollout_ordinal=?4",
                params![bounds.0, bounds.1, id, ordinal],
            )
            .map_err(|_| "provider_index_unavailable")?;
        }
    }
    if next != cursor {
        tx.execute(
            "UPDATE thread_history_projection_state SET next_rollout_byte_offset=?1
             WHERE thread_id=?2",
            params![next, id],
        )
        .map_err(|_| "provider_index_unavailable")?;
    }
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_projection_keeps_the_unread_tail_and_open_turn() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE thread_history_projection_state(thread_id TEXT, next_rollout_byte_offset INTEGER);
             CREATE TABLE thread_turns(thread_id TEXT, rollout_ordinal INTEGER,
                 rollout_byte_offset INTEGER, rollout_end_byte_offset INTEGER);
             INSERT INTO thread_history_projection_state VALUES ('a', 30);
             INSERT INTO thread_turns VALUES ('a', 4, 20, NULL);",
        ).unwrap();
        let offsets = [(0, 0), (10, 10), (20, 40), (30, 50), (40, 60)];
        rebase(&mut db, "a", &offsets).unwrap().commit().unwrap();
        let actual: (usize, usize, Option<usize>) = db
            .query_row(
                "SELECT next_rollout_byte_offset, rollout_byte_offset, rollout_end_byte_offset
             FROM thread_history_projection_state JOIN thread_turns USING(thread_id)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(actual, (50, 40, None));
        // A stale cursor must never be rounded to a nearby record.
        assert!(matches!(
            rebase(&mut db, "a", &offsets),
            Err("session_changed")
        ));
    }
}
