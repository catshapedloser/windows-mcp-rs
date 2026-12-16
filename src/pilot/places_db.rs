//! A small owner-only database. Replicas exchange only explicitly shared
//! items over a connected Pilot link. No imports from provider histories.
use super::*;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    time::Duration,
};
const ACCESS: &str = "Couldn’t open Pilot’s private saved items.";
const WRITE: &str = "The change couldn’t be verified. Check your saved items.";
const FORMAT: &str = "That saved item needs a different name or value.";
const MERGE: &str = "Saved items from the other Mac couldn’t be verified.";
const CAP: &str = "Pilot holds up to 64 labels. Update an existing one.";
const LOCAL: &str = "That name belongs to a local item. Choose a different name.";
const SHARED: &str = "That name is shared. Say “remember across devices” to update it.";
fn open(dir: &Path) -> Result<Connection> {
    let good = |m: &fs::Metadata| m.uid() == crate::pilot::socket::uid() && m.mode() & 0o077 == 0;
    let info = fs::symlink_metadata(dir).map_err(|_| ACCESS)?;
    if !info.is_dir() || !good(&info) {
        return Err(ACCESS);
    }
    let path = dir
        .canonicalize()
        .map_err(|_| ACCESS)?
        .join("pilot-places.sqlite3");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        _ => return Err(ACCESS),
    }
    let info = path.symlink_metadata().map_err(|_| ACCESS)?;
    if !good(&info) || !info.is_file() || info.nlink() != 1 {
        return Err(ACCESS);
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| ACCESS)?;
    conn.busy_timeout(Duration::from_millis(18))
        .map_err(|_| ACCESS)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF;
        PRAGMA secure_delete=ON;
        PRAGMA temp_store=MEMORY;
        CREATE TABLE IF NOT EXISTS entries(label TEXT PRIMARY KEY,record TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS previous(label TEXT PRIMARY KEY,record TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS device(singleton INTEGER PRIMARY KEY CHECK(singleton=1),origin TEXT NOT NULL);").map_err(|_|ACCESS)?;
    Ok(conn)
}
fn valid(item: &Entry) -> bool {
    if label(&item.key).as_deref() != Some(&item.key)
        || item.revision <= 0
        || item.revision > i64::MAX / 2
        || item.origin.len() != 22
        || !item
            .origin
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return false;
    }
    match item.kind {
        Kind::Removed => item.value.is_empty(),
        Kind::Place => approved_address(&item.value).is_ok_and(|v| v == item.value),
        Kind::Note => value(&item.value).is_ok_and(|v| v.0 == Kind::Note),
        Kind::Waiting | Kind::Resolved => {
            clean(&item.value)
                && item.value.len() <= 180
                && !item.value.contains('@')
                && !item.value.contains("://")
        }
    }
}
fn decode(s: &str) -> Result<Entry> {
    let item: Entry = serde_json::from_str(s).map_err(|_| FORMAT)?;
    if !valid(&item) {
        return Err(FORMAT);
    }
    Ok(item)
}
fn get(tx: &Transaction<'_>, key: &str) -> Result<Option<Entry>> {
    tx.query_row("SELECT record FROM entries WHERE label=?1", [key], |row| {
        row.get::<_, String>(0)
    })
    .optional()
    .map_err(|_| ACCESS)?
    .map(|v| decode(&v))
    .transpose()
}
fn all(tx: &Transaction<'_>) -> Result<Vec<Entry>> {
    let mut statement = tx
        .prepare("SELECT record FROM entries ORDER BY label LIMIT 65")
        .map_err(|_| ACCESS)?;
    let mut rows = statement.query([]).map_err(|_| ACCESS)?;
    let mut items = Vec::new();
    while let Some(row) = rows.next().map_err(|_| ACCESS)? {
        if items.len() >= MAX_ITEMS {
            return Err(CAP);
        }
        items.push(decode(&row.get::<_, String>(0).map_err(|_| ACCESS)?)?);
    }
    Ok(items)
}
fn write(tx: &Transaction<'_>, item: &Entry) -> Result<()> {
    if !valid(item) {
        return Err(FORMAT);
    }
    let before = get(tx, &item.key)?;
    if before.is_none() {
        let count: i32 = tx
            .query_row("SELECT count(*) FROM entries", [], |row| row.get(0))
            .map_err(|_| ACCESS)?;
        if count >= MAX_ITEMS as i32 {
            return Err(CAP);
        }
    }
    if item.kind == Kind::Removed
        || before
            .as_ref()
            .is_some_and(|prior| prior.shared != item.shared)
    {
        tx.execute("DELETE FROM previous WHERE label=?1", [&item.key])
            .map_err(|_| WRITE)?;
    } else if before.is_some() {
        tx.execute(
            "INSERT OR REPLACE INTO previous SELECT * FROM entries WHERE label=?1",
            [&item.key],
        )
        .map_err(|_| WRITE)?;
    }
    let row = serde_json::to_string(item).map_err(|_| FORMAT)?;
    tx.execute(
        "INSERT OR REPLACE INTO entries(label,record) VALUES(?1,?2)",
        params![item.key, row],
    )
    .map_err(|_| WRITE)?;
    if get(tx, &item.key)?.as_ref() != Some(item) {
        return Err(WRITE);
    }
    Ok(())
}
fn edit(tx: &Transaction<'_>, mut item: Entry) -> Result<Entry> {
    let device: Option<String> = tx
        .query_row("SELECT origin FROM device WHERE singleton=1", [], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|_| ACCESS)?;
    item.origin = if let Some(device) = device {
        device
    } else {
        let id = crate::util::rand_token(16);
        tx.execute("INSERT INTO device VALUES(1,?1)", [&id])
            .map_err(|_| WRITE)?;
        id
    };
    let previous = get(tx, &item.key)?;
    if let Some(old) = &previous {
        if old.shared != item.shared {
            if old.shared {
                return Err(SHARED);
            }
            if old.kind != Kind::Removed && (old.kind != item.kind || old.value != item.value) {
                return Err(LOCAL);
            }
        }
    }
    item.revision = previous.map_or(1, |v| v.revision + 1);
    write(tx, &item)?;
    Ok(item)
}

