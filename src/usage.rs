//! The `/usage` panel: plan limits, extra usage and what eats the limits, from Claude's `get_usage` answer.

use serde_json::{Value, json};

/// Seconds since 1970 for an RFC 3339 time such as `2026-11-24T04:30:00.411104+00:00`.
pub(crate) fn epoch(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') {
        return None;
    }
    let n = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, se) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // days since 1970-01-01 (civil calendar)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut t = days * 86_400 + h * 3600 + mi * 60 + se;
    // the part after the seconds: optional fraction, then Z or +hh:mm / -hh:mm
    let mut r = &s[19..];
    if let Some(f) = r.strip_prefix('.') {
        r = f.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    if let Some(sign) = r.chars().next().filter(|c| *c == '+' || *c == '-') {
        let z: Vec<&str> = r[1..].split(':').collect();
        let oh = z.first()?.parse::<i64>().ok()?;
        let om = z.get(1).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let off = oh * 3600 + om * 60;
        t -= if sign == '+' { off } else { -off };
    }
    Some(t)
}

/// "in 4h 5m", "in 6d 20h" or "now" for the time until `at`.
pub(crate) fn until(at: i64, now: i64) -> String {
    let s = at - now;
    if s <= 0 {
        return "now".into();
    }
    let (d, h, m) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("in {d}d {h}h")
    } else if h > 0 {
        format!("in {h}h {m}m")
    } else {
        format!("in {}m", m.max(1))
    }
}

fn bar(p: f64) -> String {
    let n = ((p.clamp(0.0, 100.0) / 100.0) * 30.0).round() as usize;
    format!("{}{}", "█".repeat(n), "░".repeat(30 - n))
}

/// The colour code of a row by how full it is: `g` green, `y` yellow, `r` red.
fn col(p: f64) -> char {
    if p >= 90.0 {
        'r'
    } else if p >= 70.0 {
        'y'
    } else {
        'g'
    }
}

fn row(v: &mut Vec<(char, String)>, name: &str, p: f64, at: Option<&str>, now: i64) {
    v.push(('w', name.to_string()));
    let r = at
        .and_then(epoch)
        .map(|t| format!("  ·  resets {}", until(t, now)))
        .unwrap_or_default();
    v.push((col(p), format!("{}  {:.0}% used{r}", bar(p), p)));
    v.push((' ', String::new()));
}

/// The panel text as (colour code, line). Colour codes: `h` heading, `w` white, `g`/`y`/`r` bar colours,
/// `m` muted, `f` faint, space for an empty line.
pub(crate) fn lines(p: &Value, now: i64) -> Vec<(char, String)> {
    let mut v: Vec<(char, String)> = vec![];
    let plan = p["subscription_type"].as_str().unwrap_or("");
    if !plan.is_empty() {
        v.push(('m', format!("plan  {plan}")));
        v.push((' ', String::new()));
    }
    let rl = &p["rate_limits"];
    if p["rate_limits_available"] == false || !rl.is_object() {
        v.push((
            'm',
            "no plan limits here (API key, not a Claude subscription)".into(),
        ));
        v.push((' ', String::new()));
    } else if let Some(ls) = rl["limits"].as_array().filter(|l| !l.is_empty()) {
        for l in ls {
            let Some(pc) = l["percent"].as_f64() else {
                continue;
            };
            let name = match l["kind"].as_str().unwrap_or("") {
                "session" => "Current session".to_string(),
                "weekly_all" => "Current week (all models)".to_string(),
                "weekly_scoped" => match l["scope"]["model"]["display_name"].as_str() {
                    Some(m) => format!("Current week ({m} only)"),
                    None => "Current week (scoped)".to_string(),
                },
                k => k.replace('_', " "),
            };
            row(&mut v, &name, pc, l["resets_at"].as_str(), now);
        }
    } else {
        for (k, name) in [
            ("five_hour", "Current session"),
            ("seven_day", "Current week (all models)"),
            ("seven_day_opus", "Current week (Opus only)"),
            ("seven_day_sonnet", "Current week (Sonnet only)"),
        ] {
            if let Some(pc) = rl[k]["utilization"].as_f64() {
                row(&mut v, name, pc, rl[k]["resets_at"].as_str(), now);
            }
        }
    }
    let sp = &rl["spend"];
    if sp["enabled"] == true {
        let used = sp["used"]["amount_minor"].as_f64().unwrap_or(0.0)
            / 10f64.powi(sp["used"]["exponent"].as_i64().unwrap_or(2) as i32);
        let cur = sp["used"]["currency"].as_str().unwrap_or("");
        row(
            &mut v,
            &format!("Extra usage  ({used:.2} {cur} spent)"),
            sp["percent"].as_f64().unwrap_or(0.0),
            None,
            now,
        );
    } else if rl["extra_usage"]["is_enabled"] == false {
        v.push(('w', "Extra usage".into()));
        v.push(('m', "off".into()));
        v.push((' ', String::new()));
    }
    let wk = &p["behaviors"]["week"];
    let recs = wk["recommendations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !recs.is_empty() {
        let n = wk["request_count"].as_u64().unwrap_or(0);
        let s = wk["session_count"].as_u64().unwrap_or(0);
        v.push(('h', "What is using your limits this week".into()));
        if n > 0 {
            v.push(('f', format!("{n} requests in {s} sessions")));
        }
        for r in recs.iter().take(5) {
            v.push((
                'w',
                format!(
                    "{:>3.0}%  {}",
                    r["pct"].as_f64().unwrap_or(0.0),
                    r["title"].as_str().unwrap_or("")
                ),
            ));
            if let Some(d) = r["detail"].as_str().filter(|d| !d.is_empty()) {
                v.push(('m', format!("      {d}")));
            }
        }
        v.push((' ', String::new()));
    }
    let s = &p["session"];
    if let Some(c) = s["total_cost_usd"].as_f64().filter(|c| *c > 0.0) {
        let a = s["total_lines_added"].as_u64().unwrap_or(0);
        let r = s["total_lines_removed"].as_u64().unwrap_or(0);
        v.push(('h', "This session".into()));
        v.push((
            'm',
            format!("${c:.2}  ·  {a} lines added  ·  {r} lines removed"),
        ));
        v.push((' ', String::new()));
    }
    while v.last().is_some_and(|x| x.0 == ' ') {
        v.pop();
    }
    v
}

