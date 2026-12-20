//! Disk-Persisted Atomic Config & Service Rollback Transaction Guard (`AF-11`).
//!
//! Closes Roadmap Gauntlet #4 (Complex Network / OS Setup Task):
//! - Snapshots every target file + FNV-1a 64-bit integrity checksum + Unix mode
//!   to `<state_dir>/tx/<tx_id>/` (`0700`/`0600` fsynced) BEFORE any mutation.
//! - Writes structured `manifest.json` + POSIX-escaped `rollback.sh`.
//! - On failed live verification probe (`verify_cmd`) OR crash recovery after
//!   `SIGKILL`, restores modified files byte-for-byte in reverse order (atomic
//!   temp + fsync + rename), deletes newly created files, and verifies restored
//!   FNV-1a hashes match pre-flight baselines identically.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Deterministic FNV-1a 64-bit integrity checksum (zero external crates).
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Safe POSIX shell single-quote escaping (`'` -> `'\''`).
pub fn shell_single_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TxStatus {
    InProgress,
    Committed,
    RolledBack,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileBackup {
    pub index: usize,
    pub target: PathBuf,
    pub existed: bool,
    pub backup_file: Option<PathBuf>,
    pub pre_hash: u64,
    pub pre_len: usize,
    pub pre_mode: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TxManifest {
    tx_id: String,
    backups: Vec<FileBackup>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
    pub tx_id: String,
    pub reason: String,
    pub restored_files: usize,
    pub removed_new_files: usize,
    pub integrity_verified: bool,
}

pub struct SysTransaction {
    pub tx_id: String,
    pub tx_dir: PathBuf,
    pub status: TxStatus,
    pub backups: Vec<FileBackup>,
}

fn is_valid_tx_id(tx_id: &str) -> bool {
    !tx_id.is_empty()
        && tx_id.len() <= 96
        && tx_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl SysTransaction {
    /// Starts an atomic transaction: creates a `0700` journal directory, snapshots
    /// every target file on disk (`0600` + fsync), and writes `manifest.json` +
    /// `rollback.sh` BEFORE any mutation takes place.
    pub fn begin(root: &Path, tx_id: &str, targets: &[&Path]) -> Result<Self, String> {
        if !is_valid_tx_id(tx_id) {
            return Err("invalid tx_id (expected 1..96 ASCII [A-Za-z0-9_-])".into());
        }
        fs::create_dir_all(root).map_err(|e| format!("mkdir tx root: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(root, fs::Permissions::from_mode(0o700));
        }

        let tx_dir = root.join(tx_id);
        fs::create_dir_all(&tx_dir).map_err(|e| format!("mkdir tx_dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tx_dir, fs::Permissions::from_mode(0o700));
        }

        let mut backups = Vec::with_capacity(targets.len());
        let mut rollback_sh = String::from("#!/bin/sh\nset -e\n");

        for (i, target) in targets.iter().enumerate() {
            let (existed, backup_file, pre_hash, pre_len, pre_mode) = match fs::symlink_metadata(target) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_file() {
                        return Err(format!(
                            "transaction target is not a regular non-symlink file: {}",
                            target.display()
                        ));
                    }
                    #[cfg(unix)]
                    let mode = {
                        use std::os::unix::fs::PermissionsExt;
                        Some(meta.permissions().mode() & 0o7777)
                    };
                    #[cfg(not(unix))]
                    let mode = None;

                    let bytes =
                        fs::read(target).map_err(|e| format!("read {}: {e}", target.display()))?;
                    let hash = fnv1a64(&bytes);
                    let len = bytes.len();
                    let bpath = tx_dir.join(format!("bak_{i}.bin"));
                    write_0600_fsync(&bpath, &bytes)?;
                    rollback_sh.push_str(&format!(
                        "cp {} {}\n",
                        shell_single_quote(&bpath.display().to_string()),
                        shell_single_quote(&target.display().to_string())
                    ));
                    (true, Some(bpath), hash, len, mode)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    rollback_sh.push_str(&format!(
                        "rm -f {}\n",
                        shell_single_quote(&target.display().to_string())
                    ));
                    (false, None, 0, 0, None)
                }
                Err(e) => return Err(format!("stat {}: {e}", target.display())),
            };

            backups.push(FileBackup {
                index: i,
                target: (*target).to_path_buf(),
                existed,
                backup_file,
                pre_hash,
                pre_len,
                pre_mode,
            });
        }

        let manifest = TxManifest {
            tx_id: tx_id.to_owned(),
            backups: backups.clone(),
        };
        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).map_err(|e| format!("encode manifest: {e}"))?;
        write_0600_fsync(&tx_dir.join("manifest.json"), &manifest_bytes)?;
        write_0600_fsync(&tx_dir.join("rollback.sh"), rollback_sh.as_bytes())?;

        Ok(Self {
            tx_id: tx_id.to_owned(),
            tx_dir,
            status: TxStatus::InProgress,
            backups,
        })
    }

    pub fn commit(mut self) -> Result<TxStatus, String> {
        self.status = TxStatus::Committed;
        write_0600_fsync(&self.tx_dir.join("state.txt"), b"COMMITTED\n")?;
        Ok(TxStatus::Committed)
    }

    /// Runs a live verification probe closure. Commits on `Ok`, or automatically
    /// rolls back ALL files in reverse order with byte-for-byte hash verification on `Err`.
    pub fn verify_and_finalize<F>(mut self, probe: F) -> Result<TxStatus, RollbackReport>
    where
        F: FnOnce() -> Result<(), String>,
    {
        match probe() {
            Ok(()) => {
                self.status = TxStatus::Committed;
                let _ = write_0600_fsync(&self.tx_dir.join("state.txt"), b"COMMITTED\n");
                Ok(TxStatus::Committed)
            }
            Err(why) => {
                let report = self.rollback(&why);
                Err(report)
            }
        }
    }

    /// Restores every modified target file atomically in reverse order and removes
    /// newly created files, verifying FNV-1a 64-bit checksums match pre-flight bytes.
    pub fn rollback(&mut self, reason: &str) -> RollbackReport {
        let mut restored = 0usize;
        let mut removed = 0usize;
        let mut all_ok = true;

        for b in self.backups.iter().rev() {
            if b.existed {
                if let Some(ref bpath) = b.backup_file {
                    if let Ok(bytes) = fs::read(bpath) {
                        if atomic_restore_file(&b.target, &bytes, b.pre_mode).is_ok() {
                            let post = fs::read(&b.target).ok();
                            if post.as_deref().map(fnv1a64) == Some(b.pre_hash)
                                && post.as_deref().map(|v| v.len()) == Some(b.pre_len)
                            {
                                restored += 1;
                                continue;
                            }
                        }
                    }
                }
                all_ok = false;
            } else if let Ok(meta) = fs::symlink_metadata(&b.target) {
                if !meta.file_type().is_symlink() && meta.is_file() {
                    if fs::remove_file(&b.target).is_ok() && fs::symlink_metadata(&b.target).is_err() {
                        removed += 1;
                    } else {
                        all_ok = false;
                    }
                } else {
                    all_ok = false;
                }
            }
        }

        self.status = TxStatus::RolledBack;
        let _ = write_0600_fsync(&self.tx_dir.join("state.txt"), b"ROLLED_BACK\n");
        RollbackReport {
            tx_id: self.tx_id.clone(),
            reason: reason.to_owned(),
            restored_files: restored,
            removed_new_files: removed,
            integrity_verified: all_ok,
        }
    }

    /// Reconstructs an unfinished `InProgress` transaction directly from disk
    /// (`manifest.json`) after a mid-config `SIGKILL` crash so it can roll back cleanly.
    pub fn recover_orphan(root: &Path, tx_id: &str) -> Result<Self, String> {
        if !is_valid_tx_id(tx_id) {
            return Err("invalid tx_id (expected 1..96 ASCII [A-Za-z0-9_-])".into());
        }
        let tx_dir = root.join(tx_id);
        if tx_dir.join("state.txt").exists() {
            return Err("transaction already finalized".into());
        }
        let raw = fs::read_to_string(tx_dir.join("manifest.json"))
            .map_err(|e| format!("read manifest.json: {e}"))?;
        let manifest: TxManifest =
            serde_json::from_str(&raw).map_err(|e| format!("parse manifest.json: {e}"))?;
        Ok(Self {
            tx_id: manifest.tx_id,
            tx_dir,
            status: TxStatus::InProgress,
            backups: manifest.backups,
        })
    }

    /// Scans `root` for every unfinished (`InProgress`) orphan transaction left
    /// behind by a crash (`SIGKILL`) and rolls each one back atomically.
    pub fn recover_all_orphans(root: &Path) -> Vec<RollbackReport> {
        let mut reports = Vec::new();
        let Ok(rd) = fs::read_dir(root) else {
            return reports;
        };
        let mut dirs: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_dir() && p.join("manifest.json").exists() && !p.join("state.txt").exists() {
                    e.file_name().to_str().map(str::to_owned)
                } else {
                    None
                }
            })
            .collect();
        dirs.sort();
        for tx_id in dirs {
            if let Ok(mut tx) = Self::recover_orphan(root, &tx_id) {
                reports.push(tx.rollback("orphan_crash_recovery"));
            }
        }
        reports
    }
}

