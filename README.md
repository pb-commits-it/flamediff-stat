# flamediff-stat

Tell a real performance regression from profiler noise, one call path at a time.

`flamediff-stat` compares **N baseline runs** with **N candidate runs** of a sampling profiler
(`perf script`, pprof, or folded stacks from py-spy, inferno and `stackcollapse-*`), aligns the
call trees across builds, and tests every call path with a rank test, a false-discovery-rate
correction and a robust effect-size interval. It prints a table, writes JSON, draws a
differential icicle, and exits `1` only when a regression passes every gate. Single self-contained
CLI binary, no server.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/perf-slow10-dark.svg">
  <img alt="Differential icicle: 20 baseline vs 20 candidate perf runs of a Rust workload. The mix function is the regression origin; its 12 callers are tinted, everything else is unchanged." src="assets/perf-slow10-light.svg">
</picture>

*20 vs 20 `perf` runs of `bench/workload-rs`, the candidate doing 10% more mixing rounds. Only
paths that passed every gate are coloured. Drawn by `flamediff-stat compare --svg`.*

## Why

A single-run differential flame graph (`difffolded.pl`, `inferno-diff-folded`, `perf diff`,
`pprof -diff_base`) subtracts two noisy samples. On the recordings below, **all 600 single-run
pairs of the same build showed at least one call path moving by 0.5% of total CPU or more**
(5 to 19 paths per pair on average). Two more problems: the baseline and the candidate are
different builds, so Rust symbol hashes, LLVM `.llvm.N` suffixes and GCC `.cold` / `.part.N`
clones differ and the same function looks removed in one tree and new in the other; and
run-to-run variance (CPU frequency, cache layout, neighbours) is usually larger than within-run
sampling noise.

`flamediff-stat` treats **the run as the unit of observation**, so the spread between runs is
what a change has to beat.

## Quick start

```sh
cargo install --path .

# Record N runs of each build, interleaved (base, head, base, head, ...).
for i in $(seq -w 1 20); do
  perf record -F 999 -g -o base.data -- ./bench-base && perf script --no-inline -i base.data > base-$i.perf
  perf record -F 999 -g -o head.data -- ./bench-head && perf script --no-inline -i head.data > head-$i.perf
done

flamediff-stat compare -b base-*.perf -c head-*.perf --svg diff.svg --json diff.json
echo $?   # 0 = no regression, 1 = regression, 2 = usage or input error
```

Output on the holdout recording (`bench/holdout/perf`, 20 vs 20 runs):

```text
flamediff-stat: 20 baseline vs 20 candidate runs · samples · metric absolute · 19 paths tested
gates: Mann-Whitney U, BH q <= 0.01, Hodges-Lehmann shift >= 0.50% of baseline total, its bootstrap 95% CI excludes 0
total per run: baseline mean 1,882 -> candidate mean 1,998 (+6.17%)

Regressions: 1 origin(s), 12 caller path(s); change = Hodges-Lehmann shift in % of baseline total
             change  relative              95% CI        p        q  path (caller › frame)
  ▲ origin   +5.47%   +11.18%    [+4.78%, +6.09%]   4.1e-8   7.9e-7  fds_workload::hash_tokens › fds_workload::mix
  + 12 caller path(s) changed with these origins (--all lists them)
```

`flamediff-stat aa -r runs/*` splits one set of runs in half many times and counts flagged paths
(each one is a false positive): a quick check of how noisy a benchmark is.
`flamediff-stat fold` prints normalized, canonical folded stacks; frame names holding `;` or
control characters (Go generic shapes, some C++ names) are escaped one-to-one and such output
starts with a `# flamediff-stat folded v1` header that tells the reader to decode them.

## How it decides

For every call path (a root-first prefix of a stack) and every run, the observation is the
path's inclusive weight: samples, perf period, or the pprof value.

1. **Tested family.** Paths whose pooled mean over all runs is at least `--min-weight` (0.5%) of
   the mean run total. The filter ignores group labels, so the rank test stays valid
   (Bourgon, Gentleman & Huber, PNAS 2010).
2. **Test.** Two-sided Mann–Whitney U on mid-ranks. The exact permutation distribution,
   conditional on the observed ties, comes from integer dynamic programming when `N <= 60` (or
   the smaller group has at most 10 runs and `N <= 400`); above that, a normal approximation with
   tie and continuity correction. The exact code is tested against enumeration of every labeling.
3. **Multiplicity.** Benjamini–Hochberg q-values over the tested family (`--fdr by` for
   Benjamini–Yekutieli under arbitrary dependence).
