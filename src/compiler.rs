use crate::ast::*;

const PRINT: &str = r#"{ printf("%s %d %d %s\n", strftime("%s", nsecs), pid, uid, comm); }"#;

// a program starting an outgoing TCP connection (state 2 is SYN_SENT, protocol 6 is TCP)
const CONNECT_PROBE: &str = "tracepoint:sock:inet_sock_set_state";
const CONNECT_FILTER: &str = "args.newstate == 2 && args.protocol == 6";
const CONNECT_PRINT: &str = r#"{ printf("%s %d %d %d %s %s\n", strftime("%s", nsecs), pid, uid, args.dport, args.family == 2 ? ntop(args.daddr) : ntop(args.daddr_v6), comm); }"#;

fn bpftrace_name(column: &str) -> &str {
    match column {
        "name" => "comm",
        "pid" => "pid",
        "user" => "uid",
        "time" => "nsecs",
        "remote_port" => "args.dport",
        _ => unreachable!(),
    }
}

fn cond_text(c: &Cond) -> String {
    // name == "curl" becomes comm == "curl"
    let bpf_col_name = bpftrace_name(&c.column);
    if c.column == "name" {
        format!("{} == \"{}\"", bpf_col_name, c.value)
    } else if c.column == "user" {
        format!("{} == {}", bpf_col_name, user_id(&c.value))
    } else {
        format!("{} == {}", bpf_col_name, c.value)
    }
}

// the kernel only knows user ids, so a name like 'root' is looked up in /etc/passwd
fn user_id(user: &str) -> u32 {
    if let Ok(id) = user.parse() {
        return id;
    }
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() > 2 && fields[0] == user {
            return fields[2].parse().unwrap_or(u32::MAX);
        }
    }
    // no such user, and no real user has this id, so nothing matches
    u32::MAX
}

fn where_filter_text(conds: &[Cond]) -> String {
    let mut filters = Vec::new();
    for c in conds {
        filters.push(cond_text(c));
    }
    filters.join(" && ")
}

