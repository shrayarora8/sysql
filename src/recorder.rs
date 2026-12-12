use crate::ast::*;
use crate::display::{self, clock, dim, green};
use crate::parser::parse;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOG_FILE: &str = "events.log";
pub const HISTORY_FILE: &str = "history.txt";
pub const COUNTS_FILE: &str = "counts.log";
pub const CONNECTIONS_FILE: &str = "connections.log";

pub fn log_file(table: &str) -> &'static str {
    if table == "connections" { CONNECTIONS_FILE } else { LOG_FILE }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn append_history(line: &str) {
    let mut history = OpenOptions::new()
        .create(true)
        .append(true)
        .open(HISTORY_FILE)
        .expect("could not open history.txt");
    writeln!(history, "{}", line).expect("could not write history.txt");
}

// Every row in events.log has to be explained by a line in history.txt, or the
// analyzer could skip a query that has answers. So before the first row of a
// recording is written, an unfinished line "start - text" goes in, and when
// bpftrace exits a finished line "start end text" follows. If sysql is killed
// in between, the unfinished line stays, and the analyzer treats that
// recording as running until now.
pub fn record(text: &str, script: &str, table: &str) {
    // one recording is one history line
    let text = text.replace(['\n', '\r'], " ");
    let text = text.as_str();
    let live = std::io::stderr().is_terminal();
    display::info(&format!("recording {}", text));
    let start = now();
    let mut child = Command::new("sudo")
        .arg("bpftrace")
        .arg("-e")
        .arg(script)
        .stdout(Stdio::piped())
        .spawn()
        .expect("could not start bpftrace");
    let stdout = child.stdout.take().unwrap();
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file(table))
        .expect("could not open the log file");
    let names = user_names();
    let mut count = 0;
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("could not read from bpftrace");
        if let Some(row) = parse_line(table, &line) {
            if count == 0 {
                append_history(&format!("{} - {}", start, text));
            }
            writeln!(log, "{}", line).expect("could not write the log file");
            count += 1;
            if live {
                let target = if table == "connections" {
                    format!("→ {}:{}", row.remote_ip, row.remote_port)
                } else {
                    format!("pid {:<8}", row.pid)
                };
                eprintln!(
                    "  {} {}  {:<16} {} {}",
                    green("+"),
                    dim(&clock(row.time)),
                    row.name,
                    target,
                    user_name(&names, &row.user)
                );
            }
        }
    }
    let status = child.wait().expect("bpftrace did not finish");
    let end = now();
    if !status.success() {
        if count == 0 {
            display::error("bpftrace failed, nothing was recorded");
        } else {
            // the rows already in events.log still need their history line
            append_history(&format!("{} {} {}", start, end, text));
            display::error(&format!("bpftrace failed after recording {} events", count));
        }
        return;
    }
    append_history(&format!("{} {} {}", start, end, text));
    display::ok(&format!(
        "recorded {} event{} in {}s",
        count,
        if count == 1 { "" } else { "s" },
        end - start
    ));
}

