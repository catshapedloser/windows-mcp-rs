//! The engine folder Pilot's ChatGPT sessions run in. It holds none of the
//! owner's rules, memories, plugins or connections, only a link to their
//! sign-in, so the model is handed Pilot's tools and nothing else.

use serde_json::{json, Value};
use std::io;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The engine resolves these links and writes through them, so a refreshed
/// sign-in stays the one every other ChatGPT app on this Mac uses.
const SHARED: [&str; 2] = ["auth.json", "auth.lock"];
/// Catalogue entries that swap direct tool calls for a script sandbox, or add
/// helper agents, patching and search next to Pilot's tools.
const EXTRAS: [&str; 3] = ["tool_mode", "multi_agent_version", "apply_patch_tool_type"];

pub(super) struct EngineHome {
    pub dir: PathBuf,
    /// Absent until another ChatGPT app has fetched the model list.
    pub catalog: Option<PathBuf>,
}

fn private_dir(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    Ok(())
}

pub(super) fn prepare(base: &Path, owner: &Path) -> io::Result<EngineHome> {
    let dir = base.join("engine");
    private_dir(&dir)?;
    if dir.is_symlink() || !dir.is_dir() || dir == owner {
        return Err(io::Error::other("Unsafe engine directory"));
    }
    private_dir(owner)?;
    for name in SHARED {
        let (link, target) = (dir.join(name), owner.join(name));
        match std::fs::read_link(&link) {
            Ok(current) if current == target => continue,
            _ if link.symlink_metadata().is_ok() => std::fs::remove_file(&link)?,
            _ => {}
        }
        symlink(&target, &link)?;
    }
    let catalog = lean_catalog(&owner.join("models_cache.json"), &dir.join("models.json"));
    Ok(EngineHome { dir, catalog })
}

fn lean_catalog(source: &Path, target: &Path) -> Option<PathBuf> {
    let mut cache: Value = serde_json::from_slice(&std::fs::read(source).ok()?).ok()?;
    let models = cache.get_mut("models")?.as_array_mut()?;
    if models.is_empty() {
        return None;
    }
    for model in models.iter_mut().filter_map(Value::as_object_mut) {
        for key in EXTRAS {
            model.remove(key);
        }
        model.insert("experimental_supported_tools".into(), json!([]));
        model.insert("supports_search_tool".into(), json!(false));
    }
    let partial = target.with_extension("partial");
    std::fs::write(&partial, serde_json::to_vec(&json!({"models":models})).ok()?).ok()?;
    std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600)).ok()?;
    std::fs::rename(&partial, target).ok()?;
    Some(target.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pilot-engine-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn shares_the_sign_in_and_nothing_else() {
        let root = scratch("links");
        let (owner, base) = (root.join("owner"), root.join("state"));
        std::fs::create_dir_all(&owner).unwrap();
        std::fs::write(owner.join("auth.json"), "{}").unwrap();
        std::fs::write(owner.join("config.toml"), "notify=[\"x\"]").unwrap();
        std::fs::write(owner.join("AGENTS.md"), "personal rules").unwrap();
        std::fs::write(
            owner.join("models_cache.json"),
            r#"{"models":[{"slug":"m","tool_mode":"code_mode_only","multi_agent_version":"v2"}]}"#,
        )
        .unwrap();
        // A plain file left where the link belongs is replaced.
        std::fs::create_dir_all(base.join("engine")).unwrap();
        std::fs::write(base.join("engine/auth.json"), "stale").unwrap();

        let home = prepare(&base, &owner).unwrap();
        assert_eq!(std::fs::read_link(home.dir.join("auth.json")).unwrap(), owner.join("auth.json"));
        assert!(!home.dir.join("config.toml").exists() && !home.dir.join("AGENTS.md").exists());
        let catalog: Value = serde_json::from_slice(&std::fs::read(home.catalog.unwrap()).unwrap()).unwrap();
        let model = &catalog["models"][0];
        assert_eq!(model["slug"], "m");
        assert!(model["tool_mode"].is_null() && model["multi_agent_version"].is_null());
        // Writing through the link reaches the owner's own sign-in.
        std::fs::write(home.dir.join("auth.json"), "new").unwrap();
        assert_eq!(std::fs::read_to_string(owner.join("auth.json")).unwrap(), "new");
        assert!(prepare(&base, &owner).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_model_list_leaves_the_engine_default() {
        let root = scratch("bare");
        let home = prepare(&root.join("state"), &root.join("owner")).unwrap();
        assert!(home.catalog.is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