/// Runs a live verification shell command with a bounded timeout (`sh -c` on Unix,
/// `cmd /C` on Windows). Returns `Ok(summary)` on exit 0, `Err(reason)` otherwise.
pub fn run_verify_cmd(cmd: &str, timeout: Duration) -> Result<String, String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Ok("verify_cmd empty (skipped)".into());
    }
    #[cfg(unix)]
    let mut command = {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(trimmed);
        c
    };
    #[cfg(windows)]
    let mut command = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(trimmed);
        c
    };
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to spawn verify_cmd: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child
                    .wait_with_output()
                    .map_err(|e| format!("collect verify_cmd output: {e}"))?;
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if status.success() {
                    let msg = if !stdout.is_empty() {
                        stdout.chars().take(180).collect()
                    } else {
                        "exit 0".into()
                    };
                    return Ok(msg);
                }
                let detail = if !stderr.is_empty() {
                    stderr
                } else if !stdout.is_empty() {
                    stdout
                } else {
                    format!("exit status {}", status.code().unwrap_or(-1))
                };
                return Err(format!(
                    "verify_cmd failed ({}): {}",
                    status.code().unwrap_or(-1),
                    detail.chars().take(240).collect::<String>()
                ));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "verify_cmd timed out after {}ms",
                        timeout.as_millis()
                    ));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("wait verify_cmd: {e}")),
        }
    }
}

