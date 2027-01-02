use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "bootstrap",
        sql: r#"
        CREATE TABLE app_state (
            key TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL,
            updated_at_unix_ms INTEGER NOT NULL
        );
    "#,
    },
    Migration {
        version: 2,
        name: "p1_chat_and_providers",
        sql: r#"
        CREATE TABLE providers (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            mode TEXT NOT NULL CHECK(mode IN ('local', 'cloud')),
            kind TEXT NOT NULL CHECK(kind IN ('ollama', 'openai_compatible')),
            base_url TEXT NOT NULL,
            default_model TEXT NOT NULL,
            api_key_cipher BLOB,
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at_unix_ms INTEGER NOT NULL,
            updated_at_unix_ms INTEGER NOT NULL
        );
        CREATE TABLE conversations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            title TEXT NOT NULL,
            mode TEXT NOT NULL CHECK(mode IN ('local', 'cloud')),
            provider_id INTEGER REFERENCES providers(id) ON DELETE SET NULL,
            model TEXT NOT NULL,
            system_prompt TEXT NOT NULL DEFAULT '',
            temperature REAL NOT NULL DEFAULT 0.7,
            max_tokens INTEGER NOT NULL DEFAULT 2048,
            created_at_unix_ms INTEGER NOT NULL,
            updated_at_unix_ms INTEGER NOT NULL
        );
        CREATE TABLE messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
            role TEXT NOT NULL CHECK(role IN ('system', 'user', 'assistant')),
            content TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'complete' CHECK(status IN ('complete', 'streaming', 'cancelled', 'error')),
            error TEXT,
            created_at_unix_ms INTEGER NOT NULL
        );
        CREATE INDEX idx_messages_conversation ON messages(conversation_id, id);
        CREATE TABLE generation_settings (
            id INTEGER PRIMARY KEY CHECK(id = 1),
            temperature REAL NOT NULL DEFAULT 0.7,
            max_tokens INTEGER NOT NULL DEFAULT 2048,
            updated_at_unix_ms INTEGER NOT NULL
        );
        INSERT OR IGNORE INTO generation_settings(id, temperature, max_tokens, updated_at_unix_ms)
        VALUES (1, 0.7, 2048, 0);
    "#,
    },
    Migration {
        version: 3,
        name: "p2_tool_audit",
        sql: r#"
        CREATE TABLE tool_audit (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            tool TEXT NOT NULL,
            target_path TEXT,
            status TEXT NOT NULL,
            detail TEXT,
            created_at_unix_ms INTEGER NOT NULL
        );
        CREATE INDEX idx_tool_audit_created ON tool_audit(id DESC);
    "#,
    },
    Migration {
        version: 4,
        name: "p2_mcp_and_tasks",
        sql: r#"
        CREATE TABLE mcp_servers (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            command TEXT NOT NULL,
            args_json TEXT NOT NULL DEFAULT '[]',
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at_unix_ms INTEGER NOT NULL
        );
        CREATE TABLE agent_tasks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            goal TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('planned','running','awaiting_confirmation','completed','failed','cancelled')),
            plan_json TEXT NOT NULL,
            result TEXT,
            error TEXT,
            created_at_unix_ms INTEGER NOT NULL,
            updated_at_unix_ms INTEGER NOT NULL
        );
        CREATE TABLE agent_checkpoints (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id INTEGER NOT NULL REFERENCES agent_tasks(id) ON DELETE CASCADE,
            step_index INTEGER NOT NULL,
            state_json TEXT NOT NULL,
            created_at_unix_ms INTEGER NOT NULL
        );
        CREATE INDEX idx_agent_checkpoints_task ON agent_checkpoints(task_id, id);
        "#,
    },
    Migration {
        version: 5,
        name: "protect_mcp_arguments",
        sql: r#"ALTER TABLE mcp_servers ADD COLUMN args_cipher BLOB;"#,
    },
    Migration {
        version: 6,
        name: "agent_task_planning_status",
        sql: r#"
        CREATE TABLE agent_tasks_new (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            goal TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('planning','planned','running','awaiting_confirmation','completed','failed','cancelled')),
            plan_json TEXT NOT NULL,
            result TEXT,
            error TEXT,
            created_at_unix_ms INTEGER NOT NULL,
            updated_at_unix_ms INTEGER NOT NULL
        );
        INSERT INTO agent_tasks_new(id,goal,status,plan_json,result,error,created_at_unix_ms,updated_at_unix_ms)
            SELECT id,goal,status,plan_json,result,error,created_at_unix_ms,updated_at_unix_ms FROM agent_tasks;
        CREATE TABLE agent_checkpoints_backup AS
            SELECT id,task_id,step_index,state_json,created_at_unix_ms FROM agent_checkpoints;
        DROP TABLE agent_checkpoints;
        DROP TABLE agent_tasks;
        ALTER TABLE agent_tasks_new RENAME TO agent_tasks;
        CREATE TABLE agent_checkpoints (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id INTEGER NOT NULL REFERENCES agent_tasks(id) ON DELETE CASCADE,
            step_index INTEGER NOT NULL,
            state_json TEXT NOT NULL,
            created_at_unix_ms INTEGER NOT NULL
        );
        INSERT INTO agent_checkpoints(id,task_id,step_index,state_json,created_at_unix_ms)
            SELECT id,task_id,step_index,state_json,created_at_unix_ms FROM agent_checkpoints_backup;
        DROP TABLE agent_checkpoints_backup;
        CREATE INDEX idx_agent_checkpoints_task ON agent_checkpoints(task_id, id);
    "#,
    },
    Migration {
        version: 7,
        name: "recovery_queue_and_history",
        sql: r#"
        ALTER TABLE agent_tasks ADD COLUMN mode TEXT NOT NULL DEFAULT 'local';
        ALTER TABLE agent_tasks ADD COLUMN provider_id INTEGER;
        ALTER TABLE agent_tasks ADD COLUMN recovery_count INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE agent_tasks ADD COLUMN recovery_pending INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE agent_tasks ADD COLUMN last_attempt_at_unix_ms INTEGER;

        CREATE TABLE comfy_jobs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL,
            workflow_json TEXT NOT NULL,
            prompt_id TEXT,
            status TEXT NOT NULL CHECK(status IN ('queued','submitted','running','completed','failed','cancelled')),
            outputs_json TEXT,
            error TEXT,
            attempts INTEGER NOT NULL DEFAULT 0,
            missing_checks INTEGER NOT NULL DEFAULT 0,
            next_attempt_at_unix_ms INTEGER NOT NULL DEFAULT 0,
            created_at_unix_ms INTEGER NOT NULL,
            started_at_unix_ms INTEGER,
            finished_at_unix_ms INTEGER,
            updated_at_unix_ms INTEGER NOT NULL
        );
        CREATE INDEX idx_comfy_jobs_status ON comfy_jobs(status, id);
        CREATE INDEX idx_comfy_jobs_prompt ON comfy_jobs(prompt_id);
    "#,
    },
    Migration {
        version: 8,
        name: "comfy_job_kinds_and_provenance",
        sql: r#"
        ALTER TABLE comfy_jobs ADD COLUMN kind TEXT NOT NULL DEFAULT 'image';
        ALTER TABLE comfy_jobs ADD COLUMN parameters_json TEXT;
        ALTER TABLE comfy_jobs ADD COLUMN provenance_json TEXT;
        CREATE INDEX idx_comfy_jobs_kind_status ON comfy_jobs(kind, status, id);
    "#,
    },
    Migration {
        version: 9,
        name: "p9_cad_jobs",
        sql: r#"
        CREATE TABLE cad_jobs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL CHECK(kind IN ('parametric','blender_convert','freecad_step')),
            template TEXT,
            label TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('queued','running','completed','failed','cancelled')),
            parameters_json TEXT NOT NULL,
            provenance_json TEXT,
            outputs_json TEXT,
            validation_json TEXT,
            error TEXT,
            error_code TEXT,
            created_at_unix_ms INTEGER NOT NULL,
            started_at_unix_ms INTEGER,
            finished_at_unix_ms INTEGER,
            updated_at_unix_ms INTEGER NOT NULL
        );
        CREATE INDEX idx_cad_jobs_status ON cad_jobs(status, id);
    "#,
    },
    Migration {
        version: 10,
        name: "managed_context_tokens",
        sql: r#"
        ALTER TABLE conversations ADD COLUMN context_tokens INTEGER;
        UPDATE conversations SET context_tokens = 8192 WHERE mode = 'local';
        CREATE INDEX idx_conversations_context ON conversations(provider_id, model);
    "#,
    },
];

