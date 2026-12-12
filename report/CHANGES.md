# Changes since the analyzer PR (notes for the report)

A running log of everything added after PR #1 and PR #2, written so each part can be lifted into
`report.tex`. Every number here comes from a real run. Each step says which report section it
feeds.

---

## Step 1: SELECT gets comparisons, DURING, COUNT, GROUP BY, ORDER BY and LIMIT

### What changed, in one example

Before, a SELECT could only say `column = value`. Now this works:

```sql
SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC LIMIT 5
```

Real output in the VM, after recording 6 seconds of a small workload:

```
┌───────┬───────┐
│ name  │ count │
├───────┼───────┤
│ ls    │ 20    │
│ curl  │ 14    │
│ sleep │ 4     │
│ seq   │ 2     │
│ sudo  │ 1     │
└───────┴───────┘
```

This closes the proposal's Target goals for **time ranges** (`DURING LAST n UNIT`) and
**aggregations** (`COUNT(*)`, `GROUP BY`). `ORDER BY` and `LIMIT` were in the proposal grammar too.

### Grammar (replaces the SELECT rule in the report)

```
SELECT Items FROM processes [DURING LAST n Unit] [WHERE Pred] [GROUP BY cols] [ORDER BY col [ASC|DESC]] [LIMIT n]
Items = * | Item, Item, ...        Item = column | COUNT(*)
Pred  = column Op value [AND ...]  Op   = = | != | < | > | <= | >=
Unit  = SECOND(S) | MINUTE(S) | HOUR(S) | DAY(S)
RECORD processes [WHERE column = value [AND ...]] FOR seconds      (unchanged)
```

The clause order matches the proposal (`Time` before `WHERE`).

### Meaning of each clause (for the semantics section)

The interpreter runs a SELECT in this order: **filter, group, sort, limit, pick columns.**

- **Comparisons.** `=` and `!=` compare text, exactly like before, so `pid = '042'` never matches
  pid 42. `<`, `>`, `<=`, `>=` compare numbers and are only allowed on `time` and `pid`, so
  `pid > 900` is true for 1000 (as text, "1000" < "900"). `name < 'b'` is rejected with
  "name is text, so it only works with = and !=".
- **DURING LAST n UNIT** means `time >= now - n*unit`. It is turned into exactly that condition
  before the analyzer and the interpreter see the query (`interpreter::resolve_during`), so it
  needs no logic of its own. `DURING LAST 0 MINUTES` is rejected, and a number too big to count in
  seconds is a parse error.
- **COUNT(*)** without GROUP BY gives one row with the number of matching rows, and that row says
  0 when nothing matches (like SQL). With `GROUP BY name` it gives one row per name. The output
  column is called `count`.
- **GROUP BY rule.** Every selected column other than `COUNT(*)` must be in GROUP BY, otherwise a
  group has many values for it. `SELECT name, pid, COUNT(*) ... GROUP BY name` is rejected with
  "pid is not in GROUP BY, so a group has many of them". This is the SQL rule.
  GROUP BY without COUNT lists each value once.
- **ORDER BY** sorts numbers as numbers (`time`, `pid`, `count`) and the rest as text. Rows that
  tie keep the order they had in the log (a stable sort), in both directions. Without GROUP BY you
  can sort by any column, even one you don't show (`SELECT name ... ORDER BY time DESC`). With
  GROUP BY you can sort by a grouped column or by the count, and `ORDER BY count` works as well as
  `ORDER BY COUNT(*)`.
- **LIMIT n** keeps the first n rows after sorting. `LIMIT 0` is allowed and gives no rows.

### Two bug fixes from the report's "unaddressed" list

1. **`time` in RECORD WHERE.** Before, `RECORD processes WHERE time = 5 FOR 5` silently compiled
   to `nsecs == 5` (nanoseconds since boot), which is never what the user meant. It is now
   rejected: "time can't be filtered while recording, use DURING or WHERE time in a SELECT".
   History lines from before this change that contain it no longer parse, so the analyzer treats
   them as unknown recordings (kept everything), which is the safe direction.
