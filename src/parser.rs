use indexmap::IndexMap;
use serde_json::Value;

use crate::models::{FilterRule, QueryNode, SourceDef};
use crate::guard::Guard;

/// LIMIT cap; also the default LIMIT of a list that gives none (DoS guard).
pub const MAX_QUERY_LIMIT: u64 = 10_000;
/// Deeper OFFSETs are rejected, not clamped: clamping silently returned the wrong page.
pub const MAX_QUERY_OFFSET: u64 = 1_000_000;
/// Query tree size cap: every node adds JOINs/subqueries to one SQL statement.
pub const MAX_QUERY_NODES: usize = 256;

/// Splits `@source` rule arguments by top-level commas only, ignoring commas inside
/// `(...)`, `[...]`, `{...}` and `'...'` literals (`''` toggles twice, so it stays inside).
/// Without this, `role: in (1, 2, 3)` would be split into three broken parts.
pub(crate) fn split_source_args(s: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut depth: i32 = 0;
    let mut in_quote = false;
    for c in s.chars() {
        if c == '\'' {
            in_quote = !in_quote;
        }
        if in_quote || c == '\'' {
            current.push(c);
            continue;
        }
        match c {
            '(' | '[' | '{' => { depth += 1; current.push(c); }
            ')' | ']' | '}' => { depth -= 1; current.push(c); }
            ',' if depth == 0 => {
                let t = current.trim().to_string();
                if !t.is_empty() { parts.push(t); }
                current.clear();
            }
            _ => current.push(c),
        }
    }
    let t = current.trim().to_string();
    if !t.is_empty() { parts.push(t); }
    parts
}

/// Splits `table[rules]` into the table name and the optional rules text.
fn split_source(source_str: &str) -> Option<(&str, Option<&str>)> {
    let (name, rules) = match source_str.split_once('[') {
        Some((name, rest)) => (name, Some(rest.strip_suffix(']')?)),
        None => (source_str, None),
    };
    // A newline has no place in a source string (it was rejected by the former regex too).
    if !crate::guard::is_name(name) || rules.is_some_and(|r| r.contains('\n')) {
        return None;
    }
    Some((name, rules))
}

/// Splits one `field: <op> value` rule. A rule without `:` is an error, never skipped:
/// a silently dropped filter returns more rows than the client asked for.
fn split_rule(part: &str) -> Result<(&str, &str), String> {
    part.split_once(':')
        .map(|(field, rest)| (field.trim(), rest.trim()))
        .ok_or_else(|| format!("Invalid rule '{}': expected 'field: value'", part))
}

fn parse_count(name: &str, value: &str) -> Result<u64, String> {
    value.parse::<u64>().map_err(|_| format!("{} must be a non-negative integer, got '{}'", name, value))
}

pub fn parse_source(source_str: &str) -> Result<SourceDef, String> {
    let (table_name, rules) = split_source(source_str)
        .ok_or_else(|| format!("Invalid @source format: {}", source_str))?;
    let table_name = table_name.to_string();

    let mut filters = Vec::new();
    let mut or_groups: Vec<Vec<FilterRule>> = Vec::new();
    let mut limit = None;
    let mut offset = None;
    let mut order = None;
    let mut join_type = None;
    let mut rel = None;

    for part in split_source_args(rules.unwrap_or("").trim()) {
        let (field, rest) = split_rule(&part)?;
        match field {
            "$limit" => limit = Some(parse_count("$limit", rest)?.min(MAX_QUERY_LIMIT)),
            "$offset" => {
                let n = parse_count("$offset", rest)?;
                if n > MAX_QUERY_OFFSET {
                    return Err(format!("$offset must not exceed {}", MAX_QUERY_OFFSET));
                }
                offset = Some(n);
            }
            "$order" => {
                Guard::check_order_format(rest)?;
                order = Some(rest.to_string());
            }
            "$join" => {
                let lower = rest.to_lowercase();
                if !matches!(lower.as_str(), "left" | "->" | "right" | "<-" | "inner" | "-><-" | "full" | "<->" | "cross") {
                    return Err(format!("Unknown $join type: {}", rest));
                }
                join_type = Some(lower);
            }
            "$rel" => {
                if !crate::guard::is_name(rest) {
                    return Err(format!("Invalid $rel: {}", rest));
                }
                rel = Some(rest.to_string());
            }
            "$or" => {
                let inner = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')).unwrap_or(rest);
                let mut group = Vec::new();
                for or_part in split_source_args(inner) {
                    let (or_field, or_rest) = split_rule(&or_part)?;
                    let (operator, value) = parse_operator_and_value(or_rest);
                    group.push(FilterRule { field: or_field.to_string(), operator, value });
                }
                if !group.is_empty() {
                    or_groups.push(group);
                }
            }
            _ => {
                let (operator, value) = parse_operator_and_value(rest);
                filters.push(FilterRule { field: field.to_string(), operator, value });
            }
        }
    }

    Ok(SourceDef { table_name, filters, or_groups, limit, offset, order, join_type, rel, from_macro: false })
}

