//! The phone or simulator: finding it, its address, its apps. All through Apple's command line tools.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Phone,
    Simulator,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Phone => "phone",
            Kind::Simulator => "simulator",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Device {
    pub kind: Kind,
    pub udid: String,
    pub name: String,
}

pub fn run(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{program} {} failed: {}", args.join(" "), why.trim()));
    }
    Ok(out.stdout)
}

/// devicectl only promises its JSON output, written to a file.
fn devicectl(args: &[&str]) -> Result<Value, String> {
    let file = std::env::temp_dir().join(format!("hands-devicectl-{}.json", std::process::id()));
    let mut all = vec!["devicectl"];
    all.extend_from_slice(args);
    let path = file.to_string_lossy().into_owned();
    all.extend_from_slice(&["--json-output", &path, "--quiet"]);
    let ran = run("xcrun", &all);
    let text = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    ran?;
    serde_json::from_slice(&text.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn phones() -> Result<Vec<Device>, String> {
    let list = devicectl(&["list", "devices"])?;
    Ok(list["result"]["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            d["hardwareProperties"]["reality"] == "physical"
                && d["hardwareProperties"]["deviceType"] == "iPhone"
                && d["connectionProperties"]["tunnelState"] != "unavailable"
        })
        .filter_map(|d| {
            Some(Device {
                kind: Kind::Phone,
                udid: d["hardwareProperties"]["udid"].as_str()?.into(),
                name: d["deviceProperties"]["name"].as_str().unwrap_or("iPhone").into(),
            })
        })
        .collect())
}

/// The one paired phone that can be reached, or the one asked for.
pub fn phone(which: Option<&str>) -> Result<Device, String> {
    let all = phones()?;
    let mut found: Vec<Device> = match which {
        Some(w) => all.iter().filter(|d| d.udid == w || d.name == w).cloned().collect(),
        None => all.clone(),
    };
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err("no iPhone can be reached. Unlock it on the same Wi-Fi as this Mac, or plug it in.".into()),
        _ => Err(format!(
            "several iPhones: name one with --device. {}",
            found.iter().map(|d| format!("{} ({})", d.name, d.udid)).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// A simulator by name or UDID, started without opening any window.
pub fn simulator(which: &str) -> Result<Device, String> {
    let list: Value = serde_json::from_slice(&run("xcrun", &["simctl", "list", "devices", "available", "-j"])?)
        .map_err(|e| e.to_string())?;
    let found = list["devices"]
        .as_object()
        .into_iter()
        .flat_map(|runtimes| runtimes.values())
        .filter_map(Value::as_array)
        .flatten()
        .find(|d| d["udid"] == which || d["name"] == which)
        .ok_or_else(|| format!("no simulator called {which}"))?;
    let udid = found["udid"].as_str().unwrap_or_default().to_string();
    if found["state"] != "Booted" {
        run("xcrun", &["simctl", "boot", &udid])?;
        run("xcrun", &["simctl", "bootstatus", &udid])?;
    }
    Ok(Device {
        kind: Kind::Simulator,
        udid,
        name: found["name"].as_str().unwrap_or("Simulator").into(),
    })
}

/// Where the runner listens. A phone is reached through Apple's developer tunnel (Wi-Fi or cable).
pub fn address(device: &Device) -> Result<String, String> {
    if device.kind == Kind::Simulator {
        return Ok("127.0.0.1".into());
    }
    let details = devicectl(&["device", "info", "details", "--device", &device.udid])?;
    details["result"]["connectionProperties"]["tunnelIPAddress"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "no tunnel to the phone. Unlock it and try again.".into())
}

/// Installed apps as (name, bundle id).
pub fn apps(device: &Device) -> Result<Vec<(String, String)>, String> {
    let mut apps = match device.kind {
        Kind::Phone => {
            let list = devicectl(&["device", "info", "apps", "--device", &device.udid, "--include-all-apps"])?;
            list["result"]["apps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| Some((a["name"].as_str()?.to_string(), a["bundleIdentifier"].as_str()?.to_string())))
                .collect::<Vec<_>>()
        }
        Kind::Simulator => {
            // simctl prints an old style list; plutil turns it into JSON.
            let listed = run("xcrun", &["simctl", "listapps", &device.udid])?;
            let file = std::env::temp_dir().join(format!("hands-apps-{}.plist", std::process::id()));
            std::fs::write(&file, listed).map_err(|e| e.to_string())?;
            let json = run("plutil", &["-convert", "json", "-o", "-", &file.to_string_lossy()]);
            let _ = std::fs::remove_file(&file);
            let map: Value = serde_json::from_slice(&json?).map_err(|e| e.to_string())?;
            map.as_object()
                .into_iter()
                .flatten()
                .filter_map(|(id, a)| {
                    let name = a["CFBundleDisplayName"].as_str().or(a["CFBundleName"].as_str())?;
                    Some((name.to_string(), id.clone()))
                })
                .collect()
        }
    };
    apps.sort();
    Ok(apps)
}

/// The signing team in this Mac's development certificate.
pub fn team() -> Option<String> {
    let pem = run("security", &["find-certificate", "-c", "Apple Development", "-p"]).ok()?;
    let file = std::env::temp_dir().join(format!("hands-cert-{}.pem", std::process::id()));
    std::fs::write(&file, pem).ok()?;
    let subject = run("openssl", &["x509", "-noout", "-subject", "-nameopt", "sep_multiline", "-in", &file.to_string_lossy()]);
    let _ = std::fs::remove_file(Path::new(&file));
    String::from_utf8(subject.ok()?)
        .ok()?
        .lines()
        .find_map(|l| l.trim().strip_prefix("OU=").map(|v| v.trim().to_string()))
}
