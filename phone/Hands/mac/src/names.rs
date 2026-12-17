//! `open Safari` to `open com.apple.mobilesafari`: the model says the name it knows.

/// The bundle id for an app name, or a short list of what it could have meant.
pub fn resolve(name: &str, apps: &[(String, String)]) -> Result<String, String> {
    let wanted = fold(name);
    for matches in [
        |have: &str, want: &str| have == want,
        |have: &str, want: &str| have.starts_with(want),
        |have: &str, want: &str| have.contains(want),
    ] {
        let found: Vec<&(String, String)> = apps.iter().filter(|(n, _)| matches(&fold(n), &wanted)).collect();
        match found.as_slice() {
            [] => continue,
            [one] => return Ok(one.1.clone()),
            many => {
                return Err(format!(
                    "\"{name}\" could be {}",
                    many.iter().take(6).map(|(n, id)| format!("{n} ({id})")).collect::<Vec<_>>().join(", ")
                ))
            }
        }
    }
    Err(format!("no app called \"{name}\""))
}

fn fold(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// A bundle id or a URL is passed on as written.
pub fn is_name(target: &str) -> bool {
    let id = target.contains('.') && !target.contains(' ') && !target.ends_with('.');
    !(id || target.contains("://"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> Vec<(String, String)> {
        [("Maps", "com.apple.Maps"), ("Google Maps", "com.google.Maps"), ("Safari", "com.apple.mobilesafari")]
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .to_vec()
    }

    #[test]
    fn the_exact_name_wins_over_a_longer_one() {
        assert_eq!(resolve("maps", &apps()).unwrap(), "com.apple.Maps");
        assert_eq!(resolve("google maps", &apps()).unwrap(), "com.google.Maps");
        assert_eq!(resolve("safa", &apps()).unwrap(), "com.apple.mobilesafari");
        assert!(resolve("a", &apps()).unwrap_err().contains("could be"));
        assert!(resolve("Slack", &apps()).is_err());
    }

    #[test]
    fn ids_and_links_are_left_alone() {
        assert!(!is_name("com.apple.Maps"));
        assert!(!is_name("https://example.com/a b"));
        assert!(is_name("Google Maps"));
        assert!(is_name("Safari"));
    }
}
