//! One-Tap Goal Recipe Pinning & Local Schedule Cards (`UF-25`).
//!
//! Bridges `AF-22` (`macro_miner.rs::DistilledMacro`) and `crate::scheduler`
//! (`ScheduledJob`):
//! - Pins proven, non-quarantined zero-token macros as up to 16 named 1-tap cards
//!   synced across Mac (`GoalTimeline.swift`), iPhone Duo (`PilotHubPanel.swift`),
//!   and Apple Watch (`PilotWatchApp.swift`, `<= 512 B` pure-ASCII ActivityKit JSON).
//! - Validates typed slot arguments (`text`, `email`, `file_path`, `url_path`) fail-closed.
//! - Hard safety wall: recipes with ANY `Committing` step (`requires_confirm_at.is_some()`)
//!   are allowed for 1-tap interactive launch (with mandatory countdown barrier),
//!   and FAIL-CLOSED BLOCKED from unattended recurring scheduling.
//! - Persists atomically to `<cfg_dir>/goal-recipes.json` (`0600` on Unix, symlink-refused,
//!   RAM-only when zero-retention is active).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MAX_PINNED_RECIPES: usize = 16;
pub const MAX_TITLE_CHARS: usize = 48;
pub const MAX_SLOT_VAL_CHARS: usize = 160;
pub const MIN_SCHEDULE_INTERVAL_SECS: u64 = 60;
pub const MAX_SCHEDULE_INTERVAL_SECS: u64 = 86_400;
pub const MAX_MIRROR_JSON_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    Text,
    Email,
    FilePath,
    UrlPath,
}

impl From<super::macro_miner::SlotKind> for SlotKind {
    fn from(k: super::macro_miner::SlotKind) -> Self {
        match k {
            super::macro_miner::SlotKind::Text => Self::Text,
            super::macro_miner::SlotKind::Email => Self::Email,
            super::macro_miner::SlotKind::FilePath => Self::FilePath,
            super::macro_miner::SlotKind::UrlPath => Self::UrlPath,
        }
    }
}

impl SlotKind {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "email" => Some(Self::Email),
            "file_path" | "filepath" => Some(Self::FilePath),
            "url_path" | "urlpath" => Some(Self::UrlPath),
            _ => None,
        }
    }
}

/// Strictly Pip trans palette (`pilotSky` / `pilotViolet`). Zero yellow/amber/orange.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaletteToken {
    #[serde(rename = "pilotSky")]
    PilotSky,
    #[serde(rename = "pilotViolet")]
    PilotViolet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroSource {
    pub macro_id: usize,
    pub support: usize,
    pub quarantined: bool,
    pub slot_kinds: Vec<SlotKind>,
    pub requires_confirm_at: Option<usize>,
    pub step_count: usize,
}