pub struct Database {
    connection: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| DatabaseError(error.to_string()))?;
        }
        let mut connection = Connection::open(path).map_err(db_error)?;
        configure(&connection).map_err(db_error)?;
        apply_migrations(&mut connection, MIGRATIONS).map_err(db_error)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn set_state(&self, key: &str, value: &str) -> Result<(), DatabaseError> {
        let connection = self.connection.lock().expect("database lock poisoned");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0);
        connection
            .execute(
                "INSERT INTO app_state(key, value, updated_at_unix_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at_unix_ms = excluded.updated_at_unix_ms",
                params![key, value, now],
            )
            .map_err(db_error)?;
        Ok(())
    }

    pub fn get_state(&self, key: &str) -> Result<Option<String>, DatabaseError> {
        let connection = self.connection.lock().expect("database lock poisoned");
        let mut statement = connection
            .prepare("SELECT value FROM app_state WHERE key = ?1")
            .map_err(db_error)?;
        let mut rows = statement.query(params![key]).map_err(db_error)?;
        match rows.next().map_err(db_error)? {
            Some(row) => Ok(Some(row.get(0).map_err(db_error)?)),
            None => Ok(None),
        }
    }
}

fn configure(connection: &Connection) -> rusqlite::Result<()> {
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
    Ok(())
}

