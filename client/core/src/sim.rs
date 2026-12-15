//! Gilbert–Elliott two-state packet-loss model, for testing FEC and recovery without bad Wi-Fi.
//! In the Bad state every packet is lost. With mean burst length B and long-run loss L:
//! P(B→G) = 1/B, P(G→B) = L·P(B→G)/(1−L).

pub struct LossSim {
    rng: u64,
    bad: bool,
    p_gb: f64,
    p_bg: f64,
    pub dropped: u64,
}

impl LossSim {
    /// `None` when `loss_pct` ≤ 0.
    pub fn new(loss_pct: f64, burst: f64) -> Option<Self> {
        if loss_pct <= 0.0 {
            return None;
        }
        let l = (loss_pct / 100.0).min(0.9);
        let p_bg = 1.0 / burst.max(1.0);
        Some(LossSim { rng: 0x9E37_79B9_7F4A_7C15, bad: false, p_gb: l * p_bg / (1.0 - l), p_bg, dropped: 0 })
    }

    fn uniform(&mut self) -> f64 {
        // xorshift64*: deterministic, so runs are reproducible.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn drop_next(&mut self) -> bool {
        let u = self.uniform();
        self.bad = if self.bad { u >= self.p_bg } else { u < self.p_gb };
        self.dropped += self.bad as u64;
        self.bad
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_run_rate_and_burst() {
        let mut s = LossSim::new(5.0, 6.0).unwrap();
        let (n, mut bursts, mut prev) = (400_000, 0u64, false);
        for _ in 0..n {
            let d = s.drop_next();
            bursts += (d && !prev) as u64;
            prev = d;
        }
        let rate = s.dropped as f64 / n as f64;
        let mean_burst = s.dropped as f64 / bursts as f64;
        assert!((rate - 0.05).abs() < 0.005, "rate {rate}");
        assert!((mean_burst - 6.0).abs() < 0.6, "burst {mean_burst}");
    }
}
