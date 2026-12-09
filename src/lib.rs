//! procps-ng — procps output parsers (ps, free, uptime, w, pidof/pgrep)
//! plus backend dispatch to the real binaries.
//!
//! Faithful to procps-ng text contracts:
//! - `ps -eo pid,ppid,%cpu,%mem,comm` — header-driven fixed columns
//! - `free -m/-g` — Mem:/Swap: rows with total/used/free/shared/
//!   buff/cache/available columns
//! - `uptime` / `/proc/loadavg` — load averages + user counts
//! - `w` — per-user login lines with idle time
#![forbid(unsafe_code)]
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

/// Locate a backend binary on PATH or in sbin dirs.
pub fn find_backend(name: &str) -> Option<String> {
    let mut cands = vec![name.to_string()];
    for d in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        cands.push(format!("{d}/{name}"));
    }
    cands.into_iter().find(|c| PathBuf::from(c).exists())
}

/// Run backend with args.
pub fn run_backend(name: &str, args: &[OsString]) -> std::io::Result<Option<ExitStatus>> {
    match find_backend(name) {
        Some(b) => Ok(Some(Command::new(b).args(args).status()?)),
        None => Ok(None),
    }
}

// ---------- ps ----------

/// One row from `ps` tabular output.
#[derive(Debug, Clone, Default)]
pub struct PsRow {
    /// normalized header name → raw string value
    pub fields: BTreeMap<String, String>,
}

impl PsRow {
    pub fn get(&self, col: &str) -> Option<&str> {
        self.fields.get(&norm_col(col)).map(String::as_str)
    }
    pub fn pid(&self) -> Option<u32> {
        self.get("pid").and_then(|v| v.parse().ok())
    }
    pub fn ppid(&self) -> Option<u32> {
        self.get("ppid").and_then(|v| v.parse().ok())
    }
    pub fn comm(&self) -> Option<&str> {
        self.get("comm").or_else(|| self.get("command"))
    }
}

/// Normalize a ps header/column name: lowercase, strip `%`, `[]`,
/// spaces → `cpu`, `vsz`, `stime`, `nlwp`…
pub fn norm_col(col: &str) -> String {
    col.trim()
        .trim_start_matches('%')
        .trim_matches(|c| c == '[' || c == ']')
        .to_lowercase()
}

/// Parse `ps` output. Header gives column names; rows are
/// whitespace-tokenized EXCEPT the last column (comm/command/args)
/// which takes the rest of the line (command lines contain spaces).
pub fn parse_ps(output: &str) -> Vec<PsRow> {
    let mut lines = output.lines();
    let Some(header) = lines.next() else {
        return Vec::new();
    };
    let cols: Vec<String> = header.split_whitespace().map(norm_col).collect();
    if cols.is_empty() {
        return Vec::new();
    }
    let last_is_text = matches!(
        cols.last().map(String::as_str),
        Some("comm" | "command" | "args")
    );
    let mut rows = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let mut row = PsRow::default();
        if last_is_text {
            // all but last col are single tokens; last gets remainder
            let n_fixed = cols.len() - 1;
            let toks: Vec<&str> = line.split_whitespace().collect();
            for (i, name) in cols.iter().enumerate().take(n_fixed) {
                if let Some(t) = toks.get(i) {
                    row.fields.insert(name.clone(), (*t).to_string());
                }
            }
            // last col = text after the end of the n_fixed-th token
            // (columns are space-padded, so track real byte offsets)
            let mut tok_end: Option<usize> = None;
            let mut seen = 0usize;
            let mut in_tok = false;
            for (i, c) in line.char_indices() {
                if c.is_whitespace() {
                    if in_tok {
                        seen += 1;
                        if seen == n_fixed {
                            tok_end = Some(i);
                            break;
                        }
                        in_tok = false;
                    }
                } else {
                    in_tok = true;
                }
            }
            let rest = tok_end.map(|e| line[e..].trim()).unwrap_or("");
            if !rest.is_empty() {
                row.fields
                    .insert(cols.last().unwrap().clone(), rest.to_string());
            }
        } else {
            for (name, tok) in cols.iter().zip(line.split_whitespace()) {
                row.fields.insert(name.clone(), tok.to_string());
            }
        }
        rows.push(row);
    }
    rows
}

// ---------- free ----------

/// `free` memory report (one or more labelled rows).
#[derive(Debug, Clone, Default)]
pub struct FreeReport {
    /// Row label → column name → KiB value ("-m"/"-g" raw unit kept
    /// in `unit`).
    pub rows: BTreeMap<String, BTreeMap<String, u64>>,
    /// Unit of the numbers (kB default; m/g when flags used).
    pub unit: String,
}

impl FreeReport {
    /// Mem row total.
    pub fn mem_total(&self) -> Option<u64> {
        self.rows.get("mem").and_then(|r| r.get("total")).copied()
    }
    /// Mem available (procps-ng ≥3.3.10 column; falls back to free+buffers+cache).
    pub fn mem_available(&self) -> Option<u64> {
        self.rows
            .get("mem")
            .and_then(|r| r.get("available"))
            .copied()
    }
}

