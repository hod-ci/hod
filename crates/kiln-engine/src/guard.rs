//! A job's gateway guard (docs/design/components.md, section 10): the files
//! it starts with, and its report, matched to the steps by time.
//!
//! The guard's directory, mounted at [`kiln_executor::GUARD`]:
//! - `inputs/<name>` and `inputs.json`: its inputs, as a component's;
//! - `hosts.json`: the hosts the job's components name (`needs:
//!   network`), as `[{"host", "origin"}]`;
//! - `ready`: written by the guard once the job may start;
//! - `report.jsonl`: written by the guard, a `{"mode"}` line, then one line
//!   per lookup or connection: `{"t_ms", "proto", "name", "ip", "port",
//!   "verdict"}`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use kiln_pipeline::ir;

use crate::StepReport;

/// A guard, as a job's preparation found it.
#[derive(Debug, Clone)]
pub(crate) struct GuardWork {
    pub origin: String,
    pub image: String,
    pub entrypoint: String,
    /// Its inputs: (name, type, value in the output file format).
    pub inputs: Vec<(String, String, String)>,
    /// The hosts the job's components name, with their origins.
    pub hosts: Vec<(String, String)>,
}

/// The most report lines read: a job that looked up more hosts than this
/// gets the first ones.
const MAX_LINES: usize = 100_000;

/// The most rows a report keeps (what a server stores): a job that reached
/// more distinct hosts gets its first ones, so the report stays small
/// enough to send.
const MAX_HOSTS: usize = 2000;

/// Writes the guard's starting files into `dir`, and returns its spec.
pub(crate) fn prepare(g: &GuardWork, dir: &Path) -> std::io::Result<kiln_executor::GuardSpec> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir.join("inputs"))?;
    let mut json = serde_json::Map::new();
    let mut env = vec![
        (
            "KILN_GUARD_DIR".to_string(),
            kiln_executor::GUARD.to_string(),
        ),
        (
            "KILN_INPUTS".into(),
            format!("{}/inputs", kiln_executor::GUARD),
        ),
        (
            "KILN_GUARD_HOSTS".into(),
            format!("{}/hosts.json", kiln_executor::GUARD),
        ),
    ];
    for (name, ty, value) in &g.inputs {
        fs::write(dir.join("inputs").join(name), value)?;
        let v = kiln_pipeline::outputs::parse(ty, value.as_bytes())
            .map(|v| kiln_pipeline::outputs::to_json(&v))
            .unwrap_or_else(|_| serde_json::Value::String(value.clone()));
        json.insert(name.clone(), v);
        env.push((
            format!("KILN_INPUT_{}", name.to_ascii_uppercase()),
            value.clone(),
        ));
    }
    fs::write(
        dir.join("inputs.json"),
        serde_json::Value::Object(json).to_string(),
    )?;
    let hosts: Vec<serde_json::Value> = g
        .hosts
        .iter()
        .map(|(host, origin)| serde_json::json!({"host": host, "origin": origin}))
        .collect();
    fs::write(
        dir.join("hosts.json"),
        serde_json::Value::Array(hosts).to_string(),
    )?;
    Ok(kiln_executor::GuardSpec {
        origin: g.origin.clone(),
        image: g.image.clone(),
        entrypoint: g.entrypoint.clone(),
        env,
        dir: dir.to_path_buf(),
    })
}

/// The guard's report in `dir`, each line counted under the step it
/// happened during (from 1; 0 outside every step). `None` if it wrote none.
pub(crate) fn report(dir: &Path, origin: &str, steps: &[StepReport]) -> Option<ir::GuardReport> {
    use std::io::BufRead as _;
    let file = fs::File::open(dir.join("report.jsonl")).ok()?;
    let spans: Vec<(u128, u128)> = steps
        .iter()
        .map(|s| {
            let start = s
                .started
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            // A little slack: the guard sees a connection after the step
            // made it, and the clocks are the same machine's.
            let end = start + (s.duration + Duration::from_millis(500)).as_millis();
            (start, end)
        })
        .collect();
    let mut mode = String::new();
    let mut counts: BTreeMap<(u32, String, String, u32, String, String), u32> = BTreeMap::new();
    for line in std::io::BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .take(MAX_LINES)
    {
        let line = line.as_str();
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(m) = v.get("mode").and_then(|m| m.as_str()) {
            mode = m.to_string();
            continue;
        }
        let s = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let t = u128::from(
            v.get("t_ms")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        );
        // The last step that had started by then and hadn't long ended.
        let step = spans
            .iter()
            .rposition(|(start, end)| *start <= t && t <= *end)
            .map_or(0, |i| u32::try_from(i + 1).unwrap_or(u32::MAX));
        let port = v
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or(0);
        let key = (step, s("name"), s("ip"), port, s("proto"), s("verdict"));
        if counts.len() >= MAX_HOSTS && !counts.contains_key(&key) {
            continue;
        }
        *counts.entry(key).or_default() += 1;
    }
    Some(ir::GuardReport {
        origin: origin.to_string(),
        mode,
        hosts: counts
            .into_iter()
            .map(
                |((step, name, address, port, protocol, verdict), count)| ir::GuardHost {
                    step,
                    name,
                    address,
                    port,
                    protocol,
                    verdict,
                    count,
                    ..Default::default()
                },
            )
            .collect(),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn lines_go_to_the_step_they_happened_during() {
        let dir = std::env::temp_dir().join(format!("kiln-guard-report-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let step = |started: SystemTime, secs| StepReport {
            name: "s".into(),
            outcome: crate::StepOutcome::Success,
            allowed: false,
            duration: Duration::from_secs(secs),
            started,
        };
        let steps = [step(t0, 2), step(t0 + Duration::from_secs(3), 2)];
        let ms = |s: u64| 1_000_000_000 + s;
        fs::write(
            dir.join("report.jsonl"),
            format!(
                "{{\"mode\":\"block\"}}\n\
                 {{\"t_ms\":{},\"proto\":\"dns\",\"name\":\"a.test\",\"verdict\":\"allowed\"}}\n\
                 {{\"t_ms\":{},\"proto\":\"tcp\",\"name\":\"a.test\",\"ip\":\"10.0.0.1\",\"port\":443,\"verdict\":\"allowed\"}}\n\
                 {{\"t_ms\":{},\"proto\":\"tcp\",\"name\":\"a.test\",\"ip\":\"10.0.0.1\",\"port\":443,\"verdict\":\"allowed\"}}\n\
                 {{\"t_ms\":{},\"proto\":\"tcp\",\"name\":\"b.test\",\"ip\":\"10.0.0.2\",\"port\":443,\"verdict\":\"blocked\"}}\n\
                 not json\n\
                 {{\"t_ms\":{},\"proto\":\"dns\",\"name\":\"late.test\",\"verdict\":\"blocked\"}}\n",
                ms(100),
                ms(200),
                ms(1_500),
                ms(3_100),
                ms(60_000)
            ),
        )
        .unwrap();
        let r = report(&dir, "kiln/egress-guard@v1", &steps).unwrap();
        assert_eq!(r.mode, "block");
        let rows: Vec<(u32, &str, &str, u32)> = r
            .hosts
            .iter()
            .map(|h| (h.step, h.name.as_str(), h.verdict.as_str(), h.count))
            .collect();
        assert_eq!(
            rows,
            [
                (0, "late.test", "blocked", 1),
                (1, "a.test", "allowed", 1),
                (1, "a.test", "allowed", 2),
                (2, "b.test", "blocked", 1),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
