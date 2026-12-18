//! SQLite persistence: downloads, segment maps, queues and settings.

use crate::error::{EngineError, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};
use shared::{
    DownloadId, DownloadKind, DownloadState, DownloadSummary, ErrorCode, OnComplete, Queue,
    QueueId, Schedule, Settings, UserError,
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL DEFAULT 'http',
    url TEXT NOT NULL,
    final_url TEXT,
    file_name TEXT NOT NULL DEFAULT '',
    name_locked INTEGER NOT NULL DEFAULT 0,
    dest_dir TEXT NOT NULL DEFAULT '',
    dir_locked INTEGER NOT NULL DEFAULT 0,
    total INTEGER,
    downloaded INTEGER NOT NULL DEFAULT 0,
    etag TEXT,
    last_modified TEXT,
    resumable INTEGER,
    state TEXT NOT NULL,
    error_code TEXT,
    error_message TEXT,
    category TEXT NOT NULL DEFAULT 'Other',
    category_locked INTEGER NOT NULL DEFAULT 0,
    queue_id INTEGER,
    queue_pos INTEGER NOT NULL DEFAULT 0,
    max_connections INTEGER NOT NULL DEFAULT 8,
    speed_limit INTEGER,
    headers_json TEXT NOT NULL DEFAULT '{}',
    checksum TEXT,
    media_json TEXT,
    created_at INTEGER NOT NULL,
    completed_at INTEGER
);
CREATE TABLE IF NOT EXISTS segments (
    download_id INTEGER NOT NULL,
    part INTEGER NOT NULL,
    idx INTEGER NOT NULL,
    start INTEGER NOT NULL,
    end_ INTEGER NOT NULL,
    written INTEGER NOT NULL,
    PRIMARY KEY (download_id, part, idx)
);
CREATE TABLE IF NOT EXISTS queues (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    max_concurrent INTEGER NOT NULL DEFAULT 3,
    schedule_json TEXT,
    on_complete TEXT NOT NULL DEFAULT 'nothing',
    running INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS vault (
    key TEXT PRIMARY KEY,
    nonce BLOB NOT NULL,
    data BLOB NOT NULL
);
INSERT OR IGNORE INTO queues (id, name, max_concurrent) VALUES (1, 'Main queue', 3);
"#;

/// A `downloads` row.
#[derive(Debug, Clone)]
pub(crate) struct DownloadRow {
    pub id: DownloadId,
    pub kind: DownloadKind,
    pub url: String,
    pub final_url: Option<String>,
    pub file_name: String,
    pub name_locked: bool,
    pub dest_dir: String,
    pub dir_locked: bool,
    pub total: Option<u64>,
    pub downloaded: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub resumable: Option<bool>,
    pub state: DownloadState,
    pub error: Option<UserError>,
    pub category: String,
    pub category_locked: bool,
    pub queue_id: Option<QueueId>,
    pub queue_pos: i64,
    pub max_connections: u32,
    pub speed_limit: Option<u64>,
    pub headers: BTreeMap<String, String>,
    pub checksum: Option<String>,
    pub media_json: Option<String>,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

impl DownloadRow {
    pub fn summary(&self) -> DownloadSummary {
        DownloadSummary {
            id: self.id,
            kind: self.kind,
            url: self.url.clone(),
            file_name: self.file_name.clone(),
            dest_dir: self.dest_dir.clone(),
            total: self.total,
            downloaded: self.downloaded,
            state: self.state,
            error: self.error.clone(),
            category: self.category.clone(),
            queue_id: self.queue_id,
            queue_pos: self.queue_pos,
            max_connections: self.max_connections,
            speed_limit: self.speed_limit,
            resumable: self.resumable,
            checksum: self.checksum.clone(),
            created_at: self.created_at,
            completed_at: self.completed_at,
        }
    }
}

/// A stored segment: `[start, end)` with `written` bytes on disk from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SegRow {
    pub start: u64,
    pub end: u64,
    pub written: u64,
}

pub(crate) struct NewDownload {
    pub kind: DownloadKind,
    pub url: String,
    pub file_name: String,
    pub name_locked: bool,
    pub dest_dir: String,
    pub dir_locked: bool,
    pub category: String,
    pub category_locked: bool,
    pub state: DownloadState,
    pub queue_id: Option<QueueId>,
    pub max_connections: u32,
    pub speed_limit: Option<u64>,
    pub headers: BTreeMap<String, String>,
    pub checksum: Option<String>,
    pub media_json: Option<String>,
}

fn code_str(c: ErrorCode) -> String {
    serde_json::to_value(c)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "other".into())
}

