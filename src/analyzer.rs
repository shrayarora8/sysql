//! Static analyzer for SELECT.
//!
//! Every row in events.log was written by some past RECORD, and a RECORD only
//! keeps the events its compiled bpftrace program lets through. So before the
//! interpreter reads the log, the analyzer reads those compiled programs and
//! asks one question: could any of them have written a row this SELECT returns?
//!
//! It over-approximates what each recording kept, which makes the answer
//! one-sided:
//!
//!   Skip  no recording could have kept a matching row, so the answer is
//!         provably empty and the interpreter is not run.
//!   Run   some recording might have kept a matching row. The interpreter runs;
//!         its answer may still be empty (that is the allowed imprecision).
//!
//! A Skip is never wrong. Anything the analyzer does not understand (a program
//! shape it does not recognise, a filter it cannot read, a history line it
//! cannot parse) makes it assume the recording kept everything, which only
//! ever turns a Skip into a Run.
//!
//! The model of one recording is a box: for each log column, either "any
//! value" or "exactly this value", plus the time window the recording ran in.
//! A SELECT is a conjunction of conditions. The analyzer reads `column = value`
//! on every column and `<`, `>`, `<=`, `>=` on time (which is what DURING turns
//! into), and ignores the rest (`!=`, and comparisons on pid). Ignoring a
//! condition only makes the query look easier to match, so it can only turn a
//! Skip into a Run, never the other way round.

use crate::ast::{Op, Select};
use crate::display::clock;

/// The probe the compiler attaches to for the `processes` table.
const PROBE: &str = "tracepoint:sched:sched_process_exec";

/// bpftrace's `comm` is a char[16], so a logged name is at most 15 bytes.
pub const NAME_MAX: usize = 15;

/// How far an event's printed time may sit outside the wall-clock window the
/// recorder measured (bpftrace converts boot time to wall time on its own, and
/// the clock can be stepped). Generous on purpose: a wider window is only less
/// precise, never wrong.
pub const CLOCK_SLACK: u64 = 300;

/// Log columns, in the order the recorder reads them (`recorder::parse_event`).
const TIME: usize = 0;
const PID: usize = 1;
const USER: usize = 2;
const NAME: usize = 3;
const LOG_COLUMNS: [&str; 4] = ["time", "pid", "user", "name"];

/// One past data collection, as the analyzer sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Collection {
    /// Shown in explanations, usually the RECORD text.
    pub label: String,
    /// The bpftrace program the compiler produced. `None` means unknown: the
    /// analyzer then assumes it kept every event at any time.
    pub script: Option<String>,
    pub start: u64,
    /// `None` when the recording never finished (interrupted, or still
    /// running in another shell), so its rows can be from any later time.
    pub end: Option<u64>,
}

