//! Token-level LCS by Myers' O((N + M)·D) diff on interned ids (07 §6.4 compute budget).

/// Matched index pairs `(i, j)` of one LCS of `a` and `b`, in order. `None` when the work
/// would exceed `cap` cells (the chunk then takes the fallback ladder).
pub(crate) fn lcs(a: &[u32], b: &[u32], cap: u64) -> Option<Vec<(usize, usize)>> {
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let ma = &a[pre..a.len() - suf];
    let mb = &b[pre..b.len() - suf];
    let mut out: Vec<(usize, usize)> = (0..pre).map(|i| (i, i)).collect();
    let mid = myers(ma, mb, cap)?;
    out.extend(mid.into_iter().map(|(i, j)| (i + pre, j + pre)));
    let (ea, eb) = (a.len() - suf, b.len() - suf);
    out.extend((0..suf).map(|k| (ea + k, eb + k)));
    Some(out)
}

fn myers(a: &[u32], b: &[u32], cap: u64) -> Option<Vec<(usize, usize)>> {
    let n = a.len() as isize;
    let m = b.len() as isize;
    if n == 0 || m == 0 {
        return Some(Vec::new());
    }
    let max = (n + m) as usize;
    let off = max as isize;
    let mut v = vec![0isize; 2 * max + 2];
    // Only the diagonals step `d` can read (k ∈ [-d-1, d+1]) are kept per step, so the
    // trace is O(D²) instead of O(D·(N + M)).
    let mut trace = Trace::default();
    let width = (n + m) as u64;
    for d in 0..=max as isize {
        if (d as u64 + 1).saturating_mul(width) > cap {
            return None;
        }
        trace.push(&v, d, off);
        let mut k = -d;
        while k <= d {
            let ki = (k + off) as usize;
            let mut x = if k == -d || (k != d && v[ki - 1] < v[ki + 1]) {
                v[ki + 1]
            } else {
                v[ki - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[ki] = x;
            if x >= n && y >= m {
                return Some(backtrack(&trace, a, b, d, off));
            }
            k += 2;
        }
    }
    Some(Vec::new())
}

/// Per step `d`: the slice `v[lo..=hi]` around the diagonals that step reads.
#[derive(Default)]
struct Trace {
    vals: Vec<isize>,
    /// (start in `vals`, `lo`) per step.
    steps: Vec<(usize, usize)>,
}

impl Trace {
    fn push(&mut self, v: &[isize], d: isize, off: isize) {
        let lo = (off - d - 1).max(0) as usize;
        let hi = ((off + d + 1) as usize).min(v.len() - 1);
        self.steps.push((self.vals.len(), lo));
        self.vals.extend_from_slice(&v[lo..=hi]);
    }

    fn get(&self, d: isize, i: usize) -> isize {
        let (start, lo) = self.steps[d as usize];
        self.vals[start + i - lo]
    }
}

fn backtrack(trace: &Trace, a: &[u32], b: &[u32], dmax: isize, off: isize) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut x = a.len() as isize;
    let mut y = b.len() as isize;
    let mut d = dmax;
    while d >= 0 {
        let k = x - y;
        let (px, py) = if d == 0 {
            (0, 0)
        } else {
            let ki = (k + off) as usize;
            let pk = if k == -d || (k != d && trace.get(d, ki - 1) < trace.get(d, ki + 1)) {
                k + 1
            } else {
                k - 1
            };
            let px = trace.get(d, (pk + off) as usize);
            (px, px - pk)
        };
        while x > px && y > py && x > 0 && y > 0 && a[(x - 1) as usize] == b[(y - 1) as usize] {
            pairs.push(((x - 1) as usize, (y - 1) as usize));
            x -= 1;
            y -= 1;
        }
        if d == 0 {
            break;
        }
        x = px;
        y = py;
        d -= 1;
    }
    pairs.reverse();
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcs_len_dp(a: &[u32], b: &[u32]) -> usize {
        let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in 0..a.len() {
            for j in 0..b.len() {
                dp[i + 1][j + 1] = if a[i] == b[j] {
                    dp[i][j] + 1
                } else {
                    dp[i][j + 1].max(dp[i + 1][j])
                };
            }
        }
        dp[a.len()][b.len()]
    }

    // Protects G2(b)/G5(c)/G8: the Myers alignment is a true LCS (checked against DP).
    #[test]
    fn myers_matches_dp() {
        let cases: &[(&[u32], &[u32])] = &[
            (&[1, 2, 3, 4, 5], &[1, 3, 4, 6, 5]),
            (&[1, 1, 2, 2], &[2, 1, 2, 1]),
            (&[], &[1, 2]),
            (&[5, 6, 7], &[5, 6, 7]),
            (&[1, 2, 3, 9, 4, 5, 6], &[1, 2, 3, 4, 5, 6]),
            (&[7, 1, 2, 7, 3], &[1, 7, 2, 3, 7]),
        ];
        for (a, b) in cases {
            let p = lcs(a, b, u64::MAX).unwrap_or_default();
            assert_eq!(p.len(), lcs_len_dp(a, b), "{a:?} {b:?}");
            assert!(p.iter().all(|&(i, j)| a[i] == b[j]));
            assert!(p.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        }
        assert!(lcs(&[1, 2, 3], &[4, 5, 6], 4).is_none());
    }
}
