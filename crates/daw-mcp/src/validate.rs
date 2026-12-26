//! Checks tool arguments against the tool's published `inputSchema` before
//! anything runs.
//!
//! Tools used to read arguments leniently: an unknown key was ignored and a
//! missing or mistyped value fell back to a default, so a note without
//! `start` silently landed on beat 1 and `"vel": 30` played at velocity 96.
//! The schemas already describe what each tool accepts, so the same JSON
//! that clients see is the contract that is enforced.
//!
//! Supported keywords are the ones the schemas use: `type`, `enum`,
//! `const`, `minimum`, `maximum`, `minItems`, `maxItems`, `items`,
//! `required`, `properties`, `additionalProperties`, `oneOf` and `anyOf`.
//! An object schema that lists `properties` is closed unless it sets
//! `additionalProperties: true`; free-form maps (plug-in `params`,
//! `synth_patch`) declare no properties and stay open. String enums match
//! case-insensitively after trimming, and [`canonical_tool_args`] then
//! rewrites them to the spelling the schema lists: several tools compare
//! those strings exactly, so `"Read"` or `"Stop"` used to pass validation
//! and then do something else (or nothing) without saying why.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{Map, Value};

fn schemas() -> &'static HashMap<String, Value> {
    static SCHEMAS: OnceLock<HashMap<String, Value>> = OnceLock::new();
    SCHEMAS.get_or_init(|| {
        crate::protocol::tool_definitions()
            .into_iter()
            .filter_map(|tool| {
                let name = tool["name"].as_str()?.to_owned();
                let mut schema = tool["inputSchema"].clone();
                if name == "batch" {
                    // Each action is checked against its own tool's schema with an
                    // indexed batch error; a 40-name enum message helps nobody.
                    if let Some(items) = schema
                        .pointer_mut("/properties/actions/items/properties/tool")
                        .and_then(Value::as_object_mut)
                    {
                        items.remove("enum");
                    }
                }
                Some((name, schema))
            })
            .collect()
    })
}

/// Validates `args` for the tool `name`. Unknown tools pass, so the caller
/// still reports them as unknown.
pub fn validate_tool_args(name: &str, args: &Map<String, Value>) -> Result<(), String> {
    validate(name, args, false)
}

/// [`validate_tool_args`] for one `batch` action, whose top-level values may
/// be `{"from_action": "1/track_id"}` references resolved while it runs.
pub fn validate_batch_action_args(name: &str, args: &Map<String, Value>) -> Result<(), String> {
    validate(name, args, true)
}

/// The arguments with every string enum value spelled as the schema lists
/// it, or `None` when they already are. Call after validation passed.
#[must_use]
pub fn canonical_tool_args(name: &str, args: &Map<String, Value>) -> Option<Map<String, Value>> {
    let schema = schemas().get(name)?;
    let mut value = Value::Object(args.clone());
    if !canonicalize(schema, &mut value) {
        return None;
    }
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// [`canonical_tool_args`] in place, for a `batch` action. Returns whether
/// anything changed.
pub fn canonicalize_tool_args(name: &str, args: &mut Map<String, Value>) -> bool {
    match canonical_tool_args(name, args) {
        Some(canonical) => {
            *args = canonical;
            true
        }
        None => false,
    }
}

fn canonicalize(schema: &Value, value: &mut Value) -> bool {
    if !schema.is_object() {
        return false;
    }
    let mut changed = false;
    if let (Some(Value::Array(allowed)), Some(text)) = (schema.get("enum"), value.as_str())
        && !allowed.iter().any(|a| a.as_str() == Some(text))
        && let Some(canonical) = allowed
            .iter()
            .filter_map(Value::as_str)
            .find(|a| a.eq_ignore_ascii_case(text.trim()))
    {
        *value = Value::String(canonical.to_owned());
        changed = true;
    }
    match value {
        Value::Object(obj) => {
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                for (key, item) in obj.iter_mut() {
                    if let Some(item_schema) = properties.get(key) {
                        changed |= canonicalize(item_schema, item);
                    }
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for item in items.iter_mut() {
                    changed |= canonicalize(item_schema, item);
                }
            }
        }
        _ => {}
    }
    for keyword in ["oneOf", "anyOf"] {
        if let Some(Value::Array(branches)) = schema.get(keyword)
            && let Some(branch) = branches
                .iter()
                .find(|branch| check(branch, value, "", true).is_ok())
        {
            changed |= canonicalize(branch, value);
        }
    }
    changed
}

fn validate(name: &str, args: &Map<String, Value>, allow_refs: bool) -> Result<(), String> {
    let Some(schema) = schemas().get(name) else {
        return Ok(());
    };
    check(schema, &Value::Object(args.clone()), "", allow_refs)
        .map_err(|err| format!("{name}: {err}"))
}

fn is_reference(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == 1 && o.get("from_action").is_some_and(Value::is_string))
}