impl MacroSource {
    pub fn from_distilled(m: &super::macro_miner::DistilledMacro) -> Self {
        Self {
            macro_id: m.id,
            support: m.support,
            quarantined: m.quarantined,
            slot_kinds: m.slot_kinds.iter().copied().map(SlotKind::from).collect(),
            requires_confirm_at: m.requires_confirm_at,
            step_count: m.steps.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedRecipeCard {
    pub recipe_id: String,
    pub title: String,
    pub macro_id: usize,
    #[serde(default)]
    pub slot_kinds: Vec<SlotKind>,
    #[serde(default)]
    pub bound_schedule_slots: Vec<String>,
    #[serde(default)]
    pub requires_confirm_at: Option<usize>,
    #[serde(default)]
    pub schedule_interval_secs: Option<u64>,
    #[serde(default)]
    pub schedule_enabled: bool,
    #[serde(default)]
    pub quarantined: bool,
    pub palette: PaletteToken,
    #[serde(default)]
    pub pinned_at_ms: u64,
    #[serde(default)]
    pub run_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum PinError {
    QuarantinedMacroBlocked,
    UnverifiedZeroSupportMacro,
    EmptyStepsMacro,
    InvalidTitle,
    DuplicateRecipeId,
    RecipeLimitReached,
    CommittingRecipeCannotAutoSchedule,
    MissingBoundSlotsForSchedule,
    InvalidScheduleInterval,
    SlotCountMismatch { expected: usize, got: usize },
    InvalidSlotValue { index: usize, reason: &'static str },
    MirrorJsonTooLarge { bytes: usize, max: usize },
    RecipeNotFound,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecipeLaunchPlan {
    pub recipe_id: String,
    pub macro_id: usize,
    pub validated_slots: Vec<String>,
    pub requires_confirm_at: Option<usize>,
    pub zero_token_replay: bool,
    pub mirror_json: String,
}

pub fn sanitize_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars().take(32) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

fn sanitize_ascii_title(raw: &str) -> Result<String, PinError> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(PinError::InvalidTitle);
    }
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() || !collapsed.is_ascii() {
        return Err(PinError::InvalidTitle);
    }
    Ok(collapsed.chars().take(MAX_TITLE_CHARS).collect())
}

pub fn validate_slot_value(kind: SlotKind, raw: &str) -> Result<String, &'static str> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("control_chars_rejected");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SLOT_VAL_CHARS {
        return Err("empty_or_oversized_slot");
    }
    match kind {
        SlotKind::Text => Ok(trimmed.to_string()),
        SlotKind::Email => {
            if trimmed.contains(char::is_whitespace) {
                return Err("whitespace_in_email");
            }
            let Some((user, domain)) = trimmed.split_once('@') else {
                return Err("missing_at_sign");
            };
            if user.is_empty()
                || domain.is_empty()
                || !domain.contains('.')
                || domain.starts_with('.')
                || domain.ends_with('.')
                || domain.contains('@')
            {
                return Err("malformed_email");
            }
            Ok(trimmed.to_string())
        }
        SlotKind::FilePath => {
            let low = trimmed.to_ascii_lowercase();
            if trimmed.contains("..")
                || trimmed.starts_with('/')
                || trimmed.starts_with('\\')
                || trimmed.starts_with('~')
                || low.contains("%2e%2e")
                || low.contains("%2f")
                || low.contains("%5c")
            {
                return Err("path_traversal_or_absolute_blocked");
            }
            if trimmed.contains(':') {
                return Err("drive_or_scheme_blocked");
            }
            Ok(trimmed.to_string())
        }
        SlotKind::UrlPath => {
            let low = trimmed.to_ascii_lowercase();
            if trimmed.contains(char::is_whitespace)
                || trimmed.contains("://")
                || trimmed.contains("..")
                || low.contains("%2e%2e")
                || low.contains("%2f")
                || low.contains("%5c")
                || trimmed.starts_with("//")
            {
                return Err("unsafe_url_path");
            }
            if low.starts_with("javascript:")
                || low.starts_with("data:")
                || low.starts_with("file:")
            {
                return Err("unsafe_url_scheme");
            }
            Ok(trimmed.to_string())
        }
    }
}

fn escape_json_ascii(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(max_chars) {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

pub fn build_mirror_json(
    recipe_id: &str,
    title: &str,
    needs_cd: bool,
    runs: u64,
    max_bytes: usize,
) -> Result<String, PinError> {
    let title_esc = escape_json_ascii(title, MAX_TITLE_CHARS);
    let mirror_json = format!(
        "{{\"recipe_id\":\"{}\",\"title\":\"{}\",\"zero_tok\":true,\"countdown\":{},\"runs\":{}}}",
        recipe_id, title_esc, needs_cd, runs
    );
    if mirror_json.len() > max_bytes {
        return Err(PinError::MirrorJsonTooLarge {
            bytes: mirror_json.len(),
            max: max_bytes,
        });
    }
    Ok(mirror_json)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedRecipesFile {
    #[serde(default)]
    recipes: Vec<PinnedRecipeCard>,
}

pub struct GoalRecipeBook {
    recipes: BTreeMap<String, PinnedRecipeCard>,
    hydrated: bool,
}

impl Default for GoalRecipeBook {
    fn default() -> Self {
        Self::new()
    }
}

impl GoalRecipeBook {
    pub fn new() -> Self {
        Self {
            recipes: BTreeMap::new(),
            hydrated: false,
        }
    }

    pub fn pin_macro(
        &mut self,
        raw_id: &str,
        raw_title: &str,
        src: &MacroSource,
        schedule_interval_secs: Option<u64>,
        schedule_bound_slots: &[&str],
        now_ms: u64,
    ) -> Result<&PinnedRecipeCard, PinError> {
        if src.quarantined {
            return Err(PinError::QuarantinedMacroBlocked);
        }
        if src.support == 0 {
            return Err(PinError::UnverifiedZeroSupportMacro);
        }
        if src.step_count == 0 {
            return Err(PinError::EmptyStepsMacro);
        }
        let recipe_id = sanitize_id(raw_id);
        if recipe_id.is_empty() {
            return Err(PinError::InvalidTitle);
        }
        if self.recipes.contains_key(&recipe_id) {
            return Err(PinError::DuplicateRecipeId);
        }
        if self.recipes.len() >= MAX_PINNED_RECIPES {
            return Err(PinError::RecipeLimitReached);
        }
        let title = sanitize_ascii_title(raw_title)?;

        let mut validated_bound = Vec::new();
        if let Some(interval) = schedule_interval_secs {
            if src.requires_confirm_at.is_some() {
                return Err(PinError::CommittingRecipeCannotAutoSchedule);
            }
            if !(MIN_SCHEDULE_INTERVAL_SECS..=MAX_SCHEDULE_INTERVAL_SECS).contains(&interval) {
                return Err(PinError::InvalidScheduleInterval);
            }
            if schedule_bound_slots.len() != src.slot_kinds.len() {
                return Err(PinError::MissingBoundSlotsForSchedule);
            }
            for (idx, (&kind, &raw)) in src
                .slot_kinds
                .iter()
                .zip(schedule_bound_slots.iter())
                .enumerate()
            {
                match validate_slot_value(kind, raw) {
                    Ok(v) => validated_bound.push(v),
                    Err(reason) => return Err(PinError::InvalidSlotValue { index: idx, reason }),
                }
            }
        }

        let palette = if src.requires_confirm_at.is_some() {
            PaletteToken::PilotViolet
        } else {
            PaletteToken::PilotSky
        };
        let card = PinnedRecipeCard {
            recipe_id: recipe_id.clone(),
            title,
            macro_id: src.macro_id,
            slot_kinds: src.slot_kinds.clone(),
            bound_schedule_slots: validated_bound,
            requires_confirm_at: src.requires_confirm_at,
            schedule_interval_secs,
            schedule_enabled: schedule_interval_secs.is_some(),
            quarantined: false,
            palette,
            pinned_at_ms: now_ms,
            run_count: 0,
        };
        self.recipes.insert(recipe_id.clone(), card);
        Ok(self.recipes.get(&recipe_id).expect("inserted card"))
    }

    pub fn set_schedule(
        &mut self,
        recipe_id: &str,
        enabled: bool,
        interval_secs: Option<u64>,
        bound_slots: Option<&[&str]>,
    ) -> Result<&PinnedRecipeCard, PinError> {
        let key = sanitize_id(recipe_id);
        let Some(card) = self.recipes.get_mut(&key) else {
            return Err(PinError::RecipeNotFound);
        };
        if !enabled {
            card.schedule_enabled = false;
            return Ok(card);
        }
        if card.quarantined {
            return Err(PinError::QuarantinedMacroBlocked);
        }
        if card.requires_confirm_at.is_some() {
            return Err(PinError::CommittingRecipeCannotAutoSchedule);
        }
        let interval = interval_secs
            .or(card.schedule_interval_secs)
            .ok_or(PinError::InvalidScheduleInterval)?;
        if !(MIN_SCHEDULE_INTERVAL_SECS..=MAX_SCHEDULE_INTERVAL_SECS).contains(&interval) {
            return Err(PinError::InvalidScheduleInterval);
        }
        if let Some(raw_slots) = bound_slots {
            if raw_slots.len() != card.slot_kinds.len() {
                return Err(PinError::MissingBoundSlotsForSchedule);
            }
            let mut clean = Vec::with_capacity(raw_slots.len());
            for (idx, (&kind, &raw)) in card.slot_kinds.iter().zip(raw_slots.iter()).enumerate() {
                match validate_slot_value(kind, raw) {
                    Ok(v) => clean.push(v),
                    Err(reason) => return Err(PinError::InvalidSlotValue { index: idx, reason }),
                }
            }
            card.bound_schedule_slots = clean;
        } else if card.bound_schedule_slots.len() != card.slot_kinds.len() {
            return Err(PinError::MissingBoundSlotsForSchedule);
        }
        card.schedule_interval_secs = Some(interval);
        card.schedule_enabled = true;
        Ok(card)
    }

    pub fn unpin(&mut self, recipe_id: &str) -> bool {
        self.recipes.remove(&sanitize_id(recipe_id)).is_some()
    }

    pub fn on_macro_quarantined(&mut self, macro_id: usize) -> usize {
        let mut affected = 0usize;
        for card in self.recipes.values_mut() {
            if card.macro_id == macro_id {
                card.quarantined = true;
                card.schedule_enabled = false;
                affected += 1;
            }
        }
        affected
    }

    pub fn prepare_launch(
        &mut self,
        recipe_id: &str,
        slot_inputs: &[&str],
    ) -> Result<RecipeLaunchPlan, PinError> {
        let key = sanitize_id(recipe_id);
        let Some(card) = self.recipes.get_mut(&key) else {
            return Err(PinError::RecipeNotFound);
        };
        if card.quarantined {
            return Err(PinError::QuarantinedMacroBlocked);
        }
        if slot_inputs.len() != card.slot_kinds.len() {
            return Err(PinError::SlotCountMismatch {
                expected: card.slot_kinds.len(),
                got: slot_inputs.len(),
            });
        }
        let mut validated = Vec::with_capacity(slot_inputs.len());
        for (idx, (&kind, &raw)) in card.slot_kinds.iter().zip(slot_inputs.iter()).enumerate() {
            match validate_slot_value(kind, raw) {
                Ok(v) => validated.push(v),
                Err(reason) => return Err(PinError::InvalidSlotValue { index: idx, reason }),
            }
        }
        let next_runs = card.run_count.saturating_add(1);
        let needs_cd = card.requires_confirm_at.is_some();
        let mirror_json = build_mirror_json(
            &card.recipe_id,
            &card.title,
            needs_cd,
            next_runs,
            MAX_MIRROR_JSON_BYTES,
        )?;
        card.run_count = next_runs;
        Ok(RecipeLaunchPlan {
            recipe_id: card.recipe_id.clone(),
            macro_id: card.macro_id,
            validated_slots: validated,
            requires_confirm_at: card.requires_confirm_at,
            zero_token_replay: true,
            mirror_json,
        })
    }

    pub fn list(&self) -> Vec<PinnedRecipeCard> {
        self.recipes.values().cloned().collect()
    }

    pub fn get(&self, recipe_id: &str) -> Option<&PinnedRecipeCard> {
        self.recipes.get(&sanitize_id(recipe_id))
    }

    pub fn len(&self) -> usize {
        self.recipes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recipes.is_empty()
    }

    pub fn recipes_path(cfg_dir: &Path) -> PathBuf {
        cfg_dir.join("goal-recipes.json")
    }

    /// Loads persisted recipes from `<cfg_dir>/goal-recipes.json` fail-closed:
    /// refuses symlinks and re-enforces the committing/quarantined schedule wall on decode.
    pub fn load_from_disk(&mut self, cfg_dir: &Path) -> usize {
        self.hydrated = true;
        let path = Self::recipes_path(cfg_dir);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return 0;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return 0;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return 0;
        };
        let Ok(parsed) = serde_json::from_str::<PersistedRecipesFile>(&raw) else {
            return 0;
        };
        let mut loaded = 0usize;
        for mut card in parsed.recipes.into_iter().take(MAX_PINNED_RECIPES) {
            let clean_id = sanitize_id(&card.recipe_id);
            let Ok(clean_title) = sanitize_ascii_title(&card.title) else {
                continue;
            };
            if clean_id.is_empty() {
                continue;
            }
            card.recipe_id = clean_id.clone();
            card.title = clean_title;
            card.palette = if card.requires_confirm_at.is_some() {
                PaletteToken::PilotViolet
            } else {
                PaletteToken::PilotSky
            };
            // Hard safety wall re-enforced on load from disk.
            if card.quarantined || card.requires_confirm_at.is_some() {
                card.schedule_enabled = false;
                card.schedule_interval_secs = None;
            } else if card.schedule_enabled {
                let valid_interval = card.schedule_interval_secs.is_some_and(|s| {
                    (MIN_SCHEDULE_INTERVAL_SECS..=MAX_SCHEDULE_INTERVAL_SECS).contains(&s)
                });
                let slots_ok = card.bound_schedule_slots.len() == card.slot_kinds.len()
                    && card
                        .slot_kinds
                        .iter()
                        .zip(card.bound_schedule_slots.iter())
                        .all(|(&k, v)| validate_slot_value(k, v).is_ok());
                if !valid_interval || !slots_ok {
                    card.schedule_enabled = false;
                }
            }
            if !self.recipes.contains_key(&clean_id) {
                self.recipes.insert(clean_id, card);
                loaded += 1;
            }
        }
        loaded
    }

    /// Atomically persists recipes (`0600` on Unix, `create_new(true)` tmp + `sync_all` + rename).
    /// Respects zero-retention (`privacy::global().is_zero_retention()` -> no disk write).
    pub fn save_to_disk(&self, cfg_dir: &Path) -> Result<bool, String> {
        if crate::privacy::global().is_zero_retention() {
            return Ok(false);
        }
        self.save_to_disk_force(cfg_dir)?;
        Ok(true)
    }

    fn save_to_disk_force(&self, cfg_dir: &Path) -> Result<(), String> {
        let path = Self::recipes_path(cfg_dir);
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err("refusing to write goal-recipes.json symlink".into());
            }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let payload = PersistedRecipesFile {
            recipes: self.list(),
        };
        let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| format!("open {}: {e}", tmp.display()))?;
            f.write_all(&bytes)
                .map_err(|e| format!("write {}: {e}", tmp.display()))?;
            f.sync_all()
                .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
        }
        #[cfg(not(unix))]
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| format!("open {}: {e}", tmp.display()))?;
            f.write_all(&bytes)
                .map_err(|e| format!("write {}: {e}", tmp.display()))?;
            let _ = f.sync_all();
        }
        std::fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))?;
        Ok(())
    }

    pub fn status_json(&self) -> Value {
        let scheduled_count = self
            .recipes
            .values()
            .filter(|c| c.schedule_enabled && !c.quarantined && c.requires_confirm_at.is_none())
            .count();
        let quarantined_count = self.recipes.values().filter(|c| c.quarantined).count();
        let total_runs: u64 = self.recipes.values().map(|c| c.run_count).sum();
        json!({
            "count": self.recipes.len(),
            "max_recipes": MAX_PINNED_RECIPES,
            "scheduled_count": scheduled_count,
            "quarantined_count": quarantined_count,
            "total_runs": total_runs,
            "recipes": self.list(),
        })
    }
}