fn summary(items: &[Entry], only_pending: bool) -> Value {
    let saved = items
        .iter()
        .filter(|v| v.kind != Kind::Removed && (!only_pending || v.kind == Kind::Waiting));
    let body = saved
        .map(|item| {
            let after = match item.kind {
                Kind::Waiting => "   Waiting",
                Kind::Resolved => "   Received",
                Kind::Place => "   Link",
                _ => "",
            };
            format!(
                "{}{}{}",
                item.key,
                after,
                if item.shared { "   ·   Shared" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let title = if only_pending {
        "Waiting for"
    } else {
        "Saved in Pilot"
    };
    if body.is_empty() {
        return present(
            title,
            if only_pending {
                "Nothing pending."
            } else {
                "No saved places or notes yet."
            },
        );
    }
    present(title, &body)
}

pub(super) fn apply(root: &Path, command: Command) -> Result<Value> {
    let mut db = open(root)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| ACCESS)?;
    let changed = match command {
        Command::List | Command::Pending => {
            return Ok(summary(&all(&tx)?, command == Command::Pending))
        }
        Command::Sync => return Ok(json!({"phase":"sync_places"})),
        Command::Open(ref key) | Command::Recall(ref key) => {
            let entry = get(&tx, key)?
                .filter(|e| e.kind != Kind::Removed)
                .ok_or(MISSING)?;
            if matches!(command, Command::Open(_)) && entry.kind == Kind::Place {
                return Ok(json!({"phase":"open_place","title":key,"url":entry.value}));
            }
            return Ok(present(
                match entry.kind {
                    Kind::Waiting => "Waiting for",
                    Kind::Resolved => "Received",
                    _ => key,
                },
                &entry.value,
            ));
        }
        Command::Save {
            key,
            value,
            kind,
            shared,
        } => {
            if let Some(old) = get(&tx, &key)? {
                if old.kind != Kind::Removed
                    && (old.kind == Kind::Waiting || kind == Kind::Waiting)
                    && old.kind != kind
                    && old.kind != Kind::Resolved
                {
                    return Err("That name already has a different use in Pilot.");
                }
            }
            edit(
                &tx,
                Entry {
                    key,
                    value,
                    kind,
                    shared,
                    revision: 0,
                    origin: String::new(),
                },
            )?
        }
        Command::Undo(ref key) => {
            let raw = tx
                .query_row("SELECT record FROM previous WHERE label=?1", [key], |row| {
                    row.get::<_, String>(0)
                })
                .optional()
                .map_err(|_| ACCESS)?
                .ok_or("There is no earlier version of that item.")?;
            let prior = decode(&raw)?;
            let current = get(&tx, key)?.ok_or(MISSING)?;
            if current.kind == Kind::Removed
                || current.shared != prior.shared
                || prior.kind == Kind::Removed
            {
                return Err("There is no earlier version of that item.");
            }
            edit(&tx, prior)?
        }
        Command::Resolve(ref key) | Command::Forget(ref key) => {
            let mut old = get(&tx, key)?
                .filter(|e| e.kind != Kind::Removed)
                .ok_or("No saved item by that name.")?;
            if matches!(command, Command::Resolve(_)) {
                if old.kind != Kind::Waiting {
                    return Err("That item isn’t waiting for a reply.");
                }
                old.kind = Kind::Resolved;
            } else {
                old.kind = Kind::Removed;
                old.value.clear();
            }
            edit(&tx, old)?
        }
        _ => return Err(FORMAT),
    };
    tx.commit().map_err(|_| WRITE)?;
    let mut result = match changed.kind {
        Kind::Waiting => present(
            "Added to waiting list",
            &format!(
                "{}\nI’m tracking this here. Mail monitoring is off.",
                changed.value
            ),
        ),
        Kind::Resolved => present("Marked received", &changed.value),
        Kind::Removed => present("Forgotten", &changed.key),
        _ => present(
            if changed.shared {
                "Saved for linked Macs"
            } else {
                "Saved on this Mac"
            },
            &format!("{}\n{}", changed.key, changed.value),
        ),
    };
    if changed.shared {
        result["sync"] = json!(true)
    }
    Ok(result)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u8,
    items: Vec<Entry>,
}

pub(crate) fn exchange(root: &Path, input: Option<&str>) -> Result<(String, usize, usize)> {
    // Only records bearing the user's explicit cross-device flag leave here.
    let mut db = open(root)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| ACCESS)?;
    let mut changes = 0;
    let mut conflicts = 0;
    if let Some(raw) = input {
        if raw.len() > 96 * 1024 {
            return Err(MERGE);
        }
        let envelope: Envelope = serde_json::from_str(raw).map_err(|_| MERGE)?;
        if envelope.version != 1 || envelope.items.len() > MAX_ITEMS {
            return Err(MERGE);
        }
        let mut unique = std::collections::HashSet::new();
        for incoming in envelope.items {
            if !incoming.shared || !valid(&incoming) || !unique.insert(incoming.key.clone()) {
                return Err(MERGE);
            }
            if let Some(local) = get(&tx, &incoming.key)? {
                if !local.shared {
                    conflicts += 1;
                    continue;
                }
                if local == incoming || local.revision > incoming.revision {
                    continue;
                }
                if local.revision == incoming.revision {
                    if local.kind == incoming.kind && local.value == incoming.value {
                        continue;
                    }
                    conflicts += 1;
                    continue;
                }
            }
            write(&tx, &incoming)?;
            changes += 1;
        }
    }
    let items = all(&tx)?.into_iter().filter(|e| e.shared).collect();
    let body = serde_json::to_string(&Envelope { version: 1, items }).map_err(|_| MERGE)?;
    if body.len() > 96 * 1024 {
        return Err(MERGE);
    }
    tx.commit().map_err(|_| WRITE)?;
    Ok((body, changes, conflicts))
}