4. **Gates.** A regression needs `q <= --alpha` (0.01), a Hodges–Lehmann shift of at least
   `--min-delta` (0.5% of the baseline mean run total), a bootstrap 95% CI of that shift that
   excludes zero (whole runs resampled within each group, B = 2000, seeded), and a positive mean
   difference. Improvements mirror this. `--max-ci-width` adds a precision gate.
5. **Origin.** Inclusive weights make every caller of a slower function slower too. A flagged
   path is an *origin* when its flagged callees explain less than half of its mean change. This
   is a reading aid, not causal identification.

With 5 runs per side the smallest attainable two-sided p is 2/252 = 0.0079, which cannot reach
q <= 0.01 once a few paths are tested; the tool warns. Use 10 or more runs per side; 20 is
better (see Power).

## Measured results

The tables come from
`cargo run --release --example experiments -- bench/holdout bench/results/holdout.json`
(`bench/results/`) and `bench/results/full-20v20.txt` at commit `4f93dd2`, default settings and a
fixed seed, on profiles recorded by `bench/record.sh` on an 8-core x86_64 Linux machine under
background CPU load. The defaults were
frozen after a pilot on a first recording (`bench/corpus`) and are evaluated here on a second,
independently recorded **holdout** corpus (`bench/holdout`, 20 runs per variant, interleaved).
Run-to-run noise on this host is high: the coefficient of variation of run totals is 12.2%
(perf; one run was 55% slower than the others), 5.1% (pprof) and 6.8% (py-spy).

**A/A: one build, 200 random 10 vs 10 resplits of its 20 runs, per source.** Resplits share runs,
so they are not independent experiments.

| Source | Paths tested per split | Splits with any flagged path | Flagged paths | Single-run diff: pairs with a path moving >= 0.5% |
|---|---:|---:|---:|---:|
| perf (Rust, `cycles:u`) | 19 | 2 / 200 | 24 | 200 / 200 (1,068 paths) |
| pprof (Go, `cpu/nanoseconds`) | 57 | 1 / 200 | 12 | 200 / 200 (3,876 paths) |
| py-spy (CPython 3.12) | 11 | 3 / 200 | 13 | 200 / 200 (1,410 paths) |

6 of 600 resplits (1.0%) flagged something. That is the family-wise rate the test allows at
`alpha = 0.01`, not zero. A post-hoc rerun at `--alpha 0.001`
(`bench/results/holdout-alpha0.001-posthoc.json`) flagged 1 of 600, at a cost in power
(perf, 10 vs 10, below: 76% down to 48.5%).

**Synthetic: 2,000 independent experiments per size** (24 leaf paths, 2,000 samples per run,
lognormal whole-run speed σ = 0.05 and per-path jitter σ = 0.03, Poisson sampling):

| Runs per side | A/A: experiments with any flag (95% CI) | Power: one leaf with 8.8% of samples 10% slower | False-discovery proportion | Coverage of the nominal 95% CI of the population Hodges–Lehmann shift |
|---:|---:|---:|---:|---:|
| 5 | 0 / 2000 (0 to 0.18%) | 0% | – | 91.3% |
| 10 | 15 / 2000 = 0.75% (0.42 to 1.23%) | 3.2% | 16.0% | 95.5% |
| 20 | 9 / 2000 = 0.45% (0.21 to 0.85%) | 25.4% | 1.1% | 95.1% |

The false-discovery proportion counts flagged paths that are neither the slowed leaf nor one of
its callers. At 10 runs per side there are few discoveries and 16% of them are such paths, well
above `alpha`; at 20 runs per side it is 1.1%.

**Power on real injected regressions.** 200 random subsets of the 20 + 20 runs; "found" means
the changed function was flagged as a regression.

| Source | Change in the candidate | Found, 5 vs 5 | Found, 10 vs 10 | 20 vs 20 (`full-20v20.txt`) |
|---|---|---:|---:|---|
| perf | `mix` does 10% more rounds | 0% | 76.0% | origin `mix`: +5.5% of total, CI [+4.8%, +6.1%], q 7.9e-7 |
| perf | `mix` does 3.3% more rounds | 0% | 0% | origins `hash_tokens` +1.7% and `delta_encode` +0.6% (the latter not part of the change) |
| pprof | `mix` does 10% more rounds | 0% | 17.5% | origin `main.mix`: +2.6% of total, CI [+1.8%, +3.5%], q 1.3e-4 |
| py-spy | `mix` does 10% more rounds | 0% | 11.5% | nothing flagged (total +6.9%, not significant) |

In the 200 perf 10 vs 10 subsets with the 10% change, 12 origins other than `mix` were flagged
as well. A 3% change in one function, or anything at 5 runs per side, is below what this host's
noise lets through at these defaults.