fn apply_migrations(connection: &mut Connection, migrations: &[Migration]) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            applied_at_unix_ms INTEGER NOT NULL,
            checksum TEXT
        );",
    )?;
    let has_checksum: i64 = connection.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('schema_migrations') WHERE name='checksum'",
        [],
        |row| row.get(0),
    )?;
    if has_checksum == 0 {
        connection.execute("ALTER TABLE schema_migrations ADD COLUMN checksum TEXT", [])?;
    }
    for migration in migrations {
        let checksum = migration_checksum(migration);
        let existing: Option<Option<String>> = connection
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version = ?1",
                params![migration.version],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(stored) = existing {
            if let Some(stored) = stored {
                if stored != checksum {
                    return Err(rusqlite::Error::InvalidQuery);
                }
            } else {
                connection.execute(
                    "UPDATE schema_migrations SET checksum=?1 WHERE version=?2 AND checksum IS NULL",
                    params![checksum, migration.version],
                )?;
            }
            continue;
        }
        let transaction = connection.transaction()?;
        apply_one(&transaction, migration, &checksum)?;
        transaction.commit()?;
    }
    Ok(())
}

fn apply_one(
    transaction: &Transaction<'_>,
    migration: &Migration,
    checksum: &str,
) -> rusqlite::Result<()> {
    transaction.execute_batch(migration.sql)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    transaction.execute(
        "INSERT INTO schema_migrations(version, name, applied_at_unix_ms, checksum) VALUES (?1, ?2, ?3, ?4)",
        params![migration.version, migration.name, now, checksum],
    )?;
    Ok(())
}

fn migration_checksum(migration: &Migration) -> String {
    let digest = Sha256::digest(migration.sql.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone)]
pub struct DatabaseError(pub String);

impl std::fmt::Display for DatabaseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for DatabaseError {}

fn db_error(error: rusqlite::Error) -> DatabaseError {
    DatabaseError(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn migrations_are_idempotent_and_state_persists() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("uaw.db");
        let first = Database::open(&path).unwrap();
        first.set_state("boot_count", "1").unwrap();
        drop(first);
        let second = Database::open(&path).unwrap();
        assert_eq!(
            second.get_state("boot_count").unwrap().as_deref(),
            Some("1")
        );
        let connection = second.connection.lock().unwrap();
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, MIGRATIONS.len() as i64);
    }

    #[test]
    fn failed_migration_rolls_back_its_changes() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at_unix_ms INTEGER NOT NULL);")
            .unwrap();
        let bad = Migration {
            version: 99,
            name: "bad",
            sql: "CREATE TABLE rollback_probe(id INTEGER); INSERT INTO missing_table VALUES (1);",
        };
        assert!(apply_migrations(&mut connection, &[bad]).is_err());
        let probe: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='rollback_probe'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(probe, 0);
    }

    #[test]
    fn migration_checksums_are_recorded_and_tampering_is_rejected() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("uaw.db");
        let database = Database::open(&path).unwrap();
        {
            let connection = database.connection.lock().unwrap();
            let missing: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM schema_migrations WHERE checksum IS NULL OR checksum=''",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(missing, 0);
            connection
                .execute(
                    "UPDATE schema_migrations SET checksum='tampered' WHERE version=1",
                    [],
                )
                .unwrap();
        }
        drop(database);
        assert!(Database::open(&path).is_err());
    }

    #[test]
    fn planning_status_migration_preserves_tasks_checkpoints_and_cascade() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        apply_migrations(&mut connection, &MIGRATIONS[..5]).unwrap();
        connection
            .execute(
                "INSERT INTO agent_tasks(id,goal,status,plan_json,created_at_unix_ms,updated_at_unix_ms) VALUES(41,'goal','planned','{\"steps\":[]}',1,1)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO agent_checkpoints(id,task_id,step_index,state_json,created_at_unix_ms) VALUES(7,41,0,'{\"step\":0}',1)",
                [],
            )
            .unwrap();

        apply_migrations(&mut connection, MIGRATIONS).unwrap();
        let task_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM agent_tasks WHERE id=41", [], |row| {
                row.get(0)
            })
            .unwrap();
        let checkpoint_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM agent_checkpoints WHERE id=7 AND task_id=41",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((task_count, checkpoint_count), (1, 1));
        connection
            .execute(
                "INSERT INTO agent_tasks(goal,status,plan_json,created_at_unix_ms,updated_at_unix_ms) VALUES('new','planning','{\"steps\":[]}',2,2)",
                [],
            )
            .unwrap();
        connection
            .execute("DELETE FROM agent_tasks WHERE id=41", [])
            .unwrap();
        let remaining: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM agent_checkpoints WHERE task_id=41",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
