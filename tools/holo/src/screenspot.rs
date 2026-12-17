//! ScreenSpot-Pro (likaixin/ScreenSpot-Pro, MIT), the public test of finding a
//! small target in a high resolution desktop screenshot. A hit is a click
//! inside the target's box, sent through the shipping translator.

use crate::{
    server::Server,
    translate::{Out, Translator},
};
use base64::Engine as _;
use serde_json::{json, Value};
use std::{collections::VecDeque, path::PathBuf, time::Instant};

const REPO: &str = "https://huggingface.co";
const SET: &str = "datasets/likaixin/ScreenSpot-Pro";
const REVISION: &str = "210e78d3844251110bff86c95835ebd37a6930fa";

pub fn folder() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/pilot-eval/screenspot-pro")
}

/// Downloads whatever is missing. Data only: JSON and images.
pub async fn fetch() -> Result<(), String> {
    let web = reqwest::Client::new();
    let root = folder();
    let mut wanted = Vec::new();
    for part in ["annotations", "images"] {
        let mut url = Some(format!("{REPO}/api/{SET}/tree/{REVISION}/{part}?recursive=true"));
        while let Some(at) = url.take() {
            let page = web.get(&at).send().await.and_then(reqwest::Response::error_for_status).map_err(|e| e.to_string())?;
            url = page.headers().get("link").and_then(|l| l.to_str().ok()).filter(|l| l.contains("rel=\"next\""))
                .and_then(|l| Some(l.split_once('<')?.1.split_once('>')?.0.to_owned()));
            let listed: Vec<Value> = page.json().await.map_err(|e| e.to_string())?;
            wanted.extend(listed.iter().filter(|f| f["type"] == "file").filter_map(|f| {
                Some((f["path"].as_str()?.to_owned(), f["size"].as_u64()?))
            }));
        }
    }
    wanted.retain(|(path, size)| {
        let inside = !path.starts_with('/') && !path.split('/').any(|p| p == "..");
        inside && std::fs::metadata(root.join(path)).map_or(true, |m| m.len() != *size)
    });
    eprintln!("{} files to fetch into {}", wanted.len(), root.display());
    for batch in wanted.chunks(6) {
        let mut running = tokio::task::JoinSet::new();
        for (path, _) in batch.iter().cloned() {
            let (web, to) = (web.clone(), root.join(&path));
            running.spawn(async move {
                let url = format!("{REPO}/{SET}/resolve/{REVISION}/{path}");
                let got = web.get(url).send().await.and_then(reqwest::Response::error_for_status).map_err(|e| e.to_string())?;
                let bytes = got.bytes().await.map_err(|e| e.to_string())?;
                std::fs::create_dir_all(to.parent().ok_or("no folder")?).map_err(|e| e.to_string())?;
                std::fs::write(to, bytes).map_err(|e| e.to_string())
            });
        }
        while let Some(done) = running.join_next().await {
            done.map_err(|e| e.to_string())??;
        }
    }
    Ok(())
}

struct Sample {
    id: String,
    instruction: String,
    image: PathBuf,
    size: (f64, f64),
    /// Left, top, right, bottom in image pixels.
    target: [f64; 4],
}

fn samples() -> Result<Vec<Sample>, String> {
    let root = folder();
    let mut files: Vec<_> = std::fs::read_dir(root.join("annotations")).map_err(|_| "run `fetch` first".to_owned())?
        .filter_map(|f| Some(f.ok()?.path())).collect();
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let listed: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| e.to_string())?)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        for s in listed {
            let n = |v: &Value| v.as_f64().unwrap_or(0.0);
            out.push(Sample {
                id: s["id"].as_str().unwrap_or_default().to_owned(),
                instruction: s["instruction"].as_str().unwrap_or_default().to_owned(),
                image: root.join("images").join(s["img_filename"].as_str().unwrap_or_default()),
                size: (n(&s["img_size"][0]), n(&s["img_size"][1])),
                target: [n(&s["bbox"][0]), n(&s["bbox"][1]), n(&s["bbox"][2]), n(&s["bbox"][3])],
            });
        }
    }
    Ok(out)
}

#[derive(serde::Serialize)]
struct Shot {
    id: String,
    hit: bool,
    seconds: f64,
    point: Option<(f64, f64)>,
}

/// One sample: the request and the picture, then where it clicked first.
async fn one(server: &mut Server, sample: &Sample) -> Result<Shot, String> {
    let bytes = std::fs::read(&sample.image).map_err(|e| format!("{}: {e}", sample.image.display()))?;
    let kind = if bytes.starts_with(&[0x89, b'P']) { "png" } else { "jpeg" };
    let url = format!("data:image/{kind};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
    let size = format!("Screenshot Original Size: ({},{}) points", sample.size.0, sample.size.1);
    let input = json!([{"type": "text", "text": format!("Click: {}", sample.instruction)}, {"type": "text", "text": size},
        {"type": "image", "url": url}]);
    let mut model = Translator::new();
    let began = Instant::now();
    let mut queue: VecDeque<Out> = model.engine(json!({"id": 1, "method": "turn/start", "params": {"input": input}})).into();
    let mut shot = Shot { id: sample.id.clone(), hit: false, seconds: 0.0, point: None };
    while let Some(item) = queue.pop_front() {
        match item {
            Out::Model(serial, body) => {
                let reply = server.ask(&body).await;
                if let Err(why) = &reply {
                    return Err(why.clone());
                }
                queue.extend(model.model(serial, reply));
            }
            Out::Engine(said) if said["method"] == "item/tool/call" => {
                if said["params"]["tool"] != "Click" {
                    break;
                }
                let loc = &said["params"]["arguments"]["loc"];
                if let (Some(x), Some(y)) = (loc[0].as_f64(), loc[1].as_f64()) {
                    let [left, top, right, bottom] = sample.target;
                    shot.hit = (left..=right).contains(&x) && (top..=bottom).contains(&y);
                    shot.point = Some((x, y));
                }
                break;
            }
            _ => {}
        }
    }
    shot.seconds = began.elapsed().as_secs_f64();
    Ok(shot)
}

/// `limit` samples spread evenly over the set, the same ones every time.
pub async fn run(server: &mut Server, label: &str, limit: usize) -> Result<(), String> {
    let all = samples()?;
    let step = (all.len() / limit.max(1)).max(1);
    let chosen: Vec<&Sample> = all.iter().step_by(step).take(limit).collect();
    let mut shots = Vec::new();
    for (at, sample) in chosen.iter().enumerate() {
        server.wait_until_quiet().await;
        shots.push(one(server, sample).await?);
        if (at + 1) % 25 == 0 || at + 1 == chosen.len() {
            let hits = shots.iter().filter(|s| s.hit).count();
            let mut times: Vec<f64> = shots.iter().map(|s| s.seconds).collect();
            times.sort_by(f64::total_cmp);
            println!("{label}: {hits}/{} hit ({:.1}%), median {:.2} s", shots.len(), 100.0 * hits as f64 / shots.len() as f64,
                times[times.len() / 2]);
            let saved = serde_json::to_string(&shots).map_err(|e| e.to_string())?;
            std::fs::write(format!("runs/{label}.screenspot.json"), saved).map_err(|e| e.to_string())?;
        }
    }
    println!("memory: server {:.1} GB, free {}% before load, {}% loaded", server.peak_gb, server.free_before, server.free_loaded);
    Ok(())
}