/// `'...'` → its text (`''` → `'`); `None` when `s` is not exactly one quoted literal.
/// A quoted rule value is always text, whatever it contains: callers quote user input.
pub(crate) fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
    let lone_quote = inner.replace("''", "").contains('\'');
    (!lone_quote).then(|| inner.replace("''", "'"))
}

/// A bound filter value: `'...'` is text; a canonical integer is a number; anything else
/// stays text (a float parse turned `NaN`/`1e400` into null and `007` into 7).
pub(crate) fn literal(s: &str) -> Value {
    if let Some(text) = unquote(s) { return Value::String(text); }
    match s.parse::<i64>() {
        Ok(n) if n.to_string() == s => Value::from(n),
        _ => Value::String(s.to_string()),
    }
}

/// Parses the value part of a rule (everything after `field:`) into (operator, value).
/// Values keep their quotes; they are removed when the value is bound (`unquote`).
pub(crate) fn parse_operator_and_value(input: &str) -> (String, String) {
    let input = input.trim();
    let op = |name: &str, value: &str| (name.to_string(), value.trim().to_string());
    if unquote(input).is_some() {
        op("eq", input)
    } else if input.eq_ignore_ascii_case("null") {
        op("is_null", "")
    } else if input.eq_ignore_ascii_case("!null") {
        op("is_not_null", "")
    } else if let Some(v) = input.strip_prefix("!:") {
        op("neq", v)
    } else if let Some(v) = input.strip_prefix('>') {
        op("gt", v)
    } else if let Some(v) = input.strip_prefix('<') {
        op("lt", v)
    } else if let Some(v) = input.strip_prefix('~') {
        op("like", v)
    } else if input.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("in ")) {
        op("in", &input[3..])
    } else if input.contains("..") {
        op("between", input)
    } else {
        op("eq", input.strip_prefix(':').unwrap_or(input))
    }
}

/// RIGHT/FULL/CROSS on a child return child rows outside the root's filters (and CROSS with ON
/// is invalid SQL): a client may choose only `left`/`inner`. Macros are trusted.
fn check_client_join(src: &SourceDef) -> Result<(), String> {
    match src.join_type.as_deref() {
        None | Some("left" | "->" | "inner" | "-><-") => Ok(()),
        Some(jt) => Err(format!("$join: {} is not allowed in a client query (use left or inner)", jt)),
    }
}

