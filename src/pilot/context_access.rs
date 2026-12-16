//! Only the current user's instruction can expand a turn's context. A provider
//! cannot turn a routine question into a request for unrelated screen or file data.
use super::normalized;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Unrelated,
    Requested,
    Review,
}

#[derive(Default)]
pub struct Task {
    text: String,
    literal: String,
    window: Option<(u32, i32)>,
    review: bool,
    /// The owner gave full access, so no wording is needed to reach the screen.
    open: bool,
}
fn contains_words(text: &str, pattern: &str) -> bool {
    !pattern.is_empty() && format!(" {text} ").contains(&format!(" {pattern} "))
}
fn contains_any(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| contains_words(text, p))
}
fn private_term(s: &str) -> bool {
    let key = normalized(s);
    contains_any(
        &key,
        &[
            "password",
            "passphrase",
            "passwords",
            "login code",
            "auth token",
            "private key",
            "recovery code",
            "one time code",
            "credit card",
            "api key",
            "api keys",
            "authorization bearer",
            "access token",
            "refresh token",
            "client secret",
            "keychain",
            "password manager",
            "seed phrase",
            "verification code",
            "security code",
            "secret",
            "secrets",
        ],
    )
}
pub fn private_text(s: &str) -> bool {
    private_term(s)
        || s.split_whitespace().any(|part| {
            let v = part.to_ascii_lowercase();
            v.starts_with("sk-")
                || v.starts_with("ghp_")
                || v.starts_with("github_pat_")
                || v.starts_with("xoxb-")
                || v.starts_with("eyj") && v.len() > 35
                || v.contains("password=")
                || v.contains("token=")
                || v.contains("api_key=")
                || v.len() > 70
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b))
        })
}
impl Task {
    pub fn new(user: &str) -> Self {
        let text = normalized(user);
        if private_term(user)
            || contains_any(
                &text,
                &[
                    "don't",
                    "do not",
                    "never",
                    "without",
                    "do nothing",
                    "not my",
                    "no access",
                ],
            )
        {
            return Self::default();
        }
        let review = contains_any(
            &text,
            &[
                "ask first",
                "ask me first",
                "ask me before",
                "check with me",
                "confirm first",
                "show me before",
            ],
        );
        Self {
            text,
            literal: user.to_lowercase(),
            review,
            window: None,
            open: false,
        }
    }
    /// A request to discuss a topic such as screen resolution is not a
    /// request for the screen. Bind before awaiting a model round trip.
    pub fn needs_screen(&self) -> bool {
        if contains_any(
            &self.text,
            &[
                "screen resolution",
                "screen size",
                "screen time",
                "screen brightness",
                "screen refresh rate",
            ],
        ) {
            return false;
        }
        contains_any(
            &self.text,
            &[
                "my screen",
                "my current screen",
                "what's on screen",
                "what is on screen",
                "this window",
                "selected window",
                "current window",
                "the active window",
                "this screen",
                "look at the screen",
                "read the screen",
                "what do you see here",
                "what's on the screen",
            ],
        ) && contains_any(
            &self.text,
            &[
                "look",
                "read",
                "check",
                "show",
                "what",
                "what's",
                "why",
                "where",
                "summarize",
                "explain",
                "see",
                "guide",
                "describe",
                "walk",
                "help",
                "review",
                "compare",
                "find",
                "visible",
                "watch",
                "watching",
                "monitor",
                "monitoring",
                "observe",
                "follow",
            ],
        )
    }
    /// Only visual instructions can attach pixels. Mentioning a window,
    /// requesting text, or requesting a preview first does not start video.
    pub fn wants_pixels(&self) -> bool {
        self.access("screen", "") == Access::Requested && self.requests_visuals()
    }
    /// Also evaluated before the window is bound. Do not pass a request
    /// to a model as if it had seen the missing window.
    pub fn requests_visuals(&self) -> bool {
        !self.review && self.needs_screen() && !contains_any(
                &self.text,
                &[
                    "text only",
                    "only the text",
                    "no images",
                    "no screenshots",
                    "no pictures",
                ],
            )
            && (self.watches_window()
                || contains_any(
                    &self.text,
                    &[
                        "look at",
                        "what color",
                        "which color",
                        "what colour",
                        "what do you see",
                        "visually",
                        "read the chart",
                        "what's shown",
                        "what is shown",
                        "describe what",
                        "this image",
                        "the image",
                        "this picture",
                        "what does this look like",
                    ],
                ))
    }
    pub fn watches_window(&self) -> bool {
        self.needs_screen()
            && contains_any(
                &self.text,
                &[
                    "keep watching this window",
                    "keep watching my screen",
                    "keep watching the selected window",
                    "keep watching the active window",
                    "continue watching this window",
                    "continue watching my screen",
                    "observe this window",
                    "observe the selected window",
                    "observe the active window",
                    "keep monitoring this window",
                    "keep monitoring my screen",
                    "watch this window",
                    "watch the selected window",
                    "watch the active window",
                    "watch my screen",
                    "watch this screen",
                    "monitor this window",
                    "monitor the selected window",
                    "monitor my screen",
                    "monitor the active window",
                    "follow the changes in this window",
                    "follow the changes on my screen",
                    "keep looking at this window",
                    "keep looking at my screen",
                ],
            )
    }

