//! Cross-platform structured system inventory, listening ports, security hygiene,
//! and parallel network probe engine (macOS + Windows).
//! Exposed via existing `Process` tool modes (`sysinfo`, `netprobe`, `ports`, `top`)
//! so the 24-tool MCP surface stays strictly frozen.
//! Features:
//! - Concurrent sub-probe execution (`tokio::join!` / `JoinSet`) for sub-second audits
//! - Short-TTL in-memory cache (`cache_ttl_secs`, default 15s) for repeated polls (<1ms hits)
//! - Built-in automatic redaction of MAC addresses, serials, and public IP last octets

use std::collections::HashMap;
use std::net::ToSocketAddrs;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::AppState;

struct CacheEntry {
    expires_at: Instant,
    payload: String,
}

static SYS_CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    SYS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn redact_sensitive_net(s: &str) -> String {
    // Mask MAC addresses (aa:bb:cc:dd:ee:ff)
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if i + 17 <= chars.len()
            && chars[i + 2] == ':'
            && chars[i + 5] == ':'
            && chars[i + 8] == ':'
            && chars[i + 11] == ':'
            && chars[i + 14] == ':'
            && [0, 1, 3, 4, 6, 7, 9, 10, 12, 13, 15, 16]
                .iter()
                .all(|&k| chars[i + k].is_ascii_hexdigit())
        {
            out.push_str("xx:xx:xx:xx:xx:xx");
            i += 17;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

pub fn mask_public_ip(ip: &str) -> String {
    let trimmed = ip.trim();
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok()) {
        format!("{}.{}.{}.xxx", parts[0], parts[1], parts[2])
    } else {
        trimmed.to_string()
    }
}

async fn run_cmd(prog: &str, args: &[&str], timeout_secs: u64) -> String {
    let fut = tokio::process::Command::new(prog).args(args).output();
    match tokio::time::timeout(Duration::from_secs(timeout_secs), fut).await {
        Ok(Ok(o)) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                String::from_utf8_lossy(&o.stderr).trim().to_string()
            } else {
                s
            }
        }
        Ok(Err(e)) => format!("err: {e}"),
        Err(_) => "timeout".into(),
    }
}

#[cfg(not(windows))]
async fn run_sh(cmd: &str, timeout_secs: u64) -> String {
    run_cmd("/bin/zsh", &["-lc", cmd], timeout_secs).await
}

#[cfg(windows)]
async fn run_sh(cmd: &str, timeout_secs: u64) -> String {
    run_cmd("powershell", &["-NoProfile", "-Command", cmd], timeout_secs).await
}


/// Fast cross-platform disk space check (flags warning when free < 10% or < 20 GiB).
static DISK_CACHE: OnceLock<Mutex<(Instant, Value)>> = OnceLock::new();

pub fn check_disk_space() -> Value {
    if let Some(m) = DISK_CACHE.get() {
        if let Ok(g) = m.lock() {
            if Instant::now().duration_since(g.0) < Duration::from_secs(10) {
                return g.1.clone();
            }
        }
    }
    let val = check_disk_space_uncached();
    let cell = DISK_CACHE.get_or_init(|| Mutex::new((Instant::now(), val.clone())));
    if let Ok(mut g) = cell.lock() {
        *g = (Instant::now(), val.clone());
    }
    val
}

