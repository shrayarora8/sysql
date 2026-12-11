# Static analyzer

Before a `SELECT` reads `events.log`, the analyzer decides whether the interpreter needs to run at all.

```
SELECT ...  → parser → analyzer ─ Skip → empty table, events.log never opened
                          │
                          └─ Run  → interpreter reads events.log → table
```

## The question it answers

Every row in `events.log` was written by some past `RECORD`, and a `RECORD` only keeps the events its compiled bpftrace program lets through. So the analyzer reads those compiled programs and asks: **could any of them have written a row this `SELECT` returns?**

- **Skip**: no recording could have kept a matching row. The answer is provably empty, so SysQL prints an empty table and says why, without reading the log.
- **Run**: some recording might have kept a matching row. The interpreter runs as before. Its answer can still be empty; that is the imprecision the design allows.

It **over-approximates** what each recording kept. A Skip is never wrong; a Run sometimes is. Anything it doesn't understand (an unfamiliar program shape, a filter it can't read, a history line it can't parse) is treated as "kept everything", which can only turn a Skip into a Run.

## How it works

For each line in `history.txt` the `RECORD` is recompiled with `compiler::compile`, so the analyzer sees exactly the program that collected the data, for example:

```
tracepoint:sched:sched_process_exec /comm == "curl" && uid == 0/ { printf("%s %d %d %s\n", strftime("%s", nsecs), pid, uid, comm); }
```

From it the analyzer builds a **box** describing what the recording could have logged:

1. **Column mapping comes from the `printf`.** Argument *i* is log column *i* (`time pid user name`). A bpftrace variable printed bare (`pid`, `uid`, `comm`) is that column.
2. **Each `var == literal` conjunct of the filter pins that column to that value.** A filter on a variable that isn't printed bare tells it nothing. For example, `RECORD ... WHERE time = X` compiles to `nsecs == X`, and the logged time is `strftime(nsecs)`, so that conjunct is ignored. If a filter has `||`, `!`, parentheses or comparisons, the whole filter is ignored.
3. **The kernel's limits are applied.** `comm` holds 15 bytes, so a pinned name is cut to 15 bytes. A pinned pid or uid above `u32::MAX` can never be logged, and neither can two different pins on one column, so either one makes the box empty.
4. **The time window is `[start − 300 s, end + 300 s]`.** It is padded because bpftrace converts boot time to wall time on its own. An unfinished recording has no upper bound.

The `SELECT` is a conjunction of `column = value`. A box is a product of per-column sets, so the `SELECT` can match a box exactly when every column can match. Each column is checked against the interpreter's own rules:

| column | the interpreter compares | so the analyzer checks |
|---|---|---|
| `name` | logged comm text | value ≤ 15 bytes, equals the pinned name |
| `pid` | `pid.to_string()` | value is a canonical u32 (`'042'` never matches), equals the pin |
| `user` | uid turned into a name via `/etc/passwd` | the pinned uid's name is the value; with no pin, some uid is shown as the value |
| `time` | unix seconds as text | canonical u64, inside the window |

A `SELECT` that contradicts itself (`name = 'a' AND name = 'b'`, a 16-byte name, `pid = 'x'`, a user no uid is shown as) is skipped whatever was recorded.

The answer is **Skip** only if every recording is ruled out, and the message lists why for each one:

```
sysql> SELECT pid FROM processes WHERE name = 'ssh' AND user = 'daemon'
● answered without reading events.log, no recording could have kept a matching row:
  #1 RECORD processes WHERE user = 'root' FOR 100: kept only user = uid 0 (shown as 'root')
  #2 RECORD processes WHERE name = 'curl' FOR 100: kept only name = 'curl'
  #3 RECORD processes WHERE name = 'date' FOR 600: kept only name = 'date'
```

## What a Skip relies on

A Skip is only sound if `history.txt` accounts for every row in `events.log`. The recorder used to write the history line only after a successful run, so a recording that was interrupted (Ctrl-C) or whose bpftrace failed left rows nobody could explain. The recorder now:

- writes an **unfinished line** `start - RECORD ...` just before the first row of a recording reaches the log, and a finished line `start end RECORD ...` when bpftrace exits, including when it fails after logging rows. When reading the history, a finished line cancels its unfinished one. An unfinished line that remains (killed mid-recording, or still running in another shell) is treated as running until now.
- turns newlines in the statement into spaces, so one recording is always one history line.

`main.rs` also feeds the analyzer an "unknown, kept everything" collection for any history line it cannot parse, and for a non-empty `events.log` with no history at all. Both force a Run.

Assumptions it does not check:

- `/etc/passwd` hasn't changed since recording. Names in `RECORD ... WHERE user = 'alice'` are resolved again when the analyzer recompiles them.
- Each line of `events.log` is one event. A program name containing a newline could inject a fake row; that is a recorder issue, not modelled here.
- `events.log` and `history.txt` are changed only by SysQL. Logs written by an older SysQL alongside a newer, non-empty history are not detected.

## Evidence

`cargo test` runs 19 analyzer tests. One is a randomized soundness check: random recordings, the rows a kernel filter would have let through them, and 10,000 random queries. Every Skip is checked against the interpreter's actual answer.

```
10000 queries: 5955 skipped (all sound), 1249 run that came back empty
```

So about 60% of the queries were answered without the interpreter, with no Skip ever wrong. About 12% ran the interpreter and got nothing back: that is the over-approximation.

Release build on a Mac with a 200,000-row `events.log`:

| query | verdict | time |
|---|---|---|
| `... WHERE name = 'ssh' AND user = 'daemon'` | Skip (each recording ruled out) | ~0.00 s |
| `... WHERE time = <before any recording>` | Skip (time windows) | ~0.00 s |
| `... WHERE name = 'ssh'` (one recording kept all names) | Run | ~4.4 s |

The analyzer's cost depends on the number of recordings, not on the size of the log. Most of the 4.4 s comes from `recorder::read_log` re-reading `/etc/passwd` once per row, a separate cost that a Skip also avoids.
