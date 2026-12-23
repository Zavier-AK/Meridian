//! SQLite persistence: sessions, runs, the event log, and usage rollups.
//!
//! The usage tables are the point. The binding constraint on this harness is the
//! subscription's rolling window, not dollars, so every run's token counts are recorded
//! per provider and can be summed over an arbitrary window.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use time::OffsetDateTime;

use crate::event::{HarnessEvent, Usage};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id             TEXT PRIMARY KEY,
    title          TEXT,
    project_root   TEXT NOT NULL,
    created_at     INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS runs (
    id                  TEXT PRIMARY KEY,
    session_id          TEXT NOT NULL REFERENCES sessions(id),
    role                TEXT NOT NULL,
    provider            TEXT NOT NULL,
    model               TEXT,
    isolation           TEXT NOT NULL,
    backend_session_id  TEXT,
    status              TEXT NOT NULL,
    started_at          INTEGER NOT NULL,
    finished_at         INTEGER
);

CREATE TABLE IF NOT EXISTS events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id  TEXT NOT NULL REFERENCES sessions(id),
    stream_key  TEXT NOT NULL,
    at          INTEGER NOT NULL,
    payload     TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS usage (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id           TEXT NOT NULL REFERENCES sessions(id),
    run_id               TEXT NOT NULL,
    provider             TEXT NOT NULL,
    model                TEXT,
    at                   INTEGER NOT NULL,
    input_tokens         INTEGER NOT NULL,
    output_tokens        INTEGER NOT NULL,
    cache_creation_tokens INTEGER NOT NULL,
    cache_read_tokens    INTEGER NOT NULL,
    cost_usd             REAL
);

CREATE INDEX IF NOT EXISTS idx_events_session ON events(session_id, id);
CREATE INDEX IF NOT EXISTS idx_usage_window   ON usage(provider, at);
CREATE INDEX IF NOT EXISTS idx_runs_session   ON runs(session_id);
CREATE INDEX IF NOT EXISTS idx_events_stream  ON events(stream_key, id);
"#;

pub struct Store {
    conn: Connection,
}

/// Each stored payload as an event, leaving out any this version can't read: one row
/// written by an older or newer build mustn't cost the whole history.
fn decode_events(
    rows: impl Iterator<Item = rusqlite::Result<String>>,
) -> Result<Vec<HarnessEvent>> {
    let mut out = Vec::new();
    for row in rows {
        let payload = row?;
        match serde_json::from_str(&payload) {
            Ok(event) => out.push(event),
            Err(error) => tracing::debug!("skipping an unreadable stored event: {error}"),
        }
    }
    Ok(out)
}

