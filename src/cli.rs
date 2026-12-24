//! Argument parsing and subcommand dispatch. Exit codes: 0 ok / no regression, 1 regression,
//! 2 usage or input error.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};

use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::parse::perf::{PerfOptions, PerfWeight};
use flamediff_stat::parse::pprof::{PprofOptions, SampleTypeSelect};
use flamediff_stat::{
    Error, Format, FrameTable, Limits, ParseOptions, Profile, fold, parse_profile,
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
    /// Parse and normalize profiles, print their sum as canonical folded stacks.
    Fold(FoldArgs),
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
    /// Maximum bytes after decompressing one gzip input.
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_decompressed_bytes)]
    max_decompressed_bytes: u64,
    /// Maximum bytes read from one input.
    #[arg(long, value_name = "BYTES", default_value_t = Limits::default().max_input_bytes)]
    max_input_bytes: u64,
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
            max_total_input_bytes: self.max_total_input_bytes,
            max_stack_depth: self.max_stack_depth,
            max_unique_frames: self.max_unique_frames,
            max_decompressed_bytes: self.max_decompressed_bytes,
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
        let io = |error| Error::Io {
            source_name: name.clone(),
            error,
        };
        let file = std::fs::File::open(path).map_err(io)?;
        let cap = self.opts.limits.max_input_bytes;
        let mut bytes = Vec::new();
        file.take(cap.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() as u64 > cap {
            return Err(Error::Limit {
                source_name: name,
                what: "input bytes (--max-input-bytes)",
                limit: cap,
            });
        }
        self.total_read += bytes.len() as u64;
        if self.total_read > self.opts.limits.max_total_input_bytes {
            return Err(Error::Limit {
                source_name: name,
                what: "total input bytes (--max-total-input-bytes)",
                limit: self.opts.limits.max_total_input_bytes,
            });
        }
        parse_profile(&name, &bytes, self.format, &self.opts, &mut self.table)
    }
}

fn cmd_fold(args: &FoldArgs) -> Result<ExitCode, Error> {
    let mut loader = Loader::new(&args.input);
    let mut profiles = Vec::with_capacity(args.files.len());
    for f in &args.files {
        profiles.push(loader.load(f)?);
    }
    let merged = fold::merge(&profiles).expect("at least one input");
    let text = fold::to_folded(&merged, &loader.table);
    let mut out = std::io::stdout().lock();
    if out.write_all(text.as_bytes()).is_err() {
        // Closed pipe (e.g. `| head`): not an error for a printing command.
        return Ok(ExitCode::SUCCESS);
    }
    Ok(ExitCode::SUCCESS)
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.cmd {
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