// RECORD COUNT(*): bpftrace keeps the tally in the kernel and prints it once, when it exits
pub fn count(text: &str, script: &str, rule: &Record) {
    let text = text.replace(['\n', '\r'], " ");
    let text = text.as_str();
    display::info(&format!("counting in the kernel: {}", text));
    let start = now();
    let output = Command::new("sudo")
        .arg("bpftrace")
        .arg("-e")
        .arg(script)
        .stderr(Stdio::inherit())
        .output()
        .expect("could not start bpftrace");
    let end = now();
    if !output.status.success() {
        display::error("bpftrace failed, nothing was counted");
        return;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let names = user_names();
    let mut lines = 0;
    let mut groups: Vec<(Vec<String>, u64)> = Vec::new();
    for line in stdout.lines() {
        if let Some((mut key, n)) = parse_count(line, &rule.group_by) {
            for (column, value) in rule.group_by.iter().zip(key.iter_mut()) {
                if column == "user" {
                    *value = user_name(&names, value);
                }
            }
            groups.push((key, n));
            lines += 1;
        }
    }
    // a total of nothing is never printed by bpftrace, but it is 0
    if rule.group_by.is_empty() && groups.is_empty() {
        groups.push((Vec::new(), 0));
    }
    groups.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let mut columns = rule.group_by.clone();
    columns.push("count".to_string());
    let mut rows = Vec::new();
    let mut saved = String::new();
    let mut total = 0;
    for (key, n) in &groups {
        let mut row = key.clone();
        row.push(n.to_string());
        rows.push(row);
        total += n;
        saved.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", start, end, text, group_text(&rule.group_by, key), n));
    }
    display::print_table(&Table { columns, rows });
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(COUNTS_FILE)
        .expect("could not open counts.log");
    file.write_all(saved.as_bytes()).expect("could not write counts.log");
    append_history(&format!("{} {} {}", start, end, text));
    display::ok(&format!(
        "counted {} event{} in {}s, {} line{} left the kernel",
        total,
        if total == 1 { "" } else { "s" },
        end - start,
        lines,
        if lines == 1 { "" } else { "s" }
    ));
}

fn group_text(group_by: &[String], key: &[String]) -> String {
    if group_by.is_empty() {
        return "all".to_string();
    }
    let mut parts = Vec::new();
    for (column, value) in group_by.iter().zip(key) {
        parts.push(format!("{} = {}", column, value));
    }
    parts.join(", ")
}

// "@counts[curl, 1000]: 7" -> (["curl", "1000"], 7), and "@count: 7" -> ([], 7)
fn parse_count(line: &str, group_by: &[String]) -> Option<(Vec<String>, u64)> {
    let (left, n) = line.rsplit_once(": ")?;
    let n = n.trim().parse().ok()?;
    if group_by.is_empty() {
        return if left == "@count" { Some((Vec::new(), n)) } else { None };
    }
    let mut rest = left.strip_prefix("@counts[")?.strip_suffix(']')?;
    // only a name can hold ", ", so take the numbers off both ends and the name is what is left
    let at = group_by.iter().position(|c| c == "name").unwrap_or(group_by.len() - 1);
    let mut front = Vec::new();
    for _ in 0..at {
        let (a, b) = rest.split_once(", ")?;
        front.push(a.to_string());
        rest = b;
    }
    let mut back = Vec::new();
    for _ in at + 1..group_by.len() {
        let (a, b) = rest.rsplit_once(", ")?;
        back.push(b.to_string());
        rest = a;
    }
    back.reverse();
    front.push(rest.to_string());
    front.extend(back);
    Some((front, n))
}

pub struct CountLine {
    pub start: u64,
    pub end: u64,
    pub rule: String,
    pub group: String,
    pub count: String,
}

pub fn read_counts() -> Vec<CountLine> {
    let text = std::fs::read_to_string(COUNTS_FILE).unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() == 5
            && let (Ok(start), Ok(end)) = (parts[0].parse(), parts[1].parse())
        {
            out.push(CountLine {
                start,
                end,
                rule: parts[2].to_string(),
                group: parts[3].to_string(),
                count: parts[4].to_string(),
            });
        }
    }
    out
}

fn parse_event(line: &str) -> Option<Row> {
    let parts: Vec<&str> = line.splitn(4, ' ').collect();
    if parts.len() != 4 {
        return None;
    }
    let time = parts[0].parse().ok()?;
    let pid: u32 = parts[1].parse().ok()?;
    let uid: u32 = parts[2].parse().ok()?;
    Some(Row {
        time,
        pid,
        name: parts[3].to_string(),
        user: uid.to_string(),
        ..Default::default()
    })
}

// uid -> name from /etc/passwd, read once; the first name for a uid wins
fn user_names() -> HashMap<String, String> {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let mut names = HashMap::new();
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() > 2 {
            names
                .entry(fields[2].to_string())
                .or_insert_with(|| fields[0].to_string());
        }
    }
    names
}

fn user_name(names: &HashMap<String, String>, uid: &str) -> String {
    names.get(uid).cloned().unwrap_or_else(|| uid.to_string())
}

fn parse_history_line(line: &str) -> Option<RecordRun> {
    let parts: Vec<&str> = line.splitn(3, ' ').collect();
    if parts.len() != 3 {
        return None;
    }
    let start = parts[0].parse().ok()?;
    let end = match parts[1] {
        "-" => None,
        end => Some(end.parse().ok()?),
    };
    match parse(parts[2])? {
        Stmt::Record(rule) => Some(RecordRun { rule, start, end }),
        _ => None,
    }
}

