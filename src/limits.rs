//! Resource bounds. Every limit is checked where the resource is consumed, so hostile or
//! accidental inputs fail with [`crate::Error::Limit`] instead of exhausting memory or time.

/// Resource limits for parsing and analysis. All are overridable from the CLI.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Bytes read from one input file.
    pub max_input_bytes: u64,
    /// Bytes in a single text line (or pprof `string_table` entry).
    pub max_line_bytes: usize,
    /// Bytes read across all inputs of one invocation.
    pub max_total_input_bytes: u64,
    /// Bytes produced by decompressing one gzip input.
    pub max_decompressed_bytes: u64,
    /// Frames in one stack.
    pub max_stack_depth: usize,
    /// Distinct normalized frame names across all inputs.
    pub max_unique_frames: usize,
    /// Nodes in the merged call tree.
    pub max_tree_nodes: usize,
    /// Runs on each side of a comparison.
    pub max_runs_per_side: usize,
    /// Bootstrap work: resamples x tested paths x (run pairs + runs).
    pub max_bootstrap_work: u64,
    /// Decoded pprof elements per file (samples, values, location ids, lines, functions, strings).
    pub max_pprof_elements: u64,
    /// Cells of the node x run weight matrix (8 bytes each).
    pub max_matrix_cells: u64,
    /// Bytes of one rendered report (JSON or SVG).
    pub max_output_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_input_bytes: 1 << 30,
            max_line_bytes: 1 << 30,
            max_total_input_bytes: 8 << 30,
            max_decompressed_bytes: 256 << 20,
            max_stack_depth: 65_536,
            max_unique_frames: 4_000_000,
            max_tree_nodes: 8_000_000,
            max_runs_per_side: 1_000,
            max_bootstrap_work: 4_000_000_000,
            max_pprof_elements: 32 << 20,
            max_matrix_cells: 64 << 20,
            max_output_bytes: 256 << 20,
        }
    }
}

/// Largest integer weight (and running total) that an `f64` represents exactly.
pub const MAX_EXACT_WEIGHT: f64 = 9_007_199_254_740_992.0;
