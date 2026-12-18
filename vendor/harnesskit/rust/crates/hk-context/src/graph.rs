//! The unit graph: typed edges for navigation, a weighted undirected view for ranking, and
//! personalized PageRank.
//!
//! Every structure is a compressed sparse row array sorted by node index, so traversal order,
//! and therefore every floating-point sum, is fixed.

use crate::model::EdgeKind;
use hk_core::ppr::WeightedCsr;
use rayon::slice::ParallelSliceMut;

#[derive(Debug, Default)]
pub(crate) struct Graph {
    n: usize,
    out_off: Vec<u32>,
    out: Vec<(u32, EdgeKind)>,
    in_off: Vec<u32>,
    inn: Vec<(u32, EdgeKind)>,
    rank: WeightedCsr,
}

/// One typed edge with its ranking weight.
pub(crate) type WeightedEdge = (u32, u32, EdgeKind, f64);

fn csr<T: Copy>(n: usize, items: &[(u32, T)]) -> (Vec<u32>, Vec<T>) {
    // `items` must be sorted by node.
    let mut off = vec![0u32; n + 1];
    for &(a, _) in items {
        off[a as usize + 1] += 1;
    }
    for i in 0..n {
        off[i + 1] += off[i];
    }
    (off, items.iter().map(|&(_, t)| t).collect())
}

impl Graph {
    /// Build from typed edges. Duplicate (from, to, kind) edges are merged (weights summed);
    /// sorting is unstable but on the full key, so equal keys are identical entries and the
    /// result does not depend on the input order;
    /// self-loops are dropped. In the ranking view each edge also points back at half weight.
    pub(crate) fn build(n: usize, mut edges: Vec<WeightedEdge>) -> Graph {
        edges.retain(|e| e.0 != e.1 && (e.0 as usize) < n && (e.1 as usize) < n);
        // Weight is the last sort key so duplicates are summed in a fixed order whatever the input order.
        edges.par_sort_unstable_by(|a, b| {
            (a.0, a.1, a.2)
                .cmp(&(b.0, b.1, b.2))
                .then(a.3.total_cmp(&b.3))
        });
        let mut merged: Vec<WeightedEdge> = Vec::with_capacity(edges.len());
        for e in edges {
            match merged.last_mut() {
                Some(m) if (m.0, m.1, m.2) == (e.0, e.1, e.2) => m.3 += e.3,
                _ => merged.push(e),
            }
        }
        let outs: Vec<(u32, (u32, EdgeKind))> = merged.iter().map(|e| (e.0, (e.1, e.2))).collect();
        let mut ins: Vec<(u32, (u32, EdgeKind))> =
            merged.iter().map(|e| (e.1, (e.0, e.2))).collect();
        ins.par_sort_unstable_by(|a, b| (a.0, a.1 .0, a.1 .1).cmp(&(b.0, b.1 .0, b.1 .1)));
        let (out_off, out) = csr(n, &outs);
        let (in_off, inn) = csr(n, &ins);

        let mut rk: Vec<(u32, u32, f64)> = Vec::with_capacity(merged.len() * 2);
        for e in &merged {
            rk.push((e.0, e.1, e.3));
            rk.push((e.1, e.0, e.3 * 0.5));
        }
        let rank = WeightedCsr::build(n, rk);
        Graph {
            n,
            out_off,
            out,
            in_off,
            inn,
            rank,
        }
    }

    /// Number of typed edges.
    #[cfg(test)]
    pub(crate) fn edge_count(&self) -> usize {
        self.out.len()
    }

    /// Typed edge counts by kind.
    pub(crate) fn counts_by_kind(&self) -> [(EdgeKind, usize); 4] {
        EdgeKind::ALL.map(|k| (k, self.out.iter().filter(|e| e.1 == k).count()))
    }

    /// Outgoing typed edges of `node`.
    pub(crate) fn outgoing(&self, node: u32) -> &[(u32, EdgeKind)] {
        let i = node as usize;
        if i >= self.n {
            return &[];
        }
        &self.out[self.out_off[i] as usize..self.out_off[i + 1] as usize]
    }

    /// Incoming typed edges of `node` (as (source, kind)).
    pub(crate) fn incoming(&self, node: u32) -> &[(u32, EdgeKind)] {
        let i = node as usize;
        if i >= self.n {
            return &[];
        }
        &self.inn[self.in_off[i] as usize..self.in_off[i + 1] as usize]
    }

