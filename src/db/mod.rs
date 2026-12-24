//! The SQLite database. One thread owns the connection, so changes happen strictly one after another.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::ops::Deref;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::error::Result;
use crate::event::{Bus, Durable, Event};
use crate::id;
use crate::paths::{Identity, OPENCODE, Paths};

/// Raise this when `schema.sql` changes, and add the step from the old version to `prepare`.
const VERSION: i64 = 1;

/// The steps by which opencode has changed its database, up to the version we know. The tables in `schema.sql` are those
/// that they lead to.
const STEPS: &str = include_str!("opencode.txt");

#[derive(Clone)]
pub struct Database {
    connection: tokio_rusqlite::Connection,
    bus: Bus,
}

impl Database {
    pub async fn open(paths: &Paths, identity: Identity, bus: Bus) -> anyhow::Result<Self> {
        let path = &paths.database;
        if identity == Identity::Opencode {
            check_opencode(path)?;
        }
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // Conversations are private: only the user may read the file.
        OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
        let connection = tokio_rusqlite::Connection::open(path).await.with_context(|| format!("{}", path.display()))?;
        let media = paths.data.join("blobs");
        let prepare = move |connection: &mut Connection| prepare(connection, identity, media);
        connection.call(move |connection| prepare(connection).map_err(crate::error::Error::Internal)).await?;
        Ok(Self { connection, bus })
    }

    /// Waits for running changes and leaves a single tidy file behind.
    pub async fn close(self) {
        if let Err(error) = self.connection.close().await {
            tracing::warn!(%error, "the database was not closed properly");
        }
    }

    pub async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        Ok(self.connection.call(move |connection| read(connection)).await?)
    }

    /// Runs `change` in one transaction. Its events go out only once everything is stored, in the order of the changes.
    pub async fn write<T: Send + 'static>(
        &self,
        change: impl FnOnce(&mut Write) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let bus = self.bus.clone();
        let run = move |connection: &mut Connection| {
            let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut write = Write { transaction, events: vec![] };
            let result = change(&mut write)?;
            write.transaction.commit()?;
            write.events.into_iter().for_each(|event| bus.publish(event));
            Ok(result)
        };
        Ok(self.connection.call(run).await?)
    }
}

/// An open transaction and the events that tell about it.
pub struct Write<'c> {
    transaction: Transaction<'c>,
    events: Vec<Event>,
}

impl Deref for Write<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.transaction
    }
}

impl Write<'_> {
    /// Takes the next number in the history of `aggregate`, a session or a project.
    pub fn number(&self, aggregate: &str) -> Result<i64> {
        Ok(self.transaction.query_row(
            "INSERT INTO event_sequence (aggregate_id, seq) VALUES (?1, 0)
             ON CONFLICT (aggregate_id) DO UPDATE SET seq = seq + 1 RETURNING seq",
            [aggregate],
            |row| row.get(0),
        )?)
    }

    /// Gives `event` the next number in the history of `aggregate` and returns the number.
    pub fn record(&mut self, aggregate: &str, version: u32, event: Event) -> Result<i64> {
        let seq = self.number(aggregate)?;
        self.announce(Event { durable: Some(Durable { aggregate: aggregate.to_owned(), seq, version }), ..event });
        Ok(seq)
    }

    /// The number of the last event of `aggregate`.
    pub fn last_number(&self, aggregate: &str) -> Result<i64> {
        let query = "SELECT seq FROM event_sequence WHERE aggregate_id = ?1";
        Ok(self.transaction.query_row(query, [aggregate], |row| row.get(0))?)
    }

    /// An event without a place in a history.
    pub fn announce(&mut self, event: Event) {
        self.events.push(event);
    }
}

/// Fails unless `path` is a database of opencode that looks exactly as we expect. Changes nothing.
pub fn check_opencode(path: &Path) -> anyhow::Result<()> {
    ensure!(path.exists(), "opencode has no database at {}. Start opencode {OPENCODE} once first", path.display());
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    ensure!(is_opencode(&connection)?, "{} is not a database of opencode", path.display());
    let mut statement = connection.prepare("SELECT id FROM migration")?;
    let done: HashSet<String> = statement.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
    let known: HashSet<_> = STEPS.lines().collect();
    if let Some(step) = done.iter().find(|step| !known.contains(step.as_str())) {
        bail!(
            "a newer opencode has changed the database ({step}); this program knows only {OPENCODE}. Nothing was touched"
        );
    }
    ensure!(
        done.len() == known.len(),
        "the database is from an older opencode. Start opencode {OPENCODE} once, so that it brings the database up to date"
    );
    Ok(())
}

fn is_opencode(connection: &Connection) -> rusqlite::Result<bool> {
    connection.table_exists(None, "migration")
}

fn prepare(connection: &mut Connection, identity: Identity, media: PathBuf) -> anyhow::Result<()> {
    if identity == Identity::Own && is_opencode(connection)? {
        bail!("this is the database of opencode. Use --as-opencode to work with it");
    }
    connection.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -64000; PRAGMA foreign_keys = ON;",
    )?;
    connection.execute_batch(crate::session::live::TABLE)?;
    // SQLite itself ignores case only in English letters.
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection.create_scalar_function("lower_all", 1, flags, |context| {
        Ok(context.get::<Option<String>>(0)?.map(|text| text.to_lowercase()))
    })?;
    // Files that opencode stores outside of the database. Their names are checked by the caller.
    connection.create_scalar_function("media_file", 1, FunctionFlags::SQLITE_UTF8, move |context| {
        Ok(std::fs::read(media.join(context.get::<String>(0)?)).ok())
    })?;
    // opencode looks after the tables itself.
    if identity == Identity::Opencode {
        return Ok(());
    }
    match connection.pragma_query_value(None, "user_version", |row| row.get(0))? {
        0 => {
            let transaction = connection.transaction()?;
            transaction.execute_batch(include_str!("schema.sql"))?;
            // opencode notes here which way of finding project icons it last used.
            transaction
                .execute("INSERT INTO kv VALUES ('project.icon.discovery_version', '2', ?1, ?1)", [id::now()])?;
            transaction.pragma_update(None, "user_version", VERSION)?;
            transaction.commit()?;
        }
        VERSION => {}
        other => bail!("the database has version {other}, but this program knows only version {VERSION}"),
    }
    Ok(())
}
