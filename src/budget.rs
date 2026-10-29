use crate::config::{BudgetCfg, Price};
use crate::provider::Usage;

#[derive(Debug)]
pub struct Budget {
    usd: Option<f64>,
    steps: Option<u32>,
    spent: f64,
    taken: u32,
}

impl Budget {
    pub fn new(cfg: &BudgetCfg) -> Self {
        Self { usd: cfg.usd, steps: cfg.steps, spent: 0.0, taken: 0 }
    }

    pub fn spent(&self) -> f64 {
        self.spent
    }

    /// Refuses a call whose worst case would pass the limit. Tokens are deliberately estimated as bytes / 2.
    pub fn reserve(&self, price: Option<&Price>, request_bytes: usize, max_tokens: u32) -> Result<(), String> {
        let Some(limit) = self.usd else { return Ok(()) };
        let Some(p) = price else { return Err("budget.usd is set but the model has no price".into()) };
        let worst = ((request_bytes as f64 / 2.0).ceil() * p.input + max_tokens as f64 * p.output) / 1e6;
        if self.spent + worst > limit {
            Err(format!(
                "budget: ${:.4} spent + ${:.4} worst case for the next call > ${limit:.2} limit",
                self.spent, worst
            ))
        } else {
            Ok(())
        }
    }

    /// Adds the real cost of a call; prices are per 1M tokens.
    pub fn settle(&mut self, price: Option<&Price>, u: &Usage) -> f64 {
        let Some(p) = price else { return 0.0 };
        let cost = (u.input as f64 * p.input
            + u.output as f64 * p.output
            + u.cache_read as f64 * p.cached_input.unwrap_or(p.input)
            + u.cache_write as f64 * p.cache_write.unwrap_or(p.input * 1.25))
            / 1e6;
        self.spent += cost;
        cost
    }

    /// Counts one wake against `budget.steps`.
    pub fn step(&mut self) -> Result<(), String> {
        self.taken += 1;
        match self.steps {
            Some(max) if self.taken > max => Err(format!("budget: step {} > {max} steps", self.taken)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Price = Price { input: 2.0, output: 10.0, cached_input: Some(0.2), cache_write: None };

    #[test]
    fn reserve_uses_worst_case() {
        let b = Budget::new(&BudgetCfg { usd: Some(0.01), steps: None });
        // 2000 bytes -> 1000 tokens x $2/M = $0.002, plus 500 out x $10/M = $0.005 -> $0.007 fits
        assert!(b.reserve(Some(&P), 2000, 500).is_ok());
        // 1000 out -> $0.002 + $0.010 = $0.012 > $0.01
        assert!(b.reserve(Some(&P), 2000, 1000).is_err());
        assert!(Budget::new(&BudgetCfg::default()).reserve(None, 10_000_000, 100_000).is_ok());
        assert!(b.reserve(None, 1, 1).is_err());
    }

    #[test]
    fn reserve_allows_worst_case_exactly_at_the_limit() {
        // worst case: 1000 tokens x $2/M + 500 out x $10/M = $0.007, exactly the limit.
        let b = Budget::new(&BudgetCfg { usd: Some(0.007), steps: None });
        assert!(b.reserve(Some(&P), 2000, 500).is_ok());
        let b = Budget::new(&BudgetCfg { usd: Some(0.0069999), steps: None });
        assert!(b.reserve(Some(&P), 2000, 500).is_err());
    }

    #[test]
    fn cjk_input_is_overestimated() {
        let text = "数".repeat(1000); // about 1000 real tokens, 3000 UTF-8 bytes
        let b = Budget::new(&BudgetCfg { usd: Some(0.0025), steps: None });
        // real cost 1000 x $2/M = $0.002 would fit, but the reservation counts 1500 tokens = $0.003
        assert!(b.reserve(Some(&P), text.len(), 0).is_err());
    }

    #[test]
    fn settle_prices_cache_separately() {
        let mut b = Budget::new(&BudgetCfg { usd: Some(1.0), steps: None });
        let u = Usage { input: 1_000_000, output: 100_000, cache_read: 1_000_000, cache_write: 1_000_000 };
        let cost = b.settle(Some(&P), &u);
        // 2.0 input + 1.0 output + 0.2 cache read + 2.5 cache write (1.25 x input)
        assert!((cost - 5.7).abs() < 1e-9, "{cost}");
        assert!((b.spent() - 5.7).abs() < 1e-9);
    }

    #[test]
    fn steps_limit() {
        let mut b = Budget::new(&BudgetCfg { usd: None, steps: Some(2) });
        assert!(b.step().is_ok());
        assert!(b.step().is_ok());
        assert!(b.step().is_err());
    }
}
