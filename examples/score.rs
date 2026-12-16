//! Independent scorer for the local, synthetic endurance corpus. It never sees
//! microphone samples, does not feed the controller, and can't drive the machine.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::PathBuf,
};
fn quantiles(mut values: Vec<i64>) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_unstable();
    let q = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
    json!({"n":values.len(),"p50":q(50),"p95":q(95),"p99":q(99),"max":values.last()})
}
fn main() {
    let path = PathBuf::from(std::env::args_os().nth(1).expect("run directory"));
    let load = |name: &str| -> Vec<Value> {
        fs::read_to_string(path.join(name))
            .unwrap_or_default()
            .lines()
            .filter_map(|x| serde_json::from_str(x).ok())
            .collect()
    };
    let events = load("live.jsonl");
    let stock = load("commands.jsonl");
    let jobs = load("background.jsonl");
    let heard = load("received.jsonl");
    let passed: HashSet<_> = stock
        .iter()
        .filter_map(|v| {
            (v["passed"] == true).then(|| v["id"].as_str().unwrap().parse::<u64>().unwrap())
        })
        .collect();
    let refs = fs::read_to_string(path.join("times.tsv")).unwrap();
    let prompts: Vec<_> = refs
        .lines()
        .map(|s| {
            let fields: Vec<_> = s.split('\t').collect();
            (
                fields[0],
                fields[1].parse::<i64>().unwrap(),
                fields[2].parse::<i64>().unwrap(),
                fields[3],
            )
        })
        .collect();
    // Files produced by 'say' include trailing silence. Use an independent
    // -50 dBFS RMS crossing, with ten millisecond bins, to find the last
    // audible part of each source phrase, not the artificial file boundary.
    let audio = fs::read(path.join("program.wav")).unwrap();
    assert_eq!(&audio[..4], b"RIFF");
    let header = audio.windows(4).position(|p| p == b"data").unwrap() + 8;
    let pcm = &audio[header..];
    let speech_end = |start: i64, stop: i64| {
        let left = (start as usize * 32).min(pcm.len());
        let right = (stop as usize * 32).min(pcm.len());
        for (i, bin) in pcm[left..right].rchunks(320).enumerate() {
            let sum: f64 = bin
                .chunks_exact(2)
                .map(|s| (i16::from_le_bytes([s[0], s[1]]) as f64 / 32768.).powi(2))
                .sum();
            if sum > 0.00001 * (bin.len() / 2) as f64 {
                return stop - 10 * i as i64;
            }
        }
        stop
    };
    let time = |e: &Value| e["ms"].as_i64().unwrap_or(0);
    let zero = events
        .iter()
        .find(|v| v["source"] == "Listening")
        .map(&time)
        .unwrap();
    let stop = events
        .iter()
        .find(|v| {
            v["phase"] == "interrupted"
                && v["detail"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("stopped"))
        })
        .map(&time);
    let end = events
        .iter()
        .find(|v| v["source"] == "End of recording")
        .map(&time);
    let mut by_id: HashMap<u64, Vec<&Value>> = HashMap::new();
    let mut groups = vec![Vec::new(); prompts.len()];
    let mut last = (0, 0);
    let mut gaps = Vec::new();
    let mut prev = 0;
    let mut writer_time = vec![];
    let mut result_lag = vec![];
    let mut final_lag = vec![];
    let mut dispatch_times = vec![];
    let mut wait_action = vec![];
    let mut early = 0;
    let mut search = 0;
    let mut failures = vec![];
    let mut by_kind = BTreeMap::new();
    let mut ok = 0;
    let mut audit = String::from(
        "seq\tgoal\tpass\tdecision_ms_from_end\tfirst_useful_ms_from_end\tfinalized_input\n",
    );
    for v in &events {
        if stop.is_some_and(|t| time(v) >= t) {
            break;
        }
        if v["kind"] == "final" {
            let t = v["audio_end_ms"].as_i64().unwrap();
            if prompts.last().is_some_and(|v| t > v.2 + 600) {
                continue;
            }
            let idx = prompts.partition_point(|p| p.1 < t - 290).saturating_sub(1);
            let id = v["id"].as_u64().unwrap();
            groups[idx].push((id, v["text"].as_str().unwrap(), time(v)));
            last = (time(v), id);
            if prev > 0 {
                gaps.push(time(v) - prev)
            }
            prev = time(v);
        }
        if v["writer"].is_string() && v["writer"] != "cancelled" {
            writer_time.push(v["elapsed_us"].as_i64().unwrap() / 1000)
        }
        if v["kind"].is_null() {
            if let Some(id) = v["id"]
                .as_u64()
                .or_else(|| (time(v) - last.0 <= 80).then_some(last.1))
            {
                by_id.entry(id).or_default().push(v)
            }
        }
    }
    for (n, &(seq, start, clip, goal)) in prompts.iter().enumerate() {
        let t = speech_end(start, clip);
        if stop.is_some_and(|s| t + zero >= s) {
            break;
        }
        if stop.is_none() && end.is_none() && t + 3200 > time(events.last().unwrap()) - zero {
            break;
        }
        let (kind, target) = goal.split_once(':').unwrap_or((goal, ""));
        let entry = by_kind.entry(kind).or_insert((0usize, 0usize));
        entry.1 += 1;
        let mut success = false;
        let mut first = None;
        let mut final_detect = None;
        let mut transcript = String::new();
        for &(id, words, stamp) in &groups[n] {
            transcript.push_str(words);
            transcript.push(' ');
            final_detect = Some(stamp - zero - t);
            let Some(answers) = by_id.get(&id) else {
                continue;
            };
            let mut right_doc = false;
            for &v in answers {
                let body = v["body"].as_str().unwrap_or("").to_lowercase();
                let phase = v["phase"].as_str().unwrap_or("");
                let hit = match kind {
                    "find" => {
                        phase == "results"
                            && v["count"] == 1
                            && v["items"][0]
                                .as_str()
                                .is_some_and(|s| s.to_lowercase().contains(target))
                    }
                    "read" | "reply" | "summary" => {
                        let m = if kind == "read" { "preview" } else { kind };
                        if phase == "document"
                            && v["mode"] == m
                            && body.contains(target)
                            && body.contains(if target == "scanner" { "p314" } else { "p315" })
                        {
                            right_doc = true;
                        }
                        right_doc
                            && (kind == "read" || (v["writer"] == kind && body.contains(target)))
                    }
                    "short" => {
                        v["writer"] == "shorter"
                            && body.contains("printer")
                            && body.split_whitespace().count() <= 25
                    }
                    "stock" => phase == "queued" && passed.contains(&id),
                    "note" => {
                        phase == "draft"
                            && match target {
                                "parts" => {
                                    body.contains("parts desk")
                                        && (body.contains("five") || body.contains('5'))
                                }
                                "four" => {
                                    body.contains("desk")
                                        && (body.contains("four") || body.contains('4'))
                                }
                                _ => {
                                    body.contains("printer")
                                        && body.contains("service desk")
                                        && body.contains("lunch")
                                }
                            }
                    }
                    "review" => phase == "review",
                    "dismiss" => phase == "dismissed",
                    "status" => phase == "status" && v["detail"] == "running",
                    _ => false,
                };
                if hit {
                    first.get_or_insert(time(v) - zero - t);
                    if v["final"] != false {
                        if let Some(us) = v["elapsed_us"].as_i64().filter(|_| v["writer"].is_null())
                        {
                            dispatch_times.push(us)
                        }
                        if kind != "stock" {
                            wait_action.push(time(v) - zero - t)
                        }
                        success = true
                    }
                }
            }
        }
        if let Some(d) = first {
            if kind == "find" || kind == "note" {
                search += 1;
                if d < 0 {
                    early += 1
                }
                result_lag.push(d);
            }
        }
        if let Some(d) = final_detect {
            final_lag.push(d);
        }
        if success {
            ok += 1;
            entry.0 += 1
        } else {
            failures.push(seq)
        }
        audit.push_str(&format!(
            "{seq}\t{goal}\t{success}\t{}\t{}\t{}\n",
            final_detect.map_or_else(String::new, |n| n.to_string()),
            first.map_or_else(String::new, |n| n.to_string()),
            transcript.trim().replace(['\n', '\t'], " ")
        ));
    }
    fs::write(path.join("audit.tsv"), audit).unwrap();
    let ok_job = |v: &&Value| v["passed"] == true;
    let result = json!({
       "audio_ms":end.map(|v|v-zero),"stopped_at_ms":stop.map(|v|v-zero),"source_complete":end.is_some() && stop.is_none(),
       "goals_planned":prompts.len(),"final_transcripts":events.iter().filter(|v|v["kind"]=="final" && stop.is_none_or(|s|time(v)<s)).count(),
       "passed":ok,"goals_scored":ok+failures.len(),"missing_or_wrong_seq":failures,
       "confirmed_by_category":by_kind,"first_correct_live_find_or_note_ms_after_end":quantiles(result_lag),
       "before_speech_end":[early,search],"speech_final_ms_after_end":quantiles(final_lag),
       "core_read_and_note_us":quantiles(dispatch_times),"completed_local_ms_after_end":quantiles(wait_action),"gaps_between_finals_ms":quantiles(gaps),"writer_ms":quantiles(writer_time),
       "writer_cancels":events.iter().filter(|v|v["writer"]=="cancelled").count(),
       "agent_requests":heard.len(),"voice_batches":[stock.iter().filter(ok_job).count(),stock.len()],
       "background_batches":[jobs.iter().filter(ok_job).count(),jobs.len()],
       "failed_events":events.iter().filter(|v|v["phase"]=="failed").count()
    });
    fs::write(
        path.join("score.json"),
        serde_json::to_string_pretty(&result).unwrap(),
    )
    .unwrap();
    println!("{result}");
}
