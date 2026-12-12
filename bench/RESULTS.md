# Benchmark: SysQL vs osquery

**Question:** what does it cost to record "every time a certain program runs" on a machine that is starting lots of programs, and does each tool keep the complete history?

## Setup

| | |
|---|---|
| machine | Lima VM on an M-series Mac: Ubuntu, Linux 7.0, 4 CPUs, 4 GB RAM |
| workload | `workload.sh N K [RATE]` starts N programs. Every K-th is `/bin/date` (the target), the rest are `/bin/true`. Without RATE it starts them as fast as it can (about 3,500 per second); with RATE it paces them |
| SysQL filtered | `RECORD processes WHERE name = 'date' FOR ...` |
| SysQL unfiltered | `RECORD processes FOR ...` (record everything, filter later) |
| osquery | osquery 5.24.1, audit mode, `process_events` table, with its audit queue and event cap raised so it has its best chance (`run_osquery.sh`) |
| recording CPU | CPU time of the recording processes (all threads) from just before the workload until a few seconds after it, read in nanoseconds from `/proc/<pid>/task/*/schedstat` |
| start-up CPU | CPU used before recording began. For SysQL this is bpftrace compiling and loading the filter, paid once per RECORD. For osquery it is the daemon starting, paid once |
| complete? | target runs found vs target runs started |
| runs | 3 per setting, tools interleaved, median reported. Raw data in `results.csv` |

osquery's eBPF mode (`bpf_process_events`) failed to process exec events on this kernel ("Failed to process one or more events from the following tracers: 149"), so audit mode was used. Audit mode is osquery's standard way to record processes on Linux.

## 1. Size: 1% of programs are the target, started as fast as possible

| program starts | SysQL filtered | SysQL unfiltered | osquery | osquery ÷ SysQL filtered | target found: SysQL / osquery |
|---|---|---|---|---|---|
| 100 | 0.005 s | 0.008 s | 0.021 s | 4x | 1/1 · 1/1 |
| 1,000 | 0.006 s | 0.026 s | 0.080 s | 14x | 10/10 · 10/10 |
| 10,000 | 0.011 s | 0.206 s | 0.655 s | 62x | 100/100 · 88–100/100 |
| 50,000 | 0.035 s | 1.057 s | 1.035 s | 29x | 500/500 · 152–177/500 |
| 100,000 | 0.063 s | 2.082 s | 3.798 s | 61x | 1000/1000 · 453–753/1000 |

At 50,000 and 100,000 osquery's CPU is lower than it would be, because it only processed the 30–60% of events it managed to receive.

**Counting start-up too** (one recording session, start to finish):

| program starts | SysQL filtered | osquery | cheaper |
|---|---|---|---|
| 100 | 0.16 s | 0.07 s | osquery, 2.5x |
| 1,000 | 0.13 s | 0.11 s | about even |
| 10,000 | 0.11 s | 0.69 s | SysQL, 6x |
| 100,000 | 0.19 s | 3.85 s | SysQL, 20x |

## 2. How much the filter throws away: 10,000 starts

| share that is the target | SysQL filtered | osquery | osquery ÷ SysQL |
|---|---|---|---|
| 0.1% | 0.006 s | 0.518 s | 84x |
| 1% | 0.011 s | 0.655 s | 62x |
| 10% | 0.029 s | 0.573 s | 20x |
| 50% | 0.117 s | 0.528 s | 4.5x |
| 100% (the filter keeps everything) | 0.222 s | 0.542 s | 2.4x |

