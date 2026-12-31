//! Argument parsing and subcommand dispatch. Exit codes: 0 ok / no regression, 1 regression,
//! 2 usage or input error.

use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{Args, Parser, Subcommand, ValueEnum};

use flamediff_stat::multi::{
    AttributionTree, MetricChannel, MultiCompareOptions, compare_multi, infer_metric_kind,
};
use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::parse::perf::{self, PerfOptions, PerfWeight};
use flamediff_stat::parse::pprof::{self, PprofOptions, SampleTypeSelect};
use flamediff_stat::report::{GateMode, GatePolicy};
use flamediff_stat::sarif::{self, SarifOptions};
use flamediff_stat::stats::{CiMethod, Fdr, Rng};
use flamediff_stat::{
    CompareOptions, Error, Format, FrameTable, Limits, Metric, ParseOptions, Profile, Verdict,
    compare, fold, parse_profile_reader, report, svg,
};

#[derive(Parser, Debug)]
#[command(
    name = "flamediff-stat",
    version,
    about = "Statistical differential flame graphs: compare N baseline vs N candidate profiles and \
             flag only call paths that changed beyond run-to-run noise.",
    after_help = "Exit status: 0 = no regression (or command succeeded), 1 = at least one regression \
                  passed every gate, 2 = usage or input error."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Compare baseline runs with candidate runs and report paths that changed beyond noise.
    Compare(CompareArgs),
    /// Multi-metric comparison across CPU, allocation, off-CPU switch, or custom channels.
    /// Recommendation: pass `--fdr by` for multi-metric CI gating because cross-metric tradeoffs
    /// can violate BH's positive-dependence (PRDS) assumption.
    Multi(MultiArgs),
    /// A/A self-check: split one set of runs in half many times; every flagged path is a false positive.
    Aa(AaArgs),
    /// Parse and normalize profiles, print their sum as canonical folded stacks.
    Fold(FoldArgs),
}

#[derive(Args, Debug)]
struct CompareArgs {
    /// Baseline runs (one profile per run).
    #[arg(short, long, required = true, num_args = 1.., value_name = "FILE")]
    baseline: Vec<PathBuf>,
    /// Candidate runs (one profile per run).
    #[arg(short, long, required = true, num_args = 1.., value_name = "FILE")]
    candidate: Vec<PathBuf>,
    #[command(flatten)]
    stats: StatsArgs,
    /// Rows per section in the terminal table.
    #[arg(long, default_value_t = 25, value_name = "N")]
    top: usize,
    /// Also list caller paths that changed only because an origin below them did.
    #[arg(long)]
    all: bool,
    /// Print the self-vs-callee call-path attribution table after the summary.
    #[arg(long)]
    attribution: bool,
    /// Write the JSON report here (`-` for stdout, which replaces the table).
    #[arg(long, value_name = "PATH")]
    json: Option<PathBuf>,
    /// JSON schema version: 1 (v0.1 compatible default) or 2 (adds gate, stability, attribution).
    #[arg(long, default_value_t = 1, value_name = "1|2")]
    json_schema: u8,
    /// Write an OASIS SARIF 2.1.0 findings report here (`-` for stdout).
    #[arg(long, value_name = "PATH")]
    sarif: Option<PathBuf>,
    /// Optional relative repository artifact URI attached as SARIF physicalLocation (required by
    /// GitHub Code Scanning to display alerts).
    #[arg(long, value_name = "URI")]
    sarif_artifact_uri: Option<String>,
    /// Write a differential SVG here.
    #[arg(long, value_name = "PATH")]
    svg: Option<PathBuf>,
    /// SVG vertical layout: icicle (root at top, default) or flamegraph (root at bottom).
    #[arg(long, value_enum, default_value = "icicle")]
    layout: LayoutArg,
    /// SVG colours: light, dark, or auto (follows the viewer's colour scheme).
    #[arg(long, value_enum, default_value = "auto")]
    theme: ThemeArg,
    #[command(flatten)]
    gate: GateArgs,
    #[command(flatten)]
    input: InputArgs,
}

