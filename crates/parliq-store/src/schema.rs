//! Connection setup and the migration runner (02b §SQLite and migrations).

use crate::{StoreError, sha256};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Parliq's SQLite `application_id` ("PQLQ").
pub const APPLICATION_ID: i32 = 0x5051_4c51;
/// The newest schema this build knows.
pub const SCHEMA_VERSION: i64 = 2;

/// Ordered embedded migrations; entry `i` moves `user_version` from `i` to `i + 1`.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_v1.sql"),
    include_str!("../migrations/0002_retention.sql"),
];

/// Bounded wait for a lock held by the other connection kind (writer vs reader).
const BUSY_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Bootstrap rule revision 1: the compiled empty vocabulary. M3's rule compiler
/// replaces this with its own canonical serialization and version string.
pub const BOOTSTRAP_DICTIONARY_JSON: &str = r#"{"v":1,"terms":[],"rules":[]}"#;
pub const BOOTSTRAP_COMPILER_VERSION: &str = "parliq-store-bootstrap/1";

fn common(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "secure_delete", true)?;
    Ok(())
}

/// The single read-write connection, owned by the writer thread.
pub(crate) fn open_writer(path: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    common(&conn)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Inconsistent(format!(
            "journal_mode is {mode}, not wal"
        )));
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // Idle checkpoint policy: the writer checkpoints when its queue goes quiet,
    // never as a side effect of a commit.
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    Ok(conn)
}

/// A query connection: read-only, `query_only`, opened after migration.
pub(crate) fn open_reader(path: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    common(&conn)?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Bring `conn` to [`SCHEMA_VERSION`]: bootstrap an empty DB, apply ordered
/// migrations to an older one, refuse a foreign, newer or inconsistent one.
/// Every step runs in one immediate transaction and rolls back on failure.
pub fn migrate(conn: &mut Connection, seed_settings: &serde_json::Value) -> Result<(), StoreError> {
    migrate_with(conn, seed_settings, MIGRATIONS)
}

pub(crate) fn migrate_with(
    conn: &mut Connection,
    seed_settings: &serde_json::Value,
    migrations: &[&str],
) -> Result<(), StoreError> {
    let app_id: i32 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let objects: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    let target = migrations.len() as i64;

    match (app_id, version) {
        (0, 0) if objects == 0 => {}
        (0, _) | (APPLICATION_ID, 0) => {
            return Err(StoreError::Inconsistent(format!(
                "application_id {app_id:#x}, user_version {version}, {objects} schema objects"
            )));
        }
        (APPLICATION_ID, v) if v > target => return Err(StoreError::Newer(v, target)),
        (APPLICATION_ID, _) => {}
        (other, _) => return Err(StoreError::Foreign(other)),
    }
    probe_features(conn)?;

    for (i, sql) in migrations.iter().enumerate().skip(version as usize) {
        let to = i as i64 + 1;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(sql)?;
        if to == 1 {
            bootstrap(&tx, seed_settings)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        }
        tx.pragma_update(None, "user_version", to)?;
        foreign_key_check(&tx)?;
        tx.commit()?;
        tracing::info!(to, "store migrated");
    }
    check_state(conn)
}

/// The bundled SQLite must carry JSON1 and FTS5 (with the secure-delete option).
fn probe_features(conn: &Connection) -> Result<(), StoreError> {
    let has = |opt: &str| -> Result<bool, StoreError> {
        Ok(
            conn.query_row("SELECT sqlite_compileoption_used(?1)", [opt], |r| {
                r.get::<_, i64>(0)
            })? == 1,
        )
    };
    if !has("ENABLE_FTS5")? {
        return Err(StoreError::Inconsistent("SQLite lacks FTS5".into()));
    }
    // JSON is built in from 3.38; `json_valid` must exist either way.
    conn.query_row("SELECT json_valid('{}')", [], |r| r.get::<_, i64>(0))?;
    Ok(())
}

fn bootstrap(
    tx: &rusqlite::Transaction<'_>,
    seed_settings: &serde_json::Value,
) -> Result<(), StoreError> {
    let now = crate::now_ms();
    tx.execute(
        "INSERT INTO settings_revisions(id, created_at_ms, format_version, settings_json)
         VALUES (1, ?1, 1, ?2)",
        rusqlite::params![now, serde_json::to_string(seed_settings)?],
    )?;
    let digest =
        sha256(format!("{BOOTSTRAP_DICTIONARY_JSON}\n{BOOTSTRAP_COMPILER_VERSION}").as_bytes());
    tx.execute(
        "INSERT INTO rule_revisions(id, created_at_ms, rules_sha256, dictionary_json, compiler_version)
         VALUES (1, ?1, ?2, ?3, ?4)",
        rusqlite::params![now, &digest[..], BOOTSTRAP_DICTIONARY_JSON, BOOTSTRAP_COMPILER_VERSION],
    )?;
    tx.execute(
        "INSERT INTO store_state(singleton, current_settings_id, current_rules_id, commit_revision)
         VALUES (1, 1, 1, 0)",
        [],
    )?;
    Ok(())
}

fn foreign_key_check(conn: &Connection) -> Result<(), StoreError> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let table: String = row.get(0)?;
        return Err(StoreError::Inconsistent(format!(
            "foreign key violation in {table}"
        )));
    }
    Ok(())
}

fn check_state(conn: &Connection) -> Result<(), StoreError> {
    let n: i64 = conn.query_row("SELECT count(*) FROM store_state", [], |r| r.get(0))?;
    if n != 1 {
        return Err(StoreError::Inconsistent(format!("{n} store_state rows")));
    }
    Ok(())
}