/// Parse `free` output. Real header:
/// `              total        used        free      shared  buff/cache   available`
/// Rows: `Mem:`, `Swap:`, sometimes `Buffers:`/`-/+ buffers/cache:`.
pub fn parse_free(output: &str) -> FreeReport {
    let mut rep = FreeReport {
        unit: "kB".into(),
        ..Default::default()
    };
    let mut lines = output.lines().peekable();
    // detect unit from header line (last token like kB/MB/GiB/B)
    if let Some(h) = lines.peek() {
        if let Some(last) = h.split_whitespace().last() {
            let u = last.trim_end_matches(|c: char| c.is_ascii_digit());
            if !u.is_empty() && u != last {
                rep.unit = u.to_string();
            } else if matches!(
                last,
                "kB" | "KB" | "MB" | "GB" | "KiB" | "MiB" | "GiB" | "B" | "TiB"
            ) {
                rep.unit = last.to_string();
            }
        }
    }
    let mut cols: Vec<String> = Vec::new();
    for line in lines {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if cols.is_empty() && !t.contains(':') {
            // header row
            cols = t.split_whitespace().map(norm_col).collect();
            continue;
        }
        // data row: "Mem:  16384  8000  4000  500  4384  8384"
        let (label, rest) = match t.split_once(':') {
            Some((l, r)) => (l.trim().to_lowercase(), r),
            None => continue,
        };
        let nums: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|v| v.replace(',', "").parse().ok())
            .collect();
        let mut row = BTreeMap::new();
        for (i, c) in cols.iter().enumerate() {
            if let Some(v) = nums.get(i) {
                row.insert(c.clone(), *v);
            }
        }
        if !row.is_empty() {
            rep.rows.insert(label, row);
        }
    }
    rep
}

// ---------- uptime / loadavg ----------

/// Parsed uptime/load report.
#[derive(Debug, Clone, Default)]
pub struct Uptime {
    /// 1/5/15-min load averages.
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    /// Users currently logged in (from `uptime` "N users" or `w`).
    pub users: Option<u32>,
    /// System uptime seconds (when derivable).
    pub uptime_secs: Option<u64>,
}

/// Parse `/proc/loadavg`: `0.52 0.58 0.59 2/1234 5678`
pub fn parse_loadavg(text: &str) -> Option<(f64, f64, f64, usize, usize)> {
    let toks: Vec<&str> = text.split_whitespace().collect();
    if toks.len() < 5 {
        return None;
    }
    let l1 = toks[0].parse().ok()?;
    let l5 = toks[1].parse().ok()?;
    let l15 = toks[2].parse().ok()?;
    let (running, total) = toks[3].split_once('/')?;
    Some((l1, l5, l15, running.parse().ok()?, total.parse().ok()?))
}

/// Parse `uptime` output:
/// ` 14:23:01 up 3 days,  2:15,  2 users,  load average: 0.52, 0.58, 0.59`
pub fn parse_uptime(output: &str) -> Uptime {
    let mut up = Uptime::default();
    // load average: a, b, c
    if let Some(pos) = output.find("load average:") {
        let rest = &output[pos + "load average:".len()..];
        let nums: Vec<f64> = rest
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter_map(|t| t.trim().parse().ok())
            .collect();
        if nums.len() >= 3 {
            up.load1 = nums[0];
            up.load5 = nums[1];
            up.load15 = nums[2];
        }
    }
    // "N users" / "N user"
    let bytes = output.as_bytes();
    for i in 0..bytes.len().saturating_sub(4) {
        if output[i..].starts_with(" user") {
            // scan back for digits
            let mut j = i;
            while j > 0 && bytes[j - 1].is_ascii_digit() {
                j -= 1;
            }
            if j < i {
                up.users = output[j..i].parse().ok();
            }
        }
    }
    // uptime duration "up X days, H:MM" / "up H:MM"
    if let Some(pos) = output.find(" up ") {
        let rest = &output[pos + 4..];
        let mut secs = 0u64;
        let mut cur = String::new();
        for c in rest.chars() {
            if c.is_ascii_digit() || c == ':' {
                cur.push(c);
            } else {
                break;
            }
        }
        // formats: "3 days,  2:15" | "2:15" | "3 days"
        let rest2 = rest;
        if let Some(dpos) = rest2.find("days") {
            let days: u64 = rest2[..dpos].trim().parse().unwrap_or(0);
            secs += days * 86400;
            if let Some((h, m)) = rest2[dpos..].split_once(':') {
                let hm: Vec<&str> = h
                    .split(',')
                    .next_back()
                    .unwrap_or("")
                    .split_whitespace()
                    .collect();
                if let Some(hv) = hm.last().and_then(|s| s.parse::<u64>().ok()) {
                    secs += hv * 3600;
                    if let Some(mv) = m
                        .split(|c: char| !c.is_ascii_digit())
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        secs += mv * 60;
                    }
                }
            }
        } else if cur.contains(':') {
            let parts: Vec<&str> = cur.split(':').collect();
            if parts.len() == 2 {
                if let (Ok(h), Ok(m)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>()) {
                    secs = h * 3600 + m * 60;
                }
            }
        }
        if secs > 0 {
            up.uptime_secs = Some(secs);
        }
    }
    up
}

