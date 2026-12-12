mod analyzer;
mod ast;
mod compiler;
mod display;
mod interpreter;
mod parser;
mod recorder;
mod repl;

use ast::*;

// runs one statement, from the shell or from the command line
pub fn execute(text: &str) {
    let text = text.trim().trim_end_matches(';').trim();
    match parser::parse(text) {
        None => display::error(&parser::diagnose(text)),
        Some(Stmt::Record(rule)) => {
            if !cfg!(target_os = "linux") {
                display::error("RECORD needs Linux with bpftrace, run it inside the VM");
                return;
            }
            let script = compiler::compile(&rule);
            if rule.count {
                recorder::count(text, &script, &rule);
            } else {
                recorder::record(text, &script, &rule.table);
            }
        }
        Some(Stmt::Select(query)) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let query = interpreter::resolve_during(&query, now);
            if query.table == "connections" {
                // the analyzer only knows processes, so it can only say "nothing recorded"
                let history = recorder::read_history_full();
                let recorded = !history.unreadable.is_empty()
                    || history.runs.iter().any(|r| r.rule.table == "connections" && !r.rule.count)
                    || std::fs::metadata(recorder::CONNECTIONS_FILE).is_ok_and(|m| m.len() > 0);
                if recorded {
                    let rows = recorder::read_log("connections");
                    display::print_table(&interpreter::run(&query, &rows));
                } else {
                    display::info("answered without reading connections.log, nothing has been recorded for connections");
                    display::print_table(&interpreter::run(&query, &[]));
                }
                return;
            }
            let users = analyzer::Users::load();
            match analyzer::analyze(&collections(), &query, &users) {
                analyzer::Verdict::Skip { reason } => {
                    // provably empty: answer without reading events.log
                    display::info(&format!("answered without reading events.log, {}", reason));
                    if recorder::read_history().iter().any(|r| r.rule.count) {
                        display::info("RECORD COUNT(*) keeps only counts, see them with \\counts");
                    }
                    display::print_table(&interpreter::run(&query, &[]));
                }
                analyzer::Verdict::Run { .. } => {
                    let rows = recorder::read_log("processes");
                    display::print_table(&interpreter::run(&query, &rows));
                }
            }
        }
    }
}

// what the analyzer gets: each past RECORD, recompiled to the bpftrace program
// that collected its rows, plus anything in history.txt it cannot vouch for
fn collections() -> Vec<analyzer::Collection> {
    let history = recorder::read_history_full();
    let mut out = Vec::new();
    for run in &history.runs {
        // only these write to events.log
        if run.rule.count || run.rule.table != "processes" {
            continue;
        }
        out.push(analyzer::Collection {
            label: display::rule_text(&run.rule),
            script: Some(compiler::compile(&run.rule)),
            start: run.start,
            end: run.end,
        });
    }
    for line in &history.unreadable {
        out.push(analyzer::Collection::unknown(line));
    }
    // rows with no recording to explain them (history.txt deleted, or written
    // by an older sysql): the analyzer must not rule them out
    if out.is_empty() && recorder::log_has_rows() {
        out.push(analyzer::Collection::unknown("events.log without history.txt"));
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.len() {
        1 => repl::start(),
        2 => execute(&args[1]),
        _ => eprintln!("usage: sysql            (interactive shell)\n       sysql \"<statement>\""),
    }
}
