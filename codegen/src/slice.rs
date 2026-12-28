//! Slices raw OpenAPI 3.0/3.1 JSON values to configured paths and reachable
//! components without external `jq` filters.

use std::collections::{BTreeSet, VecDeque};

use serde_json::{Map, Value, json};

use crate::CodegenError;

/// Fixed HTTP method keys of an OpenAPI Path Item Object.
const PATH_METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// Keeps only `required_paths`, strips streaming/multipart media types unused
/// by `lookup`, relaxes `additionalProperties: false` for forward
/// compatibility, and prunes unreachable `#/components/*` entries.
pub(crate) fn slice_openapi(
    raw_doc: &Value,
    required_paths: &[String],
    provider_name: &str,
) -> Result<Value, CodegenError> {
    let mut doc = raw_doc.clone();
    let root = doc
        .as_object_mut()
        .ok_or_else(|| CodegenError::RootNotObject {
            provider: provider_name.to_owned(),
        })?;

    let kept_paths = filter_paths(root, required_paths, provider_name)?;
    root.insert("paths".to_owned(), Value::Object(kept_paths));

    normalize_responses(&mut doc);
    let reachable = collect_reachable_refs(&doc);
    prune_components(&mut doc, &reachable);
    relax_additional_properties(&mut doc);

    Ok(doc)
}

fn normalize_responses(doc: &mut Value) {
    if let Some(paths) = doc.get_mut("paths").and_then(Value::as_object_mut) {
        paths
            .values_mut()
            .filter_map(Value::as_object_mut)
            .for_each(normalize_path_item_responses);
    }
    if let Some(responses) = doc
        .get_mut("components")
        .and_then(|c| c.get_mut("responses"))
        .and_then(Value::as_object_mut)
    {
        responses.values_mut().for_each(normalize_response_object);
    }
}

fn normalize_path_item_responses(path_obj: &mut Map<String, Value>) {
    for method in PATH_METHODS {
        let Some(responses) = path_obj
            .get_mut(method)
            .and_then(|op| op.get_mut("responses"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        responses.values_mut().for_each(normalize_response_object);
    }
}

fn normalize_response_object(response: &mut Value) {
    let Some(obj) = response.as_object_mut() else {
        return;
    };
    if obj.contains_key("$ref") {
        return;
    }
    obj.remove("headers");
    if !obj.contains_key("content") {
        obj.insert(
            "content".to_owned(),
            json!({
                "application/octet-stream": {
                    "schema": {
                        "type": "string",
                        "format": "binary"
                    }
                }
            }),
        );
    }
}

fn filter_paths(
    root: &mut Map<String, Value>,
    required_paths: &[String],
    provider_name: &str,
) -> Result<Map<String, Value>, CodegenError> {
    let paths_obj = root
        .get("paths")
        .and_then(Value::as_object)
        .ok_or_else(|| CodegenError::MissingPaths {
            provider: provider_name.to_owned(),
        })?;

    let mut kept = Map::new();
    for path_key in required_paths {
        let Some(path_entry) = paths_obj.get(path_key) else {
            return Err(CodegenError::MissingRequiredPath {
                provider: provider_name.to_owned(),
                path: path_key.clone(),
            });
        };
        let mut cleaned = path_entry.clone();
        strip_unused_media(&mut cleaned);
        kept.insert(path_key.clone(), cleaned);
    }
    Ok(kept)
}

fn strip_unused_media(path_entry: &mut Value) {
    let Some(obj) = path_entry.as_object_mut() else {
        return;
    };
    for method in PATH_METHODS {
        let Some(operation) = obj.get_mut(method).and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(req_content) = operation
            .get_mut("requestBody")
            .and_then(|body| body.get_mut("content"))
            .and_then(Value::as_object_mut)
        {
            req_content.remove("multipart/form-data");
        }
        if let Some(responses) = operation
            .get_mut("responses")
            .and_then(Value::as_object_mut)
        {
            for response in responses.values_mut() {
                if let Some(content) = response.get_mut("content").and_then(Value::as_object_mut) {
                    content.remove("text/event-stream");
                }
            }
        }
    }
}

fn collect_reachable_refs(doc: &Value) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    if let Some(paths) = doc.get("paths") {
        enqueue_refs(paths, &mut seen, &mut queue);
    }
    while let Some(pointer) = queue.pop_front() {
        if let Some(target) = resolve_pointer(doc, &pointer) {
            enqueue_refs(target, &mut seen, &mut queue);
        }
    }
    seen
}

fn enqueue_refs(node: &Value, seen: &mut BTreeSet<String>, queue: &mut VecDeque<String>) {
    match node {
        Value::Object(map) => {
            if let Some(reference) = map.get("$ref").and_then(Value::as_str)
                && reference.starts_with("#/")
                && seen.insert(reference.to_owned())
            {
                queue.push_back(reference.to_owned());
            }
            for child in map.values() {
                enqueue_refs(child, seen, queue);
            }
        }
        Value::Array(entries) => {
            for child in entries {
                enqueue_refs(child, seen, queue);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn resolve_pointer<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    let trimmed = pointer.strip_prefix("#/")?;
    let mut cursor = root;
    for raw_token in trimmed.split('/') {
        let token = raw_token.replace("~1", "/").replace("~0", "~");
        cursor = match cursor {
            Value::Object(map) => map.get(&token)?,
            Value::Array(entries) => {
                let index: usize = token.parse().ok()?;
                entries.get(index)?
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => return None,
        };
    }
    Some(cursor)
}

fn prune_components(doc: &mut Value, reachable: &BTreeSet<String>) {
    let Some(components) = doc.get_mut("components").and_then(Value::as_object_mut) else {
        return;
    };
    for (section, entries) in components.iter_mut() {
        if section == "securitySchemes" {
            continue;
        }
        if let Some(map) = entries.as_object_mut() {
            map.retain(|name, _| reachable.contains(&format!("#/components/{section}/{name}")));
        }
    }
}

fn relax_additional_properties(node: &mut Value) {
    match node {
        Value::Object(map) => {
            if map.get("additionalProperties") == Some(&Value::Bool(false)) {
                map.remove("additionalProperties");
            }
            for child in map.values_mut() {
                relax_additional_properties(child);
            }
        }
        Value::Array(entries) => {
            for child in entries {
                relax_additional_properties(child);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[cfg(test)]
mod tests;