**Alignment across builds** (perf, `base` vs `slow10`: separate builds whose crate
disambiguators all differ). With raw symbols 0.008% of the candidate's sample weight falls on a
full call path that also exists in the baseline; after normalization 99.97% does (the 1.4% of
weight with an unsymbolized leaf excluded). Within one build, 1 pair of distinct raw symbols
normalized to the same name (`<alloc::raw_vec::RawVecInner>::finish_grow`).

**Cost** (`bench/results/throughput.txt`): `compare` on 10 + 10 raw `perf script` files
(39.5 MB, 144 call-tree nodes, 24 tested paths, B = 2000) took 0.11 to 0.13 s wall with 7.6 MiB
peak RSS over 5 runs (release build, under background CPU load).

## Inputs

| Format | Detected by | Notes |
|---|---|---|
| Folded stacks | default | `a;b;c 12` per line, `#` comments, non-negative decimal weights; py-spy's empty stacks (` 3`) count as `[unknown]` |
| `perf script` | indented frame lines | default fields or `-F comm,tid,time,period,event,ip,sym,dso[,symoff]`; `--perf-weight period`; one event per file unless `--perf-event`; prefer `--no-inline` (inline-only addresses are mapped back to their function otherwise) |
| pprof | gzip or binary | `profile.proto`, gzip or raw; `--pprof-sample-type cpu` or an index (default: `default_sample_type`, else the last type); checked against `go tool pprof -traces` |

Symbol normalization, each step switchable: `+0x` offsets; Rust legacy and v0 demangling with
hashes and crate disambiguators dropped; C++ demangling with parameters kept so overloads stay
apart; compiler clone suffixes (`.llvm.N`, `.cold`, `.part.N`, `.isra.N`, `.constprop.N`,
`.lto_priv.N`, `[clone .x]`) on native symbols only, so Go names such as `main.cold` survive;
py-spy line numbers. All inputs of one comparison must measure the same unit; duplicate files
and empty profiles are rejected.

## Limits and caveats

- Runs are assumed independent and exchangeable. Interleave baseline and candidate recordings: a
  drift over time that hits one group more than the other is a real difference to this test.
- `--metric absolute` (default) assumes every run does the same work. For fixed-duration runs use
  `--metric share`, which cannot show an overall slowdown and makes one regression lower every
  other share.
- BH controls the FDR under positive dependence, which nested inclusive paths plausibly but not
  provably satisfy; the effect gates only remove BH discoveries, so the FDR statement applies to
  the BH set. `--fdr by` holds under any dependence.
- Rust legacy mangling encodes generic instantiations only in the hash, so dropping it merges
  them; `--keep-hashes` keeps them apart (v0 mangling keeps generics in the name).
- A package-level Go function literally named `cold`, profiled through `perf` rather than pprof,
  is shown under its package name; use `--keep-suffixes`.
- `perf script` side-band records (`--show-lost-events`, `--show-task-events`) are recognized by
  the record type after the `time:` field; keep the time field in such captures.
- Resource bounds (`--max-input-bytes`, `--max-decompressed-bytes`, `--max-stack-depth`,
  `--max-unique-frames`, `--max-tree-nodes`, `--max-runs-per-side`, `--max-bootstrap-work`) turn
  hostile or accidental inputs into an error with exit code 2.

## Reproduce

```sh
scripts/verify.sh       # fmt, clippy on 1.85.0 and stable, tests, release build, SVG checks
scripts/security.sh     # gitleaks (history and tree), cargo audit, npm audit, static checks
OUT_DIR=$PWD/bench/out/holdout ROUNDS=3000 PY_ROUNDS=160 bench/record.sh   # Docker
DST=$PWD/bench/holdout SRC=$PWD/bench/out/holdout/corpus bench/make_corpus.sh
cargo run --release --example experiments -- bench/holdout bench/results/holdout.json
bench/throughput.sh     # reads the raw perf files under bench/out/holdout
bench/make_assets.sh    # the figures in assets/
CHROME_DIR=/opt/google/chrome NODE_DIR=/path/to/node tools/ui/container.sh out/   # axe, Lighthouse, fonts
```

Default release builds link dynamically against the host `libc`; for a static Linux binary,
target `musl` (`rustup target add x86_64-unknown-linux-musl && cargo build --release --locked --target x86_64-unknown-linux-musl`).

To strip local source and Cargo registry paths when building a release binary outside
`scripts/verify.sh`:

```sh
RUSTFLAGS="--remap-path-prefix=${HOME}=/build --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$PWD=/src" \
  cargo build --locked --release
strings target/release/flamediff-stat | grep -c /home/   # expect 0
```

`bench/corpus/README.md` describes the recordings. The embedded font is a subset of IBM Plex Mono
(SIL OFL 1.1, `assets/fonts`).

## License

MIT
