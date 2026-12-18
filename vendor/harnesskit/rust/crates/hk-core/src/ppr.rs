//! A weighted directed graph in compressed sparse rows, and personalized PageRank by local push.

use std::collections::VecDeque;

/// Weighted adjacency in compressed sparse rows, sorted by node and then target, with duplicate
/// edges merged. Built once; read by [`WeightedCsr::personalized_pagerank`].
#[derive(Debug, Default, Clone)]
pub struct WeightedCsr {
    off: Vec<u32>,
    to: Vec<u32>,
    w: Vec<f64>,
    sum: Vec<f64>,
}

impl WeightedCsr {
    /// Build a graph of `n` nodes from (from, to, weight) edges. Edges that leave the node range,
    /// self-loops and non-positive or non-finite weights are dropped; duplicates are summed in a
    /// fixed order (the sort is on the full key), so the result does not depend on input order.
    pub fn build(n: usize, mut edges: Vec<(u32, u32, f64)>) -> WeightedCsr {
        edges.retain(|e| {
            e.0 != e.1 && (e.0 as usize) < n && (e.1 as usize) < n && e.2 > 0.0 && e.2.is_finite()
        });
        edges.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.2.total_cmp(&b.2)));
        let mut merged: Vec<(u32, u32, f64)> = Vec::with_capacity(edges.len());
        for e in edges {
            match merged.last_mut() {
                Some(m) if (m.0, m.1) == (e.0, e.1) => m.2 += e.2,
                _ => merged.push(e),
            }
        }
        let mut off = vec![0u32; n + 1];
        for e in &merged {
            off[e.0 as usize + 1] += 1;
        }
        for i in 0..n {
            off[i + 1] += off[i];
        }
        let to: Vec<u32> = merged.iter().map(|e| e.1).collect();
        let w: Vec<f64> = merged.iter().map(|e| e.2).collect();
        let sum = (0..n)
            .map(|a| w[off[a] as usize..off[a + 1] as usize].iter().sum())
            .collect();
        WeightedCsr { off, to, w, sum }
    }

    /// Number of nodes.
    pub fn len(&self) -> usize {
        self.sum.len()
    }

    /// True when the graph has no nodes.
    pub fn is_empty(&self) -> bool {
        self.sum.is_empty()
    }

    /// Number of (merged) edges.
    pub fn edge_count(&self) -> usize {
        self.to.len()
    }

    /// Neighbours of `node` with their weights.
    pub fn neighbors(&self, node: u32) -> impl Iterator<Item = (u32, f64)> + '_ {
        let i = node as usize;
        let (lo, hi) = if i < self.len() {
            (self.off[i] as usize, self.off[i + 1] as usize)
        } else {
            (0, 0)
        };
        (lo..hi).map(move |j| (self.to[j], self.w[j]))
    }

    /// Personalized PageRank with restart probability `1 - damping` to `seeds` (weights are
    /// normalized), computed by local push (Andersen, Chung and Lang, 2006): residual mass is
    /// pushed from a node while it exceeds `epsilon` times the node's weighted degree (at least
    /// one). The work depends on `epsilon`, not on the size of the graph. A node without edges
    /// absorbs the mass that reaches it.
    ///
    /// Deterministic: seeds are merged and processed in node order and the queue is first in,
    /// first out, so every floating-point sum happens in the same order on every run.
    pub fn personalized_pagerank(
        &self,
        seeds: &[(u32, f64)],
        damping: f64,
        epsilon: f64,
    ) -> Vec<f64> {
        let n = self.len();
        let mut score = vec![0f64; n];
        let mut merged: Vec<(u32, f64)> = seeds
            .iter()
            .copied()
            .filter(|&(s, w)| (s as usize) < n && w > 0.0 && w.is_finite())
            .collect();
        merged.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let total: f64 = merged.iter().map(|s| s.1).sum();
        if merged.is_empty() || total <= 0.0 {
            return score;
        }
        let mut residual = vec![0f64; n];
        for &(s, w) in &merged {
            residual[s as usize] += w / total;
        }
        let threshold = |u: usize| epsilon * self.sum[u].max(1.0);
        let mut queued = vec![false; n];
        let mut queue: VecDeque<u32> = VecDeque::new();
        for &(s, _) in &merged {
            let su = s as usize;
            if !queued[su] && residual[su] > threshold(su) {
                queued[su] = true;
                queue.push_back(s);
            }
        }
        let restart = 1.0 - damping;
        while let Some(u) = queue.pop_front() {
            let ui = u as usize;
            queued[ui] = false;
            let r = residual[ui];
            residual[ui] = 0.0;
            let (lo, hi) = (self.off[ui] as usize, self.off[ui + 1] as usize);
            if lo == hi || self.sum[ui] <= 0.0 {
                score[ui] += r;
                continue;
            }
            score[ui] += restart * r;
            let scale = damping * r / self.sum[ui];
            for j in lo..hi {
                let v = self.to[j] as usize;
                residual[v] += scale * self.w[j];
                if !queued[v] && residual[v] > threshold(v) {
                    queued[v] = true;
                    queue.push_back(v as u32);
                }
            }
        }
        score
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_merges_and_ranks_neighbours() {
        let g = WeightedCsr::build(
            5,
            vec![
                (0, 1, 1.0),
                (1, 0, 1.0),
                (0, 1, 1.0),
                (1, 2, 1.0),
                (2, 1, 1.0),
                (3, 3, 1.0),
                (4, 9, 1.0),
                (2, 3, 0.0),
            ],
        );
        assert_eq!(g.edge_count(), 4);
        assert_eq!(g.neighbors(0).collect::<Vec<_>>(), vec![(1, 2.0)]);
        let pr = g.personalized_pagerank(&[(0, 1.0)], 0.85, 1e-9);
        assert!(pr[0] > pr[2] && pr[1] > pr[2] && pr[2] > 0.0);
        assert_eq!(pr[3], 0.0);
        let total: f64 = pr.iter().sum();
        assert!((total - 1.0).abs() < 1e-6, "mass is conserved: {total}");
        assert_eq!(pr, g.personalized_pagerank(&[(0, 1.0)], 0.85, 1e-9));
        assert!(g
            .personalized_pagerank(&[], 0.85, 1e-6)
            .iter()
            .all(|&x| x == 0.0));
    }
}