fn atomic_restore_file(target: &Path, bytes: &[u8], pre_mode: Option<u32>) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir parent: {e}"))?;
    }
    let tmp_name = format!(
        ".{}.systx-restore-{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        std::process::id()
    );
    let tmp_path = target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);

    {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| format!("open restore tmp: {e}"))?;
        f.write_all(bytes).map_err(|e| format!("write tmp: {e}"))?;
        f.sync_all().map_err(|e| format!("fsync tmp: {e}"))?;
    }
    #[cfg(unix)]
    if let Some(mode) = pre_mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = pre_mode;

    if fs::rename(&tmp_path, target).is_err() {
        let _ = fs::remove_file(&tmp_path);
        fs::write(target, bytes).map_err(|e| format!("fallback write: {e}"))?;
        #[cfg(unix)]
        if let Some(mode) = pre_mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(target, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn write_0600_fsync(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    f.write_all(bytes)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    f.sync_all()
        .map_err(|e| format!("fsync {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_dir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("pilot_sys_tx_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn failed_verify_restores_configs_byte_for_byte_and_removes_new_files() {
        let dir = fresh_dir("rollback");
        let tx_root = dir.join("tx");
        let sshd = dir.join("sshd_config");
        let pf = dir.join("pf.conf");
        let new_plist = dir.join("com.example.new.plist");

        let orig_sshd = b"Port 22\nPasswordAuthentication no\n";
        let orig_pf = b"block in all\npass out all\n";
        fs::write(&sshd, orig_sshd).unwrap();
        fs::write(&pf, orig_pf).unwrap();

        let tx = SysTransaction::begin(
            &tx_root,
            "tx_net_01",
            &[sshd.as_path(), pf.as_path(), new_plist.as_path()],
        )
        .unwrap();
        assert!(tx_root.join("tx_net_01/rollback.sh").exists());
        assert!(tx_root.join("tx_net_01/manifest.json").exists());

        // Mutate existing configs and create a brand-new plist.
        fs::write(&sshd, b"Port invalid_syntax!!!\n").unwrap();
        fs::write(&pf, b"corrupt pf rule\n").unwrap();
        fs::write(&new_plist, b"<plist/>").unwrap();

        let err = tx
            .verify_and_finalize(|| Err("sshd -t failed: bad port".into()))
            .unwrap_err();
        assert_eq!(err.restored_files, 2);
        assert_eq!(err.removed_new_files, 1);
        assert!(err.integrity_verified);
        assert_eq!(fs::read(&sshd).unwrap(), orig_sshd);
        assert_eq!(fs::read(&pf).unwrap(), orig_pf);
        assert!(!new_plist.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_quote_and_manifest_handle_quotes_spaces_and_pipes() {
        assert_eq!(
            shell_single_quote("my's | config file.conf"),
            "'my'\\''s | config file.conf'"
        );
        let dir = fresh_dir("special");
        let tx_root = dir.join("tx");
        #[cfg(unix)]
        let tricky = dir.join("my's | config file.conf");
        #[cfg(windows)]
        let tricky = dir.join("my's config file.conf");
        let orig = b"safe=true\n";
        fs::write(&tricky, orig).unwrap();

        let tx = SysTransaction::begin(&tx_root, "tx_special", &[tricky.as_path()]).unwrap();
        let sh = fs::read_to_string(tx_root.join("tx_special/rollback.sh")).unwrap();
        assert!(sh.contains("'\\''"), "single quote must be POSIX escaped: {sh}");

        fs::write(&tricky, b"broken=1\n").unwrap();
        let rep = tx.verify_and_finalize(|| Err("bad".into())).unwrap_err();
        assert!(rep.integrity_verified);
        assert_eq!(fs::read(&tricky).unwrap(), orig);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_tx_id_on_recover_and_refuses_symlinks() {
        let dir = fresh_dir("guard");
        let tx_root = dir.join("tx");
        assert!(SysTransaction::recover_orphan(&tx_root, "../escape").is_err());
        assert!(SysTransaction::recover_orphan(&tx_root, "").is_err());
        #[cfg(unix)]
        {
            let real_file = dir.join("real.conf");
            let link_file = dir.join("link.conf");
            fs::write(&real_file, b"ok").unwrap();
            std::os::unix::fs::symlink(&real_file, &link_file).unwrap();
            let err = SysTransaction::begin(&tx_root, "tx_sym", &[link_file.as_path()])
                .err()
                .expect("symlink target must be rejected");
            assert!(err.contains("non-symlink"), "got {err}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_all_orphans_restores_after_simulated_sigkill() {
        let dir = fresh_dir("orphan");
        let tx_root = dir.join("tx");
        let cfg = dir.join("service.toml");
        let created = dir.join("orphan.lock");
        let orig = b"bind = \"127.0.0.1:8000\"\n";
        fs::write(&cfg, orig).unwrap();

        // Simulate crash: begin + mutate + drop tx without commit or rollback.
        {
            let tx = SysTransaction::begin(&tx_root, "tx_crash_99", &[cfg.as_path(), created.as_path()])
                .unwrap();
            fs::write(&cfg, b"TRUNCATED").unwrap();
            fs::write(&created, b"12345").unwrap();
            drop(tx);
        }
        assert_eq!(fs::read(&cfg).unwrap(), b"TRUNCATED");
        assert!(created.exists());

        let reports = SysTransaction::recover_all_orphans(&tx_root);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].tx_id, "tx_crash_99");
        assert_eq!(reports[0].restored_files, 1);
        assert_eq!(reports[0].removed_new_files, 1);
        assert!(reports[0].integrity_verified);
        assert_eq!(fs::read(&cfg).unwrap(), orig);
        assert!(!created.exists());
        // Second sweep finds zero remaining orphans.
        assert!(SysTransaction::recover_all_orphans(&tx_root).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_verify_cmd_passes_on_zero_and_fails_on_nonzero() {
        #[cfg(unix)]
        {
            assert!(run_verify_cmd("true", Duration::from_secs(3)).is_ok());
            assert!(run_verify_cmd("false", Duration::from_secs(3)).is_err());
        }
        #[cfg(windows)]
        {
            assert!(run_verify_cmd("exit /b 0", Duration::from_secs(3)).is_ok());
            assert!(run_verify_cmd("exit /b 1", Duration::from_secs(3)).is_err());
        }
    }
}