/// Bridges a pinned recipe card into `crate::scheduler` (`schedules.json`).
/// Hard safety wall: committing or quarantined recipes are NEVER scheduled and are removed
/// if previously scheduled. Zero-retention skips disk writes.
pub fn sync_recipe_with_scheduler(cfg_dir: &Path, card: &PinnedRecipeCard) {
    if crate::privacy::global().is_zero_retention() {
        return;
    }
    let job_id = format!("recipe-{}", card.recipe_id);
    if card.schedule_enabled
        && !card.quarantined
        && card.requires_confirm_at.is_none()
        && card.schedule_interval_secs.is_some()
    {
        let interval = card
            .schedule_interval_secs
            .unwrap_or(300)
            .clamp(MIN_SCHEDULE_INTERVAL_SECS, MAX_SCHEDULE_INTERVAL_SECS);
        let mut map = crate::scheduler::load_schedules(cfg_dir);
        let entry = map
            .entry(job_id.clone())
            .or_insert(crate::scheduler::ScheduledJob {
                id: job_id,
                interval_secs: interval,
                steps: vec![json!({
                    "tool": "SiteMemory",
                    "args": {
                        "action": "selftest",
                        "recipe_id": card.recipe_id,
                        "macro_id": card.macro_id,
                    }
                })],
                enabled: true,
                run_count: 0,
                last_run_epoch: 0,
                last_run_at: None,
                last_status: Some("scheduled".into()),
                last_preview: Some(card.title.clone()),
            });
        entry.interval_secs = interval;
        entry.enabled = true;
        entry.last_preview = Some(card.title.clone());
        let _ = crate::scheduler::save_schedules(cfg_dir, &map);
    } else {
        remove_recipe_schedule_job(cfg_dir, &card.recipe_id);
    }
}