/// The tabs of the settings panel, in Claude Code's order. `/status`, `/config`, `/usage` and `/stats` open on their own tab.
pub(crate) const TABS: [&str; 4] = ["Status", "Config", "Usage", "Stats"];

/// The tab index for a slash command name.
pub(crate) fn tab_of(cmd: &str) -> usize {
    match cmd {
        "status" => 0,
        "config" | "settings" => 1,
        "stats" => 3,
        _ => 2,
    }
}

fn kv(v: &mut Vec<(char, String)>, k: &str, val: &str) {
    if !val.is_empty() {
        v.push(('w', format!("{:<18}{val}", format!("{k}:"))));
    }
}

/// What the Status tab shows next to the answers from Claude.
pub(crate) struct Here<'a> {
    pub sid: &'a str,
    pub cwd: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
    pub mode: &'a str,
}

/// The Status tab: version, session, account, model, MCP servers, memory files and setting sources,
/// from the `initialize`, `get_settings` and `mcp_status` answers.
pub(crate) fn status_lines(
    info: &Value,
    set: &Value,
    mcp: &Value,
    h: &Here,
) -> Vec<(char, String)> {
    let mut v: Vec<(char, String)> = vec![];
    let s = |x: &Value| x.as_str().unwrap_or("").to_string();
    kv(&mut v, "Version", &s(&info["claude_code_version"]));
    kv(&mut v, "Session ID", h.sid);
    kv(&mut v, "cwd", h.cwd);
    let ac = &info["account"];
    let plan = s(&ac["subscriptionType"]);
    let login = if !plan.is_empty() {
        format!("{plan} account")
    } else if ac.is_object() {
        "API key".to_string()
    } else {
        String::new()
    };
    kv(&mut v, "Login method", &login);
    kv(&mut v, "Organization", &s(&ac["organization"]));
    kv(&mut v, "Email", &s(&ac["email"]));
    let pr = s(&ac["apiProvider"]);
    if !pr.is_empty() && pr != "firstParty" {
        kv(&mut v, "API provider", &pr);
    }
    v.push((' ', String::new()));
    kv(&mut v, "Model", h.model);
    kv(&mut v, "Effort", h.effort);
    kv(&mut v, "Permission mode", h.mode);
    kv(&mut v, "Output style", &s(&info["output_style"]));
    if let Some(ms) = mcp["mcpServers"].as_array() {
        let ok = ms.iter().filter(|m| m["status"] == "connected").count();
        let bad: Vec<String> = ms
            .iter()
            .filter(|m| m["status"] != "connected" && m["status"] != "disabled")
            .map(|m| format!("{} ({})", s(&m["name"]), s(&m["status"])))
            .collect();
        let mut t = format!("{ok} connected");
        if !bad.is_empty() {
            t += &format!(" · {}", bad.join(", "));
        }
        kv(&mut v, "MCP servers", &t);
    }
    let mem = memory_files(h.cwd);
    if !mem.is_empty() {
        kv(&mut v, "Memory", &mem.join(", "));
    }
    let src: Vec<String> = set["sources"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|x| match x["source"].as_str().unwrap_or("") {
            "userSettings" => "User".to_string(),
            "projectSettings" => "Project".to_string(),
            "localSettings" => "Project local".to_string(),
            "policySettings" => "Managed".to_string(),
            "flagSettings" => "Command line".to_string(),
            o => o.to_string(),
        })
        .collect();
    if !src.is_empty() {
        kv(&mut v, "Setting sources", &src.join(", "));
    }
    if info.is_null() {
        v.push(('m', "loading…".into()));
    }
    v
}

/// The CLAUDE.md files Claude reads for this folder, shortened with `~` and relative paths.
fn memory_files(cwd: &str) -> Vec<String> {
    let home = crate::sys::home();
    memory_files_in(cwd, &home, &crate::live::claude_dir())
}

fn memory_files_in(cwd: &str, home: &str, cfg: &str) -> Vec<String> {
    // the live view keeps the folder as "~/…"; walk the real path
    let cwd = match cwd.strip_prefix('~') {
        Some(r) if !home.is_empty() && (r.is_empty() || r.starts_with(['/', '\\'])) => {
            format!("{home}{r}")
        }
        _ => cwd.to_string(),
    };
    let cwd = cwd.as_str();
    let mut v = vec![];
    let mut add = |p: String| {
        if std::path::Path::new(&p).is_file() {
            let r = if let Some(x) = p.strip_prefix(&format!("{cwd}/")) {
                x.to_string()
            } else if let Some(x) = p.strip_prefix(home).filter(|_| !home.is_empty()) {
                format!("~{x}")
            } else {
                p
            };
            if !v.contains(&r) {
                v.push(r);
            }
        }
    };
    add(format!("{cfg}/CLAUDE.md"));
    // parents first, as Claude loads them, then the folder itself
    let mut dirs: Vec<&std::path::Path> = std::path::Path::new(cwd).ancestors().collect();
    dirs.reverse();
    for d in dirs {
        let d = d.to_string_lossy();
        if d == "/" || d.is_empty() {
            continue;
        }
        add(format!("{d}/CLAUDE.md"));
        add(format!("{d}/.claude/CLAUDE.md"));
        add(format!("{d}/CLAUDE.local.md"));
    }
    v
}

/// One setting value in a line: plain values as they are, lists and objects counted.
fn short_val(x: &Value) -> String {
    match x {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "-".into(),
        Value::Array(a) => format!("{} entries", a.len()),
        Value::Object(o) => format!("{} entries", o.len()),
    }
}

