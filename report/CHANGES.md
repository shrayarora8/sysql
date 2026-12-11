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
