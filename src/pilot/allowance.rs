//! Which providers have usage left. A spent one is passed over until it resets,
//! so a request never goes to a model that cannot answer it.
use super::brain::Brain;
use serde_json::Value;

/// How long a spent provider is left alone when it does not say when it resets.
const UNSAID: u64 = 30 * 60;

#[derive(Clone, Copy)]
struct Spent {
    brain: Brain,
    until: u64,
    /// Whether the provider gave that time itself.
    said: bool,
}

#[derive(Default)]
pub struct Allowance {
    spent: Vec<Spent>,
}

impl Allowance {
    pub fn spend(&mut self, brain: Brain, resets_at: Option<u64>, now: u64) {
        let real = resets_at.filter(|at| *at > now);
        self.clear(brain);
        self.spent.push(Spent { brain, until: real.unwrap_or(now + UNSAID), said: real.is_some() });
    }

    pub fn clear(&mut self, brain: Brain) {
        self.spent.retain(|s| s.brain != brain);
    }

    fn find(&self, brain: Brain, now: u64) -> Option<Spent> {
        self.spent.iter().copied().find(|s| s.brain == brain && s.until > now)
    }

    pub fn out(&self, brain: Brain, now: u64) -> bool {
        self.find(brain, now).is_some()
    }

    /// Who answers when `wanted` cannot: the first other provider with usage
    /// left. ChatGPT comes with Pilot; the others must be installed.
    pub fn stand_in(&self, wanted: Brain, installed: &[Brain], now: u64) -> Option<Brain> {
        // The model on this Mac comes last: it is free but the least capable.
        [Brain::ChatGpt, Brain::Claude, Brain::Gemini, Brain::Local]
            .into_iter()
            .find(|b| *b != wanted && !self.out(*b, now) && (*b == Brain::ChatGpt || installed.contains(b)))
    }

    /// What the owner is told.
    pub fn notice(&self, brain: Brain, next: Option<Brain>, now: u64) -> String {
        let until = self.find(brain, now).filter(|s| s.said).map(|s| format!(" until {}", clock(s.until, now)));
        let mut told = format!("{} is out of usage{}.", brain.name(), until.unwrap_or_default());
        if let Some(next) = next {
            told.push_str(&format!(" Using {}.", next.name()));
        }
        told
    }
}

/// How much of a plan is left, for the pill. The window with the least decides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Headroom {
    pub left: u8,
    pub resets_at: Option<u64>,
    pub window_mins: Option<u64>,
}