/// The Config tab: the settings in effect (merged from all sources), from the `get_settings` answer.
pub(crate) fn config_lines(set: &Value) -> Vec<(char, String)> {
    let mut v: Vec<(char, String)> = vec![];
    let Some(ef) = set["effective"].as_object() else {
        v.push(('m', "loading…".into()));
        return v;
    };
    let mut plain: Vec<(&String, &Value)> = ef.iter().filter(|(_, x)| !x.is_object()).collect();
    plain.sort_by_key(|x| x.0.to_lowercase());
    for (k, x) in plain {
        v.push(('w', format!("{k:<28}{}", short_val(x))));
    }
    let pm = &ef.get("permissions").cloned().unwrap_or(Value::Null);
    if pm.is_object() {
        v.push((' ', String::new()));
        v.push(('h', "Permissions".into()));
        if let Some(m) = pm["defaultMode"].as_str() {
            v.push(('w', format!("{:<28}{m}", "defaultMode")));
        }
        for k in ["allow", "ask", "deny"] {
            if let Some(a) = pm[k].as_array().filter(|a| !a.is_empty()) {
                v.push(('w', format!("{k:<28}{} rules", a.len())));
                for r in a.iter().take(8) {
                    v.push(('m', format!("  {}", r.as_str().unwrap_or(""))));
                }
                if a.len() > 8 {
                    v.push(('f', format!("  … {} more", a.len() - 8)));
                }
            }
        }
    }
    let mut objs: Vec<(&String, &Value)> = ef
        .iter()
        .filter(|(k, x)| x.is_object() && k.as_str() != "permissions")
        .collect();
    objs.sort_by_key(|x| x.0.to_lowercase());
    if !objs.is_empty() {
        v.push((' ', String::new()));
        v.push(('h', "Other".into()));
        for (k, x) in objs {
            v.push(('w', format!("{k:<28}{}", short_val(x))));
        }
    }
    v.push((' ', String::new()));
    v.push((
        'f',
        "read only here: change settings in ~/.claude/settings.json or with /model, /effort, shift+tab".into(),
    ));
    v
}

/// Days since 1970 for a `YYYY-MM-DD` date (the start of an RFC 3339 time works too).
fn day(s: &str) -> Option<i64> {
    epoch(&format!("{}T00:00:00Z", s.get(..10)?)).map(|t| t.div_euclid(86_400))
}

/// Days since 1970 for a `YYYY-MM-DD` date, for other modules.
pub(crate) fn day_of(s: &str) -> Option<i64> {
    day(s)
}

/// (year, month 1-12, day of month) for days since 1970.
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `YYYY-MM-DD` for days since 1970.
fn ymd(z: i64) -> String {
    let (y, m, d) = civil(z);
    format!("{y:04}-{m:02}-{d:02}")
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// "Oct 26" for days since 1970.
fn mday(z: i64) -> String {
    let (_, m, d) = civil(z);
    format!(
        "{} {d}",
        MONTHS[usize::try_from(m - 1).unwrap_or(0).min(11)]
    )
}

fn tokens(m: &Value) -> u64 {
    [
        "inputTokens",
        "outputTokens",
        "cacheReadInputTokens",
        "cacheCreationInputTokens",
    ]
    .iter()
    .map(|k| m[*k].as_u64().unwrap_or(0))
    .sum()
}

/// Token counts the way Claude Code prints them: `174.7k`, `76.4m`, `13.6b`.
fn tk(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}m", n as f64 / 1e6),
        _ => format!("{:.1}b", n as f64 / 1e9),
    }
}