#[derive(Args, Debug)]
struct MultiArgs {
    /// Baseline multi-metric profiles (pprof with multiple sample types or perf with multiple events).
    #[arg(short, long, num_args = 1.., value_name = "FILE")]
    baseline: Vec<PathBuf>,
    /// Candidate multi-metric profiles (pprof or perf).
    #[arg(short, long, num_args = 1.., value_name = "FILE")]
    candidate: Vec<PathBuf>,
    /// Comma-separated pprof sample types (by name or index) to extract from `-b`/`-c`.
    #[arg(long, value_name = "CSV")]
    pprof_sample_types: Option<String>,
    /// Comma-separated perf event names to extract from `-b`/`-c`.
    #[arg(long, value_name = "CSV")]
    perf_events: Option<String>,
    /// Extract every sample type (pprof) or event (perf) present in `-b`/`-c`.
    #[arg(long)]
    all_metrics: bool,
    /// Per-channel baseline input (`NAME=PATH`), repeatable across channels and runs.
    #[arg(long = "baseline-channel", value_name = "NAME=PATH")]
    baseline_channel: Vec<String>,
    /// Per-channel candidate input (`NAME=PATH`), repeatable across channels and runs.
    #[arg(long = "candidate-channel", value_name = "NAME=PATH")]
    candidate_channel: Vec<String>,
    /// Disable global FDR pooling across channels (use independent per-channel FDR instead).
    #[arg(long)]
    no_global_fdr: bool,
    #[command(flatten)]
    stats: StatsArgs,
    /// Rows per section in the terminal table.
    #[arg(long, default_value_t = 25, value_name = "N")]
    top: usize,
    /// Also list caller paths that changed only because an origin below them did.
    #[arg(long)]
    all: bool,
    /// Write the schema-2 multi-metric JSON report here (`-` for stdout).
    #[arg(long, value_name = "PATH")]
    json: Option<PathBuf>,
    /// Write an OASIS SARIF 2.1.0 findings report here (`-` for stdout).
    #[arg(long, value_name = "PATH")]
    sarif: Option<PathBuf>,
    /// Optional relative repository artifact URI attached as SARIF physicalLocation (required by
    /// GitHub Code Scanning to display alerts).
    #[arg(long, value_name = "URI")]
    sarif_artifact_uri: Option<String>,
    #[command(flatten)]
    gate: GateArgs,
    #[command(flatten)]
    input: InputArgs,
}

#[derive(Args, Debug)]
struct GateArgs {
    /// Gate mode: any-regression (default) or origins-only. Without --max-total-regression, both
    /// modes produce identical exit codes and differ only in reasons[] and the total-regression
    /// term (origins-only sums only outermost regression origins so nested origins are never
    /// double-counted).
    #[arg(long, value_enum, default_value = "any-regression")]
    gate_mode: GateModeArg,
    /// Exit 1 when the gate status is inconclusive (low power, boundary ambiguity, or stability
    /// demotion) instead of 0.
    #[arg(long)]
    fail_on_inconclusive: bool,
    /// Fail when the lower CI bound of total regression (root in any-regression, or sum of
    /// outermost regression origins in origins-only) exceeds this fraction of baseline mean total.
    /// Applied independently per channel in `multi`; disallowed with `--metric share`.
    #[arg(long, value_parser = fraction, value_name = "FRACTION")]
    max_total_regression: Option<f64>,
}