At 100% the filter cannot help, so the remaining 2.4x comes from SysQL doing less work per event (4 fields vs osquery's ~20).

## 3. Steady load: 10,000 starts at about 370 per second

| | recording CPU | target found |
|---|---|---|
| SysQL filtered | 0.039 s | 100/100 |
| SysQL unfiltered | 0.566 s | 100/100 |
| osquery | 1.087 s | 100/100 |

## 4. Idle: 30 seconds, nothing happening

| | CPU |
|---|---|
| SysQL | 0.042 s |
| osquery | 0.068 s |

## 5. Memory (peak)

SysQL: 168–170 MB at every size, almost all of it bpftrace's built-in compiler, held only while a recording runs. osquery: 124 MB idle, growing to 262 MB at 100,000 starts.

## 6. When osquery loses events (`why_drops.sh`)

osquery and SysQL unfiltered recorded the same workload at the same time, so SysQL's count is the ground truth.

| workload | osquery kept |
|---|---|
| 500 / 1,000 / 2,000 / 5,000 / 10,000 starts in one burst (~3,500/s) | 99.9% |
| 10,000 starts paced at 370 / 650 / 1,200 / 1,500 per second | 99.9% |
| 20,000 in one burst | 75.9% |
| 50,000 in one burst | 66% (still 66% after waiting 60 s, so the events were gone, not late) |

- osquery keeps the complete history under normal load. It only loses events when heavy load lasts for more than a few seconds.
- It is not short of CPU: its busiest thread (`AuditdNetlinkReader`) stayed under 10% of one core while losing events.
- The kernel reported audit records it could not deliver: 188,796 of them during the 50,000 run (`kauditd_printk_skb ... callbacks suppressed` in `dmesg`). osquery takes records off the kernel's audit queue more slowly than they arrive during a long burst, the queue fills, and the kernel discards the rest.
- SysQL kept every event in every run, filtered or not. Its path out of the kernel (eBPF buffer, bpftrace, a pipe) handled the full burst rate.

## 7. The CI story (`ci_story.sh`, 3 runs, median)

The use case. A CI job runs a build. An attacker has added one line that sends secrets out with
`curl`, as in the Codecov attack (2021, unnoticed for 2 months) and tj-actions (March 2025,
23,000+ repositories, caught because something noticed an unexpected outbound connection).
The person who owns the CI machine runs, next to every job:

```
RECORD processes WHERE name = 'curl' FOR 3600
RECORD COUNT(*) FROM processes GROUP BY name FOR 3600
```

The first keeps a row for every curl. The second keeps only how many times each program ran,
which is a fingerprint of the job: a new name in it, or a jump in a count, means the build changed.

The stand-in job runs 20 curls (to a closed local port) among other programs.
"normal" is 10,000 program starts, "busy" is 100,000 (a big build with many short commands).

| job | watcher | CPU used by the watcher | job time | curls found | `true` counted |
|---|---|---|---|---|---|
| normal | nobody | - | 26.88 s | - | - |
| normal | SysQL, `WHERE name = 'curl'` | 0.039 s | 27.15 s | 20/20 | - |
| normal | SysQL, `COUNT(*) GROUP BY name` | 0.028 s | 26.88 s | 20/20 | 9,980/9,980 |
| normal | osquery | 1.090 s | 27.18 s | 20/20 | 9,980/9,980 |
| busy | nobody | - | 22.99 s | - | - |
| busy | SysQL, `WHERE name = 'curl'` | 0.019 s | 22.86 s | 20/20 | - |
| busy | SysQL, `COUNT(*) GROUP BY name` | 0.025 s | 22.29 s | 20/20 | 99,980/99,980 |
| busy | osquery | 3.410 s | 25.33 s | **9/20** (1, 9, 16) | 49,503/99,980 |
| busy | osquery, watchdog off | 2.824 s | 24.59 s | **8/20** (7, 8, 13) | 42,777/99,980 |

- SysQL caught every curl in every run and counted every program exactly. osquery used 28 to 180
  times more CPU, and on the busy job it missed about half the curls. In a real attack, a missed
  curl is the one line that mattered.
- Turning osquery's watchdog off doesn't fix it, so the loss isn't osquery killing itself. It's the
  kernel's audit queue overflowing (section 6), which Red Hat and AWS both document.
- The job takes the same time with or without SysQL (the differences are noise, under 3%). With
  osquery the busy job was about 10% slower.
- The count rows show the second idea: 100,000 program starts, and only the 5 or so lines of
  totals ever leave the kernel, yet the totals are exact.

## 8. Query speed (`query_speed.sh`, median of 10 after 1 warm-up)

Both tools record the same job (N program starts, 20 of them curl, at a rate where osquery keeps
everything, so both have the same data), then answer the same three questions:

- Q1 "did curl run, when, and as whom": `SELECT time, pid, user FROM processes WHERE name = 'curl'`
- Q2 "what ran most": `SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC LIMIT 5`
- Q3 Q1 for an hour before recording started (the answer is empty)

SysQL answers from two folders: one that recorded everything, one that recorded
`WHERE name = 'curl'`. osquery is asked the same questions in its own SQL on `process_events`.

| events | question | SysQL, filtered recording | SysQL, everything recorded | osquery |
|---|---|---|---|---|
| 10,000 | Q1 | 1.2 ms | 2.4 ms | 335 ms |
| 10,000 | Q2 | - | 3.3 ms | 337 ms |
| 10,000 | Q3 | 1.0 ms (skipped) | 0.7 ms (skipped) | 337 ms |
| 100,000 | Q1 | 1.2 ms | 15.6 ms | 1,141 ms |
| 100,000 | Q2 | - | 17.0 ms | 1,084 ms |
| 100,000 | Q3 | 1.1 ms (skipped) | 0.7 ms (skipped) | 1,074 ms |

Start-up alone (a question that touches no data): SysQL 0.7 to 1.4 ms, osquery 247 ms.
Taking start-up away, at 100,000 events osquery still needs 827 to 895 ms per question and SysQL
15 to 16 ms on the full log, so the gap isn't just start-up. Every answer was the same in both tools
(20 curls, the same top 5 counts, nothing for Q3). The answers are in `query_speed_answers_*.txt`.

Why a plain file beats a database here:

1. osquery orders its stored events by time. Q1 and Q2 are about the program name, so it reads
   every event anyway and builds a 20-column row for each before SQL filters it. SysQL reads short
   4-column lines.
2. With a filtered recording there is nothing to search: the filter was compiled into the kernel
   probe, so the log only ever held the 20 curls. That's 1.2 ms at any size.
3. Q3 isn't searched at all. The analyzer reads the history, sees that no recording ran an hour
   earlier, and answers empty without opening the log. osquery has to search to find out.

A file scan grows with the log, so at tens of millions of rows an index would start to win.

## What this shows

1. **Recording something specific costs SysQL 4x to 84x less CPU than osquery**, growing with how busy the machine is and how much the filter throws away.
2. **The filter is the reason.** SysQL filtered vs unfiltered is the same code with one change, and the gap matches the share of events thrown away in the kernel.
3. **For very small recordings osquery is cheaper overall,** because SysQL pays about 0.1 s of start-up per RECORD. Above about 1,000 program starts per recording, SysQL is cheaper even counting start-up.
4. **Under sustained heavy load osquery's history becomes incomplete without any warning;** SysQL's did not.

## Caveats

- One small VM and a synthetic workload (`/bin/true` in a loop). A real workload (a large build) and a longer run on a bigger machine are next.
- osquery stores about 20 fields per event and SysQL stores 4. Section 2's 100% row shows how much of the gap comes from that.
- How much each tool slows the workload down was within the VM's run-to-run noise (about 5%), so it is not reported as a result. Baselines without any recording: 0.05 / 0.23 / 2.29 / 12.04 / 24.34 s for 100 / 1k / 10k / 50k / 100k starts.
- The CI job is a stand-in (curl to a closed local port among `/bin/true` and `/bin/date`), not a real build.
- The CPU for `RECORD COUNT(*)` doesn't include bpftrace printing the totals when it exits. That's a few lines, so it's small.
- For query speed, osquery is restarted with auditing off before the questions are timed, on the same database. Otherwise the questions themselves (which start programs) would add events to what it is searching. We checked the data stays frozen: 50 `true` runs stayed 50.
- osquery stores full paths and follows links (`/bin/true` is stored as `/usr/bin/gnutrue`), so its questions use paths.
- A tracer left over from earlier testing (a `bpftrace` on every program start) was running in the VM during sections 1 to 6. It costs every tool the same small amount per program start and isn't counted in anyone's CPU. It was stopped before sections 7 and 8.
- The first run of section 8 at 100,000 events recorded for too short a time (the job ran slower than planned), so SysQL saw 16 of the 20 curls. The recording time was made longer and section 8 was rerun. These are the rerun's numbers.

## Rerun it (inside the Linux VM, from the repo folder)

```bash
cargo build --release --target-dir ~/sysql-target
```

```bash
bench/run_all.sh
```

Single runs:

```bash
bench/run_sysql.sh filtered 10000 100
```

```bash
bench/run_osquery.sh 10000 100
```

```bash
bench/why_drops.sh 20000
```

Step 4 (about 40 minutes):

```bash
bench/run_step4.sh
```

`run_sysql.sh` expects the binary at `~/sysql-target/release/sysql`. The osquery scripts need osquery installed (`osquery_5.24.1-1.linux_arm64.deb` from github.com/osquery/osquery/releases).
