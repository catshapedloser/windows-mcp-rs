//! Persistent Goal Mode Store (Cycle 4 Pillar #1 & Gauntlet #6).
//!
//! Backed by real SQLite WAL (`PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL`)
//! on macOS (`rusqlite` against system libsqlite3) and an fsync-backed atomic WAL
//! JSONL store on Linux/Windows so all three OS targets share identical crash-resume
//! semantics with zero extra build dependencies.

#![forbid(unsafe_code)]

use super::task_state::{PlanStep, TaskMachine, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalTrigger {
    Start(String),
    Resume,
    Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalRecord {
    pub goal_id: String,
    pub title: String,
    pub status: String,
    pub pause_reason: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub completed_steps: usize,
    pub total_steps: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredStep {
    pub seq: usize,
    pub step_id: String,
    pub title: String,
    pub depends_on: Vec<String>,
    pub requires_mutation: bool,
    pub completed: bool,
    pub receipt: Option<String>,
    pub completed_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredGoalSummary {
    pub goal_id: String,
    pub title: String,
    pub status: String,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub duration_s: u64,
    pub updated_ms: u64,
    pub artifact_path: Option<String>,
    pub replay_trace_path: Option<String>,
    pub has_irreversible_steps: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentGoalRow {
    pub goal_id: String,
    pub label: String,
    pub badge: String,
    pub can_reveal: bool,
    pub can_zero_token_replay: bool,
    pub replay_needs_countdown: bool,
}

pub fn is_safe_goal_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_safe_reveal_path(p: &str) -> bool {
    let t = p.trim();
    if t.is_empty() || t.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return false;
    }
    let is_abs = t.starts_with('/')
        || t.starts_with("\\\\")
        || (t.len() >= 3
            && t.as_bytes()[0].is_ascii_alphabetic()
            && t.as_bytes()[1] == b':'
            && (t.as_bytes()[2] == b'\\' || t.as_bytes()[2] == b'/'));
    if !is_abs {
        return false;
    }
    !t.split(|c| c == '/' || c == '\\').any(|seg| seg == "..")
}

fn format_recent_dur(s: u64) -> String {
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m{:02}s", s / 60, s % 60)
    }
}

fn clamp_recent_title(t: &str, max_c: usize) -> String {
    let flat: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_c {
        flat
    } else {
        let mut s: String = flat.chars().take(max_c.saturating_sub(3)).collect();
        s.push_str("...");
        s
    }
}

/// Projects finished goal records into bounded idle-only drawer rows (`UF-13`).
/// Returns empty when `has_active_goal == true` so active goals stay uncluttered.
pub fn build_recent_goal_drawer(
    records: &[StoredGoalSummary],
    has_active_goal: bool,
    limit: usize,
) -> Vec<RecentGoalRow> {
    if has_active_goal {
        return Vec::new();
    }
    let mut finished: Vec<&StoredGoalSummary> = records
        .iter()
        .filter(|r| matches!(r.status.as_str(), "succeeded" | "failed" | "stopped"))
        .collect();
    finished.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));

    finished
        .into_iter()
        .take(limit.clamp(1, 5))
        .map(|r| {
            let badge = match r.status.as_str() {
                "succeeded" => "Done",
                "stopped" => "Stopped",
                _ => "Failed",
            };
            let title = clamp_recent_title(&r.title, 34);
            let label = format!(
                "{title} ({}/{} | {})",
                r.completed_steps,
                r.total_steps,
                format_recent_dur(r.duration_s)
            );
            let can_reveal = r
                .artifact_path
                .as_deref()
                .is_some_and(is_safe_reveal_path);
            let can_zero_token_replay = r.status == "succeeded"
                && r.completed_steps == r.total_steps
                && r.total_steps > 0
                && is_safe_goal_id(&r.goal_id)
                && r.replay_trace_path
                    .as_deref()
                    .is_some_and(is_safe_reveal_path);
            RecentGoalRow {
                goal_id: r.goal_id.clone(),
                label,
                badge: badge.to_owned(),
                can_reveal,
                can_zero_token_replay,
                replay_needs_countdown: can_zero_token_replay && r.has_irreversible_steps,
            }
        })
        .collect()
}

/// Projects stored Goal Mode steps into `UF-22` editable steps while marking
/// sealed completed prefixes immutable (`StepStatus::SealedDone`).
pub fn to_editable_steps(
    steps: &[StoredStep],
    sealed_count: usize,
) -> Vec<super::goal_editor::EditableStep> {
    let mut active_marked = false;
    steps
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let status = if idx < sealed_count || s.completed {
                super::goal_editor::StepStatus::SealedDone
            } else if !active_marked {
                active_marked = true;
                super::goal_editor::StepStatus::Active
            } else {
                super::goal_editor::StepStatus::Pending
            };
            super::goal_editor::EditableStep {
                step_id: s.step_id.clone(),
                title: s.title.clone(),
                depends_on: s.depends_on.clone(),
                status,
            }
        })
        .collect()
}