impl Collection {
    pub fn unknown(label: &str) -> Collection {
        Collection {
            label: label.to_string(),
            script: None,
            start: 0,
            end: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Run the interpreter. `candidates` are the collections (by index) that
    /// might have kept a matching row.
    Run { candidates: Vec<usize> },
    /// Do not run it: the answer is empty. `reason` says why, in words.
    Skip { reason: String },
}

/// /etc/passwd as the interpreter uses it: a uid is shown as the name on the
/// first line with that uid, or as the number if there is none.
#[derive(Debug, Clone, Default)]
pub struct Users {
    entries: Vec<(String, String)>, // (name, uid field)
}

impl Users {
    pub fn load() -> Users {
        Users::from_passwd(&std::fs::read_to_string("/etc/passwd").unwrap_or_default())
    }

    pub fn from_passwd(text: &str) -> Users {
        let mut entries = Vec::new();
        for line in text.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() > 2 {
                entries.push((fields[0].to_string(), fields[2].to_string()));
            }
        }
        Users { entries }
    }

    /// Same rule as `recorder::user_name`.
    pub fn name_of(&self, uid: u32) -> String {
        let uid = uid.to_string();
        for (name, id) in &self.entries {
            if *id == uid {
                return name.clone();
            }
        }
        uid
    }

    /// Is there any uid the interpreter would show as `shown`?
    fn someone_shown_as(&self, shown: &str) -> bool {
        // a uid with no passwd line is shown as its number
        if let Some(n) = canonical_u32(shown)
            && self.name_of(n) == shown
        {
            return true;
        }
        // a passwd line named `shown`, if it is the first line for its uid
        for (name, id) in &self.entries {
            if name == shown
                && let Some(n) = canonical_u32(id)
                && self.name_of(n) == shown
            {
                return true;
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Reading a compiled program

#[derive(Debug, Clone, PartialEq)]
enum Lit {
    Int(u64),
    Str(String),
}

impl Lit {
    fn text(&self) -> String {
        match self {
            Lit::Int(n) => n.to_string(),
            Lit::Str(s) => format!("'{}'", s),
        }
    }
}

/// What one compiled program can have written to the log.
#[derive(Debug, Clone, PartialEq)]
struct Shape {
    /// Per log column: `None` is any value, `Some` is exactly that value.
    pins: [Option<Lit>; 4],
    /// The filter can never hold (or pins a value the log cannot hold), so
    /// the program wrote no rows at all.
    empty: bool,
}

impl Shape {
    fn anything() -> Shape {
        Shape {
            pins: [None, None, None, None],
            empty: false,
        }
    }
}

/// Over-approximates what `script` can write. Never fails: what it cannot
/// read it treats as "kept everything".
fn shape(script: &str) -> Shape {
    let Some(program) = read_program(script) else {
        return Shape::anything();
    };
    let mut shape = Shape::anything();
    for (var, lit) in program.filter {
        // a filter on a variable that is not printed as-is (like nsecs, which
        // is printed through strftime) says nothing exact about a column
        let Some(column) = program.printed.iter().position(|p| p.as_deref() == Some(&var)) else {
            continue;
        };
        let fits = match (column, &lit) {
            (NAME, Lit::Str(_)) | (TIME, Lit::Int(_)) => true,
            (PID | USER, Lit::Int(n)) => {
                // the recorder drops lines whose pid or uid is not a u32
                if *n > u32::MAX as u64 {
                    shape.empty = true;
                }
                true
            }
            _ => false, // a type bpftrace would not accept; ignore it
        };
        if !fits {
            continue;
        }
        let lit = match lit {
            // comm is at most 15 bytes, so that is all of the name that can be logged
            Lit::Str(s) => Lit::Str(truncate(&s, NAME_MAX).to_string()),
            other => other,
        };
        match &shape.pins[column] {
            Some(old) if *old != lit => shape.empty = true,
            _ => shape.pins[column] = Some(lit),
        }
    }
    shape
}

struct Program {
    /// For each log column, the variable printed there if it is printed bare.
    printed: [Option<String>; 4],
    /// The `var == literal` conjuncts of the filter that could be read.
    /// Dropping a conjunct only lets more through, so this is safe.
    filter: Vec<(String, Lit)>,
}

/// Reads the one shape the compiler produces:
/// `PROBE [/filter/] { printf("fmt", a, b, c, d); }` plus an exit timer.
fn read_program(script: &str) -> Option<Program> {
    let printing: Vec<&str> = script.lines().filter(|l| l.contains("printf")).collect();
    if printing.len() != 1 {
        return None;
    }
    let rest = printing[0].trim().strip_prefix(PROBE)?.trim_start();
    let (predicate, body) = match rest.strip_prefix('/') {
        Some(after) => {
            let close = find_outside(after, "/")?;
            (&after[..close], &after[close + 1..])
        }
        None => ("", rest),
    };
    let printed = read_printf(body)?;
    Some(Program {
        printed,
        filter: read_filter(predicate),
    })
}

fn read_printf(body: &str) -> Option<[Option<String>; 4]> {
    let open = find_outside(body, "printf(")? + "printf(".len();
    let inside = &body[open..];
    let close = matching_paren(inside)?;
    let args = split_args(&inside[..close]);
    if args.len() != 5 {
        return None;
    }
    // the format must print exactly four space-separated fields, one per column
    let format = args[0].trim().strip_prefix('"')?.strip_suffix('"')?;
    let fields: Vec<&str> = format.strip_suffix("\\n")?.split(' ').collect();
    if fields.len() != 4 || !fields.iter().all(|f| f.starts_with('%') && f.len() > 1) {
        return None;
    }
    let mut printed: [Option<String>; 4] = [None, None, None, None];
    for (column, arg) in args[1..].iter().enumerate() {
        let arg = arg.trim();
        if is_ident(arg) {
            printed[column] = Some(arg.to_string());
        }
    }
    Some(printed)
}

fn read_filter(predicate: &str) -> Vec<(String, Lit)> {
    // anything but a flat chain of && could change what a conjunct means
    for op in ["||", "!", "(", "<", ">", "?"] {
        if find_outside(predicate, op).is_some() {
            return Vec::new();
        }
    }
    let mut filter = Vec::new();
    for conjunct in split_outside(predicate, "&&") {
        let sides = split_outside(conjunct, "==");
        if sides.len() != 2 {
            continue;
        }
        let (var, lit) = (sides[0].trim(), sides[1].trim());
        if let (true, Some(lit)) = (is_ident(var), read_literal(lit)) {
            filter.push((var.to_string(), lit));
        }
    }
    filter
}

fn read_literal(text: &str) -> Option<Lit> {
    if let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        // escapes could make the bytes differ from the text, so leave them out
        if inner.contains('\\') || inner.contains('"') {
            return None;
        }
        return Some(Lit::Str(inner.to_string()));
    }
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().ok().map(Lit::Int);
    }
    None
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Byte offset of the first `pat` that is not inside a "string".
fn find_outside(text: &str, pat: &str) -> Option<usize> {
    let mut in_string = false;
    for (i, c) in text.char_indices() {
        if c == '"' {
            in_string = !in_string;
        } else if !in_string && text[i..].starts_with(pat) {
            return Some(i);
        }
    }
    None
}

fn split_outside<'a>(text: &'a str, sep: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(i) = find_outside(rest, sep) {
        parts.push(&rest[..i]);
        rest = &rest[i + sep.len()..];
    }
    parts.push(rest);
    parts
}

/// Splits call arguments at the commas that are not inside a string or a nested call.
fn split_args(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut in_string, mut from) = (0, false, 0);
    for (i, c) in text.char_indices() {
        match c {
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => depth -= 1,
            ',' if !in_string && depth == 0 => {
                parts.push(&text[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

/// Offset of the `)` closing an already-opened `(`.
fn matching_paren(text: &str) -> Option<usize> {
    let mut depth = 0;
    let mut in_string = false;
    for (i, c) in text.char_indices() {
        match c {
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// The first `max` bytes, as bpftrace would cut them (backed off to a char
/// boundary, since the query side is a Rust string).
fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn canonical_u32(text: &str) -> Option<u32> {
    text.parse::<u32>().ok().filter(|n| n.to_string() == text)
}

fn canonical_u64(text: &str) -> Option<u64> {
    text.parse::<u64>().ok().filter(|n| n.to_string() == text)
}

// ---------------------------------------------------------------------------
// The decision

/// The SELECT's conditions, one per column. `Err` explains why the SELECT can
/// never match any row, whatever was recorded.
/// Also returns the range of times the SELECT allows, `from..=to`.
fn query_conditions(query: &Select, users: &Users) -> Result<Wanted, String> {
    let mut wanted: [Option<String>; 4] = [None, None, None, None];
    let (mut from, mut to) = (0u64, u64::MAX);
    for c in &query.conds {
        let column = LOG_COLUMNS
            .iter()
            .position(|name| *name == c.column)
            .expect("parser only accepts known columns");
        if c.op != Op::Eq {
            if column != TIME || c.op == Op::Ne {
                continue;
            }
            // the parser made sure this is a number
            let v: u64 = c.value.parse().expect("parser checks the number");
            let never = format!("time {} {} never holds", crate::parser::op_text(c.op), v);
            match c.op {
                Op::Lt => to = to.min(v.checked_sub(1).ok_or(never)?),
                Op::Gt => from = from.max(v.checked_add(1).ok_or(never)?),
                Op::Le => to = to.min(v),
                _ => from = from.max(v),
            }
            continue;
        }
        match &wanted[column] {
            Some(old) if *old != c.value => {
                return Err(format!(
                    "{} = '{}' and {} = '{}' can never both hold",
                    c.column, old, c.column, c.value
                ));
            }
            _ => wanted[column] = Some(c.value.clone()),
        }
    }
    if let Some(t) = &wanted[TIME]
        && canonical_u64(t).is_none()
    {
        return Err(format!("time = '{}' is not a unix time, so no row has it", t));
    }
    if let Some(t) = &wanted[TIME] {
        let t: u64 = t.parse().unwrap();
        if t < from || t > to {
            return Err(format!("time = {} is outside the other time conditions", t));
        }
        (from, to) = (t, t);
    }
    if from > to {
        return Err("the time conditions can never all hold".to_string());
    }
    if let Some(p) = &wanted[PID]
        && canonical_u32(p).is_none()
    {
        return Err(format!("pid = '{}' is not a process id, so no row has it", p));
    }
    if let Some(n) = &wanted[NAME]
        && n.len() > NAME_MAX
    {
        return Err(format!(
            "name = '{}' is longer than {} bytes, and the kernel keeps only the first {}",
            n, NAME_MAX, NAME_MAX
        ));
    }
    if let Some(u) = &wanted[USER]
        && !users.someone_shown_as(u)
    {
        return Err(format!("no uid is shown as user '{}' on this machine", u));
    }
    Ok(Wanted { values: wanted, from, to })
}

/// What a SELECT asks for: an exact value per column (or any), and a time range.
struct Wanted {
    values: [Option<String>; 4],
    from: u64,
    to: u64,
}

fn range_text(from: u64, to: u64) -> String {
    if from == to {
        format!("at {}", clock(from))
    } else if to == u64::MAX {
        format!("from {} on", clock(from))
    } else if from == 0 {
        format!("up to {}", clock(to))
    } else {
        format!("between {} and {}", clock(from), clock(to))
    }
}

/// Why `collection` cannot have kept a row matching `wanted`, or `None` if it might have.
fn rules_out(collection: &Collection, query: &Wanted, users: &Users) -> Option<String> {
    let wanted = &query.values;
    let shape = collection
        .script
        .as_deref()
        .map(shape)
        .unwrap_or_else(Shape::anything);
    if shape.empty {
        return Some("its filter can never hold, so it kept nothing".to_string());
    }
    for column in [NAME, PID, USER, TIME] {
        let Some(want) = &wanted[column] else {
            continue;
        };
        if let Some(pin) = &shape.pins[column] {
            let logged = match (column, pin) {
                (USER, Lit::Int(uid)) => users.name_of(*uid as u32),
                (_, Lit::Str(s)) => s.clone(),
                (_, Lit::Int(n)) => n.to_string(),
            };
            if logged != *want {
                let kept = if column == USER {
                    format!("uid {} (shown as '{}')", pin.text(), logged)
                } else {
                    pin.text()
                };
                return Some(format!("kept only {} = {}", LOG_COLUMNS[column], kept));
            }
        }
    }
    let (from, to) = (query.from, query.to);
    if collection.script.is_some() && (from > 0 || to < u64::MAX) {
        let low = collection.start.saturating_sub(CLOCK_SLACK);
        let high = collection.end.map(|e| e.saturating_add(CLOCK_SLACK));
        if to < low || high.is_some_and(|h| from > h) {
            let until = collection.end.map(clock).unwrap_or_else(|| "now".to_string());
            return Some(format!(
                "ran {} to {}, but the query only wants times {}",
                clock(collection.start),
                until,
                range_text(from, to)
            ));
        }
    }
    None
}

/// Decides whether the interpreter needs to run `query` at all.
pub fn analyze(collections: &[Collection], query: &Select, users: &Users) -> Verdict {
    let wanted = match query_conditions(query, users) {
        Ok(wanted) => wanted,
        Err(why) => return Verdict::Skip { reason: why },
    };
    if collections.is_empty() {
        return Verdict::Skip {
            reason: "nothing has been recorded yet".to_string(),
        };
    }
    let mut candidates = Vec::new();
    let mut reasons = Vec::new();
    for (i, collection) in collections.iter().enumerate() {
        match rules_out(collection, &wanted, users) {
            None => candidates.push(i),
            Some(why) => reasons.push(format!("  #{} {}: {}", i + 1, collection.label, why)),
        }
    }
    if candidates.is_empty() {
        Verdict::Skip {
            reason: format!(
                "no recording could have kept a matching row:\n{}",
                reasons.join("\n")
            ),
        }
    } else {
        Verdict::Run { candidates }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;
    use crate::compiler::compile;
    use crate::interpreter;
    use crate::parser::parse;

    fn users() -> Users {
        Users::from_passwd(
            "root:x:0:0:root:/root:/bin/bash\n\
             alice:x:1000:1000::/home/alice:/bin/sh\n\
             bob:x:1001:1001::/home/bob:/bin/sh\n\
             shadow:x:1000:1000::/:/bin/false\n",
        )
    }

    fn record(text: &str) -> Record {
        match parse(text) {
            Some(Stmt::Record(r)) => r,
            _ => panic!("not a RECORD: {}", text),
        }
    }

    fn select(text: &str) -> Select {
        match parse(text) {
            Some(Stmt::Select(s)) => s,
            _ => panic!("not a SELECT: {}", text),
        }
    }

    // a finished recording of `text` from time 1000 to 1030
    fn run(text: &str) -> Collection {
        Collection {
            label: text.to_string(),
            script: Some(compile(&record(text))),
            start: 1000,
            end: Some(1030),
        }
    }

    fn verdict(runs: &[Collection], query: &str) -> Verdict {
        analyze(runs, &select(query), &users())
    }

    fn skips(runs: &[Collection], query: &str) -> bool {
        matches!(verdict(runs, query), Verdict::Skip { .. })
    }

    // -- reading what the compiler produced

    #[test]
    fn test_reads_compiled_program() {
        let s = shape(&compile(&record(
            "RECORD processes WHERE name = 'curl' AND pid = 42 AND user = '1000' FOR 30",
        )));
        assert!(!s.empty);
        assert_eq!(s.pins[NAME], Some(Lit::Str("curl".to_string())));
        assert_eq!(s.pins[PID], Some(Lit::Int(42)));
        assert_eq!(s.pins[USER], Some(Lit::Int(1000)));
        assert_eq!(s.pins[TIME], None);
    }

    #[test]
    fn test_no_filter_keeps_everything() {
        assert_eq!(shape(&compile(&record("RECORD processes FOR 5"))), Shape::anything());
    }

    // the compiler used to turn time = X into nsecs == X, but the logged time is
    // strftime(nsecs), so that filter says nothing exact about the time column
    #[test]
    fn test_nsecs_filter_is_not_the_time_column() {
        // the parser now rejects this, but old history lines may still hold it
        let rule = Record {
            table: "processes".to_string(),
            conds: vec![Cond {
                column: "time".to_string(),
                op: Op::Eq,
                value: "5".to_string(),
            }],
            seconds: 5,
            count: false,
            group_by: vec![],
        };
        assert_eq!(shape(&compile(&rule)), Shape::anything());
    }

    #[test]
    fn test_contradictory_filter_is_empty() {
        let s = shape(&compile(&record(
            "RECORD processes WHERE name = 'a' AND name = 'b' FOR 5",
        )));
        assert!(s.empty);
        let s = shape(&compile(&record("RECORD processes WHERE pid = 99999999999 FOR 5")));
        assert!(s.empty);
    }

    // the kernel keeps 15 bytes of a name, so that is what could be logged
    #[test]
    fn test_long_name_is_truncated() {
        let s = shape(&compile(&record(
            "RECORD processes WHERE name = 'abcdefghijklmnopqrst' FOR 5",
        )));
        assert_eq!(s.pins[NAME], Some(Lit::Str("abcdefghijklmno".to_string())));
    }

    // anything unfamiliar means "kept everything", never "kept nothing"
    #[test]
    fn test_unfamiliar_programs_keep_everything() {
        let p = r#"{ printf("%s %d %d %s\n", strftime("%s", nsecs), pid, uid, comm); }"#;
        let odd = [
            String::new(),
            "garbage".to_string(),
            format!("kprobe:do_exit /pid == 1/ {}", p),
            format!("tracepoint:sched:sched_process_exec /pid == 1 || pid == 2/ {}", p),
            format!("tracepoint:sched:sched_process_exec /!(pid == 1)/ {}", p),
            format!("tracepoint:sched:sched_process_exec /pid != 1/ {}", p),
            format!("tracepoint:sched:sched_process_exec /pid > 1/ {}", p),
            r#"tracepoint:sched:sched_process_exec /pid == 1/ { printf("%d\n", pid); }"#.to_string(),
            format!("{}\n{}", p, p),
        ];
        for script in odd {
            assert!(!shape(&script).empty, "{}", script);
            assert_eq!(shape(&script).pins, [None, None, None, None], "{}", script);
        }
    }

    // a filter on a column printed in a different position follows the printf
    #[test]
    fn test_columns_follow_printf() {
        let script = r#"tracepoint:sched:sched_process_exec /pid == 7/ { printf("%s %d %d %s\n", strftime("%s", nsecs), uid, pid, comm); }"#;
        assert_eq!(shape(script).pins[USER], Some(Lit::Int(7)));
        assert_eq!(shape(script).pins[PID], None);
    }

    #[test]
    fn test_slash_inside_string() {
        let script = r#"tracepoint:sched:sched_process_exec /comm == "a/b"/ { printf("%s %d %d %s\n", strftime("%s", nsecs), pid, uid, comm); }"#;
        assert_eq!(shape(script).pins[NAME], Some(Lit::Str("a/b".to_string())));
    }

    // -- the decision

    #[test]
    fn test_nothing_recorded() {
        assert!(skips(&[], "SELECT * FROM processes"));
    }

    #[test]
    fn test_name_mismatch_skips() {
        let runs = [run("RECORD processes WHERE name = 'curl' FOR 30")];
        assert!(skips(&runs, "SELECT pid FROM processes WHERE name = 'ls'"));
        assert!(!skips(&runs, "SELECT pid FROM processes WHERE name = 'curl'"));
        assert!(!skips(&runs, "SELECT pid FROM processes"));
        assert!(!skips(&runs, "SELECT pid FROM processes WHERE pid = 5"));
    }

    #[test]
    fn test_one_matching_recording_is_enough() {
        let runs = [
            run("RECORD processes WHERE name = 'curl' FOR 30"),
            run("RECORD processes WHERE name = 'ls' FOR 30"),
        ];
        assert_eq!(
            verdict(&runs, "SELECT pid FROM processes WHERE name = 'ls'"),
            Verdict::Run { candidates: vec![1] }
        );
        assert!(skips(&runs, "SELECT pid FROM processes WHERE name = 'ssh'"));
    }

    #[test]
    fn test_pid() {
        let runs = [run("RECORD processes WHERE pid = 42 FOR 30")];
        assert!(skips(&runs, "SELECT * FROM processes WHERE pid = 43"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE pid = 42"));
        // the interpreter compares text, so '042' never equals 42
        assert!(skips(&runs, "SELECT * FROM processes WHERE pid = '042'"));
        assert!(skips(&[run("RECORD processes FOR 5")], "SELECT * FROM processes WHERE pid = 'x'"));
    }

    // the interpreter shows uids as names, so the analyzer compares names too
    #[test]
    fn test_user_names() {
        let runs = [run("RECORD processes WHERE user = '1000' FOR 30")];
        assert!(!skips(&runs, "SELECT * FROM processes WHERE user = 'alice'"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE user = 'bob'"));
        // uid 1000 is shown as alice, never as the number
        assert!(skips(&runs, "SELECT * FROM processes WHERE user = '1000'"));
        // 'shadow' is uid 1000 too, but alice comes first, so it is never shown
        assert!(skips(&runs, "SELECT * FROM processes WHERE user = 'shadow'"));

        let all = [run("RECORD processes FOR 30")];
        assert!(!skips(&all, "SELECT * FROM processes WHERE user = 'bob'"));
        assert!(!skips(&all, "SELECT * FROM processes WHERE user = '4242'"));
        assert!(skips(&all, "SELECT * FROM processes WHERE user = 'nobody_here'"));
        assert!(skips(&all, "SELECT * FROM processes WHERE user = 'shadow'"));
    }

    #[test]
    fn test_query_contradicts_itself() {
        let all = [run("RECORD processes FOR 30")];
        assert!(skips(&all, "SELECT * FROM processes WHERE name = 'a' AND name = 'b'"));
        assert!(!skips(&all, "SELECT * FROM processes WHERE name = 'a' AND name = 'a'"));
        assert!(skips(&all, "SELECT * FROM processes WHERE name = 'abcdefghijklmnop'"));
        assert!(!skips(&all, "SELECT * FROM processes WHERE name = 'abcdefghijklmno'"));
        assert!(skips(&all, "SELECT * FROM processes WHERE time = 'noon'"));
    }

    #[test]
    fn test_long_record_name_matches_truncated_query() {
        let runs = [run("RECORD processes WHERE name = 'abcdefghijklmnopqrst' FOR 5")];
        assert!(!skips(&runs, "SELECT * FROM processes WHERE name = 'abcdefghijklmno'"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE name = 'abc'"));
    }

    #[test]
    fn test_time_window() {
        let runs = [run("RECORD processes FOR 30")]; // ran 1000..1030
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time = 1015"));
        assert!(!skips(&runs, &format!("SELECT * FROM processes WHERE time = {}", 1030 + CLOCK_SLACK)));
        assert!(skips(&runs, &format!("SELECT * FROM processes WHERE time = {}", 1031 + CLOCK_SLACK)));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time = 1"));

        // an unfinished recording may have rows from any later time
        let mut open = run("RECORD processes FOR 30");
        open.end = None;
        assert!(!skips(&[open], "SELECT * FROM processes WHERE time = 99999999"));
    }

    #[test]
    fn test_unknown_collection_never_skips() {
        let runs = [
            run("RECORD processes WHERE name = 'curl' FOR 30"),
            Collection::unknown("unreadable history line"),
        ];
        assert!(!skips(&runs, "SELECT * FROM processes WHERE name = 'ls'"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time = 5"));
    }

    #[test]
    fn test_reason_names_each_recording() {
        let runs = [
            run("RECORD processes WHERE name = 'curl' FOR 30"),
            run("RECORD processes WHERE user = 'root' FOR 30"),
        ];
        let Verdict::Skip { reason } =
            verdict(&runs, "SELECT * FROM processes WHERE name = 'ls' AND user = 'alice'")
        else {
            panic!("expected a skip");
        };
        assert!(reason.contains("#1 RECORD processes WHERE name = 'curl' FOR 30: kept only name = 'curl'"));
        assert!(reason.contains("#2 RECORD processes WHERE user = 'root' FOR 30: kept only user = uid 0 (shown as 'root')"));
    }

    // -- the new SELECT clauses

    // != and comparisons on pid are ignored, which only ever means Run
    #[test]
    fn test_other_operators_are_ignored() {
        let runs = [run("RECORD processes WHERE name = 'curl' FOR 30")];
        assert!(!skips(&runs, "SELECT * FROM processes WHERE name != 'curl'"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE pid > 5 AND pid < 3"));
        // the = conditions still count
        assert!(skips(&runs, "SELECT * FROM processes WHERE name = 'ls' AND pid > 5"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE name = 'ls' AND name != 'x'"));
    }

    #[test]
    fn test_time_ranges() {
        let runs = [run("RECORD processes FOR 30")]; // ran 1000..1030, padded by CLOCK_SLACK
        let after = 1030 + CLOCK_SLACK;
        let before = 1000 - CLOCK_SLACK;
        assert!(!skips(&runs, &format!("SELECT * FROM processes WHERE time >= {}", after)));
        assert!(skips(&runs, &format!("SELECT * FROM processes WHERE time > {}", after)));
        assert!(skips(&runs, &format!("SELECT * FROM processes WHERE time >= {}", after + 1)));
        assert!(!skips(&runs, &format!("SELECT * FROM processes WHERE time <= {}", before)));
        assert!(skips(&runs, &format!("SELECT * FROM processes WHERE time < {}", before)));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time > 1 AND time < 99999"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time > 5000 AND time < 9000"));
        // the range can never hold, whatever was recorded
        assert!(skips(&runs, "SELECT * FROM processes WHERE time > 1020 AND time < 1010"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time > 1020 AND time < 1021"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time > 1020 AND time < 1022"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time < 0"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time > 18446744073709551615"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time <= 18446744073709551615"));
        // = and a range together
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time = 1015 AND time > 1010"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time = 1015 AND time > 1015"));
        // the edges themselves are allowed
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time = 1015 AND time >= 1015"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time = 1015 AND time <= 1015"));
        assert!(!skips(&runs, "SELECT * FROM processes WHERE time >= 1015 AND time <= 1015"));
        assert!(skips(&runs, "SELECT * FROM processes WHERE time = 1015 AND time < 1015"));

        // an unfinished recording may have rows from any later time
        let mut open = run("RECORD processes FOR 30");
        open.end = None;
        assert!(!skips(&[open.clone()], "SELECT * FROM processes WHERE time > 99999999"));
        assert!(skips(&[open], &format!("SELECT * FROM processes WHERE time < {}", before)));
        // and an unknown one at any time at all
        assert!(!skips(&[Collection::unknown("?")], "SELECT * FROM processes WHERE time > 99999999"));
    }

    // DURING turns into time >= now - n, so an old recording is ruled out
    #[test]
    fn test_during_skips_old_recordings() {
        let runs = [run("RECORD processes FOR 30")]; // ran 1000..1030
        let ask = |text: &str, now: u64| {
            let q = interpreter::resolve_during(&select(text), now);
            matches!(analyze(&runs, &q, &users()), Verdict::Skip { .. })
        };
        let hour_later = 1030 + 3600;
        assert!(ask("SELECT * FROM processes DURING LAST 10 MINUTES", hour_later));
        assert!(!ask("SELECT * FROM processes DURING LAST 2 HOURS", hour_later));
        // within the clock slack, it has to run
        assert!(!ask("SELECT * FROM processes DURING LAST 1 MINUTE", 1030 + 60));
        let Verdict::Skip { reason } = analyze(
            &runs,
            &interpreter::resolve_during(&select("SELECT * FROM processes DURING LAST 10 MINUTES"), hour_later),
            &users(),
        ) else {
            panic!("expected a skip");
        };
        assert!(reason.contains("ran 1970-01-01 00:16:40 to 1970-01-01 00:17:10, but the query only wants times from"), "{}", reason);
    }

    // a skipped COUNT still answers 0, and GROUP BY etc. don't change the verdict
    #[test]
    fn test_skip_with_count() {
        let runs = [run("RECORD processes WHERE name = 'curl' FOR 30")];
        let q = select("SELECT COUNT(*) FROM processes WHERE name = 'ls'");
        assert!(matches!(analyze(&runs, &q, &users()), Verdict::Skip { .. }));
        assert_eq!(interpreter::run(&q, &[]).rows, vec![vec!["0"]]);
        assert!(skips(&runs, "SELECT name, COUNT(*) FROM processes WHERE name = 'ls' GROUP BY name ORDER BY count DESC LIMIT 3"));
        assert!(!skips(&runs, "SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC LIMIT 3"));
    }

    // -- soundness: a Skip must never hide a row the interpreter would return

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545F4914F6CDD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }
    }

    const NAMES: [&str; 6] = ["curl", "ls", "cc1", "my app", "abcdefghijklmno", "abcdefghijklmnopqrst"];
    const PIDS: [&str; 4] = ["1", "2", "42", "4294967295"];
    const UIDS: [&str; 4] = ["0", "1000", "1001", "4242"];

    fn random_cond(rng: &mut Rng, for_query: bool) -> String {
        match rng.below(4) {
            0 => format!("name = '{}'", rng.pick(&NAMES)),
            1 => {
                let extra: &[&str] = if for_query { &["042", "x"] } else { &[] };
                let pool: Vec<&str> = PIDS.iter().chain(extra).copied().collect();
                format!("pid = '{}'", rng.pick(&pool))
            }
            2 if for_query => format!(
                "user = '{}'",
                rng.pick(&["root", "alice", "bob", "shadow", "4242", "1000", "nobody"])
            ),
            2 => format!("user = '{}'", rng.pick(&UIDS)),
            _ if !for_query => format!("name = '{}'", rng.pick(&NAMES)),
            _ => {
                // every operator, on every column it is allowed on
                let ops = ["=", "!=", "<", ">", "<=", ">="];
                match rng.below(4) {
                    0 => format!("time {} {}", rng.pick(&ops), 990 + rng.below(80)),
                    1 => format!("pid {} {}", rng.pick(&ops), rng.pick(&PIDS)),
                    2 => format!("name != '{}'", rng.pick(&NAMES)),
                    // near the edges of the padded windows, and the extremes
                    _ => format!(
                        "time {} {}",
                        rng.pick(&ops[2..]),
                        rng.pick(&["0", "650", "700", "720", "1340", "1370", "1400", "18446744073709551615"])
                    ),
                }
            }
        }
    }

    fn random_where(rng: &mut Rng, for_query: bool) -> String {
        let n = rng.below(4);
        let conds: Vec<String> = (0..n).map(|_| random_cond(rng, for_query)).collect();
        if conds.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conds.join(" AND "))
        }
    }

    /// What the kernel filter would let through, simulated from the RECORD:
    /// comm is cut to 15 bytes, and nsecs is unrelated to the logged time.
    fn kernel_keeps(rule: &Record, comm: &str, pid: &str, uid: &str, rng: &mut Rng) -> bool {
        rule.conds.iter().all(|c| match c.column.as_str() {
            "name" => c.value == comm,
            "pid" => c.value == pid,
            "user" => c.value == uid,
            _ => rng.below(2) == 0,
        })
    }

    #[test]
    fn test_skip_is_sound() {
        let users = users();
        let mut rng = Rng(0x5eed_1234_abcd_0001);
        let (mut skipped, mut empty_runs, mut trials) = (0, 0, 0);
        for _ in 0..400 {
            // some recordings, and the rows they could have logged
            let mut collections = Vec::new();
            let mut rows = Vec::new();
            for _ in 0..rng.below(4) {
                let text = format!("RECORD processes{} FOR 30", random_where(&mut rng, false));
                let rule = record(&text);
                let start = 1000 + rng.below(40) as u64;
                let end = if rng.below(5) == 0 { None } else { Some(start + rng.below(30) as u64) };
                for _ in 0..60 {
                    let comm = truncate(rng.pick(&NAMES), NAME_MAX).to_string();
                    let pid = rng.pick(&PIDS[..3]); // a real pid fits in pid_max
                    let uid = rng.pick(&UIDS);
                    let span = end.unwrap_or(start + 60) - start + 1;
                    let time = start + rng.next() % span;
                    if kernel_keeps(&rule, &comm, pid, uid, &mut rng) {
                        rows.push(Row {
                            time,
                            pid: pid.parse().unwrap(),
                            name: comm,
                            user: users.name_of(uid.parse().unwrap()),
                            ..Default::default()
                        });
                    }
                }
                collections.push(Collection {
                    label: text,
                    script: Some(compile(&rule)),
                    start,
                    end,
                });
            }
            for _ in 0..25 {
                let query = select(&format!("SELECT * FROM processes{}", random_where(&mut rng, true)));
                let answer = interpreter::run(&query, &rows);
                trials += 1;
                match analyze(&collections, &query, &users) {
                    Verdict::Skip { reason } => {
                        skipped += 1;
                        assert!(
                            answer.rows.is_empty(),
                            "unsound skip\nquery: {:?}\nreason: {}\nrows: {:?}",
                            query, reason, answer.rows
                        );
                    }
                    Verdict::Run { .. } => {
                        if answer.rows.is_empty() {
                            empty_runs += 1;
                        }
                    }
                }
            }
        }
        // the analyzer has to actually skip things, or it is no use
        assert!(skipped > trials / 5, "only {} of {} skipped", skipped, trials);
        eprintln!(
            "{} queries: {} skipped (all sound), {} run that came back empty",
            trials, skipped, empty_runs
        );
    }

    // the same check with every SELECT clause: a skipped query must give
    // exactly what it would give on an empty log
    #[test]
    fn test_skip_is_sound_with_every_clause() {
        let users = users();
        let mut rng = Rng(0x5eed_1234_abcd_0002);
        let shapes = [
            "SELECT * FROM processes",
            "SELECT COUNT(*) FROM processes",
            "SELECT name, COUNT(*) FROM processes",
            "SELECT user, name FROM processes",
        ];
        let tails = [
            "",
            " GROUP BY name",
            " GROUP BY name, user",
            " ORDER BY time DESC LIMIT 3",
            " GROUP BY name ORDER BY count DESC LIMIT 2",
            " GROUP BY user, name ORDER BY name",
            " LIMIT 1",
        ];
        let (mut skipped, mut trials) = (0, 0);
        for _ in 0..300 {
            let mut collections = Vec::new();
            let mut rows = Vec::new();
            for _ in 0..rng.below(4) {
                let text = format!("RECORD processes{} FOR 30", random_where(&mut rng, false));
                let rule = record(&text);
                let start = 1000 + rng.below(40) as u64;
                let end = if rng.below(5) == 0 { None } else { Some(start + rng.below(30) as u64) };
                for _ in 0..40 {
                    let comm = truncate(rng.pick(&NAMES), NAME_MAX).to_string();
                    let pid = rng.pick(&PIDS[..3]);
                    let uid = rng.pick(&UIDS);
                    let span = end.unwrap_or(start + 60) - start + 1;
                    let time = start + rng.next() % span;
                    if kernel_keeps(&rule, &comm, pid, uid, &mut rng) {
                        rows.push(Row {
                            time,
                            pid: pid.parse().unwrap(),
                            name: comm,
                            user: users.name_of(uid.parse().unwrap()),
                            ..Default::default()
                        });
                    }
                }
                collections.push(Collection { label: text, script: Some(compile(&rule)), start, end });
            }
            for _ in 0..25 {
                let text = format!(
                    "{}{}{}",
                    rng.pick(&shapes),
                    random_where(&mut rng, true),
                    rng.pick(&tails)
                );
                let Some(Stmt::Select(query)) = parse(&text) else {
                    continue; // e.g. a GROUP BY that doesn't fit the columns
                };
                trials += 1;
                if let Verdict::Skip { reason } = analyze(&collections, &query, &users) {
                    skipped += 1;
                    assert_eq!(
                        interpreter::run(&query, &rows),
                        interpreter::run(&query, &[]),
                        "unsound skip\nquery: {}\nreason: {}",
                        text,
                        reason
                    );
                }
            }
        }
        assert!(trials > 2000, "only {} queries parsed", trials);
        assert!(skipped > trials / 5, "only {} of {} skipped", skipped, trials);
        eprintln!("{} queries with every clause: {} skipped (all sound)", trials, skipped);
    }
}