pub fn compile(rule: &Record) -> String {
    let mut conds = where_filter_text(&rule.conds);
    let mut probe = "tracepoint:sched:sched_process_exec";
    let mut print = PRINT;
    if rule.table == "connections" {
        probe = CONNECT_PROBE;
        print = CONNECT_PRINT;
        conds = if conds.is_empty() {
            CONNECT_FILTER.to_string()
        } else {
            format!("{} && {}", CONNECT_FILTER, conds)
        };
    }
    let filter = if conds.is_empty() {
        String::new()
    } else {
        format!(" /{}/", conds)
    };
    if rule.count {
        // the kernel keeps a tally per group, and bpftrace prints it when it exits
        let keys: Vec<&str> = rule.group_by.iter().map(|c| bpftrace_name(c)).collect();
        let tally = if keys.is_empty() {
            "@count = count();".to_string()
        } else {
            format!("@counts[{}] = count();", keys.join(", "))
        };
        return format!(
            "config = {{ max_map_keys = 65536 }}\n{}{} {{ {} }}\ninterval:s:{} {{ exit(); }}\n",
            probe, filter, tally, rule.seconds
        );
    }
    format!(
        "{}{} {}\ninterval:s:{} {{ exit(); }}\n",
        probe, filter, print, rule.seconds
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(column: &str, value: &str) -> Cond {
        Cond {
            column: column.to_string(),
            op: Op::Eq,
            value: value.to_string(),
        }
    }

    #[test]
    fn test_cond_text() {
        assert_eq!(cond_text(&cond("name", "curl")), "comm == \"curl\"");
        assert_eq!(cond_text(&cond("pid", "42")), "pid == 42");
    }

    #[test]
    fn test_user() {
        assert_eq!(cond_text(&cond("user", "501")), "uid == 501");
        assert_eq!(cond_text(&cond("user", "root")), "uid == 0");
        assert_eq!(cond_text(&cond("user", "nobody_here")), "uid == 4294967295");
    }

    #[test]
    fn test_where_filter_text() {
        assert_eq!(where_filter_text(&[]), "");
        assert_eq!(
            where_filter_text(&[cond("name", "curl")]),
            "comm == \"curl\""
        );
        assert_eq!(
            where_filter_text(&[cond("name", "curl"), cond("pid", "42")]),
            "comm == \"curl\" && pid == 42"
        );
    }

    #[test]
    fn test_compile() {
        let rule = Record {
            table: "processes".to_string(),
            conds: vec![cond("name", "curl"), cond("pid", "42")],
            seconds: 30,
            count: false,
            group_by: vec![],
        };
        assert_eq!(
            compile(&rule),
            r#"tracepoint:sched:sched_process_exec /comm == "curl" && pid == 42/ { printf("%s %d %d %s\n", strftime("%s", nsecs), pid, uid, comm); }
interval:s:30 { exit(); }
"#
        );
    }

    #[test]
    fn test_compile_no_where() {
        let rule = Record {
            table: "processes".to_string(),
            conds: vec![],
            seconds: 10,
            count: false,
            group_by: vec![],
        };
        assert_eq!(
            compile(&rule),
            r#"tracepoint:sched:sched_process_exec { printf("%s %d %d %s\n", strftime("%s", nsecs), pid, uid, comm); }
interval:s:10 { exit(); }
"#
        );
    }

    fn count_rule(conds: Vec<Cond>, group_by: &[&str]) -> Record {
        Record {
            table: "processes".to_string(),
            conds,
            seconds: 15,
            count: true,
            group_by: group_by.iter().map(|c| c.to_string()).collect(),
        }
    }

    // the four shapes of RECORD COUNT(*): no group, by name, by user, by both
    #[test]
    fn test_compile_count() {
        let head = "config = { max_map_keys = 65536 }\ntracepoint:sched:sched_process_exec";
        let tail = "interval:s:15 { exit(); }\n";
        assert_eq!(
            compile(&count_rule(vec![], &[])),
            format!("{} {{ @count = count(); }}\n{}", head, tail)
        );
        assert_eq!(
            compile(&count_rule(vec![], &["name"])),
            format!("{} {{ @counts[comm] = count(); }}\n{}", head, tail)
        );
        assert_eq!(
            compile(&count_rule(vec![cond("user", "root")], &["user"])),
            format!("{} /uid == 0/ {{ @counts[uid] = count(); }}\n{}", head, tail)
        );
        assert_eq!(
            compile(&count_rule(vec![cond("name", "curl")], &["name", "user"])),
            format!("{} /comm == \"curl\"/ {{ @counts[comm, uid] = count(); }}\n{}", head, tail)
        );
    }

    fn connections(conds: Vec<Cond>) -> Record {
        Record {
            table: "connections".to_string(),
            conds,
            seconds: 60,
            count: false,
            group_by: vec![],
        }
    }

    // connections attach to the TCP state change, and WHERE is added to its filter
    #[test]
    fn test_compile_connections() {
        let print = r#"{ printf("%s %d %d %d %s %s\n", strftime("%s", nsecs), pid, uid, args.dport, args.family == 2 ? ntop(args.daddr) : ntop(args.daddr_v6), comm); }"#;
        assert_eq!(
            compile(&connections(vec![])),
            format!("tracepoint:sock:inet_sock_set_state /args.newstate == 2 && args.protocol == 6/ {}\ninterval:s:60 {{ exit(); }}\n", print)
        );
        assert_eq!(
            compile(&connections(vec![cond("remote_port", "5432"), cond("name", "psql")])),
            format!("tracepoint:sock:inet_sock_set_state /args.newstate == 2 && args.protocol == 6 && args.dport == 5432 && comm == \"psql\"/ {}\ninterval:s:60 {{ exit(); }}\n", print)
        );
        let mut count = connections(vec![]);
        count.count = true;
        count.group_by = vec!["remote_port".to_string()];
        assert_eq!(
            compile(&count),
            "config = { max_map_keys = 65536 }\ntracepoint:sock:inet_sock_set_state /args.newstate == 2 && args.protocol == 6/ { @counts[args.dport] = count(); }\ninterval:s:60 { exit(); }\n"
        );
    }
}
