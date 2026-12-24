# Recorded profile corpus

Real profiles of the three workloads in `bench/workload-{rs,go,py}`, recorded by
`bench/record.sh` and converted by `bench/make_corpus.sh`. Each source has 20 runs of each
variant, recorded interleaved (`base`, `slow3`, `slow10`, `base`, ...):

| Variant | Change |
|---|---|
| `base` | `hash_tokens` / `hashTokens` runs 30 mixing rounds per token |
| `slow3` | 31 rounds (+3.3% work in `mix`) |
| `slow10` | 33 rounds (+10% work in `mix`) |

| Source | Files | Recorder | Unit |
|---|---|---|---|
| `perf/` | `<variant>-NN.folded` | perf 6.8.12, `perf record -F 999 -e cycles:u --call-graph dwarf,16384`, `perf script --no-inline`, inside `ubuntu:24.04` with `CAP_PERFMON` | samples |
| `pprof/` | `<variant>-NN.pb.gz` (as written) | Go 1.24.13 `runtime/pprof`, 497 Hz | `cpu/nanoseconds` |
| `pyspy/` | `<variant>-NN.folded` | py-spy 0.4.1 `record -r 250 -f raw`, CPython 3.12 | samples |

The Rust variants are separate builds (`--features slow3|slow10`), so every symbol's mangling hash
and crate disambiguator differs between `base` and the candidates. perf folded files keep the
symbols exactly as recorded (v0-mangled, with crate disambiguators); only perf's `+0x..`
instruction offsets were removed, because they turn every sampled address into its own frame.
py-spy files keep line numbers. Recorded on one AMD Ryzen 7 9700X (8 cores), Linux 7.0, while other
jobs were running (1-minute load 13–26 during recording).
