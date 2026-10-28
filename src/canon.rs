use serde_json::Value;

/// Canonical JSON: object keys sorted bytewise, no whitespace.
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string serializes"));
                out.push(':');
                write_canonical(&map[k.as_str()], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&serde_json::to_string(scalar).expect("scalar serializes")),
    }
}

/// BLAKE3 over length-prefixed parts, as 64 lowercase hex characters.
pub fn hash_hex(parts: &[&[u8]]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().to_hex().to_string()
}

#[cfg(test)]
mod tests {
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
}