fn at(path: &str) -> String {
    if path.is_empty() {
        "arguments".to_owned()
    } else {
        format!("`{path}`")
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn type_matches(kind: &str, value: &Value) -> bool {
    match kind {
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn enum_matches(allowed: &Value, value: &Value) -> bool {
    if allowed == value {
        return true;
    }
    match (allowed.as_str(), value.as_str()) {
        (Some(a), Some(v)) => a.eq_ignore_ascii_case(v.trim()),
        _ => false,
    }
}

fn check(schema: &Value, value: &Value, path: &str, allow_refs: bool) -> Result<(), String> {
    if !schema.is_object() {
        return Ok(());
    }
    match schema.get("type") {
        Some(Value::String(kind)) if !type_matches(kind, value) => {
            return Err(format!(
                "{} must be {kind}, got {}",
                at(path),
                type_name(value)
            ));
        }
        Some(Value::Array(kinds))
            if !kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|k| type_matches(k, value)) =>
        {
            let names: Vec<_> = kinds.iter().filter_map(Value::as_str).collect();
            return Err(format!(
                "{} must be one of {}, got {}",
                at(path),
                names.join(", "),
                type_name(value)
            ));
        }
        _ => {}
    }
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|a| enum_matches(a, value))
    {
        let names: Vec<String> = allowed.iter().map(Value::to_string).collect();
        return Err(format!("{} must be one of {}", at(path), names.join(", ")));
    }
    if let Some(expected) = schema.get("const")
        && !enum_matches(expected, value)
    {
        return Err(format!("{} must be {expected}", at(path)));
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            return Err(format!("{} must be at least {min}, got {value}", at(path)));
        }
        if let Some(min) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
            && n <= min
        {
            return Err(format!(
                "{} must be greater than {min}, got {value}",
                at(path)
            ));
        }
        if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            return Err(format!("{} must be at most {max}, got {value}", at(path)));
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
            && (items.len() as u64) < min
        {
            return Err(format!("{} needs at least {min} item(s)", at(path)));
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
            && (items.len() as u64) > max
        {
            return Err(format!("{} exceeds the limit of {max} item(s)", at(path)));
        }
        if let Some(item_schema) = schema.get("items") {
            for (idx, item) in items.iter().enumerate() {
                check(
                    item_schema,
                    item,
                    &format!("{}[{idx}]", path_or(path)),
                    false,
                )?;
            }
        }
    }
    if let Some(obj) = value.as_object() {
        check_object(schema, obj, path, allow_refs)?;
    }
    for keyword in ["oneOf", "anyOf"] {
        let Some(Value::Array(branches)) = schema.get(keyword) else {
            continue;
        };
        let mut first_error = None;
        let matched = branches
            .iter()
            .any(|branch| match check(branch, value, path, allow_refs) {
                Ok(()) => true,
                Err(err) => {
                    first_error.get_or_insert(err);
                    false
                }
            });
        if !matched {
            return Err(match (branches.len(), first_error) {
                (1, Some(err)) => err,
                _ => format!("{} does not match any accepted form", at(path)),
            });
        }
    }
    Ok(())
}

fn path_or(path: &str) -> &str {
    if path.is_empty() { "arguments" } else { path }
}

fn check_object(
    schema: &Value,
    obj: &Map<String, Value>,
    path: &str,
    allow_refs: bool,
) -> Result<(), String> {
    let properties = schema.get("properties").and_then(Value::as_object);
    let closed = match schema.get("additionalProperties") {
        Some(Value::Bool(open)) => !open,
        Some(_) => false,
        None => properties.is_some_and(|p| !p.is_empty() || path.is_empty()),
    };
    for (key, value) in obj {
        match properties.and_then(|p| p.get(key)) {
            // Only the value is deferred. Its key must exist in a closed
            // schema and remains visible to required/anyOf/oneOf checks.
            Some(_) if allow_refs && is_reference(value) => {}
            Some(prop) => check(prop, value, &join(path, key), false)?,
            None if closed => {
                let mut known: Vec<&str> = properties
                    .into_iter()
                    .flat_map(|p| p.keys())
                    .map(String::as_str)
                    .collect();
                known.sort_unstable();
                return Err(if known.is_empty() {
                    format!("{} takes no arguments, got `{key}`", at(path))
                } else {
                    format!(
                        "unknown argument {} (accepted: {})",
                        at(&join(path, key)),
                        known.join(", ")
                    )
                });
            }
            None => {}
        }
    }
    if let Some(Value::Array(required)) = schema.get("required") {
        for key in required.iter().filter_map(Value::as_str) {
            if !obj.contains_key(key) {
                return Err(format!("{} is required", at(&join(path, key))));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn every_published_schema_is_an_object_schema() {
        for (name, schema) in schemas() {
            assert_eq!(schema["type"], "object", "{name}");
        }
    }

    #[test]
    fn rejects_unknown_missing_and_mistyped_arguments() {
        let note = |n: Value| json!({"track": 1, "notes": [n]});
        let err =
            validate_tool_args("write_midi_notes", &args(note(json!({"pitch": 60})))).unwrap_err();
        assert!(err.contains("`notes[0].start` is required"), "{err}");
        let err = validate_tool_args(
            "write_midi_notes",
            &args(note(json!({"pitch": 60, "start": 1, "vel": 30}))),
        )
        .unwrap_err();
        assert!(err.contains("unknown argument `notes[0].vel`"), "{err}");
        let err = validate_tool_args(
            "write_midi_notes",
            &args(json!({"track": 1, "clip_lenght": "2 bars"})),
        )
        .unwrap_err();
        assert!(err.contains("unknown argument `clip_lenght`"), "{err}");
        let err = validate_tool_args(
            "transform_notes",
            &args(json!({"track": 1, "operation": "humanize", "velocity_range": 300})),
        )
        .unwrap_err();
        assert!(err.contains("at most 127"), "{err}");
        let err = validate_tool_args(
            "transform_notes",
            &args(json!({"track": 1, "operation": "humanize", "seed": "7"})),
        )
        .unwrap_err();
        assert!(err.contains("`seed` must be integer, got string"), "{err}");
        let err = validate_tool_args("set_track_mix", &args(json!({"track": 1, "volume": 2.0})))
            .unwrap_err();
        assert!(err.contains("at most 1.5"), "{err}");
        let err = validate_tool_args("get_overdaw_context", &args(json!({"x": 1}))).unwrap_err();
        assert!(err.contains("takes no arguments"), "{err}");
    }

    #[test]
    fn batch_references_must_name_an_accepted_argument() {
        let reference = json!({"from_action":"1/track_id"});
        let err = validate_batch_action_args("write_midi_notes", &args(json!({"trck":reference})))
            .unwrap_err();
        assert!(err.contains("unknown argument `trck`"), "{err}");
        validate_batch_action_args("write_midi_notes", &args(json!({"track":reference}))).unwrap();
        // Even a tool with an empty property table is closed at the root.
        assert!(
            validate_batch_action_args("get_session_overview", &args(json!({"x":reference})))
                .is_err()
        );
        // A legitimate deferred field does not close an unrelated free-form map.
        validate_batch_action_args(
            "create_track",
            &args(json!({
                "output_bus":reference, "params":{"Cutoff":0.4}
            })),
        )
        .unwrap();
    }

    #[test]
    fn accepts_valid_and_lenient_forms_the_tools_already_take() {
        validate_tool_args(
            "write_midi_notes",
            &args(json!({"track": "Keys", "mode": " Replace ", "notes": [
                {"pitch": "C4", "start": "1.1.1", "duration": "1/8", "velocity": 90},
                {"pitches": [60, 64, 67], "start": 2}
            ]})),
        )
        .unwrap();
        validate_tool_args("list_plugins", &args(json!({"format": "lv2"}))).unwrap();
        // Free-form maps stay open.
        validate_tool_args(
            "create_track",
            &args(json!({"name": "Bass", "params": {"Cutoff": 0.4, "anything": 1}})),
        )
        .unwrap();
        validate_tool_args("not_a_tool", &args(json!({"x": 1}))).unwrap();
    }

    #[test]
    fn exclusive_minimum_rejects_boundary_value() {
        let err = validate_tool_args(
            "write_pitch_glide",
            &args(json!({
                "track_id": 1,
                "clip_id": 1,
                "note_id": 1,
                "semitones": 2,
                "duration_ticks": 120,
                "bend_range_semitones": 0
            })),
        )
        .unwrap_err();
        assert!(err.contains("greater than 0"), "{err}");
        validate_tool_args(
            "write_pitch_glide",
            &args(json!({
                "track_id": 1,
                "clip_id": 1,
                "note_id": 1,
                "semitones": 2,
                "duration_ticks": 120,
                "bend_range_semitones": 0.5
            })),
        )
        .unwrap();
    }
}