impl GateArgs {
    fn policy(&self) -> GatePolicy {
        GatePolicy {
            mode: match self.gate_mode {
                GateModeArg::AnyRegression => GateMode::AnyRegression,
                GateModeArg::OriginsOnly => GateMode::OriginsOnly,
            },
            fail_on_inconclusive: self.fail_on_inconclusive,
            max_total_regression: self.max_total_regression,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum LayoutArg {
    Icicle,
    Flamegraph,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum GateModeArg {
    AnyRegression,
    OriginsOnly,
}

#[derive(Args, Debug)]
struct AaArgs {
    /// Repeated runs of one build.
    #[arg(short, long, required = true, num_args = 4.., value_name = "FILE")]
    runs: Vec<PathBuf>,
    /// Number of random half/half splits.
    #[arg(long, default_value_t = 100, value_name = "K")]
    splits: u32,
    #[command(flatten)]
    stats: StatsArgs,
    #[command(flatten)]
    input: InputArgs,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ThemeArg {
    Light,
    Dark,
    Auto,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum MetricArg {
    Absolute,
    Share,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum FdrArg {
    Bh,
    By,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CiMethodArg {
    Percentile,
    Bca,
}

/// Parse `0.5%` or `0.005`.
fn fraction(s: &str) -> Result<f64, String> {
    let (num, scale) = match s.strip_suffix('%') {
        Some(n) => (n, 100.0),
        None => (s, 1.0),
    };
    let v: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("{s:?} is not a number or percentage"))?;
    let v = v / scale;
    if !(0.0..=1.0).contains(&v) || !v.is_finite() {
        return Err(format!("{s:?} must be between 0 and 1 (0% and 100%)"));
    }
    Ok(v)
}

#[derive(Args, Debug)]
struct StatsArgs {
    /// FDR level for q-values.
    #[arg(long, default_value_t = 0.01)]
    alpha: f64,
    /// Multiple-testing correction: Benjamini-Hochberg or Benjamini-Yekutieli (any dependence).
    #[arg(long, value_enum, default_value = "bh")]
    fdr: FdrArg,
    /// What one observation is: weight per run (fixed-work runs), or share of the run total
    /// (fixed-duration runs).
    #[arg(long, value_enum, default_value = "absolute")]
    metric: MetricArg,
    /// Test only paths whose pooled mean is at least this share of the mean run total.
    #[arg(long, default_value = "0.5%", value_parser = fraction, value_name = "FRACTION")]
    min_weight: f64,
    /// Report only changes of at least this share of the baseline mean run total.
    #[arg(long, default_value = "0.5%", value_parser = fraction, value_name = "FRACTION")]
    min_delta: f64,
    /// Report only changes whose CI is at most this wide (share of the baseline mean run total).
    #[arg(long, value_parser = fraction, value_name = "FRACTION")]
    max_ci_width: Option<f64>,
    /// Bootstrap resamples per tested path.
    #[arg(long, default_value_t = 2000, value_name = "B")]
    bootstrap: u32,
    /// Bootstrap CI level.
    #[arg(long, default_value_t = 0.95, value_name = "LEVEL")]
    ci_level: f64,
    /// Bootstrap CI method: percentile (default) or bca (bias-corrected and accelerated).
    #[arg(long, value_enum, default_value = "percentile")]
    ci_method: CiMethodArg,
    /// Demote flagged paths whose verdict depends on a single influential run.
    #[arg(long)]
    require_stable: bool,
    /// Seed for bootstrap resampling (and A/A splits).
    #[arg(long, default_value_t = 0)]
    seed: u64,
    /// Maximum call-tree nodes.
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_tree_nodes)]
    max_tree_nodes: usize,
    /// Maximum runs per side.
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_runs_per_side)]
    max_runs_per_side: usize,
    /// Maximum bootstrap work (resamples x tested paths x (run pairs + runs)).
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_bootstrap_work)]
    max_bootstrap_work: u64,
    /// Maximum call-tree nodes x runs (8 bytes each).
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_matrix_cells)]
    max_matrix_cells: u64,
    /// Maximum bytes of a JSON or SVG report.
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_output_bytes)]
    max_output_bytes: u64,
}

impl StatsArgs {
    fn options(&self, limits: &Limits) -> CompareOptions {
        CompareOptions {
            alpha: self.alpha,
            min_weight: self.min_weight,
            min_delta: self.min_delta,
            max_ci_width: self.max_ci_width,
            bootstrap: self.bootstrap,
            ci_level: self.ci_level,
            ci_method: match self.ci_method {
                CiMethodArg::Percentile => CiMethod::Percentile,
                CiMethodArg::Bca => CiMethod::Bca,
            },
            require_stable: self.require_stable,
            seed: self.seed,
            metric: match self.metric {
                MetricArg::Absolute => Metric::Absolute,
                MetricArg::Share => Metric::Share,
            },
            fdr: match self.fdr {
                FdrArg::Bh => Fdr::Bh,
                FdrArg::By => Fdr::By,
            },
            limits: Limits {
                max_tree_nodes: self.max_tree_nodes,
                max_runs_per_side: self.max_runs_per_side,
                max_bootstrap_work: self.max_bootstrap_work,
                max_matrix_cells: self.max_matrix_cells,
                max_output_bytes: self.max_output_bytes,
                ..limits.clone()
            },
        }
    }
}