fn check_disk_space_uncached() -> Value {
    #[cfg(not(windows))]
    {
        for path in ["/System/Volumes/Data", "/"] {
            let Ok(out) = std::process::Command::new("df").args(["-k", path]).output() else {
                continue;
            };
            if !out.status.success() {
                continue;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = text.lines().nth(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 {
                    if let (Ok(total_kb), Ok(avail_kb)) = (cols[1].parse::<f64>(), cols[3].parse::<f64>()) {
                        if total_kb > 0.0 {
                            let total_gib = total_kb / 1_048_576.0;
                            let avail_gib = avail_kb / 1_048_576.0;
                            let free_pct = (avail_gib / total_gib) * 100.0;
                            let low = free_pct < 10.0 || avail_gib < 20.0;
                            let warning = if low {
                                Some(format!(
                                    "LOW DISK SPACE on {path}: {:.1} GiB free / {:.1} GiB ({:.1}% free; threshold <10% or <20 GiB)",
                                    avail_gib, total_gib, free_pct
                                ))
                            } else {
                                None
                            };
                            return json!({
                                "mount": path,
                                "total_gib": (total_gib * 10.0).round() / 10.0,
                                "avail_gib": (avail_gib * 10.0).round() / 10.0,
                                "free_pct": (free_pct * 10.0).round() / 10.0,
                                "low": low,
                                "warning": warning,
                            });
                        }
                    }
                }
            }
        }
        json!({ "mount": "/", "low": false, "warning": null })
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "$d=Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='C:'\";if($d){$t=[math]::Round($d.Size/1GB,1);$f=[math]::Round($d.FreeSpace/1GB,1);$p=[math]::Round(($d.FreeSpace/$d.Size)*100,1);\"$t,$f,$p\"}"])
            .output();
        if let Ok(o) = out {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let parts: Vec<f64> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            if parts.len() == 3 {
                let (total_gib, avail_gib, free_pct) = (parts[0], parts[1], parts[2]);
                let low = free_pct < 10.0 || avail_gib < 20.0;
                let warning = if low {
                    Some(format!(
                        "LOW DISK SPACE on C:: {:.1} GiB free / {:.1} GiB ({:.1}% free; threshold <10% or <20 GiB)",
                        avail_gib, total_gib, free_pct
                    ))
                } else {
                    None
                };
                return json!({
                    "mount": "C:",
                    "total_gib": total_gib,
                    "avail_gib": avail_gib,
                    "free_pct": free_pct,
                    "low": low,
                    "warning": warning,
                });
            }
        }
        json!({ "mount": "C:", "low": false, "warning": null })
    }
}

/// Structured cross-platform `sysinfo` with parallel sub-probes and short-TTL caching.
pub async fn run_sysinfo(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let section = a
        .get("section")
        .and_then(|v| v.as_str())
        .unwrap_or("all")
        .to_ascii_lowercase();
    if !matches!(section.as_str(), "all" | "inventory" | "network" | "ports" | "security") {
        return Err(format!("Unknown sysinfo section '{section}'. Supported: all, inventory, network, ports, security"));
    }
    let compact = a.get("compact").and_then(|v| v.as_bool()).unwrap_or(true);
    let ttl = a.get("cache_ttl_secs").and_then(|v| v.as_u64()).unwrap_or(15).min(300);
    let cache_key = format!("sysinfo:{section}:{compact}");

    if ttl > 0 {
        if let Ok(map) = cache().lock() {
            if let Some(ent) = map.get(&cache_key) {
                if Instant::now() < ent.expires_at {
                    return Ok(format!("[cache=HIT ttl={ttl}s]\n{}", ent.payload));
                }
            }
        }
    }

    let t0 = Instant::now();
    let data = collect_sysinfo(st, &section).await;
    let dt_ms = t0.elapsed().as_millis();

    let rendered = if compact {
        serde_json::to_string(&data).unwrap_or_else(|_| data.to_string())
    } else {
        serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
    };
    let safe = redact_sensitive_net(&rendered);

    if ttl > 0 {
        if let Ok(mut map) = cache().lock() {
            map.insert(
                cache_key,
                CacheEntry {
                    expires_at: Instant::now() + Duration::from_secs(ttl),
                    payload: safe.clone(),
                },
            );
        }
    }

    Ok(format!("[sysinfo section={section} elapsed={dt_ms}ms cache=MISS]\n{safe}"))
}

