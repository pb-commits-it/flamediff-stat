# Holdout corpus

A second recording made after the defaults were frozen, used for every number in the top-level
README. Same workloads, variants, tools and layout as `bench/corpus` (see its README), with
longer runs: `OUT_DIR=$PWD/bench/out/holdout RUNS=20 ROUNDS=3000 PY_ROUNDS=160 bench/record.sh`
(about 3 s per Rust/Go run, 3 s per Python run), converted with `bench/make_corpus.sh`.
1-minute host load was 3 to 6 while it was recorded.