pub fn remove_recipe_schedule_job(cfg_dir: &Path, recipe_id: &str) {
    if crate::privacy::global().is_zero_retention() {
        return;
    }
    let job_id = format!("recipe-{}", sanitize_id(recipe_id));
    let mut map = crate::scheduler::load_schedules(cfg_dir);
    if map.remove(&job_id).is_some() {
        let _ = crate::scheduler::save_schedules(cfg_dir, &map);
    }
}

pub fn global_recipe_book() -> &'static Mutex<GoalRecipeBook> {
    static BOOK: OnceLock<Mutex<GoalRecipeBook>> = OnceLock::new();
    BOOK.get_or_init(|| Mutex::new(GoalRecipeBook::new()))
}

pub fn ensure_global_hydrated(cfg_dir: &Path) {
    if let Ok(mut b) = global_recipe_book().lock() {
        if !b.hydrated {
            b.load_from_disk(cfg_dir);
        }
    }
}

pub fn on_global_macro_quarantined(macro_id: usize) -> usize {
    global_recipe_book()
        .lock()
        .map(|mut b| b.on_macro_quarantined(macro_id))
        .unwrap_or(0)
}

pub fn pinned_recipes_wire_json() -> Value {
    global_recipe_book()
        .lock()
        .map(|b| json!(b.list()))
        .unwrap_or_else(|_| json!([]))
}

