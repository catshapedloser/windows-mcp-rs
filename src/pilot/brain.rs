//! Which company's model is answering. It follows the chosen model and nothing
//! else, so there is one place to add the next one.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Brain {
    #[default]
    ChatGpt,
    Claude,
    /// Google's Antigravity, spoken to over the Agent Client Protocol.
    Gemini,
    /// A model on this Mac, which needs no account.
    Local,
}

impl Brain {
    /// The provider a model belongs to. No chosen model means no opinion.
    pub fn of(model: &str) -> Option<Self> {
        match model {
            "" => None,
            m if m.starts_with("claude-") => Some(Self::Claude),
            m if m.starts_with("gemini-") => Some(Self::Gemini),
            m if m.starts_with("holo") => Some(Self::Local),
            _ => Some(Self::ChatGpt),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT",
            Self::Claude => "Claude",
            Self::Gemini => "Gemini",
            Self::Local => "Holo4",
        }
    }
    /// The company that makes the model, as the badge names it.
    pub fn company(self) -> &'static str {
        match self {
            Self::ChatGpt => "OpenAI",
            Self::Claude => "Anthropic",
            Self::Gemini => "Google",
            Self::Local => "H Company",
        }
    }
    /// The provider name its engine reports for a thread.
    pub fn wire(self) -> &'static str {
        match self {
            Self::ChatGpt => "openai",
            Self::Claude => "anthropic",
            Self::Gemini => "google",
            Self::Local => "local",
        }
    }
    pub fn stopped_answering(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT stopped answering. Say it again.",
            Self::Claude => "Claude stopped answering. Say it again.",
            Self::Gemini => "Gemini stopped answering. Say it again.",
            Self::Local => "Holo4 stopped answering. Say it again.",
        }
    }
    pub fn connected(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT connected",
            Self::Claude => "Claude connected",
            Self::Gemini => "Gemini connected",
            Self::Local => "Holo4 is ready on this Mac",
        }
    }
    pub fn asking(self) -> &'static str {
        match self {
            Self::ChatGpt => "Asking ChatGPT",
            Self::Claude => "Asking Claude",
            Self::Gemini => "Asking Gemini",
            Self::Local => "Asking Holo4",
        }
    }
    pub fn connecting(self) -> &'static str {
        match self {
            Self::ChatGpt => "Connecting to ChatGPT",
            Self::Claude => "Connecting to Claude",
            Self::Gemini => "Connecting to Gemini",
            Self::Local => "Starting Holo4",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_model_decides_and_no_model_decides_nothing() {
        assert_eq!(Brain::of(""), None);
        assert_eq!(Brain::of("claude-haiku"), Some(Brain::Claude));
        assert_eq!(Brain::of("gemini-4-carbon"), Some(Brain::Gemini));
        assert_eq!(Brain::of("holo4"), Some(Brain::Local));
        assert_eq!(Brain::of("gpt-6.3-astra"), Some(Brain::ChatGpt));
    }
}