2. **/etc/passwd was read once per row.** `read_log` turned each uid into a name by re-reading
   `/etc/passwd` for every row. It now reads it once into a map. The live display while
   recording had the same problem and got the same fix.
   Real timing in the VM, 200,000 rows, release build, same query
   (`SELECT pid FROM processes WHERE name = 'curl' AND pid = 1007`):
   **old binary 0.67 s, new binary 0.02 s.** The report currently says 4.4 s at 200k rows. That
   was a different setup, so rerun it before quoting a before/after pair.

RECORD itself did not change. It still only allows `=`, and that is deliberate (see below).

### Analyzer changes (Lekhit's analyzer, extended)

**What it reads now.** `=` on every column, as before, **plus `<`, `>`, `<=`, `>=` on `time`**.
It ignores `!=` and comparisons on `pid`.

**Why ignoring is safe.** Dropping a condition makes the query look easier to match. So the
analyzer can only say Run where it might have said Skip. It can never say Skip wrongly. This is
the same over-approximation argument the report already makes, applied to the query side.

**Time ranges.** All time conditions are combined into one range `from..=to`:

| condition | effect |
|---|---|
| `time > v` | from = max(from, v+1) (no such time if v is the largest number) |
| `time >= v` | from = max(from, v) |
| `time < v` | to = min(to, v-1) (no such time if v = 0) |
| `time <= v` | to = min(to, v) |
| `time = v` | v must be inside the range, then from = to = v |