pub fn goal_recipes_status_json() -> Value {
    global_recipe_book()
        .lock()
        .map(|b| b.status_json())
        .unwrap_or_else(|_| json!({"count": 0, "max_recipes": MAX_PINNED_RECIPES, "recipes": []}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_safety_wall_slot_validation_quarantine_and_0600_persistence() {
        let mut book = GoalRecipeBook::new();

        let bad_q = MacroSource {
            macro_id: 1,
            support: 3,
            quarantined: true,
            slot_kinds: vec![],
            requires_confirm_at: None,
            step_count: 4,
        };
        assert_eq!(
            book.pin_macro("q1", "Broken Macro", &bad_q, None, &[], 1_000),
            Err(PinError::QuarantinedMacroBlocked)
        );

        let committing_src = MacroSource {
            macro_id: 7,
            support: 4,
            quarantined: false,
            slot_kinds: vec![SlotKind::Email, SlotKind::FilePath],
            requires_confirm_at: Some(3),
            step_count: 4,
        };
        assert_eq!(
            book.pin_macro(
                "send-inv",
                "Send Weekly Invoice",
                &committing_src,
                Some(3600),
                &["team@example.com", "reports/q4.pdf"],
                1_000,
            ),
            Err(PinError::CommittingRecipeCannotAutoSchedule)
        );
        let pinned = book
            .pin_macro(
                "send-inv",
                "Send Weekly Invoice",
                &committing_src,
                None,
                &[],
                1_000,
            )
            .unwrap();
        assert_eq!(pinned.palette, PaletteToken::PilotViolet);
        assert!(!pinned.schedule_enabled);

        assert_eq!(
            book.set_schedule(
                "send-inv",
                true,
                Some(600),
                Some(&["team@example.com", "reports/q4.pdf"]),
            ),
            Err(PinError::CommittingRecipeCannotAutoSchedule)
        );

        assert!(matches!(
            book.prepare_launch("send-inv", &["team@example.com", "../../etc/passwd"]),
            Err(PinError::InvalidSlotValue { index: 1, .. })
        ));
        assert!(matches!(
            book.prepare_launch("send-inv", &["team@example.com", "reports/%2e%2e/secret.pdf"]),
            Err(PinError::InvalidSlotValue { index: 1, .. })
        ));
        assert!(matches!(
            book.prepare_launch("send-inv", &["not-an-email", "reports/q4.pdf"]),
            Err(PinError::InvalidSlotValue { index: 0, .. })
        ));

        let plan = book
            .prepare_launch("send-inv", &["team@example.com", "reports/q4.pdf"])
            .unwrap();
        assert_eq!(plan.requires_confirm_at, Some(3));
        assert!(plan.zero_token_replay);
        assert!(plan.mirror_json.len() <= MAX_MIRROR_JSON_BYTES);
        assert!(plan.mirror_json.contains("\"countdown\":true"));

        let safe_src = MacroSource {
            macro_id: 9,
            support: 5,
            quarantined: false,
            slot_kinds: vec![SlotKind::UrlPath],
            requires_confirm_at: None,
            step_count: 3,
        };
        assert_eq!(
            book.pin_macro("daily-dash", "Refresh Build Dashboard", &safe_src, Some(900), &[], 2_000),
            Err(PinError::MissingBoundSlotsForSchedule)
        );
        let sched = book
            .pin_macro(
                "daily-dash",
                "Refresh Build Dashboard",
                &safe_src,
                Some(900),
                &["/builds/latest"],
                2_000,
            )
            .unwrap();
        assert_eq!(sched.palette, PaletteToken::PilotSky);
        assert!(sched.schedule_enabled);

        // Atomic 0600 disk round-trip & safety wall on decode (verified unconditionally)
        let td = std::env::temp_dir().join(format!(
            "pilot_goal_recipes_{}",
            crate::util::rand_token(6)
        ));
        std::fs::create_dir_all(&td).unwrap();
        book.save_to_disk_force(&td).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(GoalRecipeBook::recipes_path(&td))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let mut reloaded = GoalRecipeBook::new();
        assert_eq!(reloaded.load_from_disk(&td), 2);
        assert!(!reloaded.get("send-inv").unwrap().schedule_enabled);
        assert!(reloaded.get("daily-dash").unwrap().schedule_enabled);
        let _ = std::fs::remove_dir_all(&td);

        assert_eq!(book.on_macro_quarantined(9), 1);
        assert_eq!(
            book.prepare_launch("daily-dash", &["/builds/latest"]),
            Err(PinError::QuarantinedMacroBlocked)
        );

        // Runtime fail-closed mirror JSON byte-budget check (no debug_assert-only guard)
        let too_big = build_mirror_json(
            "send-inv",
            "A very long recipe title with \"quotes\" inside",
            true,
            1,
            40,
        );
        assert!(matches!(
            too_big,
            Err(PinError::MirrorJsonTooLarge { max: 40, .. })
        ));
    }
}