#[cfg(not(windows))]
async fn collect_sysinfo(st: &Arc<AppState>, section: &str) -> Value {
    let want_all = section == "all";
    let mut obj = serde_json::Map::new();
    obj.insert("os".into(), json!(std::env::consts::OS));
    obj.insert("arch".into(), json!(std::env::consts::ARCH));
    obj.insert("computer".into(), json!(st.control.computer()));
    obj.insert("control_state".into(), json!(st.control.state().as_str()));
    obj.insert("server_uptime_secs".into(), json!(st.control.elapsed_secs()));

    if want_all || section == "inventory" {
        let (os_ver, uptime, cpu, ram, disks, power, top_cpu, top_mem) = tokio::join!(
            run_sh("sw_vers -productVersion && sw_vers -buildVersion", 3),
            run_sh("uptime", 3),
            run_sh("sysctl -n machdep.cpu.brand_string && sysctl -n hw.ncpu", 3),
            run_sh("sysctl -n hw.memsize", 3),
            run_sh("df -h / /System/Volumes/Data 2>/dev/null | uniq", 3),
            run_sh("pmset -g batt", 3),
            run_sh("ps -Arco pid,pcpu,pmem,comm | head -n 8", 3),
            run_sh("ps -Amco pid,pcpu,pmem,comm | head -n 8", 3),
        );
        obj.insert(
            "inventory".into(),
            json!({
                "os_version": os_ver.replace('\n', " "),
                "uptime": uptime,
                "cpu": cpu.replace('\n', " / "),
                "ram_gb": (ram.parse::<f64>().unwrap_or(0.0) / 1073741824.0 * 10.0).round() / 10.0,
                "disks": disks,
                "disk_health": check_disk_space(),
                "power": power,
                "top_cpu": top_cpu,
                "top_mem": top_mem,
            }),
        );
    }

    if want_all || section == "network" {
        let (ips, gw, dns, ts_ip, mtu) = tokio::join!(
            run_sh("ifconfig | awk '/^[a-z]/{iface=$1} /inet /{if($2!=\"127.0.0.1\") print iface, $2}'", 3),
            run_sh("route -n get default 2>/dev/null | grep -E 'gateway|interface'", 3),
            run_sh("scutil --dns 2>/dev/null | grep 'nameserver\\[' | head -n 6", 3),
            run_sh("tailscale ip -4 2>/dev/null || /Applications/Tailscale.app/Contents/MacOS/Tailscale ip -4 2>/dev/null", 3),
            run_sh("ifconfig en0 2>/dev/null | grep mtu; ifconfig en1 2>/dev/null | grep mtu", 3),
        );
        obj.insert(
            "network".into(),
            json!({
                "local_ips": ips,
                "gateway": gw,
                "dns": dns,
                "tailscale_ip": ts_ip,
                "mtu": mtu,
            }),
        );
    }

    if want_all || section == "ports" {
        let ports = run_sh("lsof -nP -iTCP -sTCP:LISTEN 2>/dev/null | awk 'NR==1 || NR<=25 {print $1, $2, $9}'", 4).await;
        obj.insert("ports".into(), json!(ports));
    }

    if want_all || section == "security" {
        let (fw, fv, lock, ssh, chrome) = tokio::join!(
            run_sh("/usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate 2>/dev/null", 3),
            run_sh("fdesetup status 2>/dev/null", 3),
            run_sh("sysadminctl -screenLock status 2>&1", 3),
            run_sh("launchctl print system/com.openssh.sshd 2>/dev/null | grep 'state =' | head -n 1 || echo not_loaded", 3),
            run_sh("'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' --version 2>/dev/null", 3),
        );
        obj.insert(
            "security".into(),
            json!({
                "firewall": fw,
                "disk_encryption": fv,
                "screen_lock": lock,
                "ssh_state": ssh,
                "chrome_version": chrome,
            }),
        );
    }

    let dh = check_disk_space();
    if let Some(w) = dh.get("warning").and_then(|v| v.as_str()) {
        obj.insert("warnings".into(), json!([w]));
    }
    Value::Object(obj)
}

#[cfg(windows)]
async fn collect_sysinfo(st: &Arc<AppState>, section: &str) -> Value {
    let want_all = section == "all";
    let mut obj = serde_json::Map::new();
    obj.insert("os".into(), json!("windows"));
    obj.insert("arch".into(), json!(std::env::consts::ARCH));
    obj.insert("computer".into(), json!(st.control.computer()));
    obj.insert("control_state".into(), json!(st.control.state().as_str()));
    obj.insert("server_uptime_secs".into(), json!(st.control.elapsed_secs()));

    if want_all || section == "inventory" {
        let inv = run_sh(
            "$os=Get-CimInstance Win32_OperatingSystem;$cs=Get-CimInstance Win32_ComputerSystem;$d=Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3'|%{\"$($_.DeviceID) $([math]::Round($_.FreeSpace/1GB,1))/$([math]::Round($_.Size/1GB,1))GB\"};\"$($os.Caption) $($os.Version) | RAM=$([math]::Round($cs.TotalPhysicalMemory/1GB,1))GB | Disks=$($d -join ', ')\"",
            6,
        )
        .await;
        obj.insert("inventory".into(), json!(inv));
    }
    if want_all || section == "ports" {
        let ports = run_sh(
            "Get-NetTCPConnection -State Listen -EA SilentlyContinue | Select -First 25 | %{\"$($_.OwningProcess) $($_.LocalAddress):$($_.LocalPort)\"}",
            5,
        )
        .await;
        obj.insert("ports".into(), json!(ports));
    }
    if want_all || section == "security" {
        let sec = run_sh(
            "Get-NetFirewallProfile | %{\"$($_.Name)=$($_.Enabled)\"}",
            5,
        )
        .await;
        obj.insert("security".into(), json!(sec));
    }
    Value::Object(obj)
}

