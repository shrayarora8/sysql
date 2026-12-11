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
pub fn record(text: &str, script: &str) {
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
        .open(LOG_FILE)
        .expect("could not open events.log");
    let names = user_names();
    let mut count = 0;
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("could not read from bpftrace");
        if let Some(row) = parse_event(&line) {
            if count == 0 {
                append_history(&format!("{} - {}", start, text));
            }
            writeln!(log, "{}", line).expect("could not write events.log");
            count += 1;
            if live {
                eprintln!(
                    "  {} {}  {:<16} pid {:<8} {}",
                    green("+"),
                    dim(&clock(row.time)),
                    row.name,
                    row.pid,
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

pub fn read_log() -> Vec<Row> {
    let text = std::fs::read_to_string(LOG_FILE).unwrap_or_default();
    let names = user_names();
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(mut row) = parse_event(line) {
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
}