fn code_parse(s: &str) -> ErrorCode {
    serde_json::from_value(serde_json::Value::String(s.into())).unwrap_or(ErrorCode::Other)
}

fn on_complete_str(c: OnComplete) -> String {
    serde_json::to_value(c)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "nothing".into())
}

fn i(v: u64) -> i64 {
    v.min(i64::MAX as u64) as i64
}

fn row_to_download(r: &Row) -> rusqlite::Result<DownloadRow> {
    let kind: String = r.get("kind")?;
    let state: String = r.get("state")?;
    let error_code: Option<String> = r.get("error_code")?;
    let error_message: Option<String> = r.get("error_message")?;
    let headers_json: String = r.get("headers_json")?;
    Ok(DownloadRow {
        id: r.get("id")?,
        kind: if kind == "media" {
            DownloadKind::Media
        } else {
            DownloadKind::Http
        },
        url: r.get("url")?,
        final_url: r.get("final_url")?,
        file_name: r.get("file_name")?,
        name_locked: r.get("name_locked")?,
        dest_dir: r.get("dest_dir")?,
        dir_locked: r.get("dir_locked")?,
        total: r.get::<_, Option<i64>>("total")?.map(|v| v as u64),
        downloaded: r.get::<_, i64>("downloaded")? as u64,
        etag: r.get("etag")?,
        last_modified: r.get("last_modified")?,
        resumable: r.get("resumable")?,
        state: DownloadState::parse(&state).unwrap_or(DownloadState::Paused),
        error: error_code.map(|c| UserError {
            code: code_parse(&c),
            message: error_message.unwrap_or_default(),
        }),
        category: r.get("category")?,
        category_locked: r.get("category_locked")?,
        queue_id: r.get("queue_id")?,
        queue_pos: r.get("queue_pos")?,
        max_connections: r.get::<_, i64>("max_connections")? as u32,
        speed_limit: r.get::<_, Option<i64>>("speed_limit")?.map(|v| v as u64),
        headers: serde_json::from_str(&headers_json).unwrap_or_default(),
        checksum: r.get("checksum")?,
        media_json: r.get("media_json")?,
        created_at: r.get("created_at")?,
        completed_at: r.get("completed_at")?,
    })
}

fn row_to_queue(r: &Row) -> rusqlite::Result<Queue> {
    let schedule: Option<String> = r.get("schedule_json")?;
    let on_complete: String = r.get("on_complete")?;
    Ok(Queue {
        id: r.get("id")?,
        name: r.get("name")?,
        max_concurrent: r.get::<_, i64>("max_concurrent")? as u32,
        schedule: schedule.and_then(|s| serde_json::from_str::<Schedule>(&s).ok()),
        on_complete: serde_json::from_value(serde_json::Value::String(on_complete))
            .unwrap_or_default(),
        running: r.get("running")?,
    })
}

