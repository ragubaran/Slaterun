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
