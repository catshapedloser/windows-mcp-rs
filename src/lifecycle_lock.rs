//! OS-managed exclusive server lifecycle lock (NOCA Pattern #5).
//!
//! - Unix (macOS / Linux): kernel-enforced `flock(LOCK_EX | LOCK_NB)` on
//!   `<config_dir>/server-<port>.lock` (`0600`). Automatically released by the
//!   kernel on process exit or crash (zero stale PID lock races).
//! - Windows: kernel-enforced named mutex `Local\WindowsMcpRs_<hash>` via
//!   Win32 `CreateMutexW`, paired with a companion metadata file. Automatically
//!   released by the kernel on process exit or crash.

use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct LockError {
    pub path: PathBuf,
    pub detail: String,
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.detail)
    }
}

impl std::error::Error for LockError {}

pub fn lock_path(dir: &Path, port: u16) -> PathBuf {
    dir.join(format!("server-{port}.lock"))
}

fn lock_fingerprint(dir: &Path, port: u16) -> String {
    let mut hasher = Sha256::new();
    hasher.update(dir.to_string_lossy().as_bytes());
    hasher.update(b":");
    hasher.update(port.to_string().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(unix)]
mod imp {
    use super::{lock_path, LockError};
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};

    const LOCK_EX: std::ffi::c_int = 2;
    const LOCK_NB: std::ffi::c_int = 4;
    const LOCK_UN: std::ffi::c_int = 8;

    extern "C" {
        fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
    }

    pub struct LifecycleLock {
        file: File,
        path: PathBuf,
    }

    impl LifecycleLock {
        pub fn try_acquire(dir: &Path, port: u16) -> Result<Self, LockError> {
            let _ = std::fs::create_dir_all(dir);
            let path = lock_path(dir, port);
            let mut file = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| LockError {
                    path: path.clone(),
                    detail: format!("failed to open lock file: {e}"),
                })?;

            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                let owner = std::fs::read_to_string(&path)
                    .ok()
                    .map(|s| s.lines().collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                let detail = if owner.is_empty() {
                    format!("held by another live server ({err})")
                } else {
                    format!("held by another live server ({owner})")
                };
                return Err(LockError { path, detail });
            }

            let _ = file.set_len(0);
            let _ = file.seek(SeekFrom::Start(0));
            let _ = writeln!(
                file,
                "pid={}\nversion={}\nport={}",
                std::process::id(),
                env!("CARGO_PKG_VERSION"),
                port
            );
            let _ = file.flush();
            Ok(Self { file, path })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn is_active(dir: &Path, port: u16) -> bool {
            let path = lock_path(dir, port);
            let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
                return false;
            };
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc == 0 {
                unsafe {
                    flock(file.as_raw_fd(), LOCK_UN);
                }
                false
            } else {
                true
            }
        }
    }

    impl Drop for LifecycleLock {
        fn drop(&mut self) {
            unsafe {
                flock(self.file.as_raw_fd(), LOCK_UN);
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{lock_fingerprint, lock_path, LockError};
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    const ERROR_ALREADY_EXISTS: u32 = 183;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub struct LifecycleLock {
        handle: *mut c_void,
        path: PathBuf,
    }

    unsafe impl Send for LifecycleLock {}
    unsafe impl Sync for LifecycleLock {}

    fn mutex_name_wide(dir: &Path, port: u16) -> Vec<u16> {
        let name = format!("Local\\WindowsMcpRs_{}", lock_fingerprint(dir, port));
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl LifecycleLock {
        pub fn try_acquire(dir: &Path, port: u16) -> Result<Self, LockError> {
            let _ = std::fs::create_dir_all(dir);
            let path = lock_path(dir, port);
            let wide = mutex_name_wide(dir, port);
            let handle = unsafe { CreateMutexW(std::ptr::null(), 1, wide.as_ptr()) };
            if handle.is_null() {
                return Err(LockError {
                    path,
                    detail: format!("CreateMutexW failed: {}", std::io::Error::last_os_error()),
                });
            }
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(LockError {
                    path,
                    detail: "named mutex already held by another live server".into(),
                });
            }
            if let Ok(mut f) = OpenOptions::new().create(true).write(true).truncate(true).open(&path) {
                let _ = writeln!(
                    f,
                    "pid={}\nversion={}\nport={}",
                    std::process::id(),
                    env!("CARGO_PKG_VERSION"),
                    port
                );
            }
            Ok(Self { handle, path })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn is_active(dir: &Path, port: u16) -> bool {
            let wide = mutex_name_wide(dir, port);
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
            if handle.is_null() {
                return false;
            }
            let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            unsafe {
                CloseHandle(handle);
            }
            exists
        }
    }

    impl Drop for LifecycleLock {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
            }
        }
    }
}

pub use imp::LifecycleLock;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_lock_blocks_second_holder_and_releases_cleanly_on_drop() {
        let td = std::env::temp_dir().join(format!("wmcp-lifecycle-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        assert!(!LifecycleLock::is_active(&td, 18442));

        let guard = LifecycleLock::try_acquire(&td, 18442).expect("first lock succeeds");
        assert!(guard.path().is_file());
        assert!(LifecycleLock::is_active(&td, 18442));

        let second = LifecycleLock::try_acquire(&td, 18442);
        assert!(second.is_err(), "concurrent lock on same dir+port must be rejected");

        // Different port in the same config dir stays independent.
        let other_port = LifecycleLock::try_acquire(&td, 18443).expect("other port succeeds");
        drop(other_port);

        drop(guard);
        assert!(!LifecycleLock::is_active(&td, 18442));
        let reacquired = LifecycleLock::try_acquire(&td, 18442).expect("re-acquire after drop succeeds");
        drop(reacquired);
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn lock_fingerprint_is_deterministic_16_hex_chars() {
        let a = lock_fingerprint(Path::new("/tmp/cfg"), 8000);
        let b = lock_fingerprint(Path::new("/tmp/cfg"), 8000);
        let c = lock_fingerprint(Path::new("/tmp/cfg"), 8001);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn ephemeral_ports_bound_in_same_dir_do_not_collide() {
        let td = std::env::temp_dir().join(format!("wmcp-ephemeral-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let l1 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let l2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p1 = l1.local_addr().unwrap().port();
        let p2 = l2.local_addr().unwrap().port();
        assert_ne!(p1, p2);
        let g1 = LifecycleLock::try_acquire(&td, p1).expect("ephemeral lock 1");
        let g2 = LifecycleLock::try_acquire(&td, p2).expect("ephemeral lock 2");
        assert!(LifecycleLock::try_acquire(&td, p1).is_err());
        drop(g1);
        drop(g2);
        let _ = std::fs::remove_dir_all(&td);
    }
}
