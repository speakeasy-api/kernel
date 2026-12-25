//! Which answers to an agent's questions may be repeated outside the request.
use serde_json::Value;
use std::collections::HashSet;

/// ACP has no standard mark for this. JSON Schema and harnesses have a few.
fn marked(value: &Value) -> bool {
    value["writeOnly"] == true
        || value["format"] == "password"
        || ["secret", "isSecret", "sensitive"]
            .iter()
            .any(|key| value[*key] == true)
}

/// The fields whose values must not be shown, stored or sent to other devices.
pub fn secrets(schema: &Value) -> HashSet<String> {
    let mut found = HashSet::new();
    let Some(properties) = schema["properties"].as_object() else {
        return found;
    };
    for (name, field) in properties {
        let meta = &field["_meta"];
        let mut nested = meta.as_object().into_iter().flat_map(|m| m.values());
        if marked(field) || marked(meta) || nested.any(marked) {
            found.insert(name.clone());
        }
    }
    // An option and the text typed instead of it are one answer.
    let mut pairs: Vec<(String, String)> = properties
        .keys()
        .filter_map(|name| Some((name.strip_suffix("_custom")?.to_owned(), name.clone())))
        .collect();
    let groups = schema["_meta"]["kit/questions"]["require_answer"].as_array();
    for group in groups.into_iter().flatten() {
        if let (Some(a), Some(b)) = (group["selection"].as_str(), group["custom"].as_str()) {
            pairs.push((a.into(), b.into()));
        }
    }
    for (a, b) in pairs {
        if found.contains(&a) || found.contains(&b) {
            found.extend([a, b]);
        }
    }
    found
}

/// The answers without those fields. Nothing that the schema does not name gets
/// through, because nobody can tell what it is.
pub fn shareable(schema: &Value, content: &Value) -> Value {
    let secrets = secrets(schema);
    let fields = content.as_object().into_iter().flatten();
    let fields = fields.filter(|(name, _)| {
        schema["properties"].get(name.as_str()).is_some() && !secrets.contains(*name)
    });
    Value::Object(fields.map(|(k, v)| (k.clone(), v.clone())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_field_marked_as_secret_is_never_shared() {
        let schema = json!({"properties":{
            "port":{"type":"string"},
            "a":{"type":"string","writeOnly":true},
            "b":{"type":"string","format":"password"},
            "c":{"type":"string","isSecret":true},
            "d":{"type":"string","_meta":{"vendor/field":{"sensitive":true}}},
            "e":{"type":"string","_meta":{"secret":true}},
            "f":{"type":"string"}, "f_custom":{"type":"string","format":"password"},
            "g":{"type":"string","secret":true}, "other":{"type":"string"}},
            "_meta":{"kit/questions":{"require_answer":[{"selection":"g","custom":"other"}]}}});
        let content = json!({"port":"1","a":"x","b":"x","c":"x","d":"x","e":"x","f":"x",
            "f_custom":"x","g":"x","other":"x","unknown":"x"});
        assert_eq!(shareable(&schema, &content), json!({"port":"1"}));
        assert_eq!(shareable(&schema, &Value::Null), json!({}));
        assert!(secrets(&Value::Null).is_empty());
    }
}