/// Token totals for one provider over some window.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ProviderUsage {
    pub provider: String,
    pub usage: Usage,
    pub cost_usd: f64,
    pub runs: u64,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("opening harness database")?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .context("configuring sqlite")?;
        conn.execute_batch(SCHEMA).context("applying schema")?;
        Ok(Self { conn })
    }

    fn now() -> i64 {
        OffsetDateTime::now_utc().unix_timestamp()
    }

    pub fn create_session(&self, id: &str, title: Option<&str>, project_root: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (id, title, project_root, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, title, project_root, Self::now()],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_run(
        &self,
        id: &str,
        session_id: &str,
        role: &str,
        provider: &str,
        model: Option<&str>,
        isolation: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO runs (id, session_id, role, provider, model, isolation, status, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', ?7)",
            params![id, session_id, role, provider, model, isolation, Self::now()],
        )?;
        Ok(())
    }

    pub fn finish_run(&self, run_id: &str, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET status = ?2, finished_at = ?3 WHERE id = ?1",
            params![run_id, status, Self::now()],
        )?;
        Ok(())
    }

    pub fn set_backend_session_id(&self, run_id: &str, backend_session_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET backend_session_id = ?2 WHERE id = ?1",
            params![run_id, backend_session_id],
        )?;
        Ok(())
    }

    /// The backend session id we can hand `--resume` / `codex exec resume` if a process dies.
    pub fn backend_session_id(&self, run_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT backend_session_id FROM runs WHERE id = ?1",
                params![run_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Most recent Claude conversation created by this harness for a project.
    ///
    /// This deliberately does not use Claude's global `--continue`: that could select an
    /// unrelated manual conversation from the same directory. The persisted id lets the
    /// next app process resume only a head session it owns.
    pub fn latest_orchestrator_backend_session(
        &self,
        project_root: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT runs.backend_session_id
                 FROM runs
                 JOIN sessions ON sessions.id = runs.session_id
                 WHERE sessions.project_root = ?1
                   AND runs.role = 'orchestrator'
                   AND runs.backend_session_id IS NOT NULL
                 ORDER BY runs.started_at DESC, runs.rowid DESC
                 LIMIT 1",
                params![project_root],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
    }

    pub fn append_event(&self, session_id: &str, event: &HarnessEvent) -> Result<()> {
        self.conn.execute(
            "INSERT INTO events (session_id, stream_key, at, payload) VALUES (?1, ?2, ?3, ?4)",
            params![
                session_id,
                event.stream_key(),
                Self::now(),
                serde_json::to_string(event)?
            ],
        )?;
        Ok(())
    }

    pub fn record_usage(
        &self,
        session_id: &str,
        run_id: &str,
        provider: &str,
        model: Option<&str>,
        usage: &Usage,
        cost_usd: Option<f64>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO usage (session_id, run_id, provider, model, at, input_tokens, output_tokens,
                                cache_creation_tokens, cache_read_tokens, cost_usd)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session_id,
                run_id,
                provider,
                model,
                Self::now(),
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_creation_input_tokens,
                usage.cache_read_input_tokens,
                cost_usd,
            ],
        )?;
        Ok(())
    }

    /// Usage per provider over the last `seconds`. Pass 5 * 3600 for the rolling window
    /// that actually governs a Pro subscription.
    pub fn usage_window(&self, seconds: i64) -> Result<Vec<ProviderUsage>> {
        let cutoff = Self::now() - seconds;
        let mut stmt = self.conn.prepare(
            "SELECT provider,
                    SUM(input_tokens), SUM(output_tokens),
                    SUM(cache_creation_tokens), SUM(cache_read_tokens),
                    COALESCE(SUM(cost_usd), 0.0), COUNT(*)
             FROM usage WHERE at >= ?1 GROUP BY provider ORDER BY provider",
        )?;

        let rows = stmt.query_map(params![cutoff], |row| {
            Ok(ProviderUsage {
                provider: row.get(0)?,
                usage: Usage {
                    input_tokens: row.get(1)?,
                    output_tokens: row.get(2)?,
                    cache_creation_input_tokens: row.get(3)?,
                    cache_read_input_tokens: row.get(4)?,
                },
                cost_usd: row.get(5)?,
                runs: row.get(6)?,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Usage per role over the last `seconds`, biggest first: where the tokens went. The
    /// `provider` of each row is the role (`orchestrator` for the head agent).
    pub fn usage_by_role(&self, seconds: i64) -> Result<Vec<ProviderUsage>> {
        let cutoff = Self::now() - seconds;
        let mut stmt = self.conn.prepare(
            "SELECT COALESCE(r.role, 'other') AS role,
                    SUM(u.input_tokens), SUM(u.output_tokens),
                    SUM(u.cache_creation_tokens), SUM(u.cache_read_tokens),
                    COALESCE(SUM(u.cost_usd), 0.0), COUNT(DISTINCT u.run_id)
             FROM usage u LEFT JOIN runs r ON r.id = u.run_id
             WHERE u.at >= ?1
             GROUP BY role
             ORDER BY SUM(u.input_tokens + u.cache_creation_tokens + u.cache_read_tokens) DESC",
        )?;
        let rows = stmt.query_map(params![cutoff], |row| {
            Ok(ProviderUsage {
                provider: row.get(0)?,
                usage: Usage {
                    input_tokens: row.get(1)?,
                    output_tokens: row.get(2)?,
                    cache_creation_input_tokens: row.get(3)?,
                    cache_read_input_tokens: row.get(4)?,
                },
                cost_usd: row.get(5)?,
                runs: row.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn session_usage(&self, session_id: &str) -> Result<ProviderUsage> {
        let mut total = ProviderUsage {
            provider: "all".into(),
            ..Default::default()
        };
        let mut stmt = self.conn.prepare(
            "SELECT SUM(input_tokens), SUM(output_tokens), SUM(cache_creation_tokens),
                    SUM(cache_read_tokens), COALESCE(SUM(cost_usd), 0.0), COUNT(*)
             FROM usage WHERE session_id = ?1",
        )?;
        stmt.query_row(params![session_id], |row| {
            total.usage = Usage {
                input_tokens: row.get::<_, Option<u64>>(0)?.unwrap_or(0),
                output_tokens: row.get::<_, Option<u64>>(1)?.unwrap_or(0),
                cache_creation_input_tokens: row.get::<_, Option<u64>>(2)?.unwrap_or(0),
                cache_read_input_tokens: row.get::<_, Option<u64>>(3)?.unwrap_or(0),
            };
            total.cost_usd = row.get(4)?;
            total.runs = row.get(5)?;
            Ok(())
        })?;
        Ok(total)
    }

    /// Replay a session's event log, for reopening a session in the UI.
    /// The conversation events for a project across all of its sessions, oldest first,
    /// keeping only the most recent `limit`.
    ///
    /// Restricted to what a chat transcript shows: what the person said, what the head
    /// agent said and did, and turns that were stopped. Worker lifecycle is left out —
    /// it belongs to the rail, and its workers are long gone after a restart.
    pub fn project_history(&self, project_root: &str, limit: usize) -> Result<Vec<HarnessEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT events.payload FROM events \
             JOIN sessions ON sessions.id = events.session_id \
             WHERE sessions.project_root = ?1 \
               AND CASE WHEN json_valid(events.payload) THEN json_extract(events.payload, '$.type') END IN \
                   ('conversation_reset', 'user_message', 'head_notice', 'cache_miss', 'assistant_text', 'tool_call', 'turn_interrupted', 'run_finished', 'error') \
             ORDER BY events.id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![project_root, limit as i64], |row| {
            row.get::<_, String>(0)
        })?;

        let mut out = decode_events(rows)?;
        out.reverse();
        Ok(out)
    }

    /// How big this project's head agent conversation was at the end of its latest turn,
    /// as last recorded: what resuming it would start by reading again.
    pub fn latest_head_context(&self, project_root: &str) -> Result<Option<u64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(events.payload, '$.tokens') FROM events \
                 JOIN sessions ON sessions.id = events.session_id \
                 WHERE sessions.project_root = ?1 \
                   AND CASE WHEN json_valid(events.payload) \
                       THEN json_extract(events.payload, '$.type') END = 'context_size' \
                 ORDER BY events.id DESC LIMIT 1",
                params![project_root],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .map(|tokens| tokens.max(0) as u64))
    }

    /// Forget which backend conversations this project's head agent could resume, so the
    /// next start is a fresh conversation, and a restart can't bring the old one back.
    pub fn forget_orchestrator_sessions(&self, project_root: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET backend_session_id = NULL
             WHERE role = 'orchestrator'
               AND session_id IN (SELECT id FROM sessions WHERE project_root = ?1)",
            params![project_root],
        )?;
        Ok(())
    }

    /// Events of one type recorded in any session on the same project as `session_id`,
    /// oldest first. How work an earlier run left waiting on the person is found again.
    pub fn project_events_of(
        &self,
        session_id: &str,
        event_type: &str,
    ) -> Result<Vec<HarnessEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT events.payload FROM events \
             JOIN sessions ON sessions.id = events.session_id \
             WHERE sessions.project_root = (SELECT project_root FROM sessions WHERE id = ?1) \
               AND CASE WHEN json_valid(events.payload) \
                   THEN json_extract(events.payload, '$.type') END = ?2 \
             ORDER BY events.id",
        )?;
        let rows = stmt.query_map(params![session_id, event_type], |row| {
            row.get::<_, String>(0)
        })?;
        decode_events(rows)
    }

    /// Everything recorded about one worker, from whichever session ran it, oldest
    /// first. How a worker from an earlier run of the app is put back together.
    pub fn worker_history(&self, worker_id: &str) -> Result<Vec<HarnessEvent>> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload FROM events WHERE stream_key = ?1 ORDER BY id")?;
        let rows = stmt.query_map(params![worker_id], |row| row.get::<_, String>(0))?;
        decode_events(rows)
    }

    pub fn replay(&self, session_id: &str) -> Result<Vec<HarnessEvent>> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload FROM events WHERE session_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0))?;
        decode_events(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_session() -> Store {
        let store = Store::in_memory().unwrap();
        store
            .create_session("s1", Some("test"), "/tmp/project")
            .unwrap();
        store
    }

    #[test]
    fn records_and_replays_events() {
        let store = store_with_session();
        let event = HarnessEvent::AssistantText {
            run_id: "r1".into(),
            text: "hello".into(),
            partial: false,
        };
        store.append_event("s1", &event).unwrap();

        let replayed = store.replay("s1").unwrap();
        assert_eq!(replayed, vec![event]);
    }

    #[test]
    fn rolls_usage_up_per_provider() {
        let store = store_with_session();
        store
            .create_run("r1", "s1", "planner", "claude", Some("opus"), "readonly")
            .unwrap();
        store
            .create_run("r2", "s1", "tester", "codex", None, "readonly")
            .unwrap();

        let claude_usage = Usage {
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 15_105,
            cache_read_input_tokens: 18_766,
        };
        store
            .record_usage(
                "s1",
                "r1",
                "claude",
                Some("opus"),
                &claude_usage,
                Some(0.06),
            )
            .unwrap();
        store
            .record_usage(
                "s1",
                "r2",
                "codex",
                None,
                &Usage {
                    input_tokens: 5,
                    output_tokens: 7,
                    ..Default::default()
                },
                None,
            )
            .unwrap();

        let window = store.usage_window(3600).unwrap();
        assert_eq!(window.len(), 2);

        let claude = window.iter().find(|p| p.provider == "claude").unwrap();
        assert_eq!(claude.usage.output_tokens, 20);
        // The floor is the number worth watching, so make sure it survives the round trip.
        assert_eq!(claude.usage.cache_creation_input_tokens, 15_105);
        assert_eq!(claude.usage.total_input(), 10 + 15_105 + 18_766);
        assert_eq!(claude.runs, 1);

        let session_total = store.session_usage("s1").unwrap();
        assert_eq!(session_total.runs, 2);
        assert_eq!(session_total.usage.output_tokens, 27);
    }

    #[test]
    fn usage_window_excludes_older_rows() {
        let store = store_with_session();
        store
            .create_run("r1", "s1", "planner", "claude", None, "readonly")
            .unwrap();
        store
            .record_usage(
                "s1",
                "r1",
                "claude",
                None,
                &Usage {
                    output_tokens: 1,
                    ..Default::default()
                },
                None,
            )
            .unwrap();

        // Backdate it past the window.
        store
            .conn
            .execute("UPDATE usage SET at = at - 7200", [])
            .unwrap();
        assert!(store.usage_window(3600).unwrap().is_empty());
        // ...but it still counts toward the session total.
        assert_eq!(store.session_usage("s1").unwrap().runs, 1);
    }

    #[test]
    fn usage_is_broken_down_by_role_biggest_first() {
        let store = store_with_session();
        for (run, role, read) in [("h", "orchestrator", 50_000), ("w", "builder", 2_000)] {
            store
                .create_run(run, "s1", role, "claude", None, "readonly")
                .unwrap();
            for _ in 0..2 {
                store
                    .record_usage(
                        "s1",
                        run,
                        "claude",
                        None,
                        &Usage {
                            input_tokens: 10,
                            cache_read_input_tokens: read,
                            ..Default::default()
                        },
                        None,
                    )
                    .unwrap();
            }
        }
        let rows = store.usage_by_role(3600).unwrap();
        assert_eq!(rows[0].provider, "orchestrator");
        assert_eq!(rows[0].usage.cache_read_input_tokens, 100_000);
        // Runs, not usage rows: the head agent records one per turn.
        assert_eq!(rows[0].runs, 1);
        assert_eq!(rows[1].provider, "builder");
    }

    #[test]
    fn round_trips_backend_session_id() {
        let store = store_with_session();
        store
            .create_run("r1", "s1", "planner", "claude", None, "readonly")
            .unwrap();
        assert_eq!(store.backend_session_id("r1").unwrap(), None);

        store.set_backend_session_id("r1", "abc-123").unwrap();
        assert_eq!(
            store.backend_session_id("r1").unwrap(),
            Some("abc-123".into())
        );
    }

    #[test]
    fn finds_only_the_latest_harness_head_session_for_a_project() {
        let store = store_with_session();
        store
            .create_run("worker", "s1", "builder", "claude", None, "worktree")
            .unwrap();
        store
            .set_backend_session_id("worker", "worker-session")
            .unwrap();
        store
            .create_run("head", "s1", "orchestrator", "claude", None, "readonly")
            .unwrap();
        store
            .set_backend_session_id("head", "head-session")
            .unwrap();

        assert_eq!(
            store
                .latest_orchestrator_backend_session("/tmp/project")
                .unwrap(),
            Some("head-session".into())
        );
        assert_eq!(
            store
                .latest_orchestrator_backend_session("/tmp/other")
                .unwrap(),
            None
        );

        // A new conversation: nothing of the head's is resumable any more, and a worker's
        // conversation (kept for sending its change back) is left alone.
        store.forget_orchestrator_sessions("/tmp/project").unwrap();
        assert_eq!(
            store
                .latest_orchestrator_backend_session("/tmp/project")
                .unwrap(),
            None
        );
        assert_eq!(
            store.backend_session_id("worker").unwrap(),
            Some("worker-session".into())
        );
    }

    #[test]
    fn one_unreadable_row_does_not_cost_the_chat_history() {
        let store = store_with_session();
        let said = HarnessEvent::UserMessage {
            run_id: "head".into(),
            text: "hello".into(),
            attachments: Vec::new(),
        };
        store.append_event("s1", &said).unwrap();
        // A row from another build: a type this one knows, with a shape it doesn't.
        store
            .conn
            .execute(
                "INSERT INTO events (session_id, stream_key, at, payload)
                 VALUES ('s1', 'head', 0, '{\"type\":\"user_message\",\"text\":42}')",
                [],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO events (session_id, stream_key, at, payload)
                 VALUES ('s1', 'head', 0, 'not json at all')",
                [],
            )
            .unwrap();
        assert_eq!(
            store.project_history("/tmp/project", 10).unwrap(),
            vec![said.clone()]
        );
        assert_eq!(store.replay("s1").unwrap(), vec![said]);
        // A cut-off payload is not valid JSON at all, which SQLite's json functions
        // would otherwise raise as an error for the whole query.
        assert_eq!(store.latest_head_context("/tmp/project").unwrap(), None);
    }

    #[test]
    fn the_latest_head_session_wins_a_tie_on_the_clock() {
        let store = store_with_session();
        for (run, backend) in [("head-1", "older"), ("head-2", "newer")] {
            store
                .create_run(run, "s1", "orchestrator", "claude", None, "readonly")
                .unwrap();
            store.set_backend_session_id(run, backend).unwrap();
        }
        // Started within the same second, as a quick restart does.
        store
            .conn
            .execute("UPDATE runs SET started_at = 1000", [])
            .unwrap();
        assert_eq!(
            store
                .latest_orchestrator_backend_session("/tmp/project")
                .unwrap(),
            Some("newer".into())
        );
    }

    #[test]
    fn a_second_connection_waits_for_the_first_ones_write() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("harness.db");
        let first = Store::open(&db).unwrap();
        first.create_session("s1", None, "/p").unwrap();
        let second = Store::open(&db).unwrap();

        first.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        first
            .conn
            .execute(
                "INSERT INTO sessions (id, project_root, created_at) VALUES ('s2', '/p', 0)",
                [],
            )
            .unwrap();
        let writer = std::thread::spawn(move || {
            // Holds the write lock a moment, then lets go.
            std::thread::sleep(std::time::Duration::from_millis(300));
            first.conn.execute_batch("COMMIT").unwrap();
        });
        // The app and the CLI can share one file. rusqlite's default busy timeout is
        // what makes this wait rather than fail at once with "database is locked".
        second.create_session("s3", None, "/p").unwrap();
        writer.join().unwrap();
    }
}