// "1797035152 3764728 501 5432 127.0.0.1 bash": time, pid, uid, port, address, name
fn parse_connection(line: &str) -> Option<Row> {
    let parts: Vec<&str> = line.splitn(6, ' ').collect();
    if parts.len() != 6 {
        return None;
    }
    let uid: u32 = parts[2].parse().ok()?;
    Some(Row {
        time: parts[0].parse().ok()?,
        pid: parts[1].parse().ok()?,
        user: uid.to_string(),
        remote_port: parts[3].parse().ok()?,
        remote_ip: parts[4].to_string(),
        name: parts[5].to_string(),
    })
}

fn parse_line(table: &str, line: &str) -> Option<Row> {
    if table == "connections" {
        parse_connection(line)
    } else {
        parse_event(line)
    }
}

pub fn read_log(table: &str) -> Vec<Row> {
    let text = std::fs::read_to_string(log_file(table)).unwrap_or_default();
    let names = user_names();
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(mut row) = parse_line(table, line) {
            row.user = user_name(&names, &row.user);
            rows.push(row);
        }
    }
    rows
}

pub struct History {
    pub runs: Vec<RecordRun>,
    // lines that could not be read back; the analyzer has to assume the worst about them
    pub unreadable: Vec<String>,
}

fn parse_history(text: &str) -> History {
    let mut runs: Vec<RecordRun> = Vec::new();
    let mut unreadable = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some(run) = parse_history_line(line) else {
            unreadable.push(line.to_string());
            continue;
        };
        // a finished line replaces the unfinished line written when it started
        if run.end.is_some()
            && let Some(i) = runs
                .iter()
                .rposition(|r| r.end.is_none() && r.start == run.start && r.rule == run.rule)
        {
            runs.remove(i);
        }
        runs.push(run);
    }
    History { runs, unreadable }
}

pub fn read_history_full() -> History {
    parse_history(&std::fs::read_to_string(HISTORY_FILE).unwrap_or_default())
}

pub fn read_history() -> Vec<RecordRun> {
    read_history_full().runs
}