#[derive(Args, Debug)]
struct FoldArgs {
    /// Profiles to read (folded stacks, perf script text or pprof).
    #[arg(required = true)]
    files: Vec<PathBuf>,
    #[command(flatten)]
    input: InputArgs,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum FormatArg {
    Auto,
    Collapsed,
    Perf,
    Pprof,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum PerfWeightArg {
    Samples,
    Period,
}

#[derive(Args, Debug)]
struct InputArgs {
    /// Input format.
    #[arg(long, value_enum, default_value = "auto")]
    format: FormatArg,
    /// Use frame names exactly as written (turns off every normalization step).
    #[arg(long)]
    no_normalize: bool,
    /// Do not demangle Rust/C++ symbols.
    #[arg(long)]
    no_demangle: bool,
    /// Keep Rust `::h<hash>` suffixes and v0 crate disambiguators.
    #[arg(long)]
    keep_hashes: bool,
    /// Keep compiler clone suffixes (`.cold`, `.part.N`, `.llvm.N`, ...).
    #[arg(long)]
    keep_suffixes: bool,
    /// Keep `+0x..` offsets.
    #[arg(long)]
    keep_offsets: bool,
    /// Keep py-spy `:line` numbers.
    #[arg(long)]
    keep_lines: bool,
    /// Unit label for folded inputs.
    #[arg(long, value_name = "NAME")]
    unit: Option<String>,
    /// perf: weight each sample by 1 (`samples`) or by its period (`period`).
    #[arg(long, value_enum, default_value = "samples")]
    perf_weight: PerfWeightArg,
    /// perf: keep only samples of this event (required when a file mixes events).
    #[arg(long, value_name = "EVENT")]
    perf_event: Option<String>,
    /// perf: do not put the command name at the root of each stack.
    #[arg(long)]
    perf_no_comm: bool,
    /// perf: keep every inlined frame line (default: one frame per address).
    #[arg(long)]
    perf_keep_inlined: bool,
    /// pprof: sample type by name (e.g. `cpu`) or index (default: default_sample_type, else last).
    #[arg(long, value_name = "NAME|INDEX")]
    pprof_sample_type: Option<String>,
    /// Maximum decoded pprof elements per file (samples, values, ids, lines, functions, strings).
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_pprof_elements)]
    max_pprof_elements: u64,
    /// Maximum bytes after decompressing one gzip input.
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_decompressed_bytes)]
    max_decompressed_bytes: u64,
    /// Maximum bytes read from one input.
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_input_bytes)]
    max_input_bytes: u64,
    /// Maximum bytes in a single text line (or pprof string_table entry).
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_line_bytes)]
    max_line_bytes: usize,
    /// Maximum bytes read across all inputs.
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_total_input_bytes)]
    max_total_input_bytes: u64,
    /// Maximum frames per stack.
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_stack_depth)]
    max_stack_depth: usize,
    /// Maximum distinct frame names.
    #[arg(long, value_name = "N", default_value_t = Limits::default().max_unique_frames)]
    max_unique_frames: usize,
}

impl InputArgs {
    fn normalize(&self) -> NormalizeOptions {
        if self.no_normalize {
            return NormalizeOptions::none();
        }
        NormalizeOptions {
            strip_offsets: !self.keep_offsets,
            demangle: !self.no_demangle,
            strip_hashes: !self.keep_hashes,
            strip_suffixes: !self.keep_suffixes,
            strip_lines: !self.keep_lines,
        }
    }

    fn format(&self) -> Option<Format> {
        match self.format {
            FormatArg::Auto => None,
            FormatArg::Collapsed => Some(Format::Collapsed),
            FormatArg::Perf => Some(Format::PerfScript),
            FormatArg::Pprof => Some(Format::Pprof),
        }
    }

    fn parse_options(&self) -> ParseOptions {
        let limits = Limits {
            max_input_bytes: self.max_input_bytes,
            max_line_bytes: self.max_line_bytes,
            max_total_input_bytes: self.max_total_input_bytes,
            max_stack_depth: self.max_stack_depth,
            max_unique_frames: self.max_unique_frames,
            max_decompressed_bytes: self.max_decompressed_bytes,
            max_pprof_elements: self.max_pprof_elements,
            ..Limits::default()
        };
        let perf = PerfOptions {
            weight: match self.perf_weight {
                PerfWeightArg::Samples => PerfWeight::Samples,
                PerfWeightArg::Period => PerfWeight::Period,
            },
            event: self.perf_event.clone(),
            comm_root: !self.perf_no_comm,
            keep_inlined: self.perf_keep_inlined,
        };
        let sample_type = match &self.pprof_sample_type {
            None => SampleTypeSelect::Default,
            Some(s) => match s.parse::<usize>() {
                Ok(i) => SampleTypeSelect::Index(i),
                Err(_) => SampleTypeSelect::Name(s.clone()),
            },
        };
        ParseOptions {
            limits,
            unit: self.unit.clone(),
            perf,
            pprof: PprofOptions { sample_type },
        }
    }
}