fn dur(ms: u64) -> String {
    let s = ms / 1000;
    let (d, h, m) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// What the logs of the days after Claude Code's last count add to its `stats-cache.json`: the day entries,
/// token sums per model, sessions, messages, the longest session and the start hours. `after` is the last
/// counted day (days since 1970, local time), `tz` the offset of local time from UTC in seconds.
/// Like Claude Code, only `<dir>/projects` is read. Each log line counts once, by its `uuid`.
pub(crate) fn live(dir: &str, after: i64, tz: i64) -> Value {
    let mut files = vec![];
    let mut todo = vec![std::path::PathBuf::from(format!("{dir}/projects"))];
    let from = (after + 1) * 86_400;
    while let Some(d) = todo.pop() {
        // lint-allow(swallowed-error): a log folder that vanished or is unreadable adds no days
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("mcp-logs-") {
                continue;
            }
            // lint-allow(swallowed-error): an entry that vanished while listing is simply not counted
            let Ok(ty) = e.file_type() else { continue };
            if ty.is_dir() {
                todo.push(p);
            } else if name.ends_with(".jsonl") {
                let m = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(i64::MAX, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
                if m.saturating_add(tz) >= from {
                    files.push(p);
                }
            }
        }
    }
    files.sort();
    #[derive(Default)]
    struct D {
        msgs: u64,
        tools: u64,
        sess: u64,
        tok: std::collections::BTreeMap<String, u64>,
    }
    let mut days: std::collections::BTreeMap<i64, D> = Default::default();
    let mut usage: std::collections::BTreeMap<String, [u64; 4]> = Default::default();
    let mut seen = std::collections::HashSet::new();
    let (mut sessions, mut msgs) = (0u64, 0u64);
    let mut hours: std::collections::BTreeMap<i64, u64> = Default::default();
    let mut longest: Option<(u64, String, String, u64)> = None;
    for f in files {
        // lint-allow(swallowed-error): a log removed or unreadable since listing adds nothing to the count
        let Ok(txt) = std::fs::read_to_string(&f) else {
            continue;
        };
        let sub = f.components().any(|c| c.as_os_str() == "subagents");
        let sid = f
            .file_stem()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        let (mut first, mut last): (Option<i64>, i64) = (None, 0);
        let (mut n_new, mut today_days) = (0u64, std::collections::BTreeSet::new());
        for line in txt.lines() {
            let Some(i) = line.find("\"timestamp\":\"") else {
                continue;
            };
            let Some(ts) = line.get(i + 13..i + 13 + 24) else {
                continue;
            };
            let Some(t) = epoch(ts) else { continue };
            first.get_or_insert(t);
            last = last.max(t);
            let dy = (t + tz).div_euclid(86_400);
            if dy <= after {
                continue;
            }
            // lint-allow(swallowed-error): a log line that is not JSON (a half-written tail) is skipped
            let Ok(o) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let kind = o["type"].as_str().unwrap_or("");
            if kind != "user" && kind != "assistant" {
                continue;
            }
            if let Some(u) = o["uuid"].as_str()
                && !seen.insert(u.to_string())
            {
                continue;
            }
            let e = days.entry(dy).or_default();
            e.msgs += 1;
            n_new += 1;
            today_days.insert(dy);
            if !sub {
                msgs += 1;
            }
            let m = &o["message"];
            if kind == "assistant" {
                e.tools += m["content"].as_array().map_or(0, |c| {
                    c.iter().filter(|x| x["type"] == "tool_use").count() as u64
                });
                let model = m["model"].as_str().unwrap_or("");
                let u = &m["usage"];
                if u.is_object() && !model.is_empty() && !model.starts_with('<') {
                    let v = [
                        u["input_tokens"].as_u64().unwrap_or(0),
                        u["output_tokens"].as_u64().unwrap_or(0),
                        u["cache_read_input_tokens"].as_u64().unwrap_or(0),
                        u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                    ];
                    *e.tok.entry(model.to_string()).or_default() += v.iter().sum::<u64>();
                    let s = usage.entry(model.to_string()).or_default();
                    for (a, b) in s.iter_mut().zip(v) {
                        *a += b;
                    }
                }
            }
        }
        if n_new > 0 && !sub {
            for d in &today_days {
                days.entry(*d).or_default().sess += 1;
            }
            let f0 = first.unwrap_or(0);
            if (f0 + tz).div_euclid(86_400) > after {
                sessions += 1;
                *hours
                    .entry((f0 + tz).rem_euclid(86_400) / 3600)
                    .or_default() += 1;
            }
            let ms = u64::try_from(last - f0).unwrap_or(0) * 1000;
            if longest.as_ref().is_none_or(|l| ms > l.0) {
                let at = format!("{}T00:00:00.000Z", ymd((f0 + tz).div_euclid(86_400)));
                longest = Some((ms, sid, at, n_new));
            }
        }
    }
    let mut v = serde_json::Map::new();
    v.insert(
        "dailyActivity".into(),
        days.iter()
            .filter(|(_, d)| d.msgs > 0)
            .map(|(k, d)| {
                json!({"date": ymd(*k), "messageCount": d.msgs, "sessionCount": d.sess, "toolCallCount": d.tools})
            })
            .collect(),
    );
    v.insert(
        "dailyModelTokens".into(),
        days.iter()
            .filter(|(_, d)| !d.tok.is_empty())
            .map(|(k, d)| json!({"date": ymd(*k), "tokensByModel": d.tok}))
            .collect(),
    );
    v.insert(
        "modelUsage".into(),
        usage
            .iter()
            .map(|(k, u)| {
                (
                    k.clone(),
                    json!({"inputTokens": u[0], "outputTokens": u[1],
                        "cacheReadInputTokens": u[2], "cacheCreationInputTokens": u[3]}),
                )
            })
            .collect(),
    );
    v.insert("totalSessions".into(), sessions.into());
    v.insert("totalMessages".into(), msgs.into());
    v.insert(
        "hourCounts".into(),
        hours
            .iter()
            .map(|(h, n)| (h.to_string(), Value::from(*n)))
            .collect(),
    );
    if let Some((ms, sid, at, n)) = longest {
        v.insert(
            "longestSession".into(),
            json!({"sessionId": sid, "timestamp": at, "duration": ms, "messageCount": n}),
        );
    }
    Value::Object(v)
}

/// Claude Code's cache plus what `live` found after its last count, as one stats object that is counted up to `today`.
pub(crate) fn merge(st: &Value, lv: &Value, today: i64) -> Value {
    let none = !lv["dailyActivity"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    if none && !st.is_object() {
        return Value::Null;
    }
    let mut o = if st.is_object() {
        st.clone()
    } else {
        json!({})
    };
    let n = |x: &Value, k: &str| x[k].as_u64().unwrap_or(0);
    for k in ["dailyActivity", "dailyModelTokens"] {
        let Some(add) = lv[k].as_array().filter(|a| !a.is_empty()) else {
            continue;
        };
        let mut all = o[k].as_array().cloned().unwrap_or_default();
        all.extend(add.iter().cloned());
        o[k] = Value::Array(all);
    }
    if let Some(mu) = lv["modelUsage"].as_object() {
        for (m, u) in mu {
            for k in [
                "inputTokens",
                "outputTokens",
                "cacheReadInputTokens",
                "cacheCreationInputTokens",
            ] {
                let t = o["modelUsage"][m][k].as_u64().unwrap_or(0) + n(u, k);
                o["modelUsage"][m][k] = t.into();
            }
        }
    }
    for k in ["totalSessions", "totalMessages"] {
        o[k] = (n(&o, k) + n(lv, k)).into();
    }
    if let Some(h) = lv["hourCounts"].as_object() {
        for (k, x) in h {
            o["hourCounts"][k] =
                (o["hourCounts"][k].as_u64().unwrap_or(0) + x.as_u64().unwrap_or(0)).into();
        }
    }
    if lv["longestSession"]["duration"].as_u64() > o["longestSession"]["duration"].as_u64() {
        o["longestSession"] = lv["longestSession"].clone();
    }
    if lv["dailyActivity"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        if o["firstSessionDate"].is_null()
            && let Some(d) = lv["dailyActivity"][0]["date"].as_str()
        {
            o["firstSessionDate"] = format!("{d}T00:00:00.000Z").into();
        }
        o["lastComputedDate"] = ymd(today).into();
    }
    o
}

/// The tabs inside the Stats tab.
pub(crate) const VIEWS: [&str; 2] = ["Overview", "Models"];
/// The date ranges of the Stats tab (`r` cycles them).
pub(crate) const RANGES: [&str; 3] = ["All time", "Last 7 days", "Last 30 days"];

/// A row of selectable names for the panel: the picked one starts with `*`, names are split by a tab.
fn picks(names: &[&str], at: usize) -> String {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("{}{n}", if i == at { "*" } else { "" }))
        .collect::<Vec<_>>()
        .join("\t")
}

/// The year of activity as a heat map: a month row (`z`), seven day rows (`x`) and the legend (`l`).
/// Every row is a 4 character label and one character per week: `.` no activity, `1`-`4` how much, space for days to come.
fn heat_rows(act: &[(i64, u64)], today: i64) -> Vec<(char, String)> {
    let dow = |d: i64| (d + 4).rem_euclid(7);
    let start = today - dow(today) - 52 * 7;
    let mut vals: Vec<u64> = act.iter().map(|x| x.1).filter(|x| *x > 0).collect();
    vals.sort_unstable();
    let q = |i: usize| {
        vals.get((vals.len().saturating_sub(1) * i) / 4)
            .copied()
            .unwrap_or(0)
    };
    let (q1, q2, q3) = (q(1), q(2), q(3));
    let by: std::collections::HashMap<i64, u64> = act.iter().copied().collect();
    let mut months = vec![' '; 53];
    let mut free = 0usize;
    for c in 0..53usize {
        let wk = start + i64::try_from(c).unwrap_or(0) * 7;
        if let Some(d) = (wk..wk + 7).find(|d| civil(*d).2 == 1)
            && c >= free
            && c + 3 <= 53
            && d <= today + 7
        {
            let name = MONTHS[usize::try_from(civil(d).1 - 1).unwrap_or(0).min(11)];
            for (i, ch) in name.chars().enumerate() {
                months[c + i] = ch;
            }
            free = c + 4;
        }
    }
    let mut v = vec![('z', format!("    {}", months.iter().collect::<String>()))];
    let lab = ["    ", "Mon ", "    ", "Wed ", "    ", "Fri ", "    "];
    for (r, l) in lab.iter().enumerate() {
        let mut s = l.to_string();
        for c in 0..53i64 {
            let d = start + c * 7 + r as i64;
            s.push(if d > today {
                ' '
            } else {
                match by.get(&d).copied().unwrap_or(0) {
                    0 => '.',
                    x if x <= q1 => '1',
                    x if x <= q2 => '2',
                    x if x <= q3 => '3',
                    _ => '4',
                }
            });
        }
        v.push(('x', s));
    }
    v.push((' ', String::new()));
    v.push(('l', String::new()));
    v
}

/// The Stats tab from Claude Code's own `stats-cache.json` plus the days after its last count (see `merge`).
/// `view` 0 is the Overview (year heat map and totals), 1 the Models; `range` is an index into `RANGES`.
/// `today` is days since 1970; `name` turns a model id into its display name.
pub(crate) fn stats_lines(
    st: &Value,
    today: i64,
    name: fn(&str) -> String,
    range: usize,
    view: usize,
) -> Vec<(char, String)> {
    let mut v: Vec<(char, String)> = vec![];
    if !st.is_object() {
        v.push((
            'm',
            "no stats yet: Claude Code writes them to ~/.claude/stats-cache.json".into(),
        ));
        return v;
    }
    let (range, view) = (range.min(2), view.min(1));
    // model names start with a capital, as in Claude Code
    let name = |m: &str| {
        let n = name(m);
        let mut c = n.chars();
        c.next()
            .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
    };
    let lo = [i64::MIN, today - 6, today - 29][range];
    v.push(('b', picks(&VIEWS, view)));
    v.push((' ', String::new()));
    let acts: Vec<(i64, &Value)> = st["dailyActivity"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| Some((day(d["date"].as_str()?)?, d)))
                .collect()
        })
        .unwrap_or_default();
    let msgs = |d: &Value| d["messageCount"].as_u64().unwrap_or(0);
    if view == 0 {
        let all: Vec<(i64, u64)> = acts.iter().map(|x| (x.0, msgs(x.1))).collect();
        v.extend(heat_rows(&all, today));
        v.push((' ', String::new()));
    }
    v.push(('d', picks(&RANGES, range)));
    v.push((' ', String::new()));
    // tokens per model in the range: all time keeps the input / output split of Claude Code's totals
    let split = range == 0 && st["modelUsage"].as_object().is_some_and(|m| !m.is_empty());
    let mut ms: Vec<(String, u64, Option<&Value>)> = vec![];
    if split {
        for (k, x) in st["modelUsage"].as_object().into_iter().flatten() {
            ms.push((k.clone(), tokens(x), Some(x)));
        }
    } else {
        let mut by: std::collections::BTreeMap<String, u64> = Default::default();
        for d in st["dailyModelTokens"].as_array().into_iter().flatten() {
            if day(d["date"].as_str().unwrap_or("")).is_some_and(|x| x >= lo) {
                for (k, x) in d["tokensByModel"].as_object().into_iter().flatten() {
                    *by.entry(k.clone()).or_default() += x.as_u64().unwrap_or(0);
                }
            }
        }
        ms = by.into_iter().map(|(k, t)| (k, t, None)).collect();
    }
    ms.sort_by_key(|x| std::cmp::Reverse(x.1));
    let total: u64 = ms.iter().map(|x| x.1).sum();
    let mut days: Vec<i64> = acts
        .iter()
        .filter(|x| x.0 >= lo && msgs(x.1) > 0)
        .map(|x| x.0)
        .collect();
    days.sort_unstable();
    days.dedup();
    if view == 1 {
        if ms.is_empty() {
            v.push(('m', "no model usage in this range".into()));
        }
        for (m, t, x) in ms.iter().take(8) {
            let pc = if total > 0 {
                *t as f64 / total as f64 * 100.0
            } else {
                0.0
            };
            v.push(('w', format!("• {}  ({pc:.1}%)", name(m))));
            let d = match x {
                Some(x) => format!(
                    "  In: {} · Out: {} · Cache read: {} · Cache write: {}",
                    tk(x["inputTokens"].as_u64().unwrap_or(0)),
                    tk(x["outputTokens"].as_u64().unwrap_or(0)),
                    tk(x["cacheReadInputTokens"].as_u64().unwrap_or(0)),
                    tk(x["cacheCreationInputTokens"].as_u64().unwrap_or(0))
                ),
                None => format!("  {} tokens", tk(*t)),
            };
            v.push(('m', d));
        }
        return v;
    }
    let (mut best, mut run) = (0, 0);
    for (i, d) in days.iter().enumerate() {
        run = if i > 0 && days[i - 1] + 1 == *d {
            run + 1
        } else {
            1
        };
        best = best.max(run);
    }
    // the current streak counts back from today, or from yesterday when today has no activity yet
    let mut cur = 0;
    // when nothing counted the last days yet, count back from the last counted day instead
    let counted = st["lastComputedDate"]
        .as_str()
        .and_then(day)
        .unwrap_or(today);
    let mut at = if days.last() == Some(&today) {
        today
    } else if counted < today - 1 {
        counted
    } else {
        today - 1
    };
    while days.binary_search(&at).is_ok() {
        cur += 1;
        at -= 1;
    }
    let pl = |n: i64| format!("{n} {}", if n == 1 { "day" } else { "days" });
    let first = st["firstSessionDate"]
        .as_str()
        .and_then(day)
        .or(days.first().copied());
    let mut span = first.map_or(0, |f| (today - f + 1).max(1));
    if range > 0 {
        span = span.min(today - lo + 1);
    }
    let top = acts
        .iter()
        .filter(|x| x.0 >= lo)
        .max_by_key(|x| (msgs(x.1), std::cmp::Reverse(x.0)))
        .filter(|x| msgs(x.1) > 0)
        .map_or("N/A".to_string(), |x| mday(x.0));
    let sessions = if range == 0 {
        st["totalSessions"].as_u64().unwrap_or(0)
    } else {
        acts.iter()
            .filter(|x| x.0 >= lo)
            .map(|x| x.1["sessionCount"].as_u64().unwrap_or(0))
            .sum()
    };
    let ls = &st["longestSession"];
    let longest = ls["duration"]
        .as_u64()
        .filter(|_| {
            range == 0
                || ls["timestamp"]
                    .as_str()
                    .and_then(day)
                    .is_some_and(|d| d >= lo)
        })
        .map_or("N/A".to_string(), dur);
    let two = |v: &mut Vec<(char, String)>, a: &str, x: String, b: &str, y: String| {
        let l = format!("{:<17}{x}", format!("{a}:"));
        let pad = l.chars().count().max(32) + 2;
        v.push(('w', format!("{l:<pad$}{:<17}{y}", format!("{b}:"))));
    };
    two(
        &mut v,
        "Favorite model",
        ms.first().map_or("N/A".into(), |m| name(&m.0)),
        "Total tokens",
        tk(total),
    );
    two(&mut v, "Sessions", tk(sessions), "Longest session", longest);
    two(
        &mut v,
        "Active days",
        format!("{}/{span}", days.len()),
        "Longest streak",
        pl(best),
    );
    two(&mut v, "Most active day", top, "Current streak", pl(cur));
    if split {
        let sum = |k: &str| {
            ms.iter()
                .map(|x| x.2.map_or(0, |u| u[k].as_u64().unwrap_or(0)))
                .sum::<u64>()
        };
        v.push((
            'f',
            format!(
                "Input {} · Output {} · Cache read {} · Cache write {}",
                tk(sum("inputTokens")),
                tk(sum("outputTokens")),
                tk(sum("cacheReadInputTokens")),
                tk(sum("cacheCreationInputTokens"))
            ),
        ));
        // Brave New World is about 83,000 tokens
        let io = sum("inputTokens") + sum("outputTokens");
        if io >= 2 * 83_000 {
            v.push((' ', String::new()));
            v.push((
                'i',
                format!(
                    "Your input and output are ~{}x the tokens in Brave New World",
                    io / 83_000
                ),
            ));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn memory_files_follow_a_tilde_folder() {
        let home = crate::scratch::Scratch::new("mem");
        let proj = home.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(home.join("CLAUDE.md"), "x").unwrap();
        std::fs::write(proj.join("CLAUDE.md"), "x").unwrap();
        let h = home.path().to_string_lossy().to_string();
        let v = memory_files_in("~/proj", &h, &format!("{h}/.claude"));
        assert_eq!(v, ["~/CLAUDE.md", "CLAUDE.md"]);
    }

    #[test]
    fn tabs_by_command() {
        assert_eq!(TABS[tab_of("status")], "Status");
        assert_eq!(TABS[tab_of("config")], "Config");
        assert_eq!(TABS[tab_of("settings")], "Config");
        assert_eq!(TABS[tab_of("usage")], "Usage");
        assert_eq!(TABS[tab_of("stats")], "Stats");
    }

    #[test]
    fn status_tab() {
        let info = json!({"claude_code_version": "2.1.331", "output_style": "default",
            "account": {"email": "a@b.c", "organization": "Org", "subscriptionType": "Claude Max", "apiProvider": "firstParty"}});
        let set = json!({"sources": [{"source": "userSettings"}, {"source": "localSettings"}]});
        let mcp = json!({"mcpServers": [{"name": "x", "status": "connected"}, {"name": "y", "status": "failed"}]});
        let h = Here {
            sid: "abc",
            cwd: "/nowhere",
            model: "opus 5.5",
            effort: "high",
            mode: "auto",
        };
        let t: Vec<String> = status_lines(&info, &set, &mcp, &h)
            .into_iter()
            .map(|x| x.1)
            .collect();
        let has = |s: &str| t.iter().any(|x| x.contains(s));
        assert!(has("2.1.331") && has("Claude Max account") && has("a@b.c") && has("abc"));
        assert!(has("1 connected · y (failed)"));
        assert!(has("User, Project local"));
        assert!(!has("API provider"));
    }

    #[test]
    fn config_tab() {
        let set = json!({"effective": {"theme": "dark", "autoCompactEnabled": true,
            "permissions": {"allow": ["Bash(ls)"], "defaultMode": "auto"}, "env": {"A": "1"}}});
        let t: Vec<String> = config_lines(&set).into_iter().map(|x| x.1).collect();
        let has = |s: &str| t.iter().any(|x| x.contains(s));
        assert!(has("theme") && has("dark") && has("autoCompactEnabled") && has("true"));
        assert!(has("1 rules") && has("Bash(ls)") && has("env"));
        assert_eq!(config_lines(&Value::Null)[0].1, "loading…");
    }

    #[test]
    fn stats_tab() {
        let today = day("2026-11-24").unwrap_or(0);
        let st = json!({
            "firstSessionDate": "2026-11-15T02:10:31.561Z",
            "lastComputedDate": "2026-11-23",
            "totalSessions": 12,
            "longestSession": {"duration": 3_723_000, "timestamp": "2026-11-10T10:00:00.000Z"},
            "dailyActivity": [
                {"date": "2026-11-16", "messageCount": 3, "sessionCount": 1},
                {"date": "2026-11-17", "messageCount": 3, "sessionCount": 1},
                {"date": "2026-11-18", "messageCount": 30, "sessionCount": 2},
                {"date": "2026-11-22", "messageCount": 1, "sessionCount": 1},
                {"date": "2026-11-23", "messageCount": 2, "sessionCount": 1}
            ],
            "dailyModelTokens": [
                {"date": "2026-11-18", "tokensByModel": {"claude-opus-5-5": 500}},
                {"date": "2026-11-23", "tokensByModel": {"claude-opus-5-5": 100, "claude-haiku-5-5": 700}}
            ],
            "modelUsage": {
                "claude-haiku-5-5": {"inputTokens": 10, "outputTokens": 10},
                "claude-opus-5-5": {"inputTokens": 1000, "outputTokens": 2000, "cacheReadInputTokens": 7000}
            }
        });
        let t = |r, v| -> Vec<String> {
            stats_lines(&st, today, |m| m.to_uppercase(), r, v)
                .into_iter()
                .map(|x| x.1)
                .collect()
        };
        let o = t(0, 0);
        let has = |t: &[String], s: &str| t.iter().any(|x| x.contains(s));
        assert!(has(&o, "Favorite model:  CLAUDE-OPUS-5-5"), "{o:?}");
        assert!(has(&o, "Total tokens:    10.0k"), "{o:?}");
        assert!(has(&o, "Current streak:  2 days"), "{o:?}");
        assert!(has(&o, "Longest streak:  3 days"), "{o:?}");
        assert!(has(&o, "Active days:     5/10"), "{o:?}");
        assert!(has(&o, "Most active day: Nov 18"), "{o:?}");
        assert!(has(&o, "Longest session: 1h 2m"), "{o:?}");
        assert!(
            has(
                &o,
                "Input 1.0k · Output 2.0k · Cache read 7.0k · Cache write 0"
            ),
            "{o:?}"
        );
        assert!(!has(&o, "Brave New World"), "too few tokens: {o:?}");
        // the heat map: a month row, seven day rows of 4 + 53 characters, the legend
        let l = stats_lines(&st, today, |m| m.into(), 0, 0);
        assert_eq!(l.iter().filter(|x| x.0 == 'x').count(), 7);
        assert!(
            l.iter()
                .filter(|x| x.0 == 'x')
                .all(|x| x.1.chars().count() == 57)
        );
        assert!(l.iter().any(|x| x.0 == 'z' && x.1.contains("Nov")));
        assert!(l.iter().any(|x| x.0 == 'l'));
        // 24 Nov 2026 is a Tuesday: its column holds the 30-message day (4) on Wednesday 18 Nov, none after Tuesday
        let wed = l
            .iter()
            .filter(|x| x.0 == 'x')
            .nth(3)
            .map(|x| x.1.clone())
            .unwrap_or_default();
        assert!(wed.contains('4'), "{wed:?}");
        // last 7 days: the sessions and tokens of those days only, no input / output split
        let w = t(1, 0);
        assert!(has(&w, "Sessions:        4"), "{w:?}");
        assert!(has(&w, "Favorite model:  CLAUDE-HAIKU-5-5"), "{w:?}");
        assert!(has(&w, "Longest session: N/A"), "{w:?}");
        assert!(!has(&w, "Cache read"), "{w:?}");
        // models view
        let m = t(0, 1);
        assert!(has(&m, "• CLAUDE-OPUS-5-5  (99.8%)"), "{m:?}");
        assert!(has(&m, "In: 1.0k · Out: 2.0k"), "{m:?}");
        assert!(
            stats_lines(&Value::Null, 0, |m| m.into(), 0, 0)[0]
                .1
                .contains("no stats")
        );
        // a cache last counted 3 days ago: the streak counts back from that day, not from yesterday
        let mut old = st.clone();
        old["lastComputedDate"] = json!("2026-11-18");
        let later = day("2026-11-21").unwrap_or(0);
        let t: Vec<String> = stats_lines(&old, later, |m| m.into(), 0, 0)
            .into_iter()
            .map(|x| x.1)
            .collect();
        assert!(
            t.iter().any(|x| x.contains("Current streak:  3 days")),
            "{t:?}"
        );
    }

    #[test]
    fn stats_big_numbers() {
        assert_eq!(tk(174_700), "174.7k");
        assert_eq!(tk(76_400_000), "76.4m");
        assert_eq!(tk(13_600_000_000), "13.6b");
        let st = json!({"modelUsage": {"claude-opus-5-5":
            {"inputTokens": 174_700, "outputTokens": 76_400_000}}});
        let t: Vec<String> = stats_lines(&st, 20_000, |m| m.into(), 0, 0)
            .into_iter()
            .map(|x| x.1)
            .collect();
        assert!(
            t.iter()
                .any(|x| x.contains("~922x the tokens in Brave New World")),
            "{t:?}"
        );
    }

    #[test]
    fn dates_round_trip() {
        for d in ["1970-01-01", "2000-02-29", "2026-11-30", "2026-12-31"] {
            assert_eq!(ymd(day(d).unwrap_or(0)), d);
        }
        assert_eq!(mday(day("2026-10-26").unwrap_or(0)), "Oct 26");
    }

    #[test]
    fn live_days_after_the_cache() {
        let dir = crate::scratch::Scratch::new("live");
        let pd = dir.join("projects/-x");
        std::fs::create_dir_all(pd.join("s1/subagents")).unwrap();
        let line = |u: &str, ty: &str, ts: &str, extra: &str| {
            format!(r#"{{"uuid":"{u}","type":"{ty}","timestamp":"{ts}","message":{{{extra}}}}}"#)
        };
        let a = r#""model":"claude-opus-5-5","content":[{"type":"tool_use"}],"usage":{"input_tokens":3,"output_tokens":4,"cache_read_input_tokens":5,"cache_creation_input_tokens":6}"#;
        let body = [
            line(
                "a",
                "user",
                "2026-11-23T10:00:00.000Z",
                r#""content":"old""#,
            ),
            line("b", "user", "2026-11-24T10:00:00.000Z", r#""content":"hi""#),
            line("c", "assistant", "2026-11-24T12:00:00.000Z", a),
            line("c", "assistant", "2026-11-24T12:00:00.000Z", a),
            line(
                "d",
                "assistant",
                "2026-11-24T12:30:00.000Z",
                r#""model":"<synthetic>","usage":{"input_tokens":9}"#,
            ),
        ]
        .join("\n");
        std::fs::write(pd.join("s1.jsonl"), body).unwrap();
        // a session that starts after the cache: counted as a new session
        let s2 = line("f", "user", "2026-11-24T09:00:00.000Z", r#""content":"x""#);
        std::fs::write(pd.join("s2.jsonl"), s2).unwrap();
        let sub = line("e", "assistant", "2026-11-24T11:00:00.000Z", a);
        std::fs::write(pd.join("s1/subagents/agent-1.jsonl"), sub).unwrap();
        let after = day("2026-11-23").unwrap_or(0);
        let lv = live(&dir.path().to_string_lossy(), after, 0);
        let d = &lv["dailyActivity"][0];
        assert_eq!(d["date"], "2026-11-24");
        assert_eq!(d["messageCount"], 5, "b, c, d, e, f once each: {lv}");
        assert_eq!(d["sessionCount"], 2);
        assert_eq!(d["toolCallCount"], 2);
        // s1 began on 23 Nov (before the cache), so only s2 is new
        assert_eq!(lv["totalSessions"], 1);
        assert_eq!(lv["modelUsage"]["claude-opus-5-5"]["outputTokens"], 8);
        assert!(lv["modelUsage"]["<synthetic>"].is_null());
        assert_eq!(lv["longestSession"]["duration"], 95_400_000);
        // merged into a cache counted up to 23 Nov
        let st = json!({"lastComputedDate": "2026-11-23", "totalSessions": 5, "dailyActivity": [
            {"date": "2026-11-23", "messageCount": 1}], "modelUsage": {"claude-opus-5-5": {"outputTokens": 100}}});
        let all = merge(&st, &lv, after + 1);
        assert_eq!(all["totalSessions"], 6);
        assert_eq!(all["lastComputedDate"], "2026-11-24");
        assert_eq!(all["dailyActivity"].as_array().map(Vec::len), Some(2));
        assert_eq!(all["modelUsage"]["claude-opus-5-5"]["outputTokens"], 108);
        assert!(merge(&Value::Null, &json!({}), 0).is_null());
    }

    #[test]
    fn epoch_of_rfc3339() {
        assert_eq!(epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(epoch("2000-03-01T00:00:00+00:00"), Some(951_868_800));
        assert_eq!(
            epoch("2026-11-24T04:30:00.411104+00:00"),
            Some(1_795_494_600)
        );
        assert_eq!(
            epoch("2026-11-24T06:30:00+02:00"),
            epoch("2026-11-24T04:30:00Z")
        );
        assert_eq!(epoch("garbage"), None);
    }

    #[test]
    fn time_until() {
        assert_eq!(until(100, 100), "now");
        assert_eq!(until(100 + 3 * 3600 + 5 * 60, 100), "in 3h 5m");
        assert_eq!(until(100 + 6 * 86_400 + 20 * 3600, 100), "in 6d 20h");
        assert_eq!(until(130, 100), "in 1m");
    }

    #[test]
    fn panel_from_limits() {
        let now = epoch("2026-11-24T00:30:00Z").unwrap_or(0);
        let p = json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "limits": [
                    {"kind": "session", "percent": 4, "resets_at": "2026-11-24T04:30:00+00:00"},
                    {"kind": "weekly_all", "percent": 75, "resets_at": "2026-11-30T21:00:00+00:00"},
                    {"kind": "weekly_scoped", "percent": 95, "resets_at": null,
                     "scope": {"model": {"display_name": "Fable"}}}
                ],
                "extra_usage": {"is_enabled": false}
            }
        });
        let l = lines(&p, now);
        let t: Vec<&str> = l.iter().map(|x| x.1.as_str()).collect();
        assert!(t.contains(&"plan  max"));
        assert!(t.contains(&"Current session"));
        assert!(t.contains(&"Current week (Fable only)"));
        assert!(t.iter().any(|x| x.contains("4% used  ·  resets in 4h 0m")));
        assert!(l.iter().any(|x| x.0 == 'y' && x.1.contains("75% used")));
        assert!(l.iter().any(|x| x.0 == 'r' && x.1.contains("95% used")));
        assert!(t.contains(&"off"));
    }

    #[test]
    fn panel_without_plan_limits() {
        let l = lines(&json!({"rate_limits_available": false}), 0);
        assert!(l[0].1.contains("no plan limits"));
    }
}