    /// Personalized PageRank with restart probability `1 - damping` to `seeds` (weights are
    /// normalized), computed by local push (Andersen, Chung and Lang, 2006): residual mass is
    /// pushed from a node while it exceeds `epsilon` times the node's weighted degree (at least
    /// one). The work depends on `epsilon`, not on the size of the graph, which keeps queries fast
    /// in large repositories. A node without edges absorbs the mass that reaches it.
    ///
    /// Deterministic: seeds are merged and processed in node order and the queue is first in,
    /// first out, so every floating-point sum happens in the same order on every run.
    pub(crate) fn personalized_pagerank(
        &self,
        seeds: &[(u32, f64)],
        damping: f64,
        epsilon: f64,
    ) -> Vec<f64> {
        if self.rank.len() != self.n {
            return vec![0.0; self.n];
        }
        self.rank.personalized_pagerank(seeds, damping, epsilon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_edges_merge_and_navigate() {
        let g = Graph::build(
            4,
            vec![
                (0, 1, EdgeKind::Contains, 1.0),
                (0, 1, EdgeKind::Contains, 1.0),
                (1, 2, EdgeKind::Calls, 0.5),
                (2, 2, EdgeKind::Calls, 1.0),
                (3, 9, EdgeKind::Calls, 1.0),
            ],
        );
        assert_eq!(g.edge_count(), 2);
        assert_eq!(g.outgoing(0), &[(1, EdgeKind::Contains)]);
        assert_eq!(g.incoming(2), &[(1, EdgeKind::Calls)]);
        assert!(g.outgoing(7).is_empty());
    }

    /// Exact PPR by power iteration to convergence, as a reference. A node without edges keeps
    /// its mass (a self-loop): pi = (1 - d) s + d M pi.
    fn exact(g: &Graph, seeds: &[(u32, f64)], d: f64) -> Vec<f64> {
        let total: f64 = seeds.iter().map(|s| s.1).sum();
        let mut s = vec![0.0; g.n];
        for &(v, w) in seeds {
            s[v as usize] += w / total;
        }
        let mut pi = s.clone();
        for _ in 0..3000 {
            let mut nx: Vec<f64> = s.iter().map(|x| (1.0 - d) * x).collect();
            for a in 0..g.n {
                let nb: Vec<(u32, f64)> = g.rank.neighbors(a as u32).collect();
                if nb.is_empty() {
                    nx[a] += d * pi[a];
                }
                let sum: f64 = nb.iter().map(|x| x.1).sum();
                for (t, w) in nb {
                    nx[t as usize] += d * pi[a] * w / sum;
                }
            }
            pi = nx;
        }
        pi
    }

    #[test]
    fn push_matches_exact_pagerank_within_tolerance() {
        let mut edges: Vec<WeightedEdge> = (0..300u32)
            .map(|i| {
                (
                    i,
                    (i * 13 + 7) % 300,
                    EdgeKind::Calls,
                    1.0 / f64::from(i % 4 + 1),
                )
            })
            .collect();
        edges.extend((0..100u32).map(|i| (i, i + 100, EdgeKind::Contains, 1.0)));
        let g = Graph::build(320, edges); // nodes 300..320 are isolated
        let seeds = [(3, 1.0), (42, 0.5), (310, 0.25)];
        let fast = g.personalized_pagerank(&seeds, 0.85, 1e-9);
        let slow = exact(&g, &seeds, 0.85);
        for (i, (a, b)) in fast.iter().zip(&slow).enumerate() {
            assert!((a - b).abs() < 1e-6, "node {i}: {a} vs {b}");
        }
        assert!((fast.iter().sum::<f64>() - 1.0).abs() < 1e-6);
        assert!(
            fast[311] == 0.0 && fast[310] > 0.0,
            "an isolated seed keeps its mass; unreachable nodes get none"
        );
        // A coarser epsilon keeps the order of the strongest nodes.
        let coarse = g.personalized_pagerank(&seeds, 0.85, 1e-5);
        let top = |v: &[f64]| {
            let mut idx: Vec<usize> = (0..v.len()).collect();
            idx.sort_by(|&a, &b| v[b].total_cmp(&v[a]).then(a.cmp(&b)));
            idx.truncate(10);
            idx
        };
        assert_eq!(top(&coarse), top(&slow));
    }

    #[test]
    fn pagerank_is_bitwise_deterministic_and_handles_no_seeds() {
        let edges: Vec<WeightedEdge> = (0..200u32)
            .map(|i| {
                (
                    i,
                    (i * 7 + 3) % 200,
                    EdgeKind::Calls,
                    1.0 / f64::from(i % 5 + 1),
                )
            })
            .collect();
        let g1 = Graph::build(200, edges.clone());
        let mut rev = edges;
        rev.reverse();
        let g2 = Graph::build(200, rev);
        let s = [(17, 2.0), (5, 1.0)];
        let a = g1.personalized_pagerank(&s, 0.85, 1e-7);
        let b = g2.personalized_pagerank(&[(5, 1.0), (17, 2.0)], 0.85, 1e-7);
        assert!(a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits()));
        assert!(g1
            .personalized_pagerank(&[], 0.85, 1e-7)
            .iter()
            .all(|&x| x == 0.0));
        assert!(g1
            .personalized_pagerank(&[(999, 1.0)], 0.85, 1e-7)
            .iter()
            .all(|&x| x == 0.0));
    }
}