struct TotalBudgetReader<R> {
    inner: R,
    file_read: u64,
    max_input: u64,
    remaining_total: u64,
    total_exceeded: bool,
}

impl<R: Read> Read for TotalBudgetReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.total_exceeded {
            return Err(std::io::Error::other("total input byte limit exceeded"));
        }
        let cap = self.max_input.min(self.remaining_total);
        let allow_u64 = cap.saturating_add(1).saturating_sub(self.file_read);
        if allow_u64 == 0 {
            if self.file_read > self.max_input {
                return Ok(0);
            }
            self.total_exceeded = true;
            return Err(std::io::Error::other("total input byte limit exceeded"));
        }
        let allow = buf.len().min(allow_u64.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..allow])?;
        self.file_read = self.file_read.saturating_add(n as u64);
        if self.file_read > self.remaining_total && self.file_read <= self.max_input {
            self.total_exceeded = true;
            return Err(std::io::Error::other("total input byte limit exceeded"));
        }
        Ok(n)
    }
}

/// Reads inputs while enforcing per-file and total byte limits.
struct Loader {
    opts: ParseOptions,
    format: Option<Format>,
    table: FrameTable,
    total_read: u64,
}

impl Loader {
    fn new(args: &InputArgs) -> Self {
        let opts = args.parse_options();
        let mut table = FrameTable::new(args.normalize());
        table.set_max_unique(opts.limits.max_unique_frames);
        Loader {
            format: args.format(),
            opts,
            table,
            total_read: 0,
        }
    }

    fn load(&mut self, path: &PathBuf) -> Result<Profile, Error> {
        let name = path.display().to_string();
        let file = std::fs::File::open(path).map_err(|error| Error::Io {
            source_name: name.clone(),
            error,
        })?;
        let remaining_total = self
            .opts
            .limits
            .max_total_input_bytes
            .saturating_sub(self.total_read);
        let mut budget = TotalBudgetReader {
            inner: file,
            file_read: 0,
            max_input: self.opts.limits.max_input_bytes,
            remaining_total,
            total_exceeded: false,
        };
        let reader = BufReader::with_capacity(64 * 1024, &mut budget);
        let res = parse_profile_reader(&name, reader, self.format, &self.opts, &mut self.table);
        if budget.total_exceeded {
            return Err(Error::Limit {
                source_name: name,
                what: "total input bytes (--max-total-input-bytes)",
                limit: self.opts.limits.max_total_input_bytes,
            });
        }
        let profile = res?;
        self.total_read = self.total_read.saturating_add(budget.file_read);
        Ok(profile)
    }

    fn load_multi_file(
        &mut self,
        path: &PathBuf,
        pprof_types: Option<&[SampleTypeSelect]>,
        perf_events: Option<&[String]>,
    ) -> Result<Vec<(String, Profile)>, Error> {
        let name = path.display().to_string();
        let file = std::fs::File::open(path).map_err(|error| Error::Io {
            source_name: name.clone(),
            error,
        })?;
        let remaining_total = self
            .opts
            .limits
            .max_total_input_bytes
            .saturating_sub(self.total_read);
        let mut budget = TotalBudgetReader {
            inner: file,
            file_read: 0,
            max_input: self.opts.limits.max_input_bytes,
            remaining_total,
            total_exceeded: false,
        };

        // Determine format: explicit flag/selection or peek first 64 KiB.
        let res = if let Some(select) = pprof_types {
            let reader = BufReader::with_capacity(64 * 1024, &mut budget);
            pprof::parse_multi_reader(&name, reader, select, &self.opts, &mut self.table)
        } else if let Some(events) = perf_events {
            let reader = BufReader::with_capacity(64 * 1024, &mut budget);
            perf::parse_multi_reader(&name, reader, events, &self.opts, &mut self.table)
        } else {
            let mut peeked = Vec::new();
            let target = (64 * 1024usize).min(
                self.opts
                    .limits
                    .max_input_bytes
                    .saturating_add(1)
                    .min(usize::MAX as u64) as usize,
            );
            let mut tmp = [0u8; 8 * 1024];
            let mut peek_err = None;
            while peeked.len() < target {
                let want = (target - peeked.len()).min(tmp.len());
                match budget.read(&mut tmp[..want]) {
                    Ok(0) => break,
                    Ok(n) => peeked.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        peek_err = Some(Error::Io {
                            source_name: name.clone(),
                            error,
                        });
                        break;
                    }
                }
            }
            if let Some(err) = peek_err {
                Err(err)
            } else {
                let fmt = self
                    .format
                    .unwrap_or_else(|| flamediff_stat::detect_format(&peeked));
                let replay = BufReader::with_capacity(
                    64 * 1024,
                    std::io::Cursor::new(peeked).chain(&mut budget),
                );
                match fmt {
                    Format::Pprof => {
                        pprof::parse_multi_reader(&name, replay, &[], &self.opts, &mut self.table)
                    }
                    Format::PerfScript => {
                        perf::parse_multi_reader(&name, replay, &[], &self.opts, &mut self.table)
                    }
                    Format::Collapsed => Err(Error::Input(format!(
                        "{name}: collapsed files contain a single metric; use --baseline-channel NAME=PATH / --candidate-channel NAME=PATH"
                    ))),
                }
            }
        };

