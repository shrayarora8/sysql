use crate::ast::*;
use crate::display::*;
use crate::recorder;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

const HELP: &str = "\
Statements
  RECORD table [WHERE column = value [AND ...]] FOR seconds
  RECORD COUNT(*) FROM table [WHERE ...] [GROUP BY name, user, remote_port] FOR seconds
  SELECT columns FROM table
      [DURING LAST n SECONDS|MINUTES|HOURS|DAYS]
      [WHERE column op value [AND ...]]
      [GROUP BY column, ...]
      [ORDER BY column [ASC|DESC]]
      [LIMIT n]

  columns is *, or a list that may include COUNT(*)
  table is processes (programs starting) or connections (outgoing TCP)
  op is = or !=, and also < > <= >= for time, pid and remote_port

Commands
  \\d          show the tables and columns you can use
  \\history    show past recordings
  \\counts     show past RECORD COUNT(*) results
  \\help       show this help
  \\q          quit

Examples
  RECORD processes WHERE name = 'curl' FOR 30
  SELECT time, pid, user FROM processes WHERE name = 'curl'
  SELECT * FROM processes DURING LAST 10 MINUTES WHERE pid > 1000
  SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC LIMIT 5
  RECORD COUNT(*) FROM processes GROUP BY name FOR 60
  RECORD connections WHERE remote_port = 5432 FOR 60";

fn show_columns() {
    let columns = [
        ("both", "time", "when it happened (UTC)"),
        ("both", "pid", "process id"),
        ("both", "name", "program name, first 15 characters"),
        ("both", "user", "who ran it"),
        ("connections", "remote_ip", "the address it connected to"),
        ("connections", "remote_port", "the port it connected to"),
    ];
    let mut rows = Vec::new();
    for (table, column, meaning) in columns {
        rows.push(vec![table.to_string(), column.to_string(), meaning.to_string()]);
    }
    print_table(&Table {
        columns: vec!["table".to_string(), "column".to_string(), "meaning".to_string()],
        rows,
    });
}

fn show_history() {
    let runs = recorder::read_history();
    if runs.is_empty() {
        info("no recordings yet, try: RECORD processes WHERE name = 'curl' FOR 30");
        return;
    }
    let mut rows = Vec::new();
    for (i, run) in runs.iter().enumerate() {
        rows.push(vec![
            (i + 1).to_string(),
            clock(run.start),
            run.end.map(clock).unwrap_or_else(|| "unfinished".to_string()),
            rule_text(&run.rule),
        ]);
    }
    print_table(&Table {
        columns: vec![
            "#".to_string(),
            "started".to_string(),
            "ended".to_string(),
            "rule".to_string(),
        ],
        rows,
    });
}

fn show_counts() {
    let counts = recorder::read_counts();
    if counts.is_empty() {
        info("no counts yet, try: RECORD COUNT(*) FROM processes GROUP BY name FOR 30");
        return;
    }
    let mut rows = Vec::new();
    for c in counts {
        rows.push(vec![clock(c.start), clock(c.end), c.rule, c.group, c.count]);
    }
    print_table(&Table {
        columns: vec![
            "started".to_string(),
            "ended".to_string(),
            "rule".to_string(),
            "group".to_string(),
            "count".to_string(),
        ],
        rows,
    });
}

// the interactive shell: read a line, run it, repeat
pub fn start() {
    println!(
        "{} {}",
        bold("SysQL 0.1"),
        dim("· record and query Linux process events")
    );
    println!("{}", dim("Type \\help for help, \\q to quit."));

    let mut editor = DefaultEditor::new().expect("could not start the line editor");
    let history_file = format!(
        "{}/.sysql_history",
        std::env::var("HOME").unwrap_or_default()
    );
    let _ = editor.load_history(&history_file);

    loop {
        match editor.readline("sysql> ") {
            Ok(line) => {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(line);
                match line {
                    "\\q" | "quit" | "exit" => break,
                    "\\help" | "\\h" | "\\?" | "help" => println!("{}", HELP),
                    "\\d" => show_columns(),
                    "\\history" => show_history(),
                    "\\counts" => show_counts(),
                    _ if line.starts_with('\\') => error("unknown command, try \\help"),
                    _ => crate::execute(line),
                }
            }
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(e) => {
                error(&e.to_string());
                break;
            }
        }
    }
    let _ = editor.save_history(&history_file);
}
