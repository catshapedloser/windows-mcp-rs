//! On-device storage actions. No input string can name a file. Only
//! independently regenerable cache formats are eligible. A scan or a
//! successful unlink alone does not prove space was returned to the volume.
use super::maintenance::Storage;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs,
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_RECORDS: usize = 12000;
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const DAY: i64 = 86400;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Preview,
    Build,
    Compiler,
    Package,
}
#[derive(Default)]
struct ResultSet {
    scanned: usize,
    selected: usize,
    logical: u64,
    removed: usize,
    bytes: u64,
    previews: usize,
    builds: usize,
    modules: usize,
    packages: usize,
    skipped: usize,
    capped: bool,
    before: Option<u64>,
    after: Option<u64>,
}
fn size(n: u64) -> String {
    match n {
        0..=999 => format!("{n} B"),
        1000..=999_999 => format!("{:.0} KB", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.2} GB", n as f64 / 1e9),
    }
}
fn free(dir: &Path) -> Option<u64> {
    let folder = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the name is NUL terminated and statvfs initializes the output on success.
    let info = unsafe {
        if libc::statvfs(folder.as_ptr(), info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    (info.f_bavail as u64).checked_mul(info.f_frsize as u64)
}
impl ResultSet {
    fn report(&self, mode: Storage) -> String {
        let mut result = match mode {
            Storage::Available => String::new(),
            Storage::Estimate => format!(
                "Up to {} of disposable cache found. Nothing removed.",
                size(self.logical)
            ),
            _ if self.removed == 0 => "No eligible temporary files found. Nothing removed.".into(),
            _ => {
                let groups = [
                    (self.previews, "old Pilot preview"),
                    (self.builds, "retired build file"),
                    (self.modules, "old compiler module"),
                    (self.packages, "cached installer"),
                ];
                let names = groups
                    .into_iter()
                    .filter(|(n, _)| *n > 0)
                    .map(|(n, k)| format!("{n} {k}{}", if n == 1 { "" } else { "s" }))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Cleared {names} ({}). Kept the originals.",
                    size(self.bytes)
                )
            }
        };
        if !result.is_empty() {
            result.push('\n')
        }
        match (self.before, self.after) {
            (Some(start), Some(end)) if self.removed > 0 && start != end => result.push_str(
                &format!("Free space went from {} to {}.", size(start), size(end)),
            ),
            (_, Some(end)) => result.push_str(&format!("{} free on this Mac.", size(end))),
            _ => result.push_str("Couldn’t verify free space on this Mac."),
        }
        if self.capped {
            result.push_str(" Reached the limit for this pass.")
        }
        if self.skipped > 0 {
            result.push_str(" Some files were busy or couldn’t be verified.")
        }
        result
    }
}
fn preview(name: &str) -> bool {
    name.strip_prefix("Reading copy ")
        .and_then(|p| p.strip_suffix(".pdf"))
        .is_some_and(|id| {
            id.len() == 8
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
        })
}
fn check_name(name: &str, group: Bucket) -> bool {
    if name.starts_with('.') || name.len() > 220 {
        return false;
    }
    match group {
        Bucket::Preview => preview(name),
        Bucket::Build => name.strip_suffix(".pilotcache").is_some_and(|hash| {
            hash.len() == 64 && hash.as_bytes().iter().all(u8::is_ascii_hexdigit)
        }),
        Bucket::Compiler => name.ends_with(".pcm") && name.contains('-'),
        Bucket::Package => name.split_once("--").is_some_and(|(hash, archive)| {
            hash.len() == 64
                && hash.as_bytes().iter().all(u8::is_ascii_hexdigit)
                && (archive.ends_with(".bottle.tar.gz") || archive.ends_with(".bottle.tar.zst"))
        }),
    }
}
fn validated(mut file: fs::File, group: Bucket, name: &str, canceled: &impl Fn() -> bool) -> bool {
    match group {
        Bucket::Build => {
            let mut digest = Sha256::new();
            let mut buf = [0; 64 * 1024];
            let mut read = 0;
            loop {
                if canceled() {
                    return false;
                }
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        read += n;
                        if read > 128 * 1024 * 1024 {
                            return false;
                        }
                        digest.update(&buf[..n])
                    }
                    Err(_) => return false,
                }
            }
            name == format!("{:x}.pilotcache", digest.finalize())
        }
        Bucket::Compiler | Bucket::Package => {
            let mut data = [0u8; 4];
            file.read_exact(&mut data).is_ok()
                && match group {
                    Bucket::Compiler => data == *b"CPCH",
                    _ => data.starts_with(&[0x1f, 0x8b, 8]) || data == [0x28, 0xb5, 0x2f, 0xfd],
                }
        }
        _ => true,
    }
}
fn directory(at: &Path) -> Option<fs::File> {
    let folder = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(at)
        .ok()?;
    let meta = folder.metadata().ok()?;
    if meta.uid() != super::socket::uid() || !meta.is_dir() || meta.mode() & 0o022 != 0 {
        return None;
    }
    Some(folder)
}
fn same(meta: &fs::Metadata, dir: &fs::File, name: &CStr) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: descriptors and names remain live. Refuse aliases and changed files.
    let check = unsafe {
        if libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            info.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        ) != 0
        {
            return false;
        }
        info.assume_init()
    };
    check.st_ino == meta.ino()
        && check.st_dev as u64 == meta.dev()
        && check.st_nlink == 1
        && check.st_mode & libc::S_IFMT == libc::S_IFREG
        && check.st_uid == meta.uid()
        && check.st_size as u64 == meta.size()
        && check.st_mtime == meta.mtime()
        && check.st_mtime_nsec == meta.mtime_nsec()
}
fn sweep(
    folder: &Path,
    bucket: Bucket,
    run: bool,
    r: &mut ResultSet,
    now: i64,
    canceled: &impl Fn() -> bool,
) {
    if canceled() || r.capped {
        return;
    }
    // All ancestors, not just the last directory, must be real.
    if folder.canonicalize().ok().as_deref() != Some(folder) {
        return;
    }
    let Some(dir) = directory(folder) else { return };
    if matches!(bucket, Bucket::Preview | Bucket::Build)
        && dir.metadata().is_ok_and(|m| m.mode() & 0o077 != 0)
    {
        return;
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if canceled() {
            return;
        }
        r.scanned += 1;
        if r.scanned > MAX_RECORDS || r.logical >= MAX_BYTES {
            r.capped = true;
            return;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !check_name(name, bucket) {
            continue;
        }
        let Ok(key) = CString::new(name) else {
            continue;
        };
        // SAFETY: opening a single basename under a validated, owned descriptor.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                key.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            continue;
        }
        // SAFETY: the descriptor above belongs solely to this File.
        let file = unsafe { fs::File::from_raw_fd(fd) };
        let Ok(m) = file.metadata() else { continue };
        if !m.is_file()
            || m.uid() != super::socket::uid()
            || m.nlink() != 1
            || m.len() == 0
            || m.len() > 128 * 1024 * 1024
        {
            continue;
        }
        let age = match bucket {
            Bucket::Preview => DAY,
            Bucket::Build => 0, // explicitly retired by the build that owned it
            Bucket::Compiler | Bucket::Package => 14 * DAY,
        };
        if m.mtime() > now - age || (age > DAY && m.atime() > now - age) || !same(&m, &dir, &key) {
            continue;
        }
        if r.logical + m.len() > MAX_BYTES {
            r.capped = true;
            break;
        }
        if (run || bucket == Bucket::Build) && !validated(file, bucket, name, canceled) {
            continue;
        }
        r.logical += m.len();
        r.selected += 1;
        if !run || canceled() {
            continue;
        }
        if !same(&m, &dir, &key) {
            r.skipped += 1;
            continue;
        }
        // SAFETY: unlinkat does not follow the final path component. Never
        // operate on directories or accept a path chosen by an agent.
        let absent = unsafe {
            let mut next = std::mem::MaybeUninit::<libc::stat>::uninit();
            libc::unlinkat(dir.as_raw_fd(), key.as_ptr(), 0) == 0
                && libc::fstatat(
                    dir.as_raw_fd(),
                    key.as_ptr(),
                    next.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                ) != 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound
        };
        if !absent {
            r.skipped += 1;
            continue;
        }
        r.removed += 1;
        r.bytes += m.len();
        match bucket {
            Bucket::Preview => r.previews += 1,
            Bucket::Build => r.builds += 1,
            Bucket::Compiler => r.modules += 1,
            Bucket::Package => r.packages += 1,
        }
    }
}
fn inspect(
    root: &Path,
    home: Option<&Path>,
    mode: Storage,
    canceled: impl Fn() -> bool,
) -> ResultSet {
    let Ok(base) = fs::canonicalize(root) else {
        return ResultSet::default();
    };
    let mut report = ResultSet {
        before: free(&base),
        ..Default::default()
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let run = matches!(mode, Storage::Reclaim | Storage::Pilot);
    if mode != Storage::Available && directory(&base).is_some() && !root.is_symlink() {
        sweep(
            &base.join("previews"),
            Bucket::Preview,
            run,
            &mut report,
            now,
            &canceled,
        );
        sweep(
            &base.join("rebuildable"),
            Bucket::Build,
            run,
            &mut report,
            now,
            &canceled,
        );
        if let Some(folder) = home.filter(|_| mode != Storage::Pilot) {
            let app = folder.join("Library/Application Support/CircuitPaw Pilot");
            // A disposable profile never gains access to the user's caches.
            if base == app || base == app.join("Phone") {
                sweep(
                    &folder.join("Library/Caches/Homebrew/downloads"),
                    Bucket::Package,
                    run,
                    &mut report,
                    now,
                    &canceled,
                );
                let path = folder.join("Library/Developer/Xcode/DerivedData/ModuleCache.noindex");
                if path.canonicalize().ok().as_ref() == Some(&path) && directory(&path).is_some() {
                    if let Ok(groups) = fs::read_dir(&path) {
                        for child in groups.flatten().take(128) {
                            if canceled() || report.capped {
                                break;
                            }
                            if child.file_type().is_ok_and(|t| t.is_dir())
                                && child
                                    .file_name()
                                    .to_string_lossy()
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric())
                            {
                                sweep(
                                    &child.path(),
                                    Bucket::Compiler,
                                    run,
                                    &mut report,
                                    now,
                                    &canceled,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    report.after = free(&base);
    report
}
pub(super) async fn perform(root: PathBuf, mode: Storage, generation: u64) -> Option<String> {
    let result = tokio::task::spawn_blocking(move || {
        let canceled = || {
            crate::interrupt::global().is_aborted()
                || crate::interrupt::global().generation() != generation
        };
        if canceled() {
            return None;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let summary = inspect(&root, home.as_deref(), mode, canceled);
        (!canceled()).then(|| summary.report(mode))
    })
    .await;
    result.unwrap_or_else(|_| Some("Couldn’t verify the storage check.".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, DirBuilderExt};
    fn fixture() -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("pilot-space-{}", crate::util::rand_token(10)));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        path.canonicalize().unwrap()
    }
    #[test]
    fn only_verified_disposable_objects() {
        let root = fixture();
        let dir = root.join("rebuildable");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let name = |s: &str| dir.join(format!("{:x}.pilotcache", Sha256::digest(s.as_bytes())));
        let original = root.join("customer.txt");
        fs::write(&original, "keep").unwrap();
        symlink(&original, name("keep")).unwrap();
        fs::write(name("valid"), "valid").unwrap();
        fs::write(name("other"), "tampered").unwrap();
        fs::write(name("shared"), "shared").unwrap();
        fs::hard_link(name("shared"), dir.join("copy")).unwrap();
        fs::write(dir.join("note.pdf"), b"original").unwrap();
        let check = inspect(&root, None, Storage::Estimate, || false);
        assert!(check.before.is_some() && check.after.is_some());
        assert_eq!((check.selected, check.logical, check.bytes), (1, 5, 0));
        assert_eq!(inspect(&root, None, Storage::Reclaim, || true).removed, 0);
        let cleaned = inspect(&root, None, Storage::Reclaim, || false);
        assert_eq!((cleaned.removed, cleaned.bytes), (1, 5));
        assert!(!name("valid").exists());
        assert_eq!(inspect(&root, None, Storage::Reclaim, || false).removed, 0);
        assert!(name("keep").is_symlink() && name("other").exists() && name("shared").exists());
        assert_eq!(fs::read_to_string(original).unwrap(), "keep");
        assert!(dir.join("note.pdf").exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn never_follow_relocated_cache() {
        let root = fixture();
        let private = fixture();
        let other = private.join(format!("{:x}.pilotcache", Sha256::digest(b"keep")));
        fs::write(&other, b"keep").unwrap();
        symlink(&private, root.join("rebuildable")).unwrap();
        assert_eq!(inspect(&root, None, Storage::Reclaim, || false).removed, 0);
        assert!(other.exists());
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(private).unwrap();
    }
}
