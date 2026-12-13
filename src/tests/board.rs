use super::*;
use serde_json::json;

fn kinds() -> Kinds {
    let mut f = Fields::new();
    f.insert("claim".into(), FieldType::String);
    f.insert("score".into(), FieldType::Integer);
    BTreeMap::from([("finding".to_string(), f)])
}

#[test]
fn validates_fields() {
    let k = kinds();
    assert!(validate(&k, "finding", &json!({"claim": "x", "score": 3})).is_ok());
    assert_eq!(validate(&k, "finding", &json!({"claim": "x"})).unwrap_err(), "missing field `score`");
    assert_eq!(validate(&k, "finding", &json!({"claim": 1, "score": 3})).unwrap_err(), "field `claim` must be string");
    assert_eq!(validate(&k, "finding", &json!({"claim": "x", "score": 1.5})).unwrap_err(), "field `score` must be integer");
    assert_eq!(validate(&k, "finding", &json!({"claim": "x", "score": 3, "z": 0})).unwrap_err(), "unknown field `z`");
    assert_eq!(validate(&k, "nope", &json!({})).unwrap_err(), "unknown kind `nope`");
    assert_eq!(validate(&k, "finding", &json!("text")).unwrap_err(), "data must be a JSON object");
}

#[test]
fn schema_lists_required_fields() {
    let s = schema_for(&kinds()["finding"]);
    assert_eq!(s["properties"]["score"]["type"], "integer");
    assert_eq!(s["required"], json!(["claim", "score"]));
    assert_eq!(s["additionalProperties"], false);
}

#[test]
fn board_counts_and_views_in_order() {
    let mut b = Board::default();
    b.push("q", json!({}), "run");
    b.push("f", json!({"i": 1}), "a");
    let last = b.push("f", json!({"i": 2}), "a");
    assert_eq!(last.n, 3);
    assert_eq!(b.count_upto("f", 1), 1);
    assert_eq!(b.count_upto("f", 2), 2);
    let v = b.view(&["f".to_string()]);
    assert_eq!(v.iter().map(|e| e.n).collect::<Vec<_>>(), vec![2, 3]);
}
