//! Files that opencode keeps outside of the messages, and what its scripts remember. They go with the last message that
//! names them.

use rusqlite::{ToSql, params};

use crate::db::Write;
use crate::error::Result;

/// Which messages of a session go away.
pub enum Gone<'a> {
    All,
    /// Those from this number on.
    From(i64),
    One(&'a str),
}

pub fn release(write: &mut Write, session: &str, gone: &Gone) -> Result<()> {
    let (which, value): (_, &dyn ToSql) = match gone {
        Gone::All => ("?2 IS NULL", &None::<i64>),
        Gone::From(seq) => ("seq >= ?2", seq),
        Gone::One(message) => ("message_id = ?2", message),
    };
    let names = |write: &Write, query: &str, values: &[&dyn ToSql]| -> Result<Vec<String>> {
        let mut statement = write.prepare_cached(query)?;
        Ok(statement.query_map(values, |row| row.get(0))?.collect::<Result<_, _>>()?)
    };
    let query = format!("DELETE FROM blob_ref_v2 WHERE session_id = ?1 AND {which} RETURNING blob_id");
    for blob in names(write, &query, &[&session, value])? {
        let query = "DELETE FROM blob_v2 WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM blob_ref_v2 WHERE blob_id = ?1)
                     RETURNING hash";
        let files = names(write, query, &[&blob])?;
        files.into_iter().for_each(|hash| write.forget(hash));
    }
    // Older files are in the database itself.
    let query = format!("DELETE FROM blob_ref WHERE session_id = ?1 AND {which} RETURNING hash");
    for hash in names(write, &query, &[&session, value])? {
        let query = "DELETE FROM blob WHERE hash = ?1 AND NOT EXISTS (SELECT 1 FROM blob_ref WHERE hash = ?1)";
        write.execute(query, [hash])?;
    }

    // What scripts remember is one piece: a script that is taken back spoils all of it.
    let from = match gone {
        Gone::All => i64::MIN,
        Gone::From(seq) => *seq,
        Gone::One(_) => return Ok(()),
    };
    let query = "DELETE FROM codemode_repl_session WHERE session_id = ?1 AND visible_seq >= ?2";
    if write.execute(query, params![session, from])? == 0 && !matches!(gone, Gone::All) {
        return Ok(());
    }
    for hash in names(write, "DELETE FROM codemode_repl_blob_ref WHERE session_id = ?1 RETURNING hash", &[&session])? {
        let query = "DELETE FROM codemode_repl_blob
                     WHERE hash = ?1 AND NOT EXISTS (SELECT 1 FROM codemode_repl_blob_ref WHERE hash = ?1)";
        write.execute(query, [hash])?;
    }
    Ok(())
}
