use super::*;
use serde_json::{Value, json};

#[test]
fn key_order_does_not_change_canonical_form() {
    let a: Value = serde_json::from_str(r#"{"b":1,"a":{"d":[2,{"y":1,"x":0}],"c":"é"}}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"a":{"c":"é","d":[2,{"x":0,"y":1}]},"b":1}"#).unwrap();
    assert_eq!(canonical(&a), canonical(&b));
    assert_eq!(canonical(&a), r#"{"a":{"c":"é","d":[2,{"x":0,"y":1}]},"b":1}"#);
}

#[test]
fn scalars_and_empty_containers() {
    assert_eq!(canonical(&json!({})), "{}");
    assert_eq!(canonical(&json!([])), "[]");
    assert_eq!(canonical(&json!(null)), "null");
    assert_eq!(canonical(&json!("a\"b")), r#""a\"b""#);
}

#[test]
fn hash_separates_parts_and_is_hex() {
    assert_ne!(hash_hex(&[b"ab", b"c"]), hash_hex(&[b"a", b"bc"]));
    let h = hash_hex(&[b"x"]);
    assert_eq!(h.len(), 64);
    assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(h, hash_hex(&[b"x"]));
}
