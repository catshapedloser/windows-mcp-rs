//! Read-only inventory and duplicate detection. This module has no network,
//! command, UI or deletion API. Report names are relative to the chosen root.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

const MAX_ENTRIES: usize = 100_000;
const MAX_HASH_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const SAMPLE_LIMIT: usize = 8;
pub type R<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    Inventory,
    Duplicates,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Scanning,
    Comparing,
    Checking,
    Verified,
    Incomplete,
    Stopped,
    Interrupted,
    Failed,
}
impl Phase {
    pub fn running(self) -> bool {
        matches!(self, Self::Scanning | Self::Comparing | Self::Checking)
    }
}
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Counts {
    pub files: u64,
    pub bytes: u64,
    pub folders: u64,
    pub read_bytes: u64,
    pub duplicate_groups: u64,
    pub extra_copies: u64,
    pub extra_bytes: u64,
    pub ignored: u64,
    pub unreadable: u64,
    pub changed: u64,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Pair {
    pub first: String,
    pub other: String,
    pub bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub goal: Goal,
    pub phase: Phase,
    pub elapsed_ms: u64,
    pub finish_offline: bool,
    pub counts: Counts,
    pub examples: Vec<Pair>,
    pub detail: String,
}
impl Report {
    pub fn new(id: String, goal: Goal, finish_offline: bool) -> Self {
        Self {
            id,
            goal,
            phase: Phase::Scanning,
            elapsed_ms: 0,
            finish_offline,
            counts: Counts::default(),
            examples: vec![],
            detail: String::new(),
        }
    }
    fn skip(&mut self) {
        self.counts.ignored += 1;
    }
    fn unreadable(&mut self) {
        self.counts.unreadable += 1;
    }
}
#[derive(PartialEq, Eq, Clone, Debug)]
struct Stamp {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: SystemTime,
    changed: (i64, i64),
}
impl Stamp {
    fn get(meta: &fs::Metadata) -> Option<Self> {
        Some(Self {
            device: meta.dev(),
            inode: meta.ino(),
            bytes: meta.len(),
            modified: meta.modified().ok()?,
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}
#[derive(Debug)]
struct Entry {
    path: PathBuf,
    stamp: Stamp,
}
impl Entry {
    fn unchanged(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .ok()
            .filter(|m| !m.is_symlink())
            .and_then(|m| Stamp::get(&m))
            .as_ref()
            == Some(&self.stamp)
    }
    fn short(&self, root: &Path) -> String {
        self.path
            .strip_prefix(root)
            .unwrap_or(Path::new(""))
            .to_string_lossy()
            .chars()
            .filter(|c| !c.is_control())
            .take(180)
            .collect()
    }
}
pub fn check_root(path: &Path) -> R<PathBuf> {
    if !path.is_absolute() || path.is_symlink() || !path.is_dir() {
        return Err("Choose a local folder, not a shortcut");
    }
    let base = path.canonicalize().map_err(|_| "Cannot open this folder")?;
    if base.parent().is_none()
        || base
            .components()
            .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
    {
        return Err("Choose a specific visible work folder");
    }
    Ok(base)
}
fn excluded(name: &std::ffi::OsStr) -> bool {
    let s = name.as_encoded_bytes();
    s.starts_with(b".")
        || [
            ".app",
            ".photoslibrary",
            ".icloud",
            ".keychain-db",
            ".bundle",
            ".framework",
        ]
        .iter()
        .any(|suffix| {
            s.len() >= suffix.len()
                && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
        })
}

fn digest(
    file: &Entry,
    buffer: &mut [u8],
    out: &mut Report,
    update: &mut impl FnMut(&mut Report) -> R<()>,
) -> R<Option<[u8; 32]>> {
    if !file.unchanged() || file.path.canonicalize().ok().as_ref() != Some(&file.path) {
        out.counts.changed += 1;
        return Ok(None);
    }
    let Ok(mut fd) = fs::File::open(&file.path) else {
        out.unreadable();
        return Ok(None);
    };
    if fd.metadata().ok().and_then(|m| Stamp::get(&m)).as_ref() != Some(&file.stamp) {
        out.counts.changed += 1;
        return Ok(None);
    }
    let mut hash = Sha256::new();
    let mut read = 0;
    loop {
        update(out)?;
        let n = match fd.read(buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                out.unreadable();
                return Ok(None);
            }
        };
        read += n as u64;
        if read > file.stamp.bytes {
            out.counts.changed += 1;
            return Ok(None);
        }
        out.counts.read_bytes += n as u64;
        hash.update(&buffer[..n]);
    }
    if read != file.stamp.bytes || !file.unchanged() {
        out.counts.changed += 1;
        return Ok(None);
    }
    Ok(Some(hash.finalize().into()))
}

/// Hooks receive progress and can terminate in every bounded file read and
/// during enumeration. Only equal-size candidates need a content read.
pub fn scan(
    path: &Path,
    report: &mut Report,
    mut update: impl FnMut(&mut Report) -> R<()>,
) -> R<()> {
    let root = check_root(path)?;
    let meta = root.symlink_metadata().map_err(|_| "Folder unavailable")?;
    let device = meta.dev();
    let mut dirs = vec![Entry {
        path: root.clone(),
        stamp: Stamp::get(&meta).ok_or("Folder metadata unavailable")?,
    }];
    let mut ids = HashSet::<(u64, u64)>::new();
    let mut sizes = BTreeMap::<u64, Vec<Entry>>::new();
    let mut visited = 0;
    let mut i = 0;
    while i < dirs.len() {
        update(report)?;
        let dir = &dirs[i];
        i += 1;
        if !dir.unchanged() || dir.path.canonicalize().ok().as_ref() != Some(&dir.path) {
            report.counts.changed += 1;
            continue;
        }
        let Ok(items) = fs::read_dir(&dir.path) else {
            if i == 1 {
                return Err("Cannot read this folder");
            }
            report.unreadable();
            continue;
        };
        report.counts.folders += 1;
        for item in items {
            update(report)?;
            visited += 1;
            if visited > MAX_ENTRIES {
                return Err("More than 100000 entries. Choose a smaller folder");
            }
            let Ok(entry) = item else {
                report.unreadable();
                continue;
            };
            if excluded(&entry.file_name()) {
                report.skip();
                continue;
            }
            let Ok(m) = entry.metadata() else {
                report.unreadable();
                continue;
            };
            if m.dev() != device || m.is_symlink() || (!m.is_file() && !m.is_dir()) {
                report.skip();
                continue;
            }
            #[cfg(target_os = "macos")]
            {
                use std::os::macos::fs::MetadataExt as MacMetadata;
                // SF_DATALESS. Never download cloud placeholders to compare.
                if MacMetadata::st_flags(&m) & 0x4000_0000 != 0 {
                    report.skip();
                    continue;
                }
            }
            if !ids.insert((m.dev(), m.ino())) {
                report.skip();
                continue;
            }
            let Some(stamp) = Stamp::get(&m) else {
                report.unreadable();
                continue;
            };
            let entry = Entry {
                path: entry.path(),
                stamp,
            };
            if m.is_dir() {
                dirs.push(entry);
                continue;
            }
            report.counts.files += 1;
            report.counts.bytes = report
                .counts
                .bytes
                .checked_add(m.len())
                .ok_or("Total bytes too large")?;
            sizes.entry(m.len()).or_default().push(entry);
        }
    }
    if report.goal == Goal::Duplicates {
        report.phase = Phase::Comparing;
        update(report)?;
        let mut buffer = vec![0u8; 256 * 1024];
        for (&size, files) in sizes
            .iter_mut()
            .rev()
            .filter(|(size, files)| **size > 0 && files.len() > 1)
        {
            if size.saturating_mul(files.len() as u64)
                > MAX_HASH_BYTES.saturating_sub(report.counts.read_bytes)
            {
                return Err("Equal-size candidates exceed 16 GiB. Choose a smaller folder");
            }
            files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            let mut seen = HashMap::<[u8; 32], (&Entry, bool)>::new();
            for file in files.iter() {
                let Some(key) = digest(file, &mut buffer, report, &mut update)? else {
                    continue;
                };
                if let Some((other, group)) = seen.get_mut(&key) {
                    if !*group {
                        *group = true;
                        report.counts.duplicate_groups += 1
                    }
                    report.counts.extra_copies += 1;
                    report.counts.extra_bytes += size;
                    if report.examples.len() < SAMPLE_LIMIT {
                        report.examples.push(Pair {
                            first: other.short(&root),
                            other: file.short(&root),
                            bytes: size,
                        })
                    }
                } else {
                    seen.insert(key, (file, false));
                }
            }
        }
        crate::vision_ring::zeroize_slice(&mut buffer);
    }
    report.phase = Phase::Checking;
    update(report)?;
    for entry in dirs.iter().chain(sizes.values().flatten()) {
        update(report)?;
        if !entry.unchanged() {
            report.counts.changed += 1;
        }
    }
    if report.counts.changed + report.counts.unreadable > 0 {
        report.phase = Phase::Incomplete;
        report.detail = "Some items changed or could not be read. Results are partial.".into();
        report.examples.clear();
    } else {
        report.phase = Phase::Verified;
        report.detail = match report.goal {
            Goal::Inventory => "Counted visible local files and checked the folder again.",
            Goal::Duplicates => "Compared equal sizes with SHA256 and checked the folder again.",
        }
        .into();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pilot-review-{}", crate::util::rand_token(10)));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("shelf")).unwrap();
        for (name, data) in [
            ("first", "a123"),
            ("shelf/copy", "a123"),
            ("different", "b123"),
            ("unique", "long file"),
            (".hidden", "a123"),
            ("empty", ""),
        ] {
            fs::write(dir.join(name), data).unwrap()
        }
        fs::hard_link(dir.join("first"), dir.join("another hardlink")).unwrap();
        std::os::unix::fs::symlink(dir.join("shelf"), dir.join("link")).unwrap();
        dir
    }
    #[test]
    fn compare_only_same_size_and_ignore_aliases() {
        let root = fixture();
        let mut r = Report::new("job".into(), Goal::Duplicates, false);
        scan(&root, &mut r, |_| Ok(())).unwrap();
        assert_eq!(r.phase, Phase::Verified);
        assert_eq!(r.counts.files, 5);
        assert_eq!(r.counts.ignored, 3);
        assert_eq!(r.counts.read_bytes, 12);
        assert_eq!(r.counts.extra_bytes, 4);
        assert_eq!(r.counts.extra_copies, 1);
        assert_eq!(r.examples.len(), 1);
        let mut counts = Report::new("job".into(), Goal::Inventory, false);
        scan(&root, &mut counts, |_| Ok(())).unwrap();
        assert_eq!(counts.counts.read_bytes, 0);
        fs::remove_dir_all(root).unwrap()
    }
    #[test]
    fn changed_or_stopped_never_verified() {
        let root = fixture();
        let mut r = Report::new("job".into(), Goal::Duplicates, false);
        let mut change = true;
        scan(&root, &mut r, |r| {
            if r.phase == Phase::Checking && change {
                change = false;
                fs::write(root.join("first"), "different").unwrap()
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(r.phase, Phase::Incomplete);
        assert!(r.examples.is_empty());
        let mut halted = Report::new("job".into(), Goal::Inventory, false);
        assert_eq!(
            scan(&root, &mut halted, |_| Err("stop")).unwrap_err(),
            "stop"
        );
        assert!(halted.phase.running());
        fs::remove_dir_all(root).unwrap()
    }
}
