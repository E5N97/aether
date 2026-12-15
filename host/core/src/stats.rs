//! Rolling per-stage samples → p50/p95/max. Never averages.

#[derive(Clone)]
pub struct Stage {
    samples: Vec<f64>,
}

impl Default for Stage {
    fn default() -> Self {
        Stage { samples: Vec::with_capacity(4096) }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Summary {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Stage {
    pub fn record_us(&mut self, us: i64) {
        self.samples.push(us as f64 / 1000.0);
    }

    pub fn summary(&self) -> Summary {
        if self.samples.is_empty() {
            return Summary::default();
        }
        let mut s = self.samples.clone();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let at = |p: f64| s[((s.len() - 1) as f64 * p).round() as usize];
        Summary { n: s.len(), p50: at(0.50), p95: at(0.95), p99: at(0.99), max: *s.last().unwrap() }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "p50 {:5.2}  p95 {:5.2}  p99 {:5.2}  max {:5.2} ms", self.p50, self.p95, self.p99, self.max)
    }
}
