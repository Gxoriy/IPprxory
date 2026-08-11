//! Vose's Alias Method —— O(1) 加权随机抽样。
//!
//! 几万节点规模下，每次连接都做 O(n) 前缀和扫描是不可接受的
//! （2,000 conn/s × 50,000 节点 = 1 亿次比较/秒）。
//! 别名表在快照生成时构建一次 O(n)，之后每次抽样 O(1)。

use rand::Rng;

#[derive(Debug, Clone, Default)]
pub struct AliasTable {
    prob: Vec<f64>,
    alias: Vec<usize>,
}

impl AliasTable {
    pub fn is_empty(&self) -> bool {
        self.prob.is_empty()
    }

    pub fn len(&self) -> usize {
        self.prob.len()
    }

    /// 由权重构建。权重非正的条目会被视为 0（永不被抽中，除非全为 0）。
    pub fn build(weights: &[f64]) -> AliasTable {
        let n = weights.len();
        if n == 0 {
            return AliasTable::default();
        }
        let sum: f64 = weights.iter().map(|w| w.max(0.0)).sum();
        // 全零权重 → 退化为均匀分布
        let scaled: Vec<f64> = if sum <= 0.0 {
            vec![1.0; n]
        } else {
            weights.iter().map(|w| w.max(0.0) * n as f64 / sum).collect()
        };

        let mut prob = vec![0.0f64; n];
        let mut alias = vec![0usize; n];
        let mut small: Vec<usize> = Vec::with_capacity(n);
        let mut large: Vec<usize> = Vec::with_capacity(n);

        for (i, &p) in scaled.iter().enumerate() {
            if p < 1.0 {
                small.push(i);
            } else {
                large.push(i);
            }
        }
        let mut scaled = scaled;

        while let (Some(&s), Some(&l)) = (small.last(), large.last()) {
            small.pop();
            large.pop();
            prob[s] = scaled[s];
            alias[s] = l;
            scaled[l] = (scaled[l] + scaled[s]) - 1.0;
            if scaled[l] < 1.0 {
                small.push(l);
            } else {
                large.push(l);
            }
        }
        for &l in &large {
            prob[l] = 1.0;
        }
        for &s in &small {
            prob[s] = 1.0;
        }

        AliasTable { prob, alias }
    }

    /// O(1) 抽样，返回下标
    pub fn sample<R: Rng + ?Sized>(&self, rng: &mut R) -> Option<usize> {
        let n = self.prob.len();
        if n == 0 {
            return None;
        }
        let i = rng.gen_range(0..n);
        if rng.gen::<f64>() < self.prob[i] {
            Some(i)
        } else {
            Some(self.alias[i])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn empty_table() {
        let t = AliasTable::build(&[]);
        assert!(t.is_empty());
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        assert!(t.sample(&mut rng).is_none());
    }

    #[test]
    fn single_entry_always_selected() {
        let t = AliasTable::build(&[7.0]);
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        for _ in 0..100 {
            assert_eq!(t.sample(&mut rng), Some(0));
        }
    }

    #[test]
    fn distribution_roughly_matches_weights() {
        // 权重 1:3:6 → 期望比例 10%/30%/60%
        let t = AliasTable::build(&[1.0, 3.0, 6.0]);
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let mut counts = [0usize; 3];
        const N: usize = 120_000;
        for _ in 0..N {
            counts[t.sample(&mut rng).unwrap()] += 1;
        }
        let p: Vec<f64> = counts.iter().map(|c| *c as f64 / N as f64).collect();
        assert!((p[0] - 0.10).abs() < 0.01, "p0={}", p[0]);
        assert!((p[1] - 0.30).abs() < 0.015, "p1={}", p[1]);
        assert!((p[2] - 0.60).abs() < 0.02, "p2={}", p[2]);
    }

    #[test]
    fn all_zero_weights_uniform() {
        let t = AliasTable::build(&[0.0, 0.0, 0.0, 0.0]);
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let mut counts = [0usize; 4];
        for _ in 0..40_000 {
            counts[t.sample(&mut rng).unwrap()] += 1;
        }
        for c in counts {
            assert!((c as f64 / 40_000.0 - 0.25).abs() < 0.02);
        }
    }

    #[test]
    fn zero_weight_never_picked_when_others_positive() {
        let t = AliasTable::build(&[0.0, 5.0]);
        let mut rng = rand::rngs::StdRng::seed_from_u64(9);
        for _ in 0..5_000 {
            assert_eq!(t.sample(&mut rng), Some(1));
        }
    }
}
