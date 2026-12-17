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
    // Named here so the model picks another or says so, instead of hunting the screen for it.
    let mut here: Vec<&str> = apps.iter().map(|(n, _)| n.as_str()).collect();
    here.sort_unstable();
    here.dedup();
    here.truncate(60);
    Err(format!("no app called \"{name}\". Installed: {}", here.join(", ")))
}

fn fold(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// What `open` was given.
#[derive(Debug, PartialEq)]
pub enum Target {
    /// Words to look up among the installed apps.
    Name,
    /// An installed bundle id, or a link with its own scheme: passed on as written.
    AsWritten,
    /// A web address said without its scheme, completed.
    Web(String),
    /// Looks like a bundle id, and no such app is installed. Launching it anyway hangs for minutes.
    Missing,
}

pub fn read(target: &str, apps: &[(String, String)]) -> Target {
    if target.contains("://") {
        return Target::AsWritten;
    }
    // "open example.com in Safari": the last words are not part of the address.
    let first = target.split_once(" in ").map_or(target, |(address, _)| address);
    if first.contains(char::is_whitespace) || !first.contains(['.', '/']) || first.ends_with('.') {
        return Target::Name;
    }
    if apps.iter().any(|(_, id)| id.eq_ignore_ascii_case(first)) {
        return Target::AsWritten;
    }
    let host = first.split('/').next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let local = name == "localhost" || name.parse::<std::net::Ipv4Addr>().is_ok() || host.contains(':');
    let ending = name.rsplit('.').next().unwrap_or_default();
    let web = local
        || first.contains('/')
        || name.starts_with("www.")
        || ["com", "org", "net", "io", "dev", "co", "edu", "gov", "us", "uk", "ai", "html"].contains(&ending);
    match web {
        true => Target::Web(format!("{}://{target}", if local { "http" } else { "https" })),
        false => Target::Missing,
    }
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
        assert!(resolve("Slack", &apps()).unwrap_err().ends_with("Installed: Google Maps, Maps, Safari"));
    }

    #[test]
    fn ids_and_links_are_left_alone_and_bare_addresses_completed() {
        assert_eq!(read("com.apple.Maps", &apps()), Target::AsWritten);
        assert_eq!(read("https://example.com/a b", &apps()), Target::AsWritten);
        assert_eq!(read("Google Maps", &apps()), Target::Name);
        assert_eq!(read("Safari", &apps()), Target::Name);
        assert_eq!(read("127.0.0.1:8931/form.html", &apps()), Target::Web("http://127.0.0.1:8931/form.html".into()));
        assert_eq!(read("example.com in Safari", &apps()), Target::Web("https://example.com in Safari".into()));
        assert_eq!(read("com.apple.mobilenotes", &apps()), Target::Missing);
    }
}
