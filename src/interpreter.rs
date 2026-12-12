use crate::ast::*;
use std::cmp::Ordering;
use std::collections::BTreeMap;

const COLUMNS: [&str; 6] = ["time", "pid", "name", "user", "remote_ip", "remote_port"];

fn field(row: &Row, column: &str) -> String {
    match column {
        "time" => row.time.to_string(),
        "pid" => row.pid.to_string(),
        "name" => row.name.clone(),
        "user" => row.user.clone(),
        "remote_ip" => row.remote_ip.clone(),
        "remote_port" => row.remote_port.to_string(),
        _ => unreachable!(),
    }
}

// = and != compare text, the others compare numbers
fn holds(row: &Row, c: &Cond) -> bool {
    let cell = field(row, &c.column);
    if c.op == Op::Eq {
        return cell == c.value;
    }
    if c.op == Op::Ne {
        return cell != c.value;
    }
    let (Ok(a), Ok(b)) = (cell.parse::<u64>(), c.value.parse::<u64>()) else {
        return false;
    };
    match c.op {
        Op::Lt => a < b,
        Op::Gt => a > b,
        Op::Le => a <= b,
        Op::Ge => a >= b,
        _ => unreachable!(),
    }
}

fn matches(row: &Row, conds: &[Cond]) -> bool {
    conds.iter().all(|c| holds(row, c))
}

// DURING LAST n becomes time >= now - n
pub fn resolve_during(query: &Select, now: u64) -> Select {
    let mut q = query.clone();
    if let Some(seconds) = q.during.take() {
        q.conds.push(Cond {
            column: "time".to_string(),
            op: Op::Ge,
            value: now.saturating_sub(seconds).to_string(),
        });
    }
    q
}

fn compare(column: &str, a: &str, b: &str) -> Ordering {
    if matches!(column, "time" | "pid" | "remote_port" | "count") {
        let x: u64 = a.parse().unwrap_or(0);
        let y: u64 = b.parse().unwrap_or(0);
        x.cmp(&y)
    } else {
        a.cmp(b)
    }
}

