use indexmap::IndexMap;
use serde_json::{json, Value};

use crate::guard::{Guard, WhitelistRule};
use crate::parser::{literal, parse_source};

/// Entry point. `op_value` is either a JSON object or a JSON array.
pub fn process_operation(op_value: &Value, guard: &Guard) -> Value {
    if !guard.has_whitelist() {
        return json!({ "isOk": false, "data": null, "rejected": [], "message": "Whitelist is required" });
    }
    let mut updates: Vec<Value> = Vec::new();
    let mut inserts: Vec<Value> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();

    let entries: Vec<(&str, &serde_json::Map<String, Value>)> = match op_value {
        Value::Object(map) => map
            .iter()
            .filter_map(|(k, v)| v.as_object().map(|obj| (k.as_str(), obj)))
            .collect(),
        Value::Array(arr) => arr
            .iter()
            .flat_map(|item| {
                item.as_object()
                    .into_iter()
                    .flat_map(|obj| obj.iter().filter_map(|(k, v)| v.as_object().map(|o| (k.as_str(), o))))
            })
            .collect(),
        _ => {
            return json!({
                "isOk": false,
                "data": null,
                "rejected": [],
                "message": "@operation must be an object or array"
            });
        }
    };

    for (source_str, fields_obj) in entries {
        if let Err(e) = process_entry(source_str, fields_obj, guard, &mut updates, &mut inserts, &mut rejected) {
            return json!({
                "isOk": false,
                "data": null,
                "rejected": rejected,
                "message": e
            });
        }
    }

    json!({
        "isOk": true,
        "data": {
            "update": updates,
            "insert": inserts
        },
        "rejected": rejected,
        "message": "success"
    })
}

/// Maps a client column name to its real column; `None` if it is not a whitelisted identifier.
/// Column names are handed to the caller, who writes them into its own UPDATE/INSERT,
/// so they must be plain identifiers even when the whitelist allows `*`.
fn real_column(rule: &WhitelistRule, name: &str) -> Option<String> {
    if !crate::guard::is_identifier(name) {
        return None;
    }
    rule.get_mapping(name)
}

fn process_entry(
    source_str: &str,
    fields_obj: &serde_json::Map<String, Value>,
    guard: &Guard,
    updates: &mut Vec<Value>,
    inserts: &mut Vec<Value>,
    rejected: &mut Vec<String>,
) -> Result<(), String> {
    let source = parse_source(source_str)?;
    let table_alias = &source.table_name;

    guard.validate_table(table_alias)?;
    let real_table = guard.resolve_alias(table_alias)?;
    let rule = guard.table_rule(table_alias)?.ok_or("Whitelist is required")?;

    let mut mapped_fields: IndexMap<String, Value> = IndexMap::new();
    for (virtual_col, field_val) in fields_obj {
        match real_column(rule, virtual_col) {
            None => rejected.push(virtual_col.clone()),
            // Values are data: the caller binds them as prepared-statement params.
            Some(real_col_name) => { mapped_fields.insert(real_col_name, field_val.clone()); }
        }
    }

    // The filter becomes the caller's `WHERE col = value`: anything it cannot express
    // (another operator, `$or`, an unknown column) would silently widen the UPDATE.
    if !source.or_groups.is_empty() {
        return Err(format!("$or is not allowed in @operation '{}'", table_alias));
    }
    if !source.filters.is_empty() {
        let mut filter_map: IndexMap<String, Value> = IndexMap::new();
        for filter in &source.filters {
            if filter.operator != "eq" {
                return Err(format!("@operation filter '{}' must be 'field: value' (equality only)", filter.field));
            }
            let real_filter_col = real_column(rule, &filter.field).ok_or_else(|| {
                format!("Column '{}' does not exist in table '{}'", filter.field, table_alias)
            })?;
            filter_map.insert(real_filter_col, literal(&filter.value));
        }
        let mut entry = serde_json::Map::new();
        entry.insert("filter".to_string(), json!(filter_map));
        entry.insert(real_table, json!(mapped_fields));
        updates.push(Value::Object(entry));
    } else {
        let mut entry = serde_json::Map::new();
        entry.insert(real_table, json!(mapped_fields));
        inserts.push(Value::Object(entry));
    }

    Ok(())
}