/// Reads the shape every provider is put in: `rateLimits.primary` and
/// `secondary`, each with a `usedPercent`.
pub fn headroom(data: &Value) -> Option<Headroom> {
    ["primary", "secondary"]
        .iter()
        .filter_map(|name| {
            let window = &data["rateLimits"][*name];
            let used = window["usedPercent"].as_f64()?;
            Some(Headroom {
                left: (100.0 - used).clamp(0.0, 100.0).round() as u8,
                resets_at: window["resetsAt"].as_u64(),
                window_mins: window["windowDurationMins"].as_u64(),
            })
        })
        .min_by_key(|window| window.left)
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "3:40 PM", with the day when it is not today or tonight.
fn clock(at: u64, now: u64) -> String {
    use chrono::TimeZone;
    let shape = if at.saturating_sub(now) > 20 * 3600 { "%a %-I:%M %p" } else { "%-I:%M %p" };
    chrono::Local.timestamp_opt(at as i64, 0).single().map_or_else(|| "later".into(), |t| t.format(shape).to_string())
}

/// Whether an engine's error says the plan's usage is gone, as opposed to a
/// fault worth showing or a busy server worth trying again.
pub fn spent_error(error: &str) -> bool {
    let said = error.to_ascii_lowercase();
    !said.contains("context")
        && [
            "usagelimitexceeded",
            "usage limit",
            "hit your limit",
            "limit reached",
            "resource_exhausted",
            "resource has been exhausted",
            "exceeded your current quota",
            "quota exceeded",
            // Antigravity's own wordings.
            "quota reached",
            "quota exhausted",
            "out of quota",
            "exhausted your capacity",
        ]
        .iter()
        .any(|k| said.contains(k))
}

/// ChatGPT's own account of the plan. `Some` when nothing is left, holding the
/// time it resets if it says.
pub fn chatgpt_spent(data: &Value) -> Option<Option<u64>> {
    let limits = &data["rateLimits"];
    let full = |name: &str| limits[name]["usedPercent"].as_f64().is_some_and(|p| p >= 100.0);
    let spent = data["ordinaryUsageAllowed"] == false
        || !limits["rateLimitReachedType"].is_null()
        || full("primary")
        || full("secondary");
    spent.then(|| {
        // The longest wait among the full windows is the one that holds.
        ["primary", "secondary"]
            .into_iter()
            .filter(|n| full(n))
            .filter_map(|n| limits[n]["resetsAt"].as_u64())
            .max()
            .or_else(|| limits["primary"]["resetsAt"].as_u64())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_tightest_window_is_what_is_left() {
        let both = json!({"rateLimits": {"primary": {"usedPercent": 10.0, "resetsAt": 5, "windowDurationMins": 300},
            "secondary": {"usedPercent": 72.0, "resetsAt": 9, "windowDurationMins": 10080}}});
        assert_eq!(headroom(&both), Some(Headroom { left: 28, resets_at: Some(9), window_mins: Some(10080) }));
        let one = json!({"rateLimits": {"primary": null, "secondary": {"usedPercent": 130}}});
        assert_eq!(headroom(&one).map(|h| h.left), Some(0));
        assert_eq!(headroom(&json!({"rateLimits": {}})), None);
    }

    #[test]
    fn a_spent_provider_is_passed_over_until_it_resets() {
        let mut plan = Allowance::default();
        plan.spend(Brain::ChatGpt, Some(5_000), 1_000);
        assert!(plan.out(Brain::ChatGpt, 4_999) && !plan.out(Brain::ChatGpt, 5_000));
        assert_eq!(plan.stand_in(Brain::ChatGpt, &[Brain::Claude], 2_000), Some(Brain::Claude));
        plan.spend(Brain::Claude, None, 2_000);
        assert_eq!(plan.stand_in(Brain::ChatGpt, &[Brain::Claude], 2_000), None);
        assert_eq!(plan.stand_in(Brain::ChatGpt, &[Brain::Claude], 2_000 + UNSAID), Some(Brain::Claude));
        assert_eq!(plan.notice(Brain::Claude, None, 2_000), "Claude is out of usage.");
        let told = plan.notice(Brain::ChatGpt, Some(Brain::Claude), 2_000);
        assert!(told.starts_with("ChatGPT is out of usage until ") && told.ends_with(" Using Claude."), "{told}");
    }

    #[test]
    fn only_a_spent_plan_counts_as_spent() {
        for said in [r#"{"codexErrorInfo":"usageLimitExceeded"}"#, "Claude usage limit reached", "RESOURCE_EXHAUSTED",
            "You have exhausted your capacity on this model", "Individual quota reached. Resets in 3h"] {
            assert!(spent_error(said), "{said}");
        }
        for said in ["null", "serverOverloaded", "context window limit reached", "429 slow down"] {
            assert!(!spent_error(said), "{said}");
        }
    }

    #[test]
    fn chatgpts_account_says_when_the_plan_is_gone() {
        let left = json!({"ordinaryUsageAllowed": true, "rateLimits": {"primary": {"usedPercent": 40, "resetsAt": 9}}});
        assert_eq!(chatgpt_spent(&left), None);
        let gone = json!({"ordinaryUsageAllowed": false, "rateLimits": {
            "primary": {"usedPercent": 100, "resetsAt": 7_000}, "secondary": {"usedPercent": 100, "resetsAt": 90_000}}});
        assert_eq!(chatgpt_spent(&gone), Some(Some(90_000)));
    }
}
