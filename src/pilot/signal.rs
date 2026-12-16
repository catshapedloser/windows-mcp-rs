//! Match a provider's requested change inside the selected window on this Mac.
//! Keep only fingerprints between observations. Never send activity, idle
//! frames or AX tree walks to the provider as evidence of a match.
use super::{mac::ax, private_text, selected, Outcome};
use sha2::{Digest, Sha256};

type Fingerprint = [u8; 32];
fn word(s: &str) -> Fingerprint {
    Sha256::digest(s.to_lowercase().as_bytes()).into()
}
fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Trigger {
    Appears(Vec<Fingerprint>),
    Vanishes(Vec<Fingerprint>),
    Layout,
    Motion,
}
impl Trigger {
    pub(super) fn parse(value: &str) -> Outcome<Self> {
        let request = value.trim();
        match request {
            "" | "layout" => return Ok(Self::Layout),
            "motion" => return Ok(Self::Motion),
            _ => {}
        }
        let Some((mode, words)) = request.split_once(':') else {
            return Err("Choose layout, motion, appears: label or disappears: label.");
        };
        if words.len() > 96 || words.chars().any(char::is_control) || private_text(words) {
            return Err("Use a short, nonprivate, visible label.");
        }
        let label: Vec<_> = tokens(words).map(word).collect();
        if !(1..=12).contains(&label.len()) {
            return Err("Use one short visible label.");
        }
        match mode.trim().to_ascii_lowercase().as_str() {
            "appears" => Ok(Self::Appears(label)),
            "disappears" => Ok(Self::Vanishes(label)),
            _ => Err("Choose layout, motion, appears: label or disappears: label."),
        }
    }
    pub(super) fn matches(&self, before: &Scene, now: &Scene) -> bool {
        // The caller has already required a distinct, newer image.
        match self {
            Self::Motion => true,
            Self::Layout => match (before.ax, now.ax) {
                (Some(a), Some(b)) if before.nodes >= 3 && now.nodes >= 3 => a != b,
                _ => before.optical != now.optical,
            },
            Self::Appears(label) => now.has(label) && !before.has(label),
            Self::Vanishes(label) => {
                before.has(label)
                    && !now.has(label)
                    && now.words.len() > 1
                    && (before.ax.is_none() || now.ax.is_some())
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Scene {
    words: Vec<Fingerprint>,
    ax: Option<Fingerprint>,
    optical: Fingerprint,
    nodes: usize,
}
impl Scene {
    fn has(&self, phrase: &[Fingerprint]) -> bool {
        !phrase.is_empty() && self.words.windows(phrase.len()).any(|s| s == phrase)
    }
    fn add(&mut self, text: &str) {
        for t in tokens(text).take(1024usize.saturating_sub(self.words.len())) {
            self.words.push(word(t));
        }
    }
    fn from_image(text: &str) -> Self {
        let mut scene = Self::default();
        scene.add(text);
        let mut digest = Sha256::new();
        for line in text.lines() {
            for part in tokens(line).filter(|p| p.chars().any(char::is_alphabetic)) {
                digest.update(word(part));
            }
        }
        scene.optical = digest.finalize().into();
        scene
    }
    fn visit(&mut self, n: &ax::Node, digest: &mut Sha256) {
        self.nodes += 1;
        digest.update(word(&n.role));
        digest.update(n.children.len().to_le_bytes());
        // Text values often change on every refresh. A role appearing, a
        // control changing its name or a new row counts as a layout event.
        if n.role == "AXButton" || n.role == "AXCheckBox" {
            for part in tokens(&n.name).filter(|p| p.chars().any(char::is_alphabetic)) {
                digest.update(word(part));
            }
        }
        self.words.push([0; 32]);
        self.add(&n.name);
        if let Some(s) = &n.value {
            self.add(s)
        }
        for c in &n.children {
            self.visit(c, digest)
        }
    }
    pub(super) fn observe(window: (u32, i32), text: &str) -> Outcome<Self> {
        let mut scene = Self::from_image(text);
        let clip = selected(window).ok_or("The selected window changed.")?;
        let Some(root) = ax::El::app(window.1).el_attr("AXFocusedWindow") else {
            return Ok(scene);
        };
        if root.window_id() != Some(window.0) {
            return Err("Focus left the selected window.");
        }
        let mut walk = ax::Walk::new(clip, false, 0.07);
        walk.max_visit = 144;
        walk.max_depth = 14;
        let tree = ax::tree_of_with_role(&root, "window", "", Some("AXWindow"), &mut walk);
        if !walk.truncated {
            let mut digest = Sha256::new();
            scene.visit(&tree, &mut digest);
            scene.ax = Some(digest.finalize().into());
        }
        selected(window).ok_or("The selected window changed.")?;
        Ok(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn literal_boundary() {
        let before = Scene::from_image("Import 20\nprocessing 10%");
        let now = Scene::from_image("Import 2\nReady to view");
        for s in [
            "appears: import 2",
            "disappears: Import 20",
            "appears: ready to view",
            "layout",
            "motion",
        ] {
            assert!(Trigger::parse(s).unwrap().matches(&before, &now), "{s}");
        }
        for s in [
            "appears: port 2",
            "disappears: import 2",
            "appears: viewer",
            "appears: import",
        ] {
            assert!(!Trigger::parse(s).unwrap().matches(&before, &now), "{s}");
        }
        for s in [
            "appears: !!!",
            "appears: hello\nworld",
            "reveal: item",
            "appears: Password",
            "anything",
            "appears: 1 2 3 4 5 6 7 8 9 10 11 12 13",
        ] {
            assert!(Trigger::parse(s).is_err(), "{s}");
        }
    }
    #[test]
    fn animated_values_do_not_exhaust_a_wait_for_a_label() {
        let before = Scene::from_image("Queue 300\nActive");
        let end = Trigger::parse("appears: Complete").unwrap();
        for step in 1..300 {
            let later = Scene::from_image(&format!("Queue {step}\nActive"));
            assert!(!Trigger::Layout.matches(&before, &later));
            assert!(!end.matches(&before, &later));
        }
        assert!(end.matches(&before, &Scene::from_image("Queue 0\nComplete")));
    }
    #[test]
    fn incomplete_read_is_not_disappearance() {
        let before = Scene::from_image("Syncing");
        let trigger = Trigger::parse("disappears: Syncing").unwrap();
        assert!(!trigger.matches(&before, &Scene::default()));
        let with_tree = Scene {
            ax: Some([1; 32]),
            ..before
        };
        assert!(!trigger.matches(&with_tree, &Scene::from_image("Other words visible")));
    }
}
