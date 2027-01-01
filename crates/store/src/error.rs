//! Store errors: opening and migrating, domain outcomes (conflict, not found) and failed writes.

use std::{io, path::PathBuf, sync::Arc};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("cannot create the database file {}", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot open the database {}", path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error(
        "the database {} cannot use WAL mode (journal mode {mode}); is it on a network filesystem?",
        path.display()
    )]
    NoWal { path: PathBuf, mode: String },
    #[error(
        "the database schema is at version {found}, newer than this uniwrt knows ({supported}); \
         run a newer uniwrt{}",
        snapshot.as_ref().map_or_else(String::new, |path| format!(
            " (pre-migration snapshots are kept at {})", path.display()
        ))
    )]
    TooNew {
        found: i64,
        supported: usize,
        snapshot: Option<PathBuf>,
    },
    #[error(
        "the database {} failed its integrity check: {detail}; restore the latest controller \
         backup or a pre-migration snapshot{}",
        path.display(),
        snapshot.as_ref().map_or_else(String::new, |dir| format!(
            " from {}", dir.display()
        ))
    )]
    Corrupt {
        path: PathBuf,
        detail: String,
        snapshot: Option<PathBuf>,
    },
    #[error("database migration {name} failed")]
    Migration {
        name: &'static str,
        #[source]
        source: rusqlite::Error,
    },
    #[error("cannot take a pre-migration snapshot at {}", path.display())]
    Snapshot {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("cannot start the database writer")]
    Writer(#[source] io::Error),
    #[error("{what} {key} already exists")]
    Conflict { what: &'static str, key: String },
    #[error("{what} {key} does not exist")]
    NotFound { what: &'static str, key: String },
    #[error("cannot encode {what}")]
    Encode {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("stored {what} of {key} cannot be decoded")]
    Decode {
        what: &'static str,
        key: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("the master key must be 64 hexadecimal digits")]
    MasterKey,
    #[error(
        "the master key cannot open {unreadable} of the vault's {total} secrets; \
         is it the key this database was sealed with?"
    )]
    WrongMasterKey { unreadable: usize, total: usize },
    #[error("secret {name} cannot be opened: it was altered or sealed under another key")]
    Unseal { name: String },
    #[error("the vault must be opened before reading or storing sealed configuration")]
    VaultLocked,
    #[error(
        "a restore is already partly applied; start the controller once to finish it, or discard the staged restore before staging another"
    )]
    ApplyPending,
    #[error("another process is changing the staged restore; try again")]
    StagingBusy,
    #[error("cannot open the staged restore's sealed key: {0}")]
    StagedKey(String),
    #[error("secret {name} is sealed with {alg}, which this uniwrt does not know")]
    UnknownSeal { name: String, alg: String },
    #[error("cannot seal secret {name}")]
    Seal { name: String },
    #[error("the log histogram would have {buckets} buckets; at most {max} are allowed")]
    TooManyBuckets { buckets: u128, max: usize },
    #[error("{username} is the last admin")]
    LastAdmin { username: String },
    #[error("revision {base} is no longer the latest: {head} is")]
    NotLatest { base: String, head: String },
    #[error("the document refers to secret {name}, which neither it nor its parent sets")]
    UnknownSecret { name: String },
    #[error("stored revision {id} cannot be read")]
    Document {
        id: i64,
        #[source]
        source: uniwrt_model::site::migrate::SchemaError,
    },
    #[error("the passphrase does not open this file")]
    Passphrase,
    #[error("not a passphrase-encrypted age file uniwrt reads: {0}")]
    NotAge(String),
    #[error("not a uniwrt controller backup: {0}")]
    NotBackup(String),
    #[error("cannot read or write {what}")]
    Io {
        what: String,
        #[source]
        source: io::Error,
    },
    #[error("the system's random number generator failed")]
    Random,
    /// The write succeeded inside its batch, but the batch did not commit.
    #[error("the write batch did not commit")]
    Commit(#[source] Arc<rusqlite::Error>),
    #[error("not enough room for {what}: {need} bytes needed")]
    NoSpace { what: &'static str, need: u64 },
    #[error("the store is closed")]
    Closed,
    /// The operation panicked, or the thread running it died.
    #[error("the database operation was aborted")]
    Aborted,
    #[error("database error")]
    Sqlite(#[from] rusqlite::Error),
}
