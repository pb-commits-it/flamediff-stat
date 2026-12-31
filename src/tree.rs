//! Call tree merged across runs: one node per distinct root-first path, with each run's inclusive
//! weight stored per node. Built iteratively (no recursion), so deep stacks are safe.

use std::collections::HashMap;

use crate::error::Error;
use crate::profile::{FrameId, Profile};

/// Index of a node; `0` is the synthetic root (`all`).
pub type NodeId = u32;

/// Merged call tree.
#[derive(Debug)]
pub struct CallTree {
    /// Frame of each node (`u32::MAX` for the root).
    pub frame: Vec<FrameId>,
    /// Parent of each node (root points to itself).
    pub parent: Vec<NodeId>,
    /// Depth (root 0).
    pub depth: Vec<u32>,
    /// Children of each node, in insertion order.
    pub children: Vec<Vec<NodeId>>,
    /// Number of runs (columns of `inclusive`).
    pub runs: usize,
    /// Inclusive weight, row-major: `inclusive[node * runs + run]`.
    pub inclusive: Vec<f64>,
}

/// Frame id used for the synthetic root.
pub const ROOT_FRAME: FrameId = u32::MAX;

impl CallTree {
    /// Merge `profiles` (all runs, in order) into one tree.
    pub fn build(profiles: &[&Profile], max_nodes: usize) -> Result<CallTree, Error> {
        Self::build_bounded(profiles, max_nodes, u64::MAX)
    }

    /// As [`CallTree::build`], also refusing more than `max_cells` matrix cells (nodes x runs).
    pub fn build_bounded(
        profiles: &[&Profile],
        max_nodes: usize,
        max_cells: u64,
    ) -> Result<CallTree, Error> {
        let runs = profiles.len();
        let mut t = CallTree {
            frame: vec![ROOT_FRAME],
            parent: vec![0],
            depth: vec![0],
            children: vec![Vec::new()],
            runs,
            inclusive: vec![0.0; runs],
        };
        let mut index: HashMap<(NodeId, FrameId), NodeId> = HashMap::new();
        for (r, p) in profiles.iter().enumerate() {
            // Sort stacks so node creation order (and thus output order) is deterministic.
            let mut stacks: Vec<(&[FrameId], f64)> =
                p.stacks.iter().map(|(k, w)| (&k[..], *w)).collect();
            stacks.sort_by(|a, b| a.0.cmp(b.0));
            for (frames, w) in stacks {
                if w == 0.0 {
                    continue;
                }
                let mut node: NodeId = 0;
                t.inclusive[r] += w;
                for &f in frames {
                    let next = match index.get(&(node, f)) {
                        Some(&n) => n,
                        None => {
                            let n = t.frame.len();
                            if n >= max_nodes {
                                return Err(Error::limit(
                                    "compare",
                                    "call-tree nodes (--max-tree-nodes)",
                                    max_nodes as u64,
                                ));
                            }
                            if (n as u64 + 1).saturating_mul(runs as u64) > max_cells {
                                return Err(Error::limit(
                                    "compare",
                                    "call-tree nodes x runs (--max-matrix-cells)",
                                    max_cells,
                                ));
                            }
                            let n = n as NodeId;
                            t.frame.push(f);
                            t.parent.push(node);
                            t.depth.push(t.depth[node as usize] + 1);
                            t.children.push(Vec::new());
                            t.children[node as usize].push(n);
                            t.inclusive.extend(std::iter::repeat_n(0.0, runs));
                            index.insert((node, f), n);
                            n
                        }
                    };
                    t.inclusive[next as usize * runs + r] += w;
                    node = next;
                }
            }
        }
        Ok(t)
    }

    /// Number of nodes including the root.
    pub fn len(&self) -> usize {
        self.frame.len()
    }

    /// True if the tree has only the root.
    pub fn is_empty(&self) -> bool {
        self.frame.len() <= 1
    }

    /// Inclusive weights of `node` for every run.
    pub fn row(&self, node: NodeId) -> &[f64] {
        let s = node as usize * self.runs;
        &self.inclusive[s..s + self.runs]
    }

    /// Path from the root's child down to `node`.
    pub fn path(&self, node: NodeId) -> Vec<FrameId> {
        let mut out = Vec::with_capacity(self.depth[node as usize] as usize);
        let mut n = node;
        while n != 0 {
            out.push(self.frame[n as usize]);
            n = self.parent[n as usize];
        }
        out.reverse();
        out
    }

    /// Nodes in pre-order (parents before children), iteratively.
    pub fn preorder(&self) -> Vec<NodeId> {
        let mut out = Vec::with_capacity(self.len());
        let mut stack = vec![0];
        while let Some(n) = stack.pop() {
            out.push(n);
            for &c in self.children[n as usize].iter().rev() {
                stack.push(c);
            }
        }
        out
    }

    /// Nodes in post-order (children before parents), iteratively.
    pub fn postorder(&self) -> Vec<NodeId> {
        let mut out = Vec::with_capacity(self.len());
        let mut stack = vec![0];
        while let Some(n) = stack.pop() {
            out.push(n);
            for &c in &self.children[n as usize] {
                stack.push(c);
            }
        }
        out.reverse();
        out
    }
}