/// 02b §Settings defaults, revision 1 (macOS). Untyped until the `SettingsV1`
/// codec lands; M7/M8 pass a seed with `input.talk_key = right_ctrl`.
pub fn default_settings_v1() -> serde_json::Value {
    let as_i_type = serde_json::json!("as_i_type");
    serde_json::json!({
        "input": {
            "talk_key": { "key": "right_option", "pass_through": true },
            "gesture": "hold_and_double_tap_latch",
            "hold_ms": 300,
            "double_tap_ms": 350,
            "max_latch_ms": 900_000
        },
        "audio": {
            "device": { "type": "system_default", "data": { "prefer_non_bluetooth": true } },
            "channel": "auto",
            "warm_window": "120s"
        },
        "engine": {
            "daily_model": null,
            "language": null,
            "engine_profile": null,
            "vocabulary_bias": true,
            "warm_dwell": { "type": "ms", "data": 180_000 }
        },
        "output": {
            "destination": "paste",
            "realtime_visible": false,
            "sounds": "off",
            "copy_unconfirmed": false
        },
        "cleanup": {
            "default_style": "light",
            "per_app_style": {
                "com.mitchellh.ghostty": as_i_type,
                "com.apple.Terminal": as_i_type,
                "com.googlecode.iterm2": as_i_type,
                "com.t3tools.t3code": as_i_type,
                "com.openai.chat": as_i_type,
                "com.anthropic.claudefordesktop": as_i_type
            },
            "show_held_badge": true,
            "lists": null,
            "clean_profile": null
        },
        "labs": { "correction_watch": false, "words_on_screen": false, "phrase_repair_r3": false },
        "retention": {
            "audio": { "type": "days", "data": 30 },
            "text": { "type": "forever" },
            "pinned_audio": { "type": "forever" }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(-1)
    }

    // Protects 02b contract check 1: bootstrap, re-open, refuse foreign/newer/inconsistent
    // DBs, roll back a failed migration; and check 9: a completed take with NULL coverage
    // is rejected by the schema (R2c, "never lose the first word" is recorded, not inferred).
    #[test]
    fn migration_contract() -> Result<(), StoreError> {
        let seed = default_settings_v1();

        // Empty → current, then a re-run is a no-op.
        let mut conn = Connection::open_in_memory()?;
        migrate(&mut conn, &seed)?;
        migrate(&mut conn, &seed)?;
        assert_eq!(version(&conn), SCHEMA_VERSION);
        let app: i32 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        assert_eq!(app, APPLICATION_ID);
        let (settings, rules, commit): (i64, i64, i64) = conn.query_row(
            "SELECT current_settings_id, current_rules_id, commit_revision FROM store_state",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!((settings, rules, commit), (1, 1, 0));

        // A v1 DB upgrades one ordered migration at a time.
        let mut old = Connection::open_in_memory()?;
        migrate_with(&mut old, &seed, &MIGRATIONS[..1])?;
        assert_eq!(version(&old), 1);

        // A later migration that fails rolls back and leaves v1 intact.
        let broken = [
            MIGRATIONS[0],
            "CREATE TABLE ok_so_far (x INTEGER); NOT SQL;",
        ];
        assert!(migrate_with(&mut old, &seed, &broken).is_err());
        assert_eq!(version(&old), 1);
        let leaked: i64 = old.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'ok_so_far'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(leaked, 0);
        migrate(&mut old, &seed)?;
        assert_eq!(version(&old), SCHEMA_VERSION);

        // Newer than this build.
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)?;
        assert!(matches!(
            migrate(&mut conn, &seed),
            Err(StoreError::Newer(v, SCHEMA_VERSION)) if v == SCHEMA_VERSION + 1
        ));

        // Someone else's DB, and tables with no Parliq identity.
        let mut foreign = Connection::open_in_memory()?;
        foreign.pragma_update(None, "application_id", 7)?;
        assert!(matches!(
            migrate(&mut foreign, &seed),
            Err(StoreError::Foreign(7))
        ));
        let mut stray = Connection::open_in_memory()?;
        stray.execute_batch("CREATE TABLE t (x INTEGER);")?;
        assert!(matches!(
            migrate(&mut stray, &seed),
            Err(StoreError::Inconsistent(_))
        ));

        // Check 9: a take that reached `complete` without coverage is refused.
        let mut conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut conn, &seed)?;
        conn.execute_batch(
            "INSERT INTO dumps(id, created_at_ms, updated_at_ms, revision) VALUES ('d', 0, 0, 1);",
        )?;
        let insert = |state: &str, audio: &str, coverage: Option<(&str, i64, Option<&str>)>| {
            conn.execute(
                "INSERT INTO takes(id, dump_id, ordinal, revision, accepted_at_ms, updated_at_ms,
                    state, output_state, settings_revision_id, rule_revision_id,
                    resolved_settings_json, audio_artifact_id, audio_state, key_down_host_ns,
                    start_coverage, start_uncovered_us, start_coverage_cause)
                 VALUES (?1, 'd', (SELECT count(*) FROM takes), 1, 0, 0, ?2, 'pending', 1, 1,
                    '{}', ?1 || '-a', ?3, 0, ?4, ?5, ?6)",
                rusqlite::params![
                    format!("{state}-{audio}-{}", coverage.is_some()),
                    state,
                    audio,
                    coverage.map(|c| c.0),
                    coverage.map(|c| c.1),
                    coverage.and_then(|c| c.2),
                ],
            )
        };
        assert!(insert("complete", "sealed", None).is_err());
        assert!(insert("pending", "partial", None).is_err());
        assert!(insert("complete", "sealed", Some(("full", 40, None))).is_err());
        assert!(insert("complete", "sealed", Some(("partial", 0, None))).is_err());
        assert!(insert("capturing", "open", None).is_ok());
        Ok(())
    }
}