fn merge_json_objects(base: &mut serde_json::Map<String, Value>, override_map: &serde_json::Map<String, Value>) {
    for (k, v) in override_map {
        let base_val = base.remove(k);
        match (base_val, v) {
            (Some(Value::Object(mut base_obj)), Value::Object(override_obj)) => {
                merge_json_objects(&mut base_obj, override_obj);
                base.insert(k.clone(), Value::Object(base_obj));
            }
            // The macro defines @fields as an object of (alias => expression/column) and
            // the caller supplies @fields as a selection list. Keep only the selected keys,
            // mapping each one through the macro's definition (so "fullName": "CONCAT(...)"
            // and "docDate": "jshshir" both resolve to what the macro says). Keys not in
            // the macro object fall back to key=>key (resolved as a column or child).
            (Some(Value::Object(base_obj)), Value::Array(arr)) if k == "@fields" => {
                let mut result = serde_json::Map::new();
                for item in arr {
                    if let Value::String(s) = item {
                        match base_obj.get(s) {
                            Some(val) => { result.insert(s.clone(), val.clone()); }
                            None      => { result.insert(s.clone(), Value::String(s.clone())); }
                        }
                    }
                }
                base.insert(k.clone(), Value::Object(result));
            }
            (_, _) => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Marks a trusted raw SQL expression. Only backend macros may produce it (see
/// `reject_client_raw`); the generator passes such SQL through unvalidated.
pub const RAW_PREFIX: &str = "__raw__:";

/// Raw SQL in `@fields` (`{"expression": ...}` or a `__raw__:` string) skips all
/// whitelist validation, so it is accepted only from backend macros. The client
/// query is checked before macros are merged in; a client may still select a
/// macro's expression by its key.
fn reject_client_raw(v: &Value) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                if k == "@fields" {
                    let values: Vec<&Value> = match child {
                        Value::Object(fields) => fields.values().collect(),
                        Value::Array(items) => items.iter().collect(),
                        _ => Vec::new(),
                    };
                    for fv in values {
                        let is_raw = fv.is_object()
                            || fv.as_str().is_some_and(|s| s.starts_with(RAW_PREFIX));
                        if is_raw {
                            return Err("@fields: raw SQL expressions are allowed only in backend macros".to_string());
                        }
                    }
                }
                reject_client_raw(child)?;
            }
            Ok(())
        }
        Value::Array(items) => items.iter().try_for_each(reject_client_raw),
        _ => Ok(()),
    }
}

fn count_nodes(node: &QueryNode) -> usize {
    1 + node.children.iter().map(count_nodes).sum::<usize>()
}

pub fn parse_json(json_str: &str, external_macros: Option<&IndexMap<String, Value>>) -> Result<QueryNode, String> {
    let parsed: Value = serde_json::from_str(json_str).map_err(|e| e.to_string())?;
    reject_client_raw(&parsed)?;
    if let Value::Object(map) = &parsed {
        let empty_macros = IndexMap::new();
        let macros = external_macros.unwrap_or(&empty_macros);
        let root = if let Some(Value::Object(data_map)) = map.get("@data") {
            parse_query_node("@data", data_map, macros, false, None)?
        } else if let Some(Value::Object(data_list_map)) = map.get("@data[]") {
            parse_query_node("@data[]", data_list_map, macros, false, None)?
        } else {
            return Err("Root JSON must contain either '@data' or '@data[]'".to_string());
        };
        if count_nodes(&root) > MAX_QUERY_NODES {
            return Err(format!("Query must not contain more than {} nodes", MAX_QUERY_NODES));
        }
        return Ok(root);
    }
    Err("Root JSON must be an object".to_string())
}