        if budget.total_exceeded {
            return Err(Error::Limit {
                source_name: name,
                what: "total input bytes (--max-total-input-bytes)",
                limit: self.opts.limits.max_total_input_bytes,
            });
        }
        let profiles = res?;
        self.total_read = self.total_read.saturating_add(budget.file_read);
        Ok(profiles)
    }
}

fn cmd_fold(args: &FoldArgs) -> Result<ExitCode, Error> {
    let mut loader = Loader::new(&args.input);
    let mut profiles = Vec::with_capacity(args.files.len());
    for f in &args.files {
        profiles.push(loader.load(f)?);
    }
    let merged = fold::merge(&profiles).expect("at least one input")?;
    let text = fold::to_folded(&merged, &loader.table)?;
    let mut out = std::io::stdout().lock();
    if out.write_all(text.as_bytes()).is_err() {
        // Closed pipe (e.g. `| head`): not an error for a printing command.
        return Ok(ExitCode::SUCCESS);
    }
    Ok(ExitCode::SUCCESS)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn write_out(path: &PathBuf, text: &str) -> Result<(), Error> {
    if path.as_os_str() == "-" {
        let _ = std::io::stdout().lock().write_all(text.as_bytes());
        return Ok(());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.fds-tmp-{}-{seq}", std::process::id()));
    let io_err = |error| Error::Io {
        source_name: path.display().to_string(),
        error,
    };
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(io_err)?;
    if let Err(error) = f.write_all(text.as_bytes()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(error));
    }
    drop(f);
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(error));
    }
    Ok(())
}

fn cmd_compare(args: &CompareArgs) -> Result<ExitCode, Error> {
    if args.json_schema != 1 && args.json_schema != 2 {
        return Err(Error::Input(format!(
            "unsupported --json-schema {} (expected 1 or 2)",
            args.json_schema
        )));
    }
    let policy = args.gate.policy();
    let mut loader = Loader::new(&args.input);
    let mut base = Vec::with_capacity(args.baseline.len());
    for f in &args.baseline {
        base.push(loader.load(f)?);
    }
    let mut cand = Vec::with_capacity(args.candidate.len());
    for f in &args.candidate {
        cand.push(loader.load(f)?);
    }
    let opts = args.stats.options(&loader.opts.limits);
    let cmp = compare(&base, &cand, &opts)?;
    let gate = report::evaluate_gate(&cmp, &loader.table, &policy)?;

    // Render every requested output in memory BEFORE writing any file so errors never leave partial files.
    let mut pending: Vec<(&PathBuf, String)> = Vec::new();
    if let Some(p) = &args.json {
        let text = if args.json_schema == 2 {
            report::render_json_v2(&cmp, &loader.table, &policy)?
        } else {
            report::render_json(&cmp, &loader.table)?
        };
        pending.push((p, text));
    }
    if let Some(p) = &args.svg {
        let svg_opts = svg::SvgOptions {
            theme: match args.theme {
                ThemeArg::Light => svg::Theme::Light,
                ThemeArg::Dark => svg::Theme::Dark,
                ThemeArg::Auto => svg::Theme::Auto,
            },
            layout: match args.layout {
                LayoutArg::Icicle => svg::SvgLayout::Icicle,
                LayoutArg::Flamegraph => svg::SvgLayout::Flamegraph,
            },
        };
        pending.push((
            p,
            svg::render_svg_with_options(&cmp, &loader.table, &svg_opts)?,
        ));
    }
    if let Some(p) = &args.sarif {
        let sarif_opts = SarifOptions {
            artifact_uri: args.sarif_artifact_uri.clone(),
        };
        pending.push((p, sarif::render_sarif(&cmp, &loader.table, &sarif_opts)?));
    }

    let stdout_taken = pending.iter().any(|(p, _)| p.as_os_str() == "-");
    for (p, text) in &pending {
        write_out(p, text)?;
    }
    if !stdout_taken {
        let mut table_out = report::render_table(&cmp, &loader.table, args.top, args.all);
        if args.attribution {
            let attr = AttributionTree::from_comparison(&cmp);
            table_out.push_str(&report::render_attribution_table(
                &cmp,
                &attr,
                &loader.table,
                args.top,
            ));
        }
        let _ = std::io::stdout().lock().write_all(table_out.as_bytes());
    }
    Ok(ExitCode::from(gate.exit_code))
}