pub(crate) fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub(crate) struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(EngineError::Invalid(format!(
                "database was created by a newer version (schema {version})"
            )));
        }
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T> {
        let mut c = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        Ok(f(&mut c)?)
    }

    // -- downloads ----------------------------------------------------------

    pub fn insert_download(&self, d: &NewDownload) -> Result<DownloadId> {
        self.with(|c| {
            let pos: i64 = match d.queue_id {
                Some(q) => c.query_row(
                    "SELECT COALESCE(MAX(queue_pos), 0) + 1 FROM downloads WHERE queue_id = ?1",
                    [q],
                    |r| r.get(0),
                )?,
                None => 0,
            };
            c.execute(
                "INSERT INTO downloads (kind, url, file_name, name_locked, dest_dir, dir_locked,
                    category, category_locked, state, queue_id, queue_pos, max_connections,
                    speed_limit, headers_json, checksum, media_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    if d.kind == DownloadKind::Media { "media" } else { "http" },
                    d.url,
                    d.file_name,
                    d.name_locked,
                    d.dest_dir,
                    d.dir_locked,
                    d.category,
                    d.category_locked,
                    d.state.as_str(),
                    d.queue_id,
                    pos,
                    d.max_connections,
                    d.speed_limit.map(i),
                    serde_json::to_string(&d.headers).unwrap_or_else(|_| "{}".into()),
                    d.checksum,
                    d.media_json,
                    now_ts(),
                ],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn get_download(&self, id: DownloadId) -> Result<DownloadRow> {
        self.with(|c| {
            c.query_row("SELECT * FROM downloads WHERE id = ?1", [id], row_to_download)
                .optional()
        })?
        .ok_or(EngineError::NoSuchDownload(id))
    }

    pub fn list_downloads(&self) -> Result<Vec<DownloadRow>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT * FROM downloads ORDER BY id")?;
            let rows = st.query_map([], row_to_download)?;
            rows.collect()
        })
    }

    pub fn set_state(
        &self,
        id: DownloadId,
        state: DownloadState,
        error: Option<&UserError>,
    ) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET state = ?2, error_code = ?3, error_message = ?4 WHERE id = ?1",
                params![
                    id,
                    state.as_str(),
                    error.map(|e| code_str(e.code)),
                    error.map(|e| e.message.clone())
                ],
            )
        })?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_metadata(
        &self,
        id: DownloadId,
        final_url: &str,
        file_name: &str,
        dest_dir: &str,
        category: &str,
        total: Option<u64>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        resumable: bool,
    ) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET final_url = ?2, file_name = ?3, dest_dir = ?4, category = ?5,
                    total = ?6, etag = ?7, last_modified = ?8, resumable = ?9 WHERE id = ?1",
                params![
                    id,
                    final_url,
                    file_name,
                    dest_dir,
                    category,
                    total.map(i),
                    etag,
                    last_modified,
                    resumable
                ],
            )
        })?;
        Ok(())
    }

    pub fn set_url(&self, id: DownloadId, url: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET url = ?2, final_url = NULL WHERE id = ?1",
                params![id, url],
            )
        })?;
        Ok(())
    }

    pub fn set_file_name(&self, id: DownloadId, name: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET file_name = ?2 WHERE id = ?1",
                params![id, name],
            )
        })?;
        Ok(())
    }

    pub fn set_speed_limit(&self, id: DownloadId, limit: Option<u64>) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET speed_limit = ?2 WHERE id = ?1",
                params![id, limit.map(i)],
            )
        })?;
        Ok(())
    }

    pub fn set_media_json(&self, id: DownloadId, json: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET media_json = ?2 WHERE id = ?1",
                params![id, json],
            )
        })?;
        Ok(())
    }

    pub fn set_total(&self, id: DownloadId, total: Option<u64>) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET total = ?2 WHERE id = ?1",
                params![id, total.map(i)],
            )
        })?;
        Ok(())
    }

    pub fn set_completed(&self, id: DownloadId, file_name: &str, size: u64) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "UPDATE downloads SET state = 'completed', error_code = NULL, error_message = NULL,
                    file_name = ?2, total = ?3, downloaded = ?3, completed_at = ?4 WHERE id = ?1",
                params![id, file_name, i(size), now_ts()],
            )?;
            tx.execute("DELETE FROM segments WHERE download_id = ?1", [id])?;
            tx.commit()
        })?;
        Ok(())
    }

    /// Forget progress (restart from zero).
    pub fn reset_progress(&self, id: DownloadId) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "UPDATE downloads SET downloaded = 0, total = NULL, etag = NULL,
                    last_modified = NULL, resumable = NULL, completed_at = NULL WHERE id = ?1",
                [id],
            )?;
            tx.execute("DELETE FROM segments WHERE download_id = ?1", [id])?;
            tx.commit()
        })?;
        Ok(())
    }

    pub fn delete_download(&self, id: DownloadId) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM segments WHERE download_id = ?1", [id])?;
            tx.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
            tx.commit()
        })?;
        Ok(())
    }

    pub fn set_queue(&self, id: DownloadId, queue: Option<QueueId>) -> Result<()> {
        self.with(|c| {
            let pos: i64 = match queue {
                Some(q) => c.query_row(
                    "SELECT COALESCE(MAX(queue_pos), 0) + 1 FROM downloads WHERE queue_id = ?1",
                    [q],
                    |r| r.get(0),
                )?,
                None => 0,
            };
            c.execute(
                "UPDATE downloads SET queue_id = ?2, queue_pos = ?3 WHERE id = ?1",
                params![id, queue, pos],
            )
        })?;
        Ok(())
    }

    pub fn reorder_queue(&self, ids: &[DownloadId]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            for (pos, id) in ids.iter().enumerate() {
                tx.execute(
                    "UPDATE downloads SET queue_pos = ?2 WHERE id = ?1",
                    params![id, pos as i64 + 1],
                )?;
            }
            tx.commit()
        })?;
        Ok(())
    }

    // -- segments -------------------------------------------------------------

    pub fn load_segments(&self, id: DownloadId, part: u32) -> Result<Vec<SegRow>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT start, end_, written FROM segments
                 WHERE download_id = ?1 AND part = ?2 ORDER BY start",
            )?;
            let rows = st.query_map(params![id, part], |r| {
                Ok(SegRow {
                    start: r.get::<_, i64>(0)? as u64,
                    end: r.get::<_, i64>(1)? as u64,
                    written: r.get::<_, i64>(2)? as u64,
                })
            })?;
            rows.collect()
        })
    }

    /// Replace one part's segment map and the download's byte count in one transaction.
    pub fn save_segments(
        &self,
        id: DownloadId,
        part: u32,
        segs: &[SegRow],
        downloaded: u64,
    ) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "DELETE FROM segments WHERE download_id = ?1 AND part = ?2",
                params![id, part],
            )?;
            {
                let mut st = tx.prepare(
                    "INSERT INTO segments (download_id, part, idx, start, end_, written)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for (idx, s) in segs.iter().enumerate() {
                    st.execute(params![id, part, idx as i64, i(s.start), i(s.end), i(s.written)])?;
                }
            }
            tx.execute(
                "UPDATE downloads SET downloaded = ?2 WHERE id = ?1",
                params![id, i(downloaded)],
            )?;
            tx.commit()
        })?;
        Ok(())
    }

    pub fn clear_segments(&self, id: DownloadId) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM segments WHERE download_id = ?1", [id]))?;
        Ok(())
    }

    pub fn set_downloaded(&self, id: DownloadId, downloaded: u64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE downloads SET downloaded = ?2 WHERE id = ?1",
                params![id, i(downloaded)],
            )
        })?;
        Ok(())
    }

    // -- queues ---------------------------------------------------------------

    pub fn list_queues(&self) -> Result<Vec<Queue>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT * FROM queues ORDER BY id")?;
            let rows = st.query_map([], row_to_queue)?;
            rows.collect()
        })
    }

    pub fn get_queue(&self, id: QueueId) -> Result<Option<Queue>> {
        self.with(|c| {
            c.query_row("SELECT * FROM queues WHERE id = ?1", [id], row_to_queue)
                .optional()
        })
    }

    pub fn create_queue(&self, name: &str, max_concurrent: u32) -> Result<QueueId> {
        self.with(|c| {
            c.execute(
                "INSERT INTO queues (name, max_concurrent) VALUES (?1, ?2)",
                params![name, max_concurrent],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn update_queue(&self, q: &Queue) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE queues SET name = ?2, max_concurrent = ?3, schedule_json = ?4,
                    on_complete = ?5, running = ?6 WHERE id = ?1",
                params![
                    q.id,
                    q.name,
                    q.max_concurrent.max(1),
                    q.schedule.as_ref().and_then(|s| serde_json::to_string(s).ok()),
                    on_complete_str(q.on_complete),
                    q.running
                ],
            )
        })?;
        Ok(())
    }

    pub fn set_queue_running(&self, id: QueueId, running: bool) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE queues SET running = ?2 WHERE id = ?1",
                params![id, running],
            )
        })?;
        Ok(())
    }

    pub fn delete_queue(&self, id: QueueId) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "UPDATE downloads SET queue_id = NULL, state = CASE WHEN state = 'queued' THEN 'paused' ELSE state END
                 WHERE queue_id = ?1",
                [id],
            )?;
            tx.execute("DELETE FROM queues WHERE id = ?1", [id])?;
            tx.commit()
        })?;
        Ok(())
    }

    // -- settings ---------------------------------------------------------------

    pub fn load_settings(&self) -> Result<Settings> {
        let v: Option<String> = self.with(|c| {
            c.query_row("SELECT value FROM settings WHERE key = 'settings'", [], |r| {
                r.get(0)
            })
            .optional()
        })?;
        Ok(v.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    pub fn save_settings(&self, s: &Settings) -> Result<()> {
        let json = serde_json::to_string(s).map_err(|e| EngineError::Invalid(e.to_string()))?;
        self.with(|c| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES ('settings', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [json],
            )
        })?;
        Ok(())
    }

    // -- encrypted vault (cookie jars) -------------------------------------------

    pub fn vault_put(&self, key: &str, nonce: &[u8], data: &[u8]) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO vault (key, nonce, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET nonce = excluded.nonce, data = excluded.data",
                params![key, nonce, data],
            )
        })?;
        Ok(())
    }

    pub fn vault_get(&self, key: &str) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        self.with(|c| {
            c.query_row(
                "SELECT nonce, data FROM vault WHERE key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
    }

    pub fn vault_delete(&self, key: &str) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM vault WHERE key = ?1", [key]))?;
        Ok(())
    }
}