fn parse_query_node(name: &str, map: &serde_json::Map<String, Value>, macros: &IndexMap<String, Value>, in_macro: bool, inherited_join: Option<String>) -> Result<QueryNode, String> {
    let mut working_map = map.clone();
    let mut macro_overrides = None;
    let mut macro_name_opt = None;
    
    if let Some(Value::String(s)) = working_map.get("@source") {
        let base_name = s.split('[').next().unwrap_or(s).trim();
        if macros.contains_key(base_name) {
            macro_name_opt = Some(base_name.to_string());
            let overrides = parse_source(s)?;
            check_client_join(&overrides)?;
            macro_overrides = Some(overrides);
            working_map.remove("@source");
        }
    }
    
    let mut current_in_macro = in_macro;
    let mut current_inherited_join = inherited_join;

    if let Some(macro_name) = macro_name_opt {
        current_in_macro = true;
        if let Some(Value::Object(macro_def)) = macros.get(&macro_name) {
            let mut merged = macro_def.clone();
            merge_json_objects(&mut merged, &working_map);
            working_map = merged;
            if let Some(overrides) = &macro_overrides
                && overrides.join_type.is_some() {
                    current_inherited_join = overrides.join_type.clone();
                }
        } else {
            return Err(format!("Macro '{}' not found", macro_name));
        }
    }

    let (clean_name, is_list) = if name.ends_with("[]") {
        (name.trim_end_matches("[]").to_string(), true)
    } else {
        (name.to_string(), false)
    };
    
    let mut node = QueryNode {
        name: clean_name,
        is_list,
        source: None,
        flatten: false,
        fields: IndexMap::new(),
        children: Vec::new(),
        mode: None,
        from_macro: in_macro,
    };
    
    for (k, v) in &working_map {
        match k.as_str() {
            "@source" => {
                if let Value::String(s) = v {
                    let mut src = parse_source(s)?;
                    if !current_in_macro { check_client_join(&src)?; }
                    if let Some(overrides) = &macro_overrides {
                        // Merge macro overrides into the base source
                        src.filters.extend(overrides.filters.clone());
                        src.or_groups.extend(overrides.or_groups.clone());
                        if overrides.limit.is_some() { src.limit = overrides.limit; }
                        if overrides.offset.is_some() { src.offset = overrides.offset; }
                        if overrides.order.is_some() { src.order = overrides.order.clone(); }
                        if overrides.join_type.is_some() { src.join_type = overrides.join_type.clone(); }
                        if overrides.rel.is_some() { src.rel = overrides.rel.clone(); }
                    }
                    
                    // Apply inherited join if no join_type is present on the source itself
                    if src.join_type.is_none() {
                        src.join_type = current_inherited_join.clone();
                    }
                    
                    src.from_macro = current_in_macro;
                    node.source = Some(src);
                }
            }
            "@mode" => { if let Value::String(s) = v { node.mode = Some(s.to_lowercase()); } }
            "@fields" => {
                if let Value::Object(fm) = v {
                    for (fk, fv) in fm {
                        match fv {
                            Value::String(fvs) => { node.fields.insert(fk.clone(), fvs.clone()); }
                            Value::Object(obj) => {
                                match obj.get("expression") {
                                    Some(Value::String(expr)) => {
                                        node.fields.insert(fk.clone(), format!("{RAW_PREFIX}{expr}"));
                                    }
                                    _ => {
                                        return Err(format!(
                                            "@fields '{}': object value must contain a string \"expression\" key",
                                            fk
                                        ));
                                    }
                                }
                            }
                            _ => {
                                return Err(format!(
                                    "@fields '{}': value must be a string or an object with an \"expression\" key",
                                    fk
                                ));
                            }
                        }
                    }
                } else if let Value::Array(arr) = v {
                    for item in arr { if let Value::String(s) = item { node.fields.insert(s.clone(), s.clone()); } }
                }
            }
            "@flatten" => { if let Value::Bool(b) = v { node.flatten = *b; } }
            _ => {
                if !k.starts_with('@') {
                    if let Value::Object(child_map) = v {
                            let child = parse_query_node(k, child_map, macros, current_in_macro, current_inherited_join.clone())?;
                            node.children.push(child);
                    } else if let Value::Array(arr) = v {
                        let mut wrapper = QueryNode {
                            name: k.clone(),
                            is_list: k.ends_with("[]"),
                            source: None,
                            flatten: false,
                            fields: IndexMap::new(),
                            children: Vec::new(),
                            mode: None,
                            from_macro: in_macro,
                        };
                        for (idx, item) in arr.iter().enumerate() {
                            if let Value::Object(item_map) = item {
                                let child = parse_query_node(&idx.to_string(), item_map, macros, current_in_macro, current_inherited_join.clone())?;
                                wrapper.children.push(child);
                            }
                        }
                        node.children.push(wrapper);
                    }
                }
            }
        }
    }
    
    // Safety check: if macro_overrides were provided but no @source was found in macro (standalone structural macro),
    // we should still maybe do something, but typically macros have a @source.
    
    Ok(node)
}