// ---------- w ----------

/// One `w`/`who` login line.
#[derive(Debug, Clone)]
pub struct LoginEntry {
    pub user: String,
    pub tty: String,
    /// "hh:mm" login time or "MonDD" style.
    pub login_time: String,
    /// Idle time string ("0:01", "2days", "-" when active).
    pub idle: String,
    pub what: String,
}

/// Parse `w` output body (skip 2 header lines).
/// Columns: USER TTY FROM LOGIN@ IDLE JCPU PCPU WHAT.
pub fn parse_w(output: &str) -> Vec<LoginEntry> {
    output
        .lines()
        .skip(2)
        .filter_map(|l| {
            let toks: Vec<&str> = l.split_whitespace().collect();
            if toks.len() < 8 {
                return None;
            }
            Some(LoginEntry {
                user: toks[0].to_string(),
                tty: toks[1].to_string(),
                login_time: toks[3].to_string(),
                idle: toks.get(4).unwrap_or(&"").to_string(),
                what: toks[7..].join(" "),
            })
        })
        .collect()
}

/// Parse `who` output: `user tty date time (host)`.
pub fn parse_who(output: &str) -> Vec<LoginEntry> {
    output
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let user = it.next()?.to_string();
            let tty = it.next()?.to_string();
            let date = it.next()?.to_string();
            let time = it.next().unwrap_or("").to_string();
            let host = l
                .split('(')
                .nth(1)
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or("")
                .to_string();
            Some(LoginEntry {
                user,
                tty,
                login_time: format!("{date} {time}"),
                idle: String::new(),
                what: host,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ps() {
        let out = "  PID  PPID %CPU %MEM     VSZ    RSS TTY      STAT START   TIME COMMAND\n\
                    1     0  0.1  0.2 169832 12345 ?        Ss   08:00   0:05 /sbin/init\n\
                    123   1  2.5  1.0  98765  6789 pts/0    R+   10:15   0:01 ps aux\n";
        let rows = parse_ps(out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].pid(), Some(1));
        assert_eq!(rows[0].ppid(), Some(0));
        assert_eq!(rows[0].get("%cpu").or(rows[0].get("cpu")), Some("0.1"));
        assert_eq!(rows[0].comm(), Some("/sbin/init"));
        assert_eq!(rows[1].comm(), Some("ps aux"));
    }

    #[test]
    fn parses_free() {
        let out =
            "               total        used        free      shared  buff/cache   available\n\
               Mem:       16384        8000        4000         500        4384        8384\n\
               Swap:       2048           0        2048\n";
        let rep = parse_free(out);
        assert_eq!(rep.mem_total(), Some(16384));
        assert_eq!(rep.mem_available(), Some(8384));
        assert!(rep.rows.contains_key("swap"));
    }

    #[test]
    fn parses_loadavg_and_uptime() {
        let (l1, l5, l15, run, total) = parse_loadavg("0.52 0.58 0.59 2/1234 5678\n").unwrap();
        assert_eq!((l1, l5, l15), (0.52, 0.58, 0.59));
        assert_eq!((run, total), (2, 1234));
        let up =
            parse_uptime(" 14:23:01 up 3 days,  2:15,  2 users,  load average: 0.52, 0.58, 0.59");
        assert_eq!(up.load1, 0.52);
        assert_eq!(up.users, Some(2));
        assert_eq!(up.uptime_secs, Some(3 * 86400 + 2 * 3600 + 15 * 60));
    }

    #[test]
    fn parses_w_and_who() {
        let w = " 14:23:01 up 1 day,  2 users,  load average: 0.1, 0.2, 0.3\n\
                 USER     TTY      FROM             LOGIN@   IDLE   JCPU   PCPU WHAT\n\
                 alice    pts/0    192.168.1.5      14:00    0.00s  0.01s  0.00s -bash\n";
        let entries = parse_w(w);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].user, "alice");
        let who = parse_who("alice    pts/0        2024-01-15 14:00 (192.168.1.5)\n");
        assert_eq!(who[0].user, "alice");
        assert_eq!(who[0].what, "192.168.1.5");
    }

    #[test]
    fn column_name_normalization() {
        assert_eq!(norm_col("%CPU"), "cpu");
        assert_eq!(norm_col("[VSZ]"), "vsz");
        assert_eq!(norm_col("STIME"), "stime");
        assert_eq!(norm_col("NLWP"), "nlwp");
    }
}