Then:
- if `from > to`, the query can never match anything (Skip, "the time conditions can never all
  hold"), whatever was recorded.
- a finished recording that ran `start..end` is ruled out when the range doesn't touch
  `start - 300 .. end + 300` (the same 300 s clock slack as before). An unfinished recording has
  no end, and an unknown one is never ruled out.

**Why this matters (good for the results/discussion).** `DURING` becomes `time >= now - n`, so
the analyzer can now answer "what ran in the last 10 minutes?" without opening the log when the
only recording was hours ago. Real output in the VM, with one recording made 2 hours earlier:

```
sysql> SELECT COUNT(*) FROM processes DURING LAST 10 MINUTES
● answered without reading events.log, no recording could have kept a matching row:
  #1 RECORD processes FOR 30: ran 2026-12-11 21:37:42 to 2026-12-11 21:38:12, but the query only wants times from 2026-12-11 23:27:42 on
┌───────┐
│ count │
├───────┤
│ 0     │
└───────┘
```

This is the "empty because nothing happened vs empty because nothing was recorded" point.
osquery would return 0 here too, and you couldn't tell which kind of 0 it is.

**A skipped query still gives the right answer.** On a Skip, `main.rs` now runs the interpreter
on an empty list of rows instead of printing a blank table. That's how a skipped `COUNT(*)`
correctly says 0.

**Why RECORD stays `=` only.** The analyzer reads the bpftrace program each RECORD compiled to.
If RECORD allowed `name != 'curl'`, the analyzer would need to understand `!=` filters in
bpftrace, or it would risk wrong skips. Comparisons belong in SELECT, where ignoring them is safe.

### Tests (41 before, 61 now, all pass on the Mac and in the VM)

- **Parser, 8 new tests.** Every new token and clause parses into the right AST. Every rule above
  is rejected when broken (text compared with `<`, `pid > 'x'`, RECORD with `>` or `time`,
  `DURING LAST 0`, unknown units, overflow, the GROUP BY rule, ORDER BY rules, a bad LIMIT,
  clauses in the wrong order). Every new error message is checked to say what to fix.
- **Interpreter, 7 new tests.** Number vs text comparison (1000 > 900), DURING with a fixed "now",
  COUNT with no rows (one row saying 0), GROUP BY on one and two columns, ORDER BY on a column you
  don't show, stable ties, LIMIT 0, and every clause in one query.
- **Analyzer, 4 new tests.** Ignored operators never cause a Skip. Time ranges at the exact edges
  of the padded window (`>=` vs `>` at `end + 300`). Contradictions (`time > 1020 AND time < 1021`).
  `time < 0` and `time > the largest number`. DURING ruling out an old recording but not one inside
  the slack. A skipped COUNT answering 0.
- **Soundness, random (Lekhit's test, extended).** RECORDs are random as before. Queries now also
  use `!=`, `<`, `>`, `<=`, `>=`, and times near the edges of the padded windows. Result:
  **10,000 queries, 6,265 skipped, every skip correct.**
- **Soundness with every clause (new).** The same random recordings, and queries that mix
  COUNT, GROUP BY, ORDER BY and LIMIT. The check is stronger here: a skipped query must give
  **exactly** the table it would give on an empty log (so a skipped COUNT has to say 0).
  **4,786 queries, 2,969 skipped, every skip correct.**
- **Do the tests catch real bugs? (mutation testing).** I broke the analyzer's new time code on
  purpose in ways that would give wrong answers, and checked a test failed each time. I tried 6
  breaks first: moving the window edge, and off-by-one mistakes in each of `<`, `<=`, `>`, `>=`.
  5 were caught. The missed one was `time = X AND time >= X` being wrongly skipped. I added edge
  tests for it, and then it and one more break (`time = X AND time <= X`) were both caught. Two
  other breaks I tried turned out to be harmless (they only made the analyzer more careful), and
  passing them is correct.

### Files touched

- modified `src/ast.rs` (`Op`, `Order`, new `Select` fields)
- modified `src/parser.rs` (new tokens, keywords, clauses, a `check` step that gives the error
  messages)
- modified `src/interpreter.rs` (filter, group, sort, limit, `resolve_during`)
- modified `src/analyzer.rs` (time ranges, ignore other operators, tests)
- modified `src/main.rs` (resolve DURING, skipped queries answered from an empty log)
- modified `src/recorder.rs` (passwd read once)
- modified `src/repl.rs` (`\help`)
- modified `src/compiler.rs`, `src/display.rs` (test fixtures only)

The compiler output and the log format are unchanged, so old `events.log` files still work.

### Limits found while testing

- **Overlapping recordings log the same event twice.** Two RECORDs running at the same time both
  write into `events.log`. In the VM run above, curl ran 7 times but `COUNT(*)` says 14, because a
  `RECORD processes` and a `RECORD processes WHERE name = 'curl'` were both running. This is older
  behaviour, not new. One sentence in the limitations section.
- The analyzer ignores `pid` comparisons and `!=`, so it never skips on them, even when it could
  (`pid > 5 AND pid < 3` runs and comes back empty).
- GROUP BY output without ORDER BY is sorted by the grouped values as text.

### What to update in report.tex

- Goals: time ranges and aggregations move from "not achieved" to achieved. `<`, `>` and COUNT are
  no longer missing. OR is still missing.
- Grammar and semantics: the new SELECT rule and the clause meanings above.
- Analyzer section: the time range extension and the "ignoring is safe" argument.
- Results: the two soundness numbers, the mutation testing, the passwd timing.
- Unaddressed list: remove the `time`/nsecs bug and the per-row passwd lookup. Add the
  overlapping recordings note.
- AI statement: Step 1 code and tests were written with Claude Code, then reviewed and tested by
  Shray in the VM.

---

## Step 2: counting inside the kernel (RECORD COUNT(*))

### What changed, in one example

Before, every event travelled from the kernel to SysQL and into `events.log`, and was counted
later by a SELECT. Now you can ask the kernel to keep the tally itself:

```
sysql> RECORD COUNT(*) FROM processes GROUP BY name FOR 60
● counting in the kernel: RECORD COUNT(*) FROM processes GROUP BY name FOR 60
┌──────┬───────┐
│ name │ count │
├──────┼───────┤
│ true │ 90000 │
│ date │ 10002 │
│ bash │ 1     │
└──────┴───────┘
✓ counted 100003 events in 61s, 3 lines left the kernel
```

That was a real 100,000-program burst in the VM (`workload.sh 100000 10`, 31 s, about 3,200
starts per second). 100,003 events happened and **3 lines** crossed from the kernel to SysQL.
The counts are exact: 90,000 `true` and 10,000 `date` from the workload, plus the 2 `date` calls
the test script made to time itself, and the 1 `bash` that ran the workload.

This is the proposal's **reach goal** (in-kernel GROUP BY / COUNT). It extends the thesis from
"filter in the kernel" to "compute in the kernel". osquery can't do this by design, because it has
to receive every event before it can count it.

### Grammar (add to the report)

```
RECORD COUNT(*) FROM processes [WHERE column = value [AND ...]] [GROUP BY cols] FOR seconds
cols = name | user | name, user | user, name
```

It reads like a SELECT that runs inside the kernel while events happen. WHERE has the same rules
as RECORD (`=` only, no `time`).

### What it compiles to

```
RECORD COUNT(*) FROM processes WHERE user = 'root' GROUP BY name FOR 15
```
becomes
```
config = { max_map_keys = 65536 }
tracepoint:sched:sched_process_exec /uid == 0/ { @counts[comm] = count(); }
interval:s:15 { exit(); }
```

- `@counts[comm] = count()` adds 1 to that name's tally in a kernel map (a small key/value table
  that lives in the kernel). `GROUP BY user` is `@counts[uid]`, `GROUP BY name, user` is
  `@counts[comm, uid]`, and no GROUP BY is one `@count`.
- When the program exits, bpftrace prints each map entry once, like `@counts[ls, 0]: 2`. SysQL
  reads those lines, turns uids into user names, sorts by count and prints the table.
- **Why `count()` and not `+= 1`.** `count()` keeps one tally per CPU and adds them up when it is
  read, so no update is lost when 4 CPUs count at the same moment. A shared `+= 1` can lose
  updates under load.
- **Why `max_map_keys = 65536`.** By default a bpftrace map holds 4,096 entries, so names past
  that would not be counted. I checked that the setting works on bpftrace 0.25.
- **What I tried first.** Printing the counts myself with a `for` loop over the map in an `END`
  block. The kernel refused to load it (error -13), so I used bpftrace's own printout at exit.

### Where the counts go

- printed as a table when the recording ends
- saved in `counts.log` (one line per group, with the start and end time and the rule), shown again
  with the new `\counts` command
- the RECORD line goes into `history.txt` like any recording, so `\history` lists it

### Is this losing history? (good for the discussion section)

No, it's a choice per recording. `RECORD processes` keeps every event, so you can later ask who
ran curl and when. `RECORD COUNT(*)` keeps only "curl ran 7 times between 10:00 and 10:15". That
is still history (saved with its time window), just less detailed, and in exchange it is nearly
free and exact even in a burst. You can run both at once. A sensible use is a cheap count left on
all day, and a full `RECORD processes WHERE name = 'curl'` turned on when a count looks odd.
**SysQL lets the user choose how much history to keep, and pay only for that much.**

### Analyzer

A count recording writes nothing to `events.log`, so `main.rs` leaves it out of the analyzer's list
of recordings. That's sound because the analyzer only reasons about which recordings could have
written rows to the log. When a SELECT is skipped and a count recording exists, SysQL adds the hint
"RECORD COUNT(*) keeps only counts, see them with \counts".

### Edge cases

- Names with spaces, commas or `: ` (`my app`, `a, b`, `a: b`). The line is split at the last
  `: `, and a two-column key is split next to the uid, since a uid never contains `, `.
- Nothing matched. A plain `COUNT(*)` shows 0 (bpftrace prints nothing for an empty map, so SysQL
  fills in the 0). A grouped count shows an empty table. Both match what SELECT does.
- `GROUP BY pid` and `GROUP BY time` are rejected ("RECORD COUNT(*) can group by name or user").
  Grouping by pid would give one group per program run, which is just rows again.
- `GROUP BY name, name` is rejected. `RECORD processes GROUP BY name` (no COUNT) points the user at
  the COUNT form.

### Tests (61 before, 67 now)

- **Parser (2):** the new form in each shape and case, every rule rejected, the error messages.
- **Compiler (1):** the exact bpftrace text for all four GROUP BY shapes, with and without WHERE.
- **Recorder (2 new, 1 extended):** reading bpftrace's count lines for every shape and awkward
  name, rejecting lines that aren't counts, the `counts.log` group text, and a count RECORD
  surviving the trip through `history.txt`.
- **Display (1):** a count rule written back reads exactly as typed, so history parses it again.

Checks in the VM (real runs, not unit tests):
- **Same answer both ways.** `RECORD processes FOR 12` and `RECORD COUNT(*) FROM processes GROUP BY
  name FOR 12` ran at the same time over `workload.sh 2000 10`. The kernel count and
  `SELECT name, COUNT(*) ... GROUP BY name` over the saved rows were identical
  (true 1800, date 200, bash 1).
- **Exact at 100,000** (the burst above).
- WHERE with a count (3 `date` plus 1 `sudo date` gave 4), `GROUP BY user, name`, no match giving 0
  or an empty table, `\counts`, `\history`, and the analyzer hint.

### Files touched

- modified `src/ast.rs` (`Record` gets `count` and `group_by`)
- modified `src/parser.rs`, `src/compiler.rs`, `src/display.rs`, `src/main.rs`, `src/repl.rs`
- modified `src/recorder.rs` (`count`, `parse_count`, `read_counts`)
- modified `.gitignore` (`counts.log`)

`RECORD processes` and SELECT are unchanged.

### Limits

- Only the totals are kept, by design (see above).
- Counts can't be queried with SELECT. They're shown when the recording ends and with `\counts`.
- Ctrl-C during a count recording stops SysQL too, so those counts are lost.

### What to update in report.tex

- Goals: the reach goal "in-kernel GROUP BY/COUNT" is achieved.
- Grammar: the RECORD COUNT(*) rule. Semantics: a count recording keeps a tally per group in a
  kernel map, and `history.txt` and `counts.log` hold its result.
- Implementation: the compiled program above, `count()` vs `+= 1`, and the failed `END` loop.
- Results: 100,003 events with 3 lines out, and the identical-tables check. The Step 4 benchmark adds
  CPU numbers.
- AI statement: Step 2 code and tests were written with Claude Code, then tested by Shray in the VM.

---

## Step 3: the connections table (network events)

### What changed, in one example

The proposal's Minimum goal asked for process **and network** events. SysQL now has a second
table, `connections`, with one row each time a program starts an outgoing TCP connection. The
proposal's own example now works:

```
sysql> RECORD connections WHERE remote_port = 5432 FOR 8
✓ recorded 3 events in 8s
sysql> SELECT name, remote_ip, remote_port FROM connections
┌──────┬───────────┬─────────────┐
│ name │ remote_ip │ remote_port │
├──────┼───────────┼─────────────┤
│ bash │ 127.0.0.1 │ 5432        │
│ bash │ 127.0.0.1 │ 5432        │
│ bash │ 127.0.0.1 │ 5432        │
└──────┴───────────┴─────────────┘
```

That was a real run in the VM where I made 6 connections (3 to port 5432, 2 to 8080 over IPv6,
1 to 443). The kernel filter let only the 3 port-5432 ones through.

### The table

| column | meaning |
|---|---|
| time, pid, name, user | same as processes |
| remote_ip | the address it connected to, IPv4 (`127.0.0.1`) or IPv6 (`::1`) |
| remote_port | the port it connected to |

### What it compiles to

```
RECORD connections WHERE remote_port = 5432 FOR 60
```
becomes
```
tracepoint:sock:inet_sock_set_state /args.newstate == 2 && args.protocol == 6 && args.dport == 5432/
  { printf("%s %d %d %d %s %s\n", strftime("%s", nsecs), pid, uid, args.dport,
           args.family == 2 ? ntop(args.daddr) : ntop(args.daddr_v6), comm); }
interval:s:60 { exit(); }
```

- `inet_sock_set_state` is a kernel tracepoint that fires whenever a TCP connection changes state.
  State 2 (`SYN_SENT`) is the moment a program sends the first packet of a new connection, and
  protocol 6 is TCP. It fires inside the program that is connecting, so `pid`, `uid` and `comm`
  are that program's.
- `ntop` turns the raw address bytes into text. `family == 2` is IPv4, otherwise IPv6.
- The port comes from the tracepoint already in normal byte order, so `remote_port = 5432`
  compares directly.
- `comm` is printed last because a program name can contain spaces.

### Rules

- RECORD can filter on `name`, `pid`, `user`, `remote_port` with `=`. `remote_ip` is rejected in
  RECORD ("RECORD can't filter on remote_ip, record and use WHERE remote_ip in a SELECT"), because
  comparing addresses inside a bpftrace filter isn't simple.
- `remote_port` compares as a number (`remote_port > 1000`). `remote_ip` is text (`=` and `!=`).
- `RECORD COUNT(*) FROM connections` can group by `name`, `user` or `remote_port`.
- Columns belong to their table: `SELECT remote_port FROM processes` is an error that lists the
  right columns. `SELECT *` expands to the table's own columns.
- Everything from Steps 1 and 2 works on connections (DURING, COUNT, GROUP BY, ORDER BY, LIMIT,
  counting in the kernel).

### Where the data goes

Rows go in their own file, `connections.log`, so `events.log` and everything that reads it
(including the analyzer) is untouched.

### Analyzer

Lekhit's analyzer models the `processes` table (its probe and its printf), so I kept it for
processes only.
- Connection recordings are left out of its list, since they write nothing to `events.log`.
- A SELECT on connections is answered instantly ("nothing has been recorded for connections") if
  no connections recording exists, no history line is unreadable, and `connections.log` is empty.
  Otherwise it runs. That's always safe because it never skips when rows could exist.
- Future work: extend the box model to the new columns (pin `remote_port` from the filter), so
  `RECORD connections WHERE remote_port = 5432` lets `... WHERE remote_port = 22` skip.

### Tests (67 before, 72 now)

- **Parser (1):** `SELECT *` per table, the new columns in every clause, columns rejected on the
  wrong table, the remote_ip rules, and the error messages.
- **Compiler (1):** the exact bpftrace text with no filter, with port and name filters, and the
  kernel count by port.
- **Recorder (2):** reading a connection line (IPv4, IPv6, names with spaces, bad lines), and
  kernel count keys that hold a port next to a name and a user.
- **Interpreter (1):** GROUP BY port, ports compared as numbers, ORDER BY port, COUNT on an address.

Checks in the VM: 3 recordings at once (each in its own folder, so they don't double-log) over 6
known connections.
- `RECORD connections` got all 6 with the right names, addresses and ports.
- `WHERE remote_port = 5432` kept exactly 3.
- `RECORD COUNT(*) FROM connections GROUP BY remote_port` gave 5432 3, 8080 2, 443 1, which is the
  same as `SELECT remote_port, COUNT(*) ... GROUP BY remote_port` over the saved rows.
- A folder with nothing recorded answered instantly.

### Files touched

- modified `src/ast.rs` (`Row` gets `remote_ip` and `remote_port`)
- modified `src/parser.rs` (columns per table, the new rules)
- modified `src/compiler.rs` (the TCP probe)
- modified `src/recorder.rs` (`connections.log`, `parse_connection`, count keys with ports)
- modified `src/interpreter.rs`, `src/main.rs`, `src/repl.rs` (`\d` lists both tables)
- modified `.gitignore`

### Limits

- Only outgoing TCP connections. No incoming connections (`accept`) and no UDP.
- No benchmark against osquery for connections. The processes benchmark is the comparison.
- The analyzer doesn't reason about connections beyond "nothing was recorded".

### What to update in report.tex

- Goals: the Minimum goal's network events are achieved.
- Grammar: Table = processes | connections, and the two new columns.
- Implementation: the tracepoint and why state 2.
- AI statement: Step 3 code and tests were written with Claude Code, then tested by Shray in the VM.

## Step 4: benchmarks that tell one story (CI supply-chain attacks)

### The story, with sources

- **Codecov, 2021.** An attacker changed Codecov's upload script so it sent the CI machine's
  environment variables (secrets) to the attacker's server with `curl`. It ran in customers' CI
  for about 2 months before anyone noticed.
  https://about.codecov.io/security-update/ and
  https://www.rapid7.com/blog/post/2021/04/16/codecov-discloses-supply-chain-compromise/
- **tj-actions/changed-files, March 2025.** A popular GitHub Action used by 23,000+ repositories was
  changed to dump CI secrets. StepSecurity's Harden-Runner caught it because the job made an
  outbound connection it had never made before.
  https://www.stepsecurity.io/blog/harden-runner-detection-tj-actions-changed-files-action-is-compromised
  and https://unit42.paloaltonetworks.com/github-actions-supply-chain-attack/
- **Why the usual tool misses things.** osquery gets process events from Linux audit. When programs
  start faster than audit's queue drains, the kernel drops events (documented by Red Hat
  https://access.redhat.com/solutions/44602 and AWS
  https://aws.amazon.com/premiumsupport/knowledge-center/troubleshoot-audit-backlog-errors-ec2/).
  osquery's own docs warn about audit's performance cost:
  https://osquery.readthedocs.io/en/latest/deployment/process-auditing/

### The use case

Next to every CI job, the machine's owner runs:

```
RECORD processes WHERE name = 'curl' FOR 3600
RECORD COUNT(*) FROM processes GROUP BY name FOR 3600
RECORD connections FOR 3600
```

After the job: `SELECT time, user FROM processes WHERE name = 'curl'` says if and when curl ran.
`\counts` compared between two builds shows a new program name or a count that jumped.
`SELECT remote_ip, remote_port, COUNT(*) FROM connections GROUP BY remote_ip, remote_port` shows
every place the job connected to.

Where osquery is still better: when you don't know what to look for. It records everything with
about 20 fields and has many more tables. SysQL wins when you can write the question down before it
happens, which is exactly the CI case: "did anything run curl or connect somewhere new".

### Part A: watching the job (`bench/ci_story.sh`, 3 runs, median)

| job | watcher | watcher CPU | job time | curls found |
|---|---|---|---|---|
| normal (10k starts) | SysQL filter | 0.039 s | 27.15 s | 20/20 |
| normal | SysQL count | 0.028 s | 26.88 s | 20/20, every count exact |
| normal | osquery | 1.090 s | 27.18 s | 20/20 |
| busy (100k starts) | SysQL filter | 0.019 s | 22.86 s | 20/20 |
| busy | SysQL count | 0.025 s | 22.29 s | 20/20, 99,980/99,980 `true` |
| busy | osquery | 3.410 s | 25.33 s | 9/20 (runs: 1, 9, 16) |
| busy | osquery, watchdog off | 2.824 s | 24.59 s | 8/20 (runs: 7, 8, 13) |

Without any watcher the jobs take 26.88 s and 22.99 s.

### Part B: answering questions (`bench/query_speed.sh`, median of 10)

Same data in both tools (recorded at 1,500 starts per second, where osquery keeps everything).

| events | question | SysQL filtered | SysQL everything | osquery |
|---|---|---|---|---|
| 100,000 | did curl run (20 rows) | 1.2 ms | 15.6 ms | 1,141 ms |
| 100,000 | top 5 programs | - | 17.0 ms | 1,084 ms |
| 100,000 | curl an hour before recording (0 rows) | 1.1 ms, skipped | 0.7 ms, skipped | 1,074 ms |
| 10,000 | did curl run | 1.2 ms | 2.4 ms | 335 ms |

Start-up alone: SysQL about 1 ms, osquery 247 ms. Without start-up, osquery still takes
827 to 895 ms at 100,000 events, about 55 times SysQL's full-log time. All answers matched.

### The PL reading of each result (use this in the report)

- **Nothing lost, little CPU:** the compiler turns the RECORD's WHERE into the probe's filter, so
  the check runs in the kernel before an event is copied anywhere. osquery copies every event out
  through audit and then filters, and the copy is what overflows.
- **Exact counts with 5 lines out:** the compiler turns `COUNT(*) GROUP BY name` into a bpftrace
  map, so the aggregation itself runs in the kernel. The language lets the user say "I only need
  totals" and the compiler uses it.
- **1.2 ms at any size:** the filtered log only holds what the program asked for, again because of
  the compiled filter.
- **Q3 at 0.7 ms:** the analyzer reads the compiled recordings in the history, proves no recording
  could hold a matching row, and answers without the log. This is the soundness theorem in action.
- **The cost:** questions you didn't plan for can't be answered from a filtered recording, and
  the analyzer will say so instead of pretending.

### Mistakes found while benchmarking (honest notes)

- osquery's client prints a "Connected to extension socket" line, which first counted as a row.
- osquery kept recording while it was being timed (the timing loop starts programs), so it was
  restarted with auditing off on the same database to freeze its data. Checked: 50 `true` stayed 50.
- The first 100,000 query-speed run recorded for 86 s but the job took about 104 s, so SysQL
  saw 16 of 20 curls. Recording time was made longer and the run repeated.
- A tracer from November testing was still running in the VM during the older benchmarks.

### Files

- new `bench/ci_story.sh`, `bench/query_speed.sh`, `bench/run_step4.sh`
- modified `bench/workload.sh` (`TARGET=curl`)
- new results `bench/ci_story.csv`, `bench/query_speed.csv`, `bench/query_speed_answers_*.txt`
- `bench/RESULTS.md` sections 7 and 8, new caveats

### What to update in report.tex

- Intro 1.1: the CI story with Codecov and tj-actions as the motivation.
- Results: replace the old recording table with Part A, add Part B, keep the old drops result as
  the "why".
- Related work: StepSecurity Harden-Runner (watches CI network calls, a product not a language).
- References: Codecov, tj-actions, audit backlog docs, osquery docs.