    pub fn awaits_change(&self)->bool {
        self.watches_window() && self.wants_pixels() && contains_any(&self.text,&[
            "if","until","when","once","as soon as","wait for","let me know if",
            "tell me when","alert me","notify me","watch for"
        ])
    }
    pub fn bind(&mut self, id: u32, pid: i32) {
        if self.needs_screen() && id != 0 && pid > 0 {
            self.window = Some((id, pid))
        }
    }
    fn names_file(&self, value: &str) -> bool {
        let wanted = value.to_lowercase();
        // Normalized speech alone cannot distinguish a path separator from
        // a dash. Never let a tool pick a sibling or a nested namesake.
        if wanted.is_empty()
            || wanted.contains("//")
            || wanted.contains("/./")
            || wanted.ends_with('/')
            || value.chars().any(char::is_control)
        {
            return false;
        }
        let token = |c: char| c.is_alphanumeric() || matches!(c, '/' | '_' | '-' | '.' | '\\');
        self.literal.match_indices(&wanted).any(|(i, m)| {
            let after = &self.literal[i + m.len()..];
            !self.literal[..i].chars().next_back().is_some_and(token)
                && (!after.chars().next().is_some_and(token)
                    || after
                        .strip_prefix('.')
                        .is_some_and(|s| s.is_empty() || s.starts_with(char::is_whitespace)))
        })
    }
    pub fn window(&self) -> Option<(u32, i32)> {
        self.window
    }
    #[cfg(target_os="macos")]
    pub(super) fn storage(&self,action:&str)->Option<super::maintenance::Storage>{
        if self.review || self.text.is_empty(){return None}
        super::maintenance::tool_scope(&self.text,action)
    }
    /// Full access: reach the front window whatever the request said.
    pub fn grant(&mut self, window: Option<(u32, i32)>) {
        self.open = true;
        self.review = false;
        self.window = window.filter(|(id, pid)| *id != 0 && *pid > 0);
    }
    pub fn access(&self, action: &str, value: &str) -> Access {
        if self.open && !private_term(value) && (action != "screen" || self.window.is_some()) {
            return Access::Requested;
        }
        if self.text.is_empty() || private_term(value) {
            return Access::Unrelated;
        }
        let requested = match action {
            #[cfg(target_os="macos")]
            "storage"|"clear_cache"=>value.is_empty() && self.storage(action).is_some(),
            "screen" => self.window.is_some(),
            "guide" => contains_any(
                &self.text,
                &[
                    "walk",
                    "show",
                    "guide",
                    "where",
                    "point",
                    "highlight",
                    "annotate",
                    "bubble",
                    "help me",
                ],
            ),
            "open" => {
                let app = normalized(value);
                let name = app.strip_prefix("microsoft ").unwrap_or(&app);
                contains_any(
                    &self.text,
                    &["open", "launch", "start", "bring up", "go to"],
                ) && contains_words(&self.text, name)
            }
            "preview" => {
                let path = Path::new(value);
                !value.is_empty()
                    && !path.is_absolute()
                    && path
                        .components()
                        .all(|p| matches!(p, std::path::Component::Normal(_)))
                    && !value.split('/').any(|s| s.starts_with('.'))
                    && self.names_file(value)
                    && contains_any(
                        &self.text,
                        &[
                            "read",
                            "summarize",
                            "use",
                            "using",
                            "draft",
                            "preview",
                            "compare",
                            "review",
                            "analyze",
                            "check",
                            "explain",
                            "look",
                            "find",
                            "from",
                        ],
                    )
            }
            "search" => {
                let words = normalized(value);
                words.len() >= 3
                    && contains_words(&self.text, &words)
                    && contains_any(
                        &self.text,
                        &["find", "look for", "search", "which files", "locate"],
                    )
            }
            _ => false,
        };
        if !requested {
            Access::Unrelated
        } else if self.review && matches!(action, "screen" | "preview" | "search") {
            Access::Review
        } else {
            Access::Requested
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn pixels_require_a_visual_request_and_an_exact_window() {
        for phrase in [
            "Read this window",
            "What is the current window called?",
            "Watch a movie",
            "Look at my screen but ask first",
            "Watch this screen text only",
            "Don't watch this window",
            "Tell me about screen resolution",
            "Open the Downloads folder",
        ] {
            let mut t = Task::new(phrase);
            t.bind(25, 110);
            assert!(!t.wants_pixels(), "{phrase}");
            assert!(!t.requests_visuals(),"{phrase}");
        }
        for instruction in [
            "Watch a movie in this window",
            "Which monitor is this window on",
            "Follow a link from my screen",
            "Read this window and give me text only",
            "Watch this window but no screenshots",
        ] {
            let mut t = Task::new(instruction);
            t.bind(25, 110);
            assert!(!t.wants_pixels(), "{instruction}");
        }
        let mut live = Task::new("Watch this window and report the changing colors.");
        assert!(live.requests_visuals());
        assert!(!live.wants_pixels());
        live.bind(25, 110);
        assert!(live.watches_window() && live.wants_pixels());
        assert!(!live.awaits_change());
        let mut conditional=Task::new("Watch this window and tell me if the list grows.");
        assert!(!conditional.awaits_change());
        conditional.bind(38,43);
        assert!(conditional.awaits_change());
        let mut still = Task::new("Look at my screen and tell me the color of the dot");
        still.bind(25, 110);
        assert!(!still.watches_window() && still.wants_pixels());
    }

    use super::*;
    #[test]
    fn continuing_an_explicit_watch_preserves_the_window_boundary(){
        for text in ["Keep watching this window until my second update","Observe this window and alert me when the status changes","Continue watching my screen until the list grows"]{
            let mut task=Task::new(text); assert!(!task.awaits_change());
            task.bind(77,90); assert!(task.awaits_change(),"{text}");
        }
        for text in ["I am watching a video in this window","Do not keep watching my screen","Keep watching this window but ask first","Keep watching my screen, text only"]{
            let mut task=Task::new(text);task.bind(77,90);assert!(!task.wants_pixels(),"{text}");
        }
    }
    #[test]
    fn ordinary_questions_never_open_the_desktop_or_request_an_approval() {
        for text in [
            "What’s seventeen times twenty three?",
            "Review the shelf",
            "Why is my screen resolution important without looking at it?",
            "Do not read my screen",
            "What's on my credit card",
        ] {
            let mut task = Task::new(text);
            task.bind(33, 75);
            for (op, arg) in [
                ("screen", ""),
                ("preview", "orders.txt"),
                ("search", "taxes"),
                ("open", "Excel"),
            ] {
                assert_eq!(task.access(op, arg), Access::Unrelated, "{text}")
            }
        }
    }
    #[test]
    fn explicit_target_or_rejected() {
        let mut t = Task::new("Read this window and explain the total");
        assert_eq!(t.access("screen", ""), Access::Unrelated);
        t.bind(7, 80);
        assert_eq!(t.window(), Some((7, 80)));
        assert_eq!(t.access("screen", ""), Access::Requested);
        let t = Task::new("Please review inventory.txt");
        assert_eq!(t.access("preview", "inventory.txt"), Access::Requested);
        assert_eq!(t.access("preview", "../inventory.txt"), Access::Unrelated);
        assert_eq!(t.access("preview", "other.txt"), Access::Unrelated);
        assert_eq!(
            Task::new("Review inventory.txt and ask first").access("preview", "inventory.txt"),
            Access::Review
        );
        assert!(private_text("Please keep my private key safe"));
        assert_eq!(
            Task::new("Review sales-inventory.txt.").access("preview", "sales/inventory.txt"),
            Access::Unrelated
        );
        assert_eq!(
            Task::new("Review sales/inventory.txt.").access("preview", "inventory.txt"),
            Access::Unrelated
        );
        assert_eq!(
            Task::new("Read 'sales/inventory.txt'").access("preview", "sales/inventory.txt"),
            Access::Requested
        );
        assert_eq!(
            Task::new("Review inventory.txt.bak").access("preview", "inventory.txt"),
            Access::Unrelated
        );
        assert_eq!(
            Task::new("Review inventory.txt.").access("preview", "inventory.txt"),
            Access::Requested
        );
    }
}