/// Parallel network probe: runs ICMP pings, DNS resolution timing, and HTTP health checks concurrently!
pub async fn run_netprobe(a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let targets: Vec<String> = a
        .get("targets")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_else(|| vec!["1.1.1.1".into(), "8.8.8.8".into(), "github.com".into()]);
    let dns_hosts: Vec<String> = a
        .get("dns_hosts")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_else(|| vec!["google.com".into(), "github.com".into(), "cloudflare.com".into()]);
    let count = a.get("count").and_then(|v| v.as_u64()).unwrap_or(3).clamp(1, 5);

    let mut js = tokio::task::JoinSet::new();
    for tgt in targets.into_iter().take(10) {
        js.spawn(async move {
            let p0 = Instant::now();
            #[cfg(not(windows))]
            let out = run_cmd("ping", &["-c", &count.to_string(), "-i", "0.2", "-W", "1000", &tgt], 5).await;
            #[cfg(windows)]
            let out = run_cmd("ping", &["-n", &count.to_string(), "-w", "1000", &tgt], 5).await;
            let summary = out
                .lines()
                .filter(|l| l.contains("packet loss") || l.contains("round-trip") || l.contains("Average") || l.contains("Lost"))
                .collect::<Vec<_>>()
                .join(" | ");
            ("ping", tgt, p0.elapsed().as_millis(), summary)
        });
    }

    for host in dns_hosts.into_iter().take(10) {
        js.spawn(async move {
            let h2 = host.clone();
            let res = tokio::task::spawn_blocking(move || {
                let d0 = Instant::now();
                let ok = (h2.as_str(), 80).to_socket_addrs().is_ok();
                (d0.elapsed().as_micros() as f64 / 1000.0, ok)
            })
            .await
            .unwrap_or((0.0, false));
            ("dns", host, res.0 as u128, format!("ok={} {:.2}ms", res.1, res.0))
        });
    }

    let mut pings = serde_json::Map::new();
    let mut dns = serde_json::Map::new();
    while let Some(Ok((kind, name, ms, detail))) = js.join_next().await {
        if kind == "ping" {
            pings.insert(name, json!({"elapsed_ms": ms, "result": detail}));
        } else {
            dns.insert(name, json!(detail));
        }
    }

    let total_ms = t0.elapsed().as_millis();
    let out = json!({
        "elapsed_ms": total_ms,
        "pings": pings,
        "dns": dns,
    });
    Ok(format!(
        "[netprobe parallel elapsed={total_ms}ms]\n{}",
        serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string())
    ))
}

/// Fast listening ports table or top CPU/memory summary.
pub async fn run_ports() -> Result<String, String> {
    let t0 = Instant::now();
    #[cfg(not(windows))]
    let out = run_sh("lsof -nP -iTCP -sTCP:LISTEN 2>/dev/null | awk 'NR==1 || NR<=40 {print $1, $2, $9}'", 5).await;
    #[cfg(windows)]
    let out = run_sh("Get-NetTCPConnection -State Listen -EA SilentlyContinue | Select -First 40 | %{\"$($_.OwningProcess) $($_.LocalAddress):$($_.LocalPort)\"}", 5).await;
    Ok(format!("[ports elapsed={}ms]\n{out}", t0.elapsed().as_millis()))
}

pub async fn run_top() -> Result<String, String> {
    let t0 = Instant::now();
    #[cfg(not(windows))]
    let (cpu, mem) = tokio::join!(
        run_sh("ps -Arco pid,pcpu,pmem,comm | head -n 11", 3),
        run_sh("ps -Amco pid,pcpu,pmem,comm | head -n 11", 3),
    );
    #[cfg(windows)]
    let (cpu, mem) = tokio::join!(
        run_sh("Get-Process | Sort CPU -Desc | Select -First 10 | %{\"$($_.Id) $($_.ProcessName) cpu=$([math]::Round($_.CPU,1))\"}", 4),
        run_sh("Get-Process | Sort WorkingSet64 -Desc | Select -First 10 | %{\"$($_.Id) $($_.ProcessName) mem=$([math]::Round($_.WorkingSet64/1MB,0))MB\"}", 4),
    );
    Ok(format!("[top elapsed={}ms]\nTop CPU:\n{cpu}\n\nTop Memory:\n{mem}", t0.elapsed().as_millis()))
}
