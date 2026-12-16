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

#[test]
fn charge_worst_books_the_reserved_worst_case() {
    let mut b = Budget::new(&BudgetCfg { usd: Some(1.0), steps: None });
    // 2000 request bytes -> 1000 tokens x $2/M, plus 500 output tokens x $10/M
    let cost = b.charge_worst(&P, 2000, 500);
    assert!((cost - 0.007).abs() < 1e-9, "{cost}");
    assert!((b.spent() - 0.007).abs() < 1e-9);
}