/// Converts a paused or failed Goal Mode state into a plain-English, redacted
/// `UF-23` Failure Autopsy & One-Click Self-Repair Card matching the iPhone
/// `RemoteFailureAutopsy` wire schema.
pub fn diagnose_goal_failure(
    error_code: &str,
    pause_or_error_message: &str,
    committing_step: bool,
    tool_name: Option<&str>,
    step_index: usize,
) -> super::failure_autopsy::FailureAutopsyCard {
    super::failure_autopsy::diagnose_failure(&super::failure_autopsy::FailureContext {
        error_code,
        raw_message: pause_or_error_message,
        committing_step,
        tool_name,
        step_index,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn status_to_str(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Planning => "planning",
        TaskStatus::Running => "running",
        TaskStatus::AwaitingInput => "awaiting_input",
        TaskStatus::Interrupted => "interrupted",
        TaskStatus::Succeeded => "succeeded",
        TaskStatus::Failed => "failed",
        TaskStatus::Stopped => "stopped",
    }
}

pub fn str_to_status(s: &str) -> TaskStatus {
    match s {
        "planning" => TaskStatus::Planning,
        "running" => TaskStatus::Running,
        "awaiting_input" => TaskStatus::AwaitingInput,
        "interrupted" => TaskStatus::Interrupted,
        "succeeded" => TaskStatus::Succeeded,
        "failed" => TaskStatus::Failed,
        "stopped" => TaskStatus::Stopped,
        _ => TaskStatus::Running,
    }
}

/// Detects natural spoken or typed Goal Mode phrases without colliding with
/// ordinary single-turn requests.
pub fn detect_goal_trigger(utterance: &str) -> Option<GoalTrigger> {
    let trimmed = utterance.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "resume goal" | "resume my goal" | "continue goal" | "continue the goal" | "resume the goal"
    ) {
        return Some(GoalTrigger::Resume);
    }
    if matches!(
        lower.as_str(),
        "goal status" | "show goal" | "show goal status" | "how is the goal going"
    ) {
        return Some(GoalTrigger::Status);
    }
    for prefix in [
        "complete this goal:",
        "complete this goal",
        "make this task a goal:",
        "make this task a goal",
        "run as a goal:",
        "run as a goal",
        "track this as a goal:",
        "track this as a goal",
    ] {
        if lower.starts_with(prefix) {
            let rest = trimmed[prefix.len()..].trim().trim_start_matches([':', '-', ' ']);
            let title = if rest.is_empty() { trimmed.to_owned() } else { rest.to_owned() };
            return Some(GoalTrigger::Start(title));
        }
    }
    None
}

#[cfg(unix)]
fn enforce_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn enforce_0600(_path: &Path) {}

#[cfg(target_os = "macos")]
mod backend {
    use super::*;
    use rusqlite::{params, Connection, OptionalExtension};

    pub struct GoalStore {
        path: PathBuf,
        conn: Connection,
    }

    impl GoalStore {
        pub fn open(path: &Path) -> Result<Self, String> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let conn = Connection::open(path).map_err(|e| e.to_string())?;
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = FULL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;
                 CREATE TABLE IF NOT EXISTS goals (
                     goal_id TEXT PRIMARY KEY,
                     title TEXT NOT NULL,
                     status TEXT NOT NULL,
                     pause_reason TEXT,
                     created_ms INTEGER NOT NULL,
                     updated_ms INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS goal_steps (
                     goal_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     step_id TEXT NOT NULL,
                     title TEXT NOT NULL,
                     deps_json TEXT NOT NULL,
                     requires_mutation INTEGER NOT NULL,
                     completed INTEGER NOT NULL DEFAULT 0,
                     receipt TEXT,
                     completed_ms INTEGER,
                     PRIMARY KEY (goal_id, seq),
                     UNIQUE (goal_id, step_id),
                     FOREIGN KEY (goal_id) REFERENCES goals(goal_id) ON DELETE CASCADE
                 );",
            )
            .map_err(|e| e.to_string())?;
            enforce_0600(path);
            let wal = PathBuf::from(format!("{}-wal", path.display()));
            let shm = PathBuf::from(format!("{}-shm", path.display()));
            enforce_0600(&wal);
            enforce_0600(&shm);
            Ok(Self {
                path: path.to_path_buf(),
                conn,
            })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn create_goal_from_machine(
            &mut self,
            goal_id: &str,
            title: &str,
            machine: &TaskMachine,
        ) -> Result<GoalRecord, String> {
            if goal_id.trim().is_empty() {
                return Err("goal_id must not be empty".into());
            }
            if machine.steps().is_empty() {
                return Err("goal requires at least one validated plan step".into());
            }
            let ts = now_ms();
            let status = status_to_str(machine.status());
            let tx = self.conn.transaction().map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO goals (goal_id, title, status, pause_reason, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?4)
                 ON CONFLICT(goal_id) DO UPDATE SET title = excluded.title, updated_ms = excluded.updated_ms",
                params![goal_id, title, status, ts as i64],
            )
            .map_err(|e| e.to_string())?;
            for (seq, step) in machine.steps().iter().enumerate() {
                let deps_json = serde_json::to_string(&step.depends_on).map_err(|e| e.to_string())?;
                let comp = if step.completed { 1i64 } else { 0i64 };
                let comp_ms = if step.completed { Some(ts as i64) } else { None };
                tx.execute(
                    "INSERT OR IGNORE INTO goal_steps
                     (goal_id, seq, step_id, title, deps_json, requires_mutation, completed, receipt, completed_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        goal_id,
                        seq as i64,
                        step.id,
                        step.title,
                        deps_json,
                        if step.requires_mutation { 1i64 } else { 0i64 },
                        comp,
                        step.receipt,
                        comp_ms
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
            enforce_0600(&self.path);
            self.load_goal_record(goal_id)
        }

        /// Atomically marks one step complete. Returns `Ok(true)` if transitioned from
        /// pending -> completed, or `Ok(false)` if already completed (strictly idempotent).
        pub fn record_step_complete(
            &mut self,
            goal_id: &str,
            step_id: &str,
            receipt: &str,
        ) -> Result<bool, String> {
            if receipt.trim().is_empty() {
                return Err("step completion requires a non-empty receipt".into());
            }
            let ts = now_ms() as i64;
            let tx = self.conn.transaction().map_err(|e| e.to_string())?;
            let changed = tx
                .execute(
                    "UPDATE goal_steps
                     SET completed = 1, receipt = ?1, completed_ms = ?2
                     WHERE goal_id = ?3 AND step_id = ?4 AND completed = 0",
                    params![receipt.trim(), ts, goal_id, step_id],
                )
                .map_err(|e| e.to_string())?;
            if changed > 0 {
                tx.execute(
                    "UPDATE goals SET updated_ms = ?1 WHERE goal_id = ?2",
                    params![ts, goal_id],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
            Ok(changed > 0)
        }

        pub fn set_status(
            &mut self,
            goal_id: &str,
            status: TaskStatus,
            pause_reason: Option<&str>,
        ) -> Result<(), String> {
            let ts = now_ms() as i64;
            let updated = self
                .conn
                .execute(
                    "UPDATE goals SET status = ?1, pause_reason = ?2, updated_ms = ?3 WHERE goal_id = ?4",
                    params![status_to_str(status), pause_reason, ts, goal_id],
                )
                .map_err(|e| e.to_string())?;
            if updated == 0 {
                return Err(format!("unknown goal_id '{goal_id}'"));
            }
            Ok(())
        }

        pub fn load_goal_record(&self, goal_id: &str) -> Result<GoalRecord, String> {
            let row = self
                .conn
                .query_row(
                    "SELECT g.goal_id, g.title, g.status, g.pause_reason, g.created_ms, g.updated_ms,
                            COALESCE(SUM(CASE WHEN s.completed = 1 THEN 1 ELSE 0 END), 0),
                            COUNT(s.seq)
                     FROM goals g
                     LEFT JOIN goal_steps s ON s.goal_id = g.goal_id
                     WHERE g.goal_id = ?1
                     GROUP BY g.goal_id",
                    params![goal_id],
                    |r| {
                        Ok(GoalRecord {
                            goal_id: r.get(0)?,
                            title: r.get(1)?,
                            status: r.get(2)?,
                            pause_reason: r.get(3)?,
                            created_ms: r.get::<_, i64>(4)?.max(0) as u64,
                            updated_ms: r.get::<_, i64>(5)?.max(0) as u64,
                            completed_steps: r.get::<_, i64>(6)?.max(0) as usize,
                            total_steps: r.get::<_, i64>(7)?.max(0) as usize,
                        })
                    },
                )
                .optional()
                .map_err(|e| e.to_string())?;
            row.ok_or_else(|| format!("unknown goal_id '{goal_id}'"))
        }

        pub fn load_steps(&self, goal_id: &str) -> Result<Vec<StoredStep>, String> {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT seq, step_id, title, deps_json, requires_mutation, completed, receipt, completed_ms
                     FROM goal_steps WHERE goal_id = ?1 ORDER BY seq ASC",
                )
                .map_err(|e| e.to_string())?;
            let iter = stmt
                .query_map(params![goal_id], |r| {
                    let deps_raw: String = r.get(3)?;
                    let depends_on: Vec<String> =
                        serde_json::from_str(&deps_raw).unwrap_or_default();
                    Ok(StoredStep {
                        seq: r.get::<_, i64>(0)?.max(0) as usize,
                        step_id: r.get(1)?,
                        title: r.get(2)?,
                        depends_on,
                        requires_mutation: r.get::<_, i64>(4)? != 0,
                        completed: r.get::<_, i64>(5)? != 0,
                        receipt: r.get(6)?,
                        completed_ms: r.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
                    })
                })
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for item in iter {
                out.push(item.map_err(|e| e.to_string())?);
            }
            Ok(out)
        }

        pub fn list_active_goals(&self) -> Result<Vec<GoalRecord>, String> {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT g.goal_id, g.title, g.status, g.pause_reason, g.created_ms, g.updated_ms,
                            COALESCE(SUM(CASE WHEN s.completed = 1 THEN 1 ELSE 0 END), 0),
                            COUNT(s.seq)
                     FROM goals g
                     LEFT JOIN goal_steps s ON s.goal_id = g.goal_id
                     WHERE g.status NOT IN ('succeeded', 'stopped')
                     GROUP BY g.goal_id
                     ORDER BY g.updated_ms DESC",
                )
                .map_err(|e| e.to_string())?;
            let iter = stmt
                .query_map([], |r| {
                    Ok(GoalRecord {
                        goal_id: r.get(0)?,
                        title: r.get(1)?,
                        status: r.get(2)?,
                        pause_reason: r.get(3)?,
                        created_ms: r.get::<_, i64>(4)?.max(0) as u64,
                        updated_ms: r.get::<_, i64>(5)?.max(0) as u64,
                        completed_steps: r.get::<_, i64>(6)?.max(0) as usize,
                        total_steps: r.get::<_, i64>(7)?.max(0) as usize,
                    })
                })
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for item in iter {
                out.push(item.map_err(|e| e.to_string())?);
            }
            Ok(out)
        }

        pub fn list_finished_goals(&self, limit: usize) -> Result<Vec<GoalRecord>, String> {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT g.goal_id, g.title, g.status, g.pause_reason, g.created_ms, g.updated_ms,
                            COALESCE(SUM(CASE WHEN s.completed = 1 THEN 1 ELSE 0 END), 0),
                            COUNT(s.seq)
                     FROM goals g
                     LEFT JOIN goal_steps s ON s.goal_id = g.goal_id
                     WHERE g.status IN ('succeeded', 'failed', 'stopped')
                     GROUP BY g.goal_id
                     ORDER BY g.updated_ms DESC
                     LIMIT ?1",
                )
                .map_err(|e| e.to_string())?;
            let iter = stmt
                .query_map(params![limit.clamp(1, 20) as i64], |r| {
                    Ok(GoalRecord {
                        goal_id: r.get(0)?,
                        title: r.get(1)?,
                        status: r.get(2)?,
                        pause_reason: r.get(3)?,
                        created_ms: r.get::<_, i64>(4)?.max(0) as u64,
                        updated_ms: r.get::<_, i64>(5)?.max(0) as u64,
                        completed_steps: r.get::<_, i64>(6)?.max(0) as usize,
                        total_steps: r.get::<_, i64>(7)?.max(0) as usize,
                    })
                })
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for item in iter {
                out.push(item.map_err(|e| e.to_string())?);
            }
            Ok(out)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod backend {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;

    #[derive(Serialize, Deserialize)]
    struct GoalBundle {
        record: GoalRecord,
        steps: Vec<StoredStep>,
    }

    pub struct GoalStore {
        path: PathBuf,
        goals: BTreeMap<String, GoalBundle>,
    }

    impl GoalStore {
        pub fn open(path: &Path) -> Result<Self, String> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut goals = BTreeMap::new();
            if path.is_file() {
                let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                for line in raw.lines().filter(|l| !l.trim().is_empty()) {
                    if let Ok(bundle) = serde_json::from_str::<GoalBundle>(line) {
                        goals.insert(bundle.record.goal_id.clone(), bundle);
                    }
                }
            }
            Ok(Self {
                path: path.to_path_buf(),
                goals,
            })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        fn flush_atomic(&self) -> Result<(), String> {
            let tmp = self.path.with_extension("tmp");
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp).map_err(|e| e.to_string())?;
            for bundle in self.goals.values() {
                writeln!(file, "{}", serde_json::to_string(bundle).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            }
            file.sync_all().map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())?;
            enforce_0600(&self.path);
            Ok(())
        }

        pub fn create_goal_from_machine(
            &mut self,
            goal_id: &str,
            title: &str,
            machine: &TaskMachine,
        ) -> Result<GoalRecord, String> {
            if goal_id.trim().is_empty() {
                return Err("goal_id must not be empty".into());
            }
            if machine.steps().is_empty() {
                return Err("goal requires at least one validated plan step".into());
            }
            let ts = now_ms();
            if let Some(existing) = self.goals.get_mut(goal_id) {
                existing.record.title = title.to_owned();
                existing.record.updated_ms = ts;
                let rec = existing.record.clone();
                self.flush_atomic()?;
                return Ok(rec);
            }
            let steps: Vec<StoredStep> = machine
                .steps()
                .iter()
                .enumerate()
                .map(|(seq, s)| StoredStep {
                    seq,
                    step_id: s.id.clone(),
                    title: s.title.clone(),
                    depends_on: s.depends_on.clone(),
                    requires_mutation: s.requires_mutation,
                    completed: s.completed,
                    receipt: s.receipt.clone(),
                    completed_ms: s.completed.then_some(ts),
                })
                .collect();
            let completed_steps = steps.iter().filter(|s| s.completed).count();
            let record = GoalRecord {
                goal_id: goal_id.to_owned(),
                title: title.to_owned(),
                status: status_to_str(machine.status()).to_owned(),
                pause_reason: None,
                created_ms: ts,
                updated_ms: ts,
                completed_steps,
                total_steps: steps.len(),
            };
            self.goals.insert(
                goal_id.to_owned(),
                GoalBundle {
                    record: record.clone(),
                    steps,
                },
            );
            self.flush_atomic()?;
            Ok(record)
        }

        pub fn record_step_complete(
            &mut self,
            goal_id: &str,
            step_id: &str,
            receipt: &str,
        ) -> Result<bool, String> {
            if receipt.trim().is_empty() {
                return Err("step completion requires a non-empty receipt".into());
            }
            let Some(bundle) = self.goals.get_mut(goal_id) else {
                return Err(format!("unknown goal_id '{goal_id}'"));
            };
            let Some(step) = bundle.steps.iter_mut().find(|s| s.step_id == step_id) else {
                return Err(format!("unknown step_id '{step_id}'"));
            };
            if step.completed {
                return Ok(false);
            }
            let ts = now_ms();
            step.completed = true;
            step.receipt = Some(receipt.trim().to_owned());
            step.completed_ms = Some(ts);
            bundle.record.completed_steps = bundle.steps.iter().filter(|s| s.completed).count();
            bundle.record.updated_ms = ts;
            self.flush_atomic()?;
            Ok(true)
        }

        pub fn set_status(
            &mut self,
            goal_id: &str,
            status: TaskStatus,
            pause_reason: Option<&str>,
        ) -> Result<(), String> {
            let Some(bundle) = self.goals.get_mut(goal_id) else {
                return Err(format!("unknown goal_id '{goal_id}'"));
            };
            bundle.record.status = status_to_str(status).to_owned();
            bundle.record.pause_reason = pause_reason.map(str::to_owned);
            bundle.record.updated_ms = now_ms();
            self.flush_atomic()?;
            Ok(())
        }

        pub fn load_goal_record(&self, goal_id: &str) -> Result<GoalRecord, String> {
            self.goals
                .get(goal_id)
                .map(|b| b.record.clone())
                .ok_or_else(|| format!("unknown goal_id '{goal_id}'"))
        }

        pub fn load_steps(&self, goal_id: &str) -> Result<Vec<StoredStep>, String> {
            self.goals
                .get(goal_id)
                .map(|b| b.steps.clone())
                .ok_or_else(|| format!("unknown goal_id '{goal_id}'"))
        }

        pub fn list_active_goals(&self) -> Result<Vec<GoalRecord>, String> {
            let mut out: Vec<GoalRecord> = self
                .goals
                .values()
                .filter(|b| !matches!(b.record.status.as_str(), "succeeded" | "stopped"))
                .map(|b| b.record.clone())
                .collect();
            out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
            Ok(out)
        }

        pub fn list_finished_goals(&self, limit: usize) -> Result<Vec<GoalRecord>, String> {
            let mut out: Vec<GoalRecord> = self
                .goals
                .values()
                .filter(|b| matches!(b.record.status.as_str(), "succeeded" | "failed" | "stopped"))
                .map(|b| b.record.clone())
                .collect();
            out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
            out.truncate(limit.clamp(1, 20));
            Ok(out)
        }
    }
}

pub use backend::GoalStore;

fn extract_step_artifact(receipt: Option<&str>) -> Option<String> {
    let raw = receipt?.trim();
    if let Some(p) = raw.strip_prefix("artifact:") {
        let trimmed = p.trim();
        return is_safe_reveal_path(trimmed).then(|| trimmed.to_owned());
    }
    is_safe_reveal_path(raw).then(|| raw.to_owned())
}

fn compact_steps_for_goal(
    title: &str,
    steps: &[StoredStep],
    pinned_constraints: &[&str],
    chunk_size: usize,
) -> super::goal_compactor::CompactedGoalContext {
    let records: Vec<super::goal_compactor::GoalStepRecord> = steps
        .iter()
        .map(|s| super::goal_compactor::GoalStepRecord {
            seq: s.seq + 1,
            step_id: s.step_id.clone(),
            title: s.title.clone(),
            completed: s.completed,
            receipt: s.receipt.clone(),
            artifact_path: extract_step_artifact(s.receipt.as_deref()),
        })
        .collect();
    let mut compactor =
        super::goal_compactor::GoalMilestoneCompactor::new(title, pinned_constraints, chunk_size);
    compactor.compact(&records)
}

impl GoalStore {
    /// Builds a KV-prefix-stable 3-zone compacted goal resume context (`AF-28`)
    /// directly from durable `GoalStore` rows without mutating earlier milestones.
    pub fn compacted_resume_context(
        &self,
        goal_id: &str,
        pinned_constraints: &[&str],
        chunk_size: usize,
    ) -> Result<super::goal_compactor::CompactedGoalContext, String> {
        let record = self.load_goal_record(goal_id)?;
        let steps = self.load_steps(goal_id)?;
        Ok(compact_steps_for_goal(
            &record.title,
            &steps,
            pinned_constraints,
            chunk_size,
        ))
    }

    /// Exports a pure-ASCII, secret/path/IP/email-redacted Markdown run receipt (`UF-19`)
    /// directly from durable `GoalStore` rows and the live 7-day `WeeklySummary`.
    pub fn export_redacted_receipt_md(
        &self,
        goal_id: &str,
        weekly: &super::efficiency::WeeklySummary,
    ) -> Result<String, String> {
        let record = self.load_goal_record(goal_id)?;
        let steps = self.load_steps(goal_id)?;
        let owned_artifacts: Vec<String> = steps
            .iter()
            .filter_map(|s| extract_step_artifact(s.receipt.as_deref()))
            .collect();
        let artifact_refs: Vec<&str> = owned_artifacts.iter().map(String::as_str).collect();
        let duration_s = record.updated_ms.saturating_sub(record.created_ms) / 1000;
        Ok(super::efficiency::render_redacted_receipt_md(
            &record.title,
            &record.status,
            record.completed_steps,
            record.total_steps,
            duration_s,
            &artifact_refs,
            weekly,
        ))
    }

    /// Reconstructs an exact `TaskMachine` from persisted durable state and returns
    /// `(GoalRecord, TaskMachine, next_pending_step_index)`.
    pub fn resume_machine(&self, goal_id: &str) -> Result<(GoalRecord, TaskMachine, usize), String> {
        let record = self.load_goal_record(goal_id)?;
        let stored = self.load_steps(goal_id)?;
        let mut machine = TaskMachine::running();
        let plan: Vec<PlanStep> = stored
            .iter()
            .map(|s| PlanStep {
                id: s.step_id.clone(),
                title: s.title.clone(),
                depends_on: s.depends_on.clone(),
                requires_mutation: s.requires_mutation,
                completed: false,
                receipt: None,
            })
            .collect();
        machine.set_plan(plan)?;
        for s in &stored {
            if s.completed {
                let receipt = s.receipt.as_deref().unwrap_or("persisted");
                machine.complete_step(&s.step_id, receipt)?;
            }
        }
        let next_pending = stored
            .iter()
            .position(|s| !s.completed)
            .unwrap_or(stored.len());
        Ok((record, machine, next_pending))
    }

    /// Emits a compact `goal_progress` wire packet for Companion HUD / iPhone Duo (`UF-01`).
    pub fn progress_packet(
        &self,
        goal_id: &str,
        privacy_redactions: u64,
        can_undo: bool,
    ) -> Result<Value, String> {
        let record = self.load_goal_record(goal_id)?;
        let steps = self.load_steps(goal_id)?;
        let current_step = steps
            .iter()
            .find(|s| !s.completed)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "All steps complete".into());
        let recent: Vec<String> = steps
            .iter()
            .filter(|s| s.completed)
            .rev()
            .take(4)
            .map(|s| {
                let rcpt = s.receipt.as_deref().unwrap_or("done");
                format!("{}: {}", s.title, rcpt)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let compacted = compact_steps_for_goal(&record.title, &steps, &[], 10);
        let elapsed_s = now_ms().saturating_sub(record.created_ms) / 1000;
        let state = if record.pause_reason.is_some() || record.status == "interrupted" {
            "paused"
        } else if record.status == "succeeded" {
            "completed"
        } else if record.status == "stopped" {
            "stopped"
        } else {
            "running"
        };
        Ok(json!({
            "phase": "goal_progress",
            "goal_id": record.goal_id,
            "title": record.title,
            "step": record.completed_steps,
            "total": record.total_steps,
            "elapsed_s": elapsed_s,
            "state": state,
            "step_label": current_step,
            "pause_reason": record.pause_reason,
            "recent": recent,
            "privacy_redactions": privacy_redactions,
            "can_undo": can_undo,
            "compacted_steps_sealed": compacted.sealed_step_count,
            "compacted_prompt_chars": compacted.full_prompt.len(),
        }))
    }

    /// Loads finished goal receipts from durable storage and validates matching
    /// zero-token `LiteReplay` traces in `traces_dir` (`UF-13`).
    pub fn recent_completed_drawer(
        &self,
        traces_dir: &Path,
        has_active_goal: bool,
        limit: usize,
    ) -> Vec<RecentGoalRow> {
        if has_active_goal {
            return Vec::new();
        }
        let Ok(records) = self.list_finished_goals(limit.clamp(1, 5)) else {
            return Vec::new();
        };
        let mut summaries = Vec::with_capacity(records.len());
        for rec in records {
            let steps = self.load_steps(&rec.goal_id).unwrap_or_default();
            let artifact_path = steps.iter().rev().find_map(|s| {
                let raw = s.receipt.as_deref()?.trim();
                if let Some(p) = raw.strip_prefix("artifact:") {
                    let trimmed = p.trim();
                    return is_safe_reveal_path(trimmed).then(|| trimmed.to_owned());
                }
                is_safe_reveal_path(raw).then(|| raw.to_owned())
            });
            let (replay_trace_path, has_irreversible_steps) = if is_safe_goal_id(&rec.goal_id) {
                let candidate = traces_dir.join(format!("{}.jsonl", rec.goal_id));
                if candidate.is_file() {
                    match super::replay_trace::ReplayTrace::load_jsonl(&candidate) {
                        Ok(trace) if !trace.steps.is_empty() => (
                            Some(candidate.to_string_lossy().into_owned()),
                            trace.steps.iter().any(|st| st.irreversible),
                        ),
                        _ => (None, false),
                    }
                } else {
                    (None, false)
                }
            } else {
                (None, false)
            };
            summaries.push(StoredGoalSummary {
                goal_id: rec.goal_id,
                title: rec.title,
                status: rec.status,
                completed_steps: rec.completed_steps,
                total_steps: rec.total_steps,
                duration_s: rec.updated_ms.saturating_sub(rec.created_ms) / 1000,
                updated_ms: rec.updated_ms,
                artifact_path,
                replay_trace_path,
                has_irreversible_steps,
            });
        }
        build_recent_goal_drawer(&summaries, has_active_goal, limit)
    }
}

/// Executes deterministic Goal Mode worker steps up to `stop_after` (used by the
/// real `SIGKILL` crash-resume gauntlet CLI hook in `src/main.rs`).
pub fn run_stress_worker_step_loop(
    db_path: &Path,
    goal_id: &str,
    total_steps: usize,
    stop_after: Option<usize>,
    side_effect_log: &Path,
) -> Result<(usize, usize), String> {
    use std::io::Write;
    let mut store = GoalStore::open(db_path)?;
    if store.load_goal_record(goal_id).is_err() {
        let mut m = TaskMachine::running();
        let mut plan = Vec::with_capacity(total_steps);
        for i in 0..total_steps {
            let mut st = PlanStep::new(format!("s{i}"), format!("Step {}", i + 1), true);
            if i > 0 {
                st = st.with_deps([format!("s{}", i - 1)]);
            }
            plan.push(st);
        }
        m.set_plan(plan)?;
        store.create_goal_from_machine(goal_id, "Crash-resume gauntlet", &m)?;
    }
    let (_, mut machine, start_idx) = store.resume_machine(goal_id)?;
    let limit = stop_after.unwrap_or(total_steps).min(total_steps);
    let mut executed_now = 0usize;
    let mut log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(side_effect_log)
        .map_err(|e| e.to_string())?;
    for i in start_idx..limit {
        let sid = format!("s{i}");
        let rcpt = format!("committed-{sid}");
        if store.record_step_complete(goal_id, &sid, &rcpt)? {
            writeln!(log_file, "{sid}").map_err(|e| e.to_string())?;
            log_file.sync_all().map_err(|e| e.to_string())?;
            machine.complete_step(&sid, rcpt)?;
            executed_now += 1;
        }
    }
    let rec = store.load_goal_record(goal_id)?;
    if rec.completed_steps >= total_steps {
        let _ = machine.assess_and_complete("changed", true, None);
        store.set_status(goal_id, TaskStatus::Succeeded, None)?;
    }
    Ok((rec.completed_steps, executed_now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_wal_goal_store_persists_60_steps_and_resumes_idempotently_at_step_31() {
        let td = std::env::temp_dir().join(format!("wmcp-goal-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let db = td.join("goals.db");

        let mut plan = Vec::with_capacity(60);
        for i in 0..60usize {
            let mut s = PlanStep::new(format!("s{i}"), format!("Goal step {}", i + 1), true);
            if i > 0 {
                s = s.with_deps([format!("s{}", i - 1)]);
            }
            plan.push(s);
        }

        {
            let mut store = GoalStore::open(&db).expect("open goal store");
            let mut m = TaskMachine::running();
            m.set_plan(plan).unwrap();
            let rec = store
                .create_goal_from_machine("g60", "60-step endurance", &m)
                .unwrap();
            assert_eq!(rec.total_steps, 60);
            assert_eq!(rec.completed_steps, 0);

            for i in 0..30usize {
                assert!(store
                    .record_step_complete("g60", &format!("s{i}"), &format!("rcpt-{i}"))
                    .unwrap());
            }
            // Idempotent re-record of an already committed step must return false.
            assert!(!store
                .record_step_complete("g60", "s15", "dup-rcpt")
                .unwrap());
            store
                .set_status("g60", TaskStatus::Interrupted, Some("Waiting for reconnect"))
                .unwrap();
            let pkt = store.progress_packet("g60", 3, true).unwrap();
            assert_eq!(pkt["phase"], "goal_progress");
            assert_eq!(pkt["step"], 30);
            assert_eq!(pkt["total"], 60);
            assert_eq!(pkt["state"], "paused");
            assert_eq!(pkt["pause_reason"], "Waiting for reconnect");
            assert_eq!(pkt["privacy_redactions"], 3);
            assert_eq!(pkt["recent"].as_array().unwrap().len(), 4);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "goal store must be 0600");
        }

        // Reopen cleanly from disk and resume strictly at step index 30 (Step 31).
        let mut store2 = GoalStore::open(&db).expect("reopen goal store");
        let active = store2.list_active_goals().unwrap();
        assert_eq!(active.len(), 1);
        let (rec, mut resumed_machine, next_idx) = store2.resume_machine("g60").unwrap();
        assert_eq!(rec.completed_steps, 30);
        assert_eq!(next_idx, 30);
        assert_eq!(
            resumed_machine.steps().iter().filter(|s| s.completed).count(),
            30
        );

        for i in next_idx..60usize {
            assert!(store2
                .record_step_complete("g60", &format!("s{i}"), &format!("rcpt-{i}"))
                .unwrap());
            resumed_machine
                .complete_step(&format!("s{i}"), format!("rcpt-{i}"))
                .unwrap();
        }
        assert_eq!(
            resumed_machine.assess_and_complete("changed", true, None),
            crate::pilot::task_state::AssessorVerdict::Approved
        );
        store2.set_status("g60", TaskStatus::Succeeded, None).unwrap();
        assert!(store2.list_active_goals().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn natural_goal_triggers_parse_start_resume_and_status() {
        assert_eq!(
            detect_goal_trigger("complete this goal: organize Q4 invoices"),
            Some(GoalTrigger::Start("organize Q4 invoices".into()))
        );
        assert_eq!(
            detect_goal_trigger("make this task a goal clean downloads"),
            Some(GoalTrigger::Start("clean downloads".into()))
        );
        assert_eq!(detect_goal_trigger("resume goal"), Some(GoalTrigger::Resume));
        assert_eq!(detect_goal_trigger("goal status"), Some(GoalTrigger::Status));
        assert_eq!(detect_goal_trigger("open Notes and write hello"), None);
    }

    #[test]
    fn recent_completed_drawer_hides_during_active_goal_and_gates_zero_token_replay() {
        let td = std::env::temp_dir().join(format!("wmcp-goal-drawer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let db = td.join("goals.db");
        let traces = td.join("traces");
        std::fs::create_dir_all(&traces).unwrap();

        let mut store = GoalStore::open(&db).unwrap();
        let mut m1 = TaskMachine::running();
        m1.set_plan(vec![PlanStep::new("s0", "Export Q4 report", true)]).unwrap();
        store.create_goal_from_machine("g_ok", "Export Q4 report", &m1).unwrap();
        store
            .record_step_complete("g_ok", "s0", "artifact:/tmp/q4_report.docx")
            .unwrap();
        m1.complete_step("s0", "artifact:/tmp/q4_report.docx").unwrap();
        assert_eq!(
            m1.assess_and_complete("changed", true, None),
            crate::pilot::task_state::AssessorVerdict::Approved
        );
        store.set_status("g_ok", TaskStatus::Succeeded, None).unwrap();

        let trace = super::super::replay_trace::ReplayTrace::from_verified_machine(
            "g_ok",
            "Export Q4 report",
            &m1,
            &[("s0".into(), "Click".into(), json!({"label": 1}), true)],
        )
        .unwrap();
        trace.save_jsonl_0600(&traces.join("g_ok.jsonl")).unwrap();

        let mut m2 = TaskMachine::running();
        m2.set_plan(vec![PlanStep::new("s0", "Cleanup scratch", true)]).unwrap();
        store.create_goal_from_machine("g_stopped", "Cleanup scratch", &m2).unwrap();
        store.set_status("g_stopped", TaskStatus::Stopped, None).unwrap();

        assert!(store.recent_completed_drawer(&traces, true, 5).is_empty());

        let rows = store.recent_completed_drawer(&traces, false, 5);
        assert_eq!(rows.len(), 2);
        let ok_row = rows.iter().find(|r| r.goal_id == "g_ok").unwrap();
        assert_eq!(ok_row.badge, "Done");
        assert!(ok_row.can_reveal);
        assert!(ok_row.can_zero_token_replay);
        assert!(ok_row.replay_needs_countdown);
        assert!(ok_row.label.chars().count() <= 56);

        let stopped_row = rows.iter().find(|r| r.goal_id == "g_stopped").unwrap();
        assert_eq!(stopped_row.badge, "Stopped");
        assert!(!stopped_row.can_zero_token_replay);

        assert!(!is_safe_reveal_path("/tmp/../etc/passwd"));
        assert!(!is_safe_reveal_path("relative/path.txt"));
        assert!(!is_safe_goal_id("../escape"));

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn compacted_resume_context_and_progress_packet_seal_durable_milestones() {
        let td = std::env::temp_dir().join(format!("wmcp-goal-compact-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let db = td.join("goals.db");

        let mut plan = Vec::with_capacity(25);
        for i in 0..25usize {
            let mut s = PlanStep::new(format!("s{i}"), format!("Audit batch item {}", i + 1), true);
            if i > 0 {
                s = s.with_deps([format!("s{}", i - 1)]);
            }
            plan.push(s);
        }
        let mut store = GoalStore::open(&db).unwrap();
        let mut m = TaskMachine::running();
        m.set_plan(plan).unwrap();
        store
            .create_goal_from_machine("g_compact", "Audit 25 ledger items", &m)
            .unwrap();
        for i in 0..23usize {
            let rcpt = if i == 9 {
                "artifact:/tmp/ledger_chunk_1.csv".to_owned()
            } else {
                format!("verified-row-{i}")
            };
            assert!(store
                .record_step_complete("g_compact", &format!("s{i}"), &rcpt)
                .unwrap());
        }

        let ctx = store
            .compacted_resume_context("g_compact", &["Never send without countdown"], 10)
            .unwrap();
        assert_eq!(ctx.sealed_step_count, 20);
        assert_eq!(ctx.live_step_count, 5);
        assert_eq!(ctx.done_step_ids.len(), 23);
        assert!(ctx.full_prompt.contains("[MILESTONE M1 steps 1..=10]"));
        assert!(ctx.full_prompt.contains("[MILESTONE M2 steps 11..=20]"));
        assert!(ctx.full_prompt.contains("/tmp/ledger_chunk_1.csv"));
        assert!(ctx.full_prompt.contains("Never send without countdown"));

        let pkt = store.progress_packet("g_compact", 0, true).unwrap();
        assert_eq!(pkt["compacted_steps_sealed"], 20);
        assert!(pkt["compacted_prompt_chars"].as_u64().unwrap_or(0) > 0);

        let weekly = super::super::efficiency::WeeklyEfficiencyLedger::default().summarize();
        let md = store.export_redacted_receipt_md("g_compact", &weekly).unwrap();
        assert!(md.starts_with("# CircuitPaw Pilot Receipt: Audit 25 ledger items"));
        assert!(md.contains("23/25 steps"));
        assert!(md.contains("/tmp/ledger_chunk_1.csv"));
        assert!(md.is_ascii());

        let _ = std::fs::remove_dir_all(&td);
    }
}
