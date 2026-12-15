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
        let worst = worst_case(p, request_bytes, max_tokens);
        if self.spent + worst > limit {
            Err(format!(
                "budget: ${:.4} spent + ${:.4} worst case for the next call > ${limit:.2} limit",
                self.spent, worst
            ))
        } else {
            Ok(())
        }
    }

    /// Charges the reserved worst case for a call that was billed but whose usage is unknown.
    pub fn charge_worst(&mut self, p: &Price, request_bytes: usize, max_tokens: u32) -> f64 {
        let cost = worst_case(p, request_bytes, max_tokens);
        self.spent += cost;
        cost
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

fn worst_case(p: &Price, request_bytes: usize, max_tokens: u32) -> f64 {
    ((request_bytes as f64 / 2.0).ceil() * p.input + max_tokens as f64 * p.output) / 1e6
}

#[cfg(test)]
#[path = "tests/budget.rs"]
mod tests;
