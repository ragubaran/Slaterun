use crate::canon::{canonical, hash_hex};
use serde_json::Value;
use std::collections::HashMap;

/// Counts identical (agent, request, result) repeats.
#[derive(Debug, Default)]
pub struct LoopDetector {
    counts: HashMap<(String, String), u32>,
}

impl LoopDetector {
    pub fn observe(&mut self, agent: &str, effect_key: &str, result: &Value, threshold: u32) -> Result<(), String> {
        let fingerprint = hash_hex(&[effect_key.as_bytes(), canonical(result).as_bytes()]);
        let count = self.counts.entry((agent.to_string(), fingerprint)).or_insert(0);
        *count += 1;
        if *count >= threshold {
            Err(format!("loop: `{agent}` repeated the same call with the same result {count} times"))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn third_identical_repeat_stops() {
        let mut d = LoopDetector::default();
        assert!(d.observe("a", "k", &json!("ok"), 3).is_ok());
        assert!(d.observe("a", "k", &json!("ok"), 3).is_ok());
        assert!(d.observe("b", "k", &json!("ok"), 3).is_ok());
        assert!(d.observe("a", "k", &json!("other"), 3).is_ok());
        assert!(d.observe("a", "k", &json!("ok"), 3).unwrap_err().contains("3 times"));
    }
}