fn parse_channel_spec(spec: &str) -> Result<(String, PathBuf), Error> {
    let Some((name, path)) = spec.split_once('=') else {
        return Err(Error::Input(format!(
            "invalid channel spec {:?}; expected NAME=PATH",
            report::sanitize(spec)
        )));
    };
    let name = name.trim();
    if name.is_empty() || path.is_empty() {
        return Err(Error::Input(format!(
            "invalid channel spec {:?}; both NAME and PATH must be non-empty",
            report::sanitize(spec)
        )));
    }
    Ok((name.to_string(), PathBuf::from(path)))
}

fn cmd_multi(args: &MultiArgs) -> Result<ExitCode, Error> {
    let use_files = !args.baseline.is_empty() || !args.candidate.is_empty();
    let use_channels = !args.baseline_channel.is_empty() || !args.candidate_channel.is_empty();
    if use_files && use_channels {
        return Err(Error::Input(
            "use either -b/-c with multi-metric files OR --baseline-channel/--candidate-channel, not both"
                .into(),
        ));
    }
    if !use_files && !use_channels {
        return Err(Error::Input(
            "provide either -b/-c multi-metric files or --baseline-channel/--candidate-channel"
                .into(),
        ));
    }
    if args.pprof_sample_types.is_some() && args.perf_events.is_some() {
        return Err(Error::Input(
            "cannot combine --pprof-sample-types with --perf-events".into(),
        ));
    }

    let mut loader = Loader::new(&args.input);
    let mut base_by_chan: BTreeMap<String, Vec<Profile>> = BTreeMap::new();
    let mut cand_by_chan: BTreeMap<String, Vec<Profile>> = BTreeMap::new();

    if use_files {
        if args.baseline.is_empty() || args.candidate.is_empty() {
            return Err(Error::Input(
                "both --baseline and --candidate are required".into(),
            ));
        }
        let pprof_sel: Option<Vec<SampleTypeSelect>> = if let Some(csv) = &args.pprof_sample_types {
            let mut v = Vec::new();
            for tok in csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                match tok.parse::<usize>() {
                    Ok(i) => v.push(SampleTypeSelect::Index(i)),
                    Err(_) => v.push(SampleTypeSelect::Name(tok.to_string())),
                }
            }
            if v.is_empty() {
                return Err(Error::Input(
                    "--pprof-sample-types must list at least one sample type".into(),
                ));
            }
            Some(v)
        } else {
            None
        };
        let perf_sel: Option<Vec<String>> = if let Some(csv) = &args.perf_events {
            let v: Vec<String> = csv
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if v.is_empty() {
                return Err(Error::Input(
                    "--perf-events must list at least one event".into(),
                ));
            }
            Some(v)
        } else {
            None
        };
        if pprof_sel.is_none() && perf_sel.is_none() && !args.all_metrics {
            return Err(Error::Input(
                "with -b/-c specify --pprof-sample-types, --perf-events, or --all-metrics".into(),
            ));
        }
        for f in &args.baseline {
            for (label, prof) in
                loader.load_multi_file(f, pprof_sel.as_deref(), perf_sel.as_deref())?
            {
                base_by_chan.entry(label).or_default().push(prof);
            }
        }
        for f in &args.candidate {
            for (label, prof) in
                loader.load_multi_file(f, pprof_sel.as_deref(), perf_sel.as_deref())?
            {
                cand_by_chan.entry(label).or_default().push(prof);
            }
        }
    } else {
        for spec in &args.baseline_channel {
            let (name, path) = parse_channel_spec(spec)?;
            let prof = loader.load(&path)?;
            base_by_chan.entry(name).or_default().push(prof);
        }
        for spec in &args.candidate_channel {
            let (name, path) = parse_channel_spec(spec)?;
            let prof = loader.load(&path)?;
            cand_by_chan.entry(name).or_default().push(prof);
        }
    }

    let mut channels = Vec::new();
    let base_keys: Vec<String> = base_by_chan.keys().cloned().collect();
    let cand_keys: Vec<String> = cand_by_chan.keys().cloned().collect();
    if base_keys != cand_keys {
        return Err(Error::Input(format!(
            "baseline channels ({}) do not match candidate channels ({})",
            base_keys.join(", "),
            cand_keys.join(", ")
        )));
    }
    for name in base_keys {
        let b = base_by_chan.remove(&name).unwrap_or_default();
        let c = cand_by_chan.remove(&name).unwrap_or_default();
        let unit = b.first().map_or("", |p| p.meta.unit.as_str());
        let kind = infer_metric_kind(&name, unit);
        channels.push(MetricChannel {
            name,
            kind,
            baseline: b,
            candidate: c,
        });
    }

    let policy = args.gate.policy();
    let opts = MultiCompareOptions {
        compare: args.stats.options(&loader.opts.limits),
        global_fdr: !args.no_global_fdr,
    };
    let mc = compare_multi(&channels, &opts)?;
    let gate = report::evaluate_multi_gate(&mc, &loader.table, &policy)?;

    // Render all requested outputs before writing any of them.
    let mut pending: Vec<(&PathBuf, String)> = Vec::new();
    if let Some(p) = &args.json {
        pending.push((
            p,
            report::render_multi_json_with_gate(&mc, &loader.table, &policy)?,
        ));
    }
    if let Some(p) = &args.sarif {
        let sarif_opts = SarifOptions {
            artifact_uri: args.sarif_artifact_uri.clone(),
        };
        pending.push((
            p,
            sarif::render_multi_sarif(&mc, &loader.table, &sarif_opts)?,
        ));
    }

    let stdout_taken = pending.iter().any(|(p, _)| p.as_os_str() == "-");
    for (p, text) in &pending {
        write_out(p, text)?;
    }
    if !stdout_taken {
        let _ = std::io::stdout().lock().write_all(
            report::render_multi_table(&mc, &loader.table, args.top, args.all).as_bytes(),
        );
    }
    Ok(ExitCode::from(gate.exit_code))
}