pub fn run(query: &Select, rows: &[Row]) -> Table {
    let kept = rows.iter().filter(|row| matches(row, &query.conds));
    let grouped = !query.group_by.is_empty() || query.columns.iter().any(|c| c == "count");

    // every row as all its values, named by `names`
    let mut names: Vec<String> = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    if grouped {
        let mut groups: BTreeMap<Vec<String>, u64> = BTreeMap::new();
        for row in kept {
            let key = query.group_by.iter().map(|c| field(row, c)).collect();
            *groups.entry(key).or_insert(0) += 1;
        }
        if query.group_by.is_empty() && groups.is_empty() {
            // COUNT(*) of nothing is one row saying 0
            groups.insert(Vec::new(), 0);
        }
        names.extend(query.group_by.iter().cloned());
        names.push("count".to_string());
        for (mut key, n) in groups {
            key.push(n.to_string());
            table.push(key);
        }
    } else {
        names.extend(COLUMNS.iter().map(|c| c.to_string()));
        for row in kept {
            table.push(COLUMNS.iter().map(|c| field(row, c)).collect());
        }
    }

    let at = |column: &str| names.iter().position(|n| n == column).unwrap();
    if let Some(order) = &query.order_by {
        let i = at(&order.column);
        table.sort_by(|a, b| {
            let o = compare(&order.column, &a[i], &b[i]);
            if order.desc { o.reverse() } else { o }
        });
    }
    if let Some(n) = query.limit {
        table.truncate(n);
    }

    let picks: Vec<usize> = query.columns.iter().map(|c| at(c)).collect();
    let mut out = Vec::new();
    for cells in &table {
        out.push(picks.iter().map(|&i| cells[i].clone()).collect());
    }
    Table {
        columns: query.columns.clone(),
        rows: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(time: u64, pid: u32, name: &str, user: &str) -> Row {
        Row {
            time,
            pid,
            name: name.to_string(),
            user: user.to_string(),
            ..Default::default()
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            row(1795390635, 10, "curl", "shrayarora"),
            row(1795390636, 11, "ls", "shrayarora"),
            row(1795390640, 12, "curl", "root"),
        ]
    }

    fn select(columns: &[&str], conds: &[(&str, &str)]) -> Select {
        let mut c = Vec::new();
        for (column, value) in conds {
            c.push(Cond {
                column: column.to_string(),
                op: Op::Eq,
                value: value.to_string(),
            });
        }
        let mut cols = Vec::new();
        for column in columns {
            cols.push(column.to_string());
        }
        Select {
            columns: cols,
            table: "processes".to_string(),
            during: None,
            conds: c,
            group_by: vec![],
            order_by: None,
            limit: None,
        }
    }

    // the example from the lesson: filter on name, keep two columns
    #[test]
    fn test_filter_and_pick() {
        let t = run(&select(&["pid", "user"], &[("name", "curl")]), &rows());
        assert_eq!(t.columns, vec!["pid", "user"]);
        assert_eq!(t.rows, vec![vec!["10", "shrayarora"], vec!["12", "root"]]);
    }

    // no WHERE keeps every row
    #[test]
    fn test_no_where() {
        assert_eq!(run(&select(&["name"], &[]), &rows()).rows.len(), 3);
    }

    // every condition has to hold
    #[test]
    fn test_and() {
        let t = run(
            &select(&["pid"], &[("name", "curl"), ("user", "root")]),
            &rows(),
        );
        assert_eq!(t.rows, vec![vec!["12"]]);
    }

    // numbers are compared as text, and nothing matching gives an empty table
    #[test]
    fn test_pid_and_empty() {
        assert_eq!(
            run(&select(&["name"], &[("pid", "11")]), &rows()).rows,
            vec![vec!["ls"]]
        );
        assert!(
            run(&select(&["name"], &[("name", "bash")]), &rows())
                .rows
                .is_empty()
        );
    }
}

#[cfg(test)]
mod clause_tests {
    use super::*;
    use crate::parser::parse;

    fn row(time: u64, pid: u32, name: &str, user: &str) -> Row {
        Row {
            time,
            pid,
            name: name.to_string(),
            user: user.to_string(),
            ..Default::default()
        }
    }

    // a small log: ls 3 times, curl twice, bash once
    fn log() -> Vec<Row> {
        vec![
            row(100, 9, "ls", "alice"),
            row(105, 10, "curl", "root"),
            row(110, 900, "ls", "root"),
            row(120, 1000, "bash", "alice"),
            row(130, 11, "curl", "alice"),
            row(140, 12, "ls", "alice"),
        ]
    }

    fn ask(text: &str) -> Vec<Vec<String>> {
        match parse(text) {
            Some(Stmt::Select(q)) => run(&resolve_during(&q, 150), &log()).rows,
            _ => panic!("did not parse: {}", text),
        }
    }

    fn col(text: &str) -> Vec<String> {
        ask(text).into_iter().map(|r| r[0].clone()).collect()
    }

    // numbers compare as numbers: 1000 > 900 even though "1000" < "900" as text
    #[test]
    fn test_comparisons() {
        assert_eq!(col("SELECT pid FROM processes WHERE pid > 900"), vec!["1000"]);
        assert_eq!(col("SELECT pid FROM processes WHERE pid >= 900"), vec!["900", "1000"]);
        assert_eq!(col("SELECT pid FROM processes WHERE pid < 10"), vec!["9"]);
        assert_eq!(col("SELECT pid FROM processes WHERE pid <= 10"), vec!["9", "10"]);
        assert_eq!(col("SELECT name FROM processes WHERE name != 'ls'"), vec!["curl", "bash", "curl"]);
        assert_eq!(col("SELECT pid FROM processes WHERE time > 110 AND time < 140"), vec!["1000", "11"]);
        assert!(col("SELECT pid FROM processes WHERE time > 140 AND time < 100").is_empty());
        assert_eq!(col("SELECT pid FROM processes WHERE pid > '0999'"), vec!["1000"]);
        // = still compares text, so 042 is not 42
        assert!(col("SELECT pid FROM processes WHERE pid = '09'").is_empty());
        assert_eq!(col("SELECT pid FROM processes WHERE pid != '09'").len(), 6);
    }

    // the log ends at 140 and "now" is 150 in these tests
    #[test]
    fn test_during() {
        assert_eq!(col("SELECT pid FROM processes DURING LAST 30 SECONDS"), vec!["1000", "11", "12"]);
        assert_eq!(col("SELECT pid FROM processes DURING LAST 30 SECONDS WHERE name = 'ls'"), vec!["12"]);
        assert_eq!(col("SELECT pid FROM processes DURING LAST 1 MINUTE").len(), 6);
        assert!(col("SELECT pid FROM processes DURING LAST 5 SECONDS").is_empty());
        // more than now goes back to time 0, not below
        assert_eq!(col("SELECT pid FROM processes DURING LAST 100 DAYS").len(), 6);
        let q = Select {
            during: Some(50),
            ..match parse("SELECT * FROM processes") {
                Some(Stmt::Select(s)) => s,
                _ => unreachable!(),
            }
        };
        let r = resolve_during(&q, 150);
        assert_eq!(r.during, None);
        assert_eq!(r.conds, vec![Cond { column: "time".to_string(), op: Op::Ge, value: "100".to_string() }]);
    }

    #[test]
    fn test_count() {
        assert_eq!(ask("SELECT COUNT(*) FROM processes"), vec![vec!["6"]]);
        assert_eq!(ask("SELECT COUNT(*) FROM processes WHERE name = 'curl'"), vec![vec!["2"]]);
        // nothing matches: still one row, saying 0
        assert_eq!(ask("SELECT COUNT(*) FROM processes WHERE name = 'vim'"), vec![vec!["0"]]);
        assert_eq!(ask("SELECT COUNT(*), COUNT(*) FROM processes"), vec![vec!["6", "6"]]);
        let empty = run(
            &match parse("SELECT COUNT(*) FROM processes") {
                Some(Stmt::Select(s)) => s,
                _ => unreachable!(),
            },
            &[],
        );
        assert_eq!(empty.rows, vec![vec!["0"]]);
    }

    #[test]
    fn test_group_by() {
        assert_eq!(
            ask("SELECT name, COUNT(*) FROM processes GROUP BY name"),
            vec![vec!["bash", "1"], vec!["curl", "2"], vec!["ls", "3"]]
        );
        // columns come out in the order asked for
        assert_eq!(ask("SELECT COUNT(*), name FROM processes GROUP BY name")[0], vec!["1", "bash"]);
        assert_eq!(
            ask("SELECT name, user, COUNT(*) FROM processes GROUP BY name, user"),
            vec![
                vec!["bash", "alice", "1"],
                vec!["curl", "alice", "1"],
                vec!["curl", "root", "1"],
                vec!["ls", "alice", "2"],
                vec!["ls", "root", "1"],
            ]
        );
        // GROUP BY without COUNT lists each value once
        assert_eq!(col("SELECT user FROM processes GROUP BY user"), vec!["alice", "root"]);
        // no rows means no groups
        assert!(ask("SELECT name, COUNT(*) FROM processes WHERE name = 'vim' GROUP BY name").is_empty());
    }

    #[test]
    fn test_order_by() {
        assert_eq!(col("SELECT pid FROM processes ORDER BY pid"), vec!["9", "10", "11", "12", "900", "1000"]);
        assert_eq!(col("SELECT pid FROM processes ORDER BY pid DESC")[0], "1000");
        assert_eq!(col("SELECT name FROM processes ORDER BY name LIMIT 2"), vec!["bash", "curl"]);
        // sorting by a column that isn't shown
        assert_eq!(col("SELECT name FROM processes ORDER BY time DESC LIMIT 2"), vec!["ls", "curl"]);
        // ties keep log order, in both directions
        assert_eq!(col("SELECT pid FROM processes WHERE name = 'ls' ORDER BY name DESC"), vec!["9", "900", "12"]);
        assert_eq!(
            ask("SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY COUNT(*) DESC"),
            vec![vec!["ls", "3"], vec!["curl", "2"], vec!["bash", "1"]]
        );
        assert_eq!(col("SELECT name FROM processes GROUP BY name ORDER BY count DESC LIMIT 1"), vec!["ls"]);
    }

    #[test]
    fn test_limit() {
        assert_eq!(col("SELECT pid FROM processes LIMIT 2"), vec!["9", "10"]);
        assert!(col("SELECT pid FROM processes LIMIT 0").is_empty());
        assert_eq!(col("SELECT pid FROM processes LIMIT 100").len(), 6);
        assert_eq!(ask("SELECT COUNT(*) FROM processes LIMIT 0").len(), 0);
    }

    // the example from the plan, every clause together
    #[test]
    fn test_everything() {
        assert_eq!(
            ask("SELECT user, COUNT(*) FROM processes DURING LAST 45 SECONDS WHERE pid > 9 AND name != 'bash' GROUP BY user ORDER BY COUNT(*) DESC LIMIT 1"),
            vec![vec!["alice", "2"]]
        );
    }

    // the same clauses work on connections, and ports compare as numbers
    #[test]
    fn test_connections() {
        let conn = |time: u64, name: &str, ip: &str, port: u32| Row {
            time,
            pid: 7,
            name: name.to_string(),
            user: "alice".to_string(),
            remote_ip: ip.to_string(),
            remote_port: port,
        };
        let rows = vec![
            conn(100, "psql", "10.0.0.5", 5432),
            conn(101, "curl", "93.184.215.14", 443),
            conn(102, "psql", "10.0.0.5", 5432),
            conn(103, "curl", "::1", 8080),
        ];
        let ask = |text: &str| match parse(text) {
            Some(Stmt::Select(q)) => run(&q, &rows).rows,
            _ => panic!("did not parse: {}", text),
        };
        assert_eq!(
            ask("SELECT remote_port, COUNT(*) FROM connections GROUP BY remote_port ORDER BY count DESC"),
            vec![vec!["5432", "2"], vec!["443", "1"], vec!["8080", "1"]]
        );
        assert_eq!(
            ask("SELECT name, remote_ip FROM connections WHERE remote_port > 1000 AND name != 'psql'"),
            vec![vec!["curl", "::1"]]
        );
        assert_eq!(ask("SELECT remote_port FROM connections ORDER BY remote_port LIMIT 1"), vec![vec!["443"]]);
        assert_eq!(ask("SELECT COUNT(*) FROM connections WHERE remote_ip = '10.0.0.5'"), vec![vec!["2"]]);
    }
}
