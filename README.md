# SysQL

A small SQL-like language for recording and querying what programs run on a Linux machine.

`RECORD` says what to watch for. It is compiled into an eBPF filter that runs **inside the kernel**, so events you didn't ask for are thrown away before they cost anything. `SELECT` asks questions about what was recorded.

```
sysql> RECORD processes WHERE name = 'curl' FOR 30
● recording RECORD processes WHERE name = 'curl' FOR 30
  + 2026-11-23 03:20:05  curl             pid 2422102  ubuntu
  + 2026-11-23 03:20:05  curl             pid 2422107  root
✓ recorded 2 events in 30s

sysql> SELECT time, pid, user FROM processes WHERE name = 'curl'
┌─────────────────────┬─────────┬────────┐
│ time                │ pid     │ user   │
├─────────────────────┼─────────┼────────┤
│ 2026-11-23 03:20:05 │ 2422102 │ ubuntu │
│ 2026-11-23 03:20:05 │ 2422107 │ root   │
└─────────────────────┴─────────┴────────┘
(2 rows)
```

## Install

**Linux** (Ubuntu or Debian), one line:

```bash
cd ~ && git clone https://github.com/shrayarora8/sysql && cd sysql && ./install.sh
```

`install.sh` installs bpftrace and Rust if they're missing, builds SysQL, and puts `sysql` on your PATH.

**Mac**, start a Linux VM with [Lima](https://lima-vm.io) first, then run the Linux line inside it:

```bash
brew install lima && limactl start --name=sysql --tty=false template://ubuntu-lts && limactl shell sysql
```

**Windows**: run the Linux line inside WSL2 (Ubuntu).

## Try it

Open two terminals on the Linux machine.

1. In the first one, start SysQL and record:

```bash
sysql
```

```
RECORD processes FOR 20
```

2. In the second one, within those 20 seconds, do anything. For example, compile a tiny C program:

```bash
echo 'int main(){return 0;}' > /tmp/a.c && cc /tmp/a.c -o /tmp/a
```

3. Back in the first one, ask what happened:

```
SELECT time, pid, name FROM processes
```

You'll see every program that started, including the ones `cc` ran behind the scenes (`cc1`, `as`, `collect2`, `ld`).

## Change what it does

| to change | write | example |
|---|---|---|
| which events to keep | `WHERE column = value` | `WHERE name = 'ssh'`, `WHERE user = 'root'`, `WHERE pid = 1234` |
| several conditions at once | `AND` | `WHERE name = 'curl' AND user = 'root'` |
| keep everything | leave out WHERE | `RECORD processes FOR 60` |
| how long to record | `FOR seconds` | `FOR 3600` is an hour |
| which columns to show | list them, or `*` | `SELECT name, user FROM processes` |
| compare numbers (SELECT) | `!=` `<` `>` `<=` `>=` | `WHERE pid > 1000`, `WHERE name != 'true'` |
| only recent rows (SELECT) | `DURING LAST n unit` | `DURING LAST 10 MINUTES` (SECONDS, MINUTES, HOURS, DAYS) |
| count, group, sort, cut (SELECT) | `COUNT(*)` `GROUP BY` `ORDER BY` `LIMIT` | `SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC LIMIT 5` |
| count inside the kernel | `RECORD COUNT(*) FROM ...` | `RECORD COUNT(*) FROM processes GROUP BY name FOR 60` |
| outgoing TCP connections | the `connections` table | `RECORD connections WHERE remote_port = 443 FOR 60` |

Tables: `processes` has `time`, `pid`, `name` (first 15 characters, a kernel limit), `user`. `connections` has those plus `remote_ip` and `remote_port`.

`RECORD COUNT(*)` keeps only the totals, so 100,000 program starts become a few lines. It prints them when it finishes, and `\counts` shows them again later. You can't ask about single rows from a count recording.

In the shell: `\help`, `\d` (columns), `\history` (past recordings), `\counts` (past kernel counts), `\q` (quit). Up-arrow brings back earlier lines, and keywords work in any case.

One statement without the shell:

```bash
sysql "SELECT * FROM processes WHERE name = 'curl'"
```

Recordings are saved in `events.log`, `connections.log`, `counts.log` and `history.txt` in the folder you run `sysql` from.

## How it works

```
"RECORD processes WHERE name = 'curl' FOR 30"
     │ parser      text → syntax tree
     │ compiler    syntax tree → bpftrace program
     ▼
tracepoint:sched:sched_process_exec /comm == "curl"/ { printf(...); }
interval:s:30 { exit(); }
     │ bpftrace loads this into the kernel; the filter runs on every program start
     │ recorder    reads the matching events and appends them to events.log
     ▼
"SELECT ..."  → parser → analyzer ─ provably empty → empty table, events.log not read
                             └─ might match → interpreter reads events.log → table
```

The **analyzer** reads the bpftrace programs the compiler produced for past recordings and decides whether a `SELECT` could possibly return a row. If no recording could have kept one, SysQL answers right away without reading the log. It over-approximates: it never skips a query that has answers, and sometimes runs one that turns out empty. Design, soundness and numbers: [ANALYZER.md](ANALYZER.md).

The code is in `src/`: `parser.rs`, `compiler.rs`, `recorder.rs`, `interpreter.rs`, `analyzer.rs`, plus `repl.rs` and `display.rs` for the shell.

## Compared with osquery

The use case is a CI machine watching for a build that secretly runs `curl` (as in the Codecov and tj-actions attacks). On a busy job of 100,000 program starts, SysQL caught all 20 curls with about 0.02 s of CPU; osquery caught about 9 of 20 with 3.4 s, because the kernel's audit queue overflowed. On the same 100,000 events, SysQL answered "did curl run" in 1.2 ms from a filtered recording and 15.6 ms from a full one; osquery took about 1.1 s. A question about a time nobody recorded is answered by the analyzer in under 1 ms without reading the log. Full numbers, method and caveats: [bench/RESULTS.md](bench/RESULTS.md).

## Limits

- Two tables. Connections are outgoing TCP only (no incoming, no UDP).
- No OR, no joins, no `AS OF`.
- `RECORD` filters only with `=` (the comparisons are for `SELECT`).
- The analyzer reasons about `processes` recordings; for `connections` it only knows "nothing was recorded".
- Needs Linux, bpftrace and sudo, because loading code into the kernel needs root.

## Tests

```bash
cargo test
```

ECS 240 (UC Davis) final project.
