use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
}

impl FieldType {
    pub fn json_type(self) -> &'static str {
        match self {
            FieldType::String => "string",
            FieldType::Number => "number",
            FieldType::Integer => "integer",
            FieldType::Boolean => "boolean",
            FieldType::Object => "object",
            FieldType::Array => "array",
        }
    }

    fn matches(self, v: &Value) -> bool {
        match self {
            FieldType::String => v.is_string(),
            FieldType::Number => v.is_number(),
            FieldType::Integer => v.is_i64() || v.is_u64(),
            FieldType::Boolean => v.is_boolean(),
            FieldType::Object => v.is_object(),
            FieldType::Array => v.is_array(),
        }
    }
}

pub type Fields = BTreeMap<String, FieldType>;
pub type Kinds = BTreeMap<String, Fields>;

/// Every declared field present with the right type, and nothing undeclared.
pub fn check_fields(fields: &Fields, data: &Value) -> Result<(), String> {
    let obj = data.as_object().ok_or("data must be a JSON object")?;
    for (name, ty) in fields {
        let v = obj.get(name).ok_or_else(|| format!("missing field `{name}`"))?;
        if !ty.matches(v) {
            return Err(format!("field `{name}` must be {}", ty.json_type()));
        }
    }
    if let Some(extra) = obj.keys().find(|k| !fields.contains_key(*k)) {
        return Err(format!("unknown field `{extra}`"));
    }
    Ok(())
}

pub fn validate(kinds: &Kinds, kind: &str, data: &Value) -> Result<(), String> {
    let fields = kinds.get(kind).ok_or_else(|| format!("unknown kind `{kind}`"))?;
    check_fields(fields, data)
}

/// JSON Schema for a field map, used in prompts and tool definitions.
pub fn schema_for(fields: &Fields) -> Value {
    let props: serde_json::Map<String, Value> =
        fields.iter().map(|(n, t)| (n.clone(), json!({"type": t.json_type()}))).collect();
    json!({
        "type": "object",
        "properties": props,
        "required": fields.keys().collect::<Vec<_>>(),
        "additionalProperties": false,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub n: u64,
    pub kind: String,
    pub data: Value,
    pub by: String,
}

#[derive(Debug, Default)]
pub struct Board {
    pub entries: Vec<Entry>,
}

impl Board {
    pub fn push(&mut self, kind: &str, data: Value, by: &str) -> Entry {
        let entry = Entry { n: self.entries.len() as u64 + 1, kind: kind.to_string(), data, by: by.to_string() };
        self.entries.push(entry.clone());
        entry
    }

    /// Entries of `kind` among the first `idx + 1` entries.
    pub fn count_upto(&self, kind: &str, idx: usize) -> usize {
        self.entries.iter().take(idx + 1).filter(|e| e.kind == kind).count()
    }

    /// Entries of the given kinds, oldest first.
    pub fn view(&self, kinds: &[String]) -> Vec<&Entry> {
        self.entries.iter().filter(|e| kinds.contains(&e.kind)).collect()
    }

    /// One entry by its 1-based entry number.
    pub fn get(&self, n: u64) -> Option<&Entry> {
        n.checked_sub(1).and_then(|i| self.entries.get(i as usize)).filter(|e| e.n == n)
    }
}

#[cfg(test)]
mod tests {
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
}