fn cmd_aa(args: &AaArgs) -> Result<ExitCode, Error> {
    let mut loader = Loader::new(&args.input);
    let mut runs = Vec::with_capacity(args.runs.len());
    for f in &args.runs {
        runs.push(loader.load(f)?);
    }
    let opts = args.stats.options(&loader.opts.limits);
    let mut rng = Rng::new(opts.seed ^ 0xa11a_a11a);
    let n = runs.len();
    let half = n / 2;
    let mut total_flagged = 0usize;
    let mut splits_with_flags = 0u32;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "A/A self-check: {n} runs, {} random {half} vs {} splits",
        args.splits,
        n - half
    );
    let mut tested = 0usize;
    for k in 0..args.splits {
        let mut idx: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            idx.swap(i, j);
        }
        let base: Vec<Profile> = idx[..half].iter().map(|&i| runs[i].clone()).collect();
        let cand: Vec<Profile> = idx[half..].iter().map(|&i| runs[i].clone()).collect();
        let cmp = compare(&base, &cand, &opts)?;
        let flagged = cmp.regressions() + cmp.improvements();
        tested = cmp.tested;
        if flagged > 0 {
            splits_with_flags += 1;
            total_flagged += flagged;
            let _ = writeln!(out, "  split {k}: {flagged} path(s) flagged");
            for v in [Verdict::Regression, Verdict::Improvement] {
                for s in cmp.flagged(v) {
                    let _ = writeln!(
                        out,
                        "    {} {}",
                        v.name(),
                        report::path_label(&cmp, s.node, &loader.table, 100)
                    );
                }
            }
        }
    }
    let _ = writeln!(
        out,
        "false positives: {total_flagged} path(s) in {splits_with_flags} of {} splits ({tested} paths tested per split)",
        args.splits
    );
    Ok(if total_flagged > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.cmd {
        Cmd::Compare(a) => cmd_compare(a),
        Cmd::Multi(a) => cmd_multi(a),
        Cmd::Aa(a) => cmd_aa(a),
        Cmd::Fold(a) => cmd_fold(a),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!(
                "flamediff-stat: error: {}",
                flamediff_stat::report::sanitize(&e.to_string())
            );
            ExitCode::from(2)
        }
    }
}