// looks at the file size only, the rows are not read
pub fn log_has_rows() -> bool {
    std::fs::metadata(LOG_FILE).is_ok_and(|m| m.len() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_event() {
        assert_eq!(
            parse_event("1795390635 219653 501 curl"),
            Some(Row {
                time: 1795390635,
                pid: 219653,
                name: "curl".to_string(),
                user: "501".to_string(),
                ..Default::default()
            })
        );
        assert_eq!(parse_event("1795 219 501 my app").unwrap().name, "my app");
        assert_eq!(parse_event(""), None);
        assert_eq!(parse_event("Attached 2 probes"), None);
        assert_eq!(parse_event("a b c d"), None);
    }

    // uid 0 is always root, and an unknown uid stays a number
    #[test]
    fn test_user_name() {
        let names = user_names();
        assert_eq!(user_name(&names, "0"), "root");
        assert_eq!(user_name(&names, "4294967295"), "4294967295");
    }

    // a history line comes back as a Record through the parser
    #[test]
    fn test_parse_history_line() {
        let run =
            parse_history_line("100 130 RECORD processes WHERE name = 'curl' FOR 30").unwrap();
        assert_eq!(run.start, 100);
        assert_eq!(run.end, Some(130));
        assert_eq!(run.rule.seconds, 30);
        assert_eq!(run.rule.conds[0].value, "curl");
        assert_eq!(
            parse_history_line("100 130 SELECT pid FROM processes"),
            None
        );
        assert_eq!(parse_history_line("garbage"), None);
        let count = parse_history_line("100 115 RECORD COUNT(*) FROM processes GROUP BY name FOR 15").unwrap();
        assert!(count.rule.count);
        assert_eq!(count.rule.group_by, vec!["name"]);
        assert_eq!(
            parse_history_line("100 - RECORD processes FOR 30").unwrap().end,
            None
        );
    }

    // an unfinished line is dropped once its finished line follows, and kept if not
    #[test]
    fn test_parse_history() {
        let h = parse_history(
            "100 - RECORD processes WHERE name = 'curl' FOR 30\n\
             100 130 RECORD processes WHERE name = 'curl' FOR 30\n\
             200 - RECORD processes FOR 60\n\
             300 301 RECORD processes WHERE pid = 1 FOR 1\n\
             \n\
             not a history line\n",
        );
        let ends: Vec<(u64, Option<u64>)> = h.runs.iter().map(|r| (r.start, r.end)).collect();
        assert_eq!(ends, vec![(100, Some(130)), (200, None), (300, Some(301))]);
        assert_eq!(h.unreadable, vec!["not a history line".to_string()]);
    }

    fn by(columns: &[&str]) -> Vec<String> {
        columns.iter().map(|c| c.to_string()).collect()
    }

    // the lines bpftrace prints for each GROUP BY shape, including awkward names
    #[test]
    fn test_parse_count() {
        let key = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_count("@count: 22", &[]), Some((vec![], 22)));
        assert_eq!(parse_count("@counts[curl]: 7", &by(&["name"])), Some((key(&["curl"]), 7)));
        assert_eq!(parse_count("@counts[my app]: 1", &by(&["name"])), Some((key(&["my app"]), 1)));
        assert_eq!(parse_count("@counts[a: b]: 3", &by(&["name"])), Some((key(&["a: b"]), 3)));
        assert_eq!(parse_count("@counts[1000]: 4", &by(&["user"])), Some((key(&["1000"]), 4)));
        assert_eq!(
            parse_count("@counts[a, b, 1000]: 2", &by(&["name", "user"])),
            Some((key(&["a, b", "1000"]), 2))
        );
        assert_eq!(
            parse_count("@counts[0, a, b]: 2", &by(&["user", "name"])),
            Some((key(&["0", "a, b"]), 2))
        );
        assert_eq!(parse_count("Attached 2 probes", &by(&["name"])), None);
        assert_eq!(parse_count("", &[]), None);
        assert_eq!(parse_count("@counts[curl]: 7", &[]), None);
        assert_eq!(parse_count("@counts[curl]: x", &by(&["name"])), None);
    }

    #[test]
    fn test_group_text() {
        assert_eq!(group_text(&[], &[]), "all");
        assert_eq!(group_text(&by(&["name"]), &by(&["ls"])), "name = ls");
        assert_eq!(group_text(&by(&["name", "user"]), &by(&["ls", "root"])), "name = ls, user = root");
    }

    #[test]
    fn test_parse_connection() {
        assert_eq!(
            parse_connection("1797035152 3764728 501 5432 127.0.0.1 bash"),
            Some(Row {
                time: 1797035152,
                pid: 3764728,
                name: "bash".to_string(),
                user: "501".to_string(),
                remote_ip: "127.0.0.1".to_string(),
                remote_port: 5432,
            })
        );
        let v6 = parse_connection("1797035152 3764729 501 8080 ::1 my app").unwrap();
        assert_eq!((v6.remote_ip.as_str(), v6.name.as_str()), ("::1", "my app"));
        assert_eq!(parse_connection("1797035152 3764729 501 8080 ::1"), None);
        assert_eq!(parse_connection("1797035152 1 501 port ::1 curl"), None);
        // a process line is not a connection, and the other way round
        assert_eq!(parse_line("connections", "1795390635 219653 501 curl"), None);
        assert_eq!(parse_line("processes", "1797035152 1 501 5432 ::1 curl").unwrap().name, "5432 ::1 curl");
    }

    // counts with a port in the key, in any order next to a name
    #[test]
    fn test_parse_count_ports() {
        let key = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_count("@counts[5432]: 3", &by(&["remote_port"])), Some((key(&["5432"]), 3)));
        assert_eq!(
            parse_count("@counts[5432, a, b, 1000]: 2", &by(&["remote_port", "name", "user"])),
            Some((key(&["5432", "a, b", "1000"]), 2))
        );
        assert_eq!(
            parse_count("@counts[1000, 443]: 9", &by(&["user", "remote_port"])),
            Some((key(&["1000", "443"]), 9))
        );
    }
}
