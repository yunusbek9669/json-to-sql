use indexmap::IndexMap;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};

struct TableMapping {
    real_name: String,
    col_map: HashMap<String, String>,
    unrestricted_star: bool,
}

pub fn process_info_request(
    info_arr: &[Value],
    whitelist_str: Option<&str>,
    relations_str: Option<&str>,
    macros_str: Option<&str>,
) -> Value {
    let directive = parse_tables_directive(info_arr);

    if let TableDirective::EmptyError = directive {
        return json!({
            "isOk": false,
            "sql": null,
            "params": null,
            "message": "@tables requires a value: use @tables[*] for all tables or @tables[t1, t2~] for specific ones"
        });
    }

    let is_tables = !matches!(directive, TableDirective::NotPresent);

    // Resolve table_filter: expand any "prefix~" patterns against whitelist aliases
    let table_filter: Option<Vec<String>> = match directive {
        TableDirective::Filter(patterns) => {
            let wl_str = whitelist_str.unwrap_or("{}");
            let wl: IndexMap<String, Value> = serde_json::from_str(wl_str).unwrap_or_default();
            let all_aliases: Vec<String> = wl.keys().map(|k| whitelist_key_alias(k).to_string()).collect();
            Some(expand_table_filter(patterns, &all_aliases))
        }
        _ => None,
    };

    let is_relations = info_arr.iter().any(|v| v.as_str() == Some("@relations"));
    
    let mut info_result = serde_json::Map::new();
    let mut included_relations = String::from("[]");

    let macros: IndexMap<String, Value> = macros_str.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();

    if is_relations && relations_str.is_some() {
        let rel_str = relations_str.unwrap_or("{}");
        let rel_map: IndexMap<String, String> = serde_json::from_str(rel_str).unwrap_or_default();

        let included_keys: Option<HashSet<String>> = table_filter
            .as_ref()
            .map(|filter| find_connecting_relations(filter, &rel_map));

        let annotated: Vec<String> = rel_map
            .iter()
            .filter(|(key, _)| match &included_keys {
                Some(keys) => keys.contains(*key),
                None => true,
            })
            .map(|(key, tpl)| annotate_relation(key, tpl))
            .collect();
        included_relations = serde_json::to_string(&annotated).unwrap_or_else(|_| "[]".to_string());
    }

    let mut build_args = vec![];
    if is_tables && whitelist_str.is_some() {
        build_args.push("'tables', COALESCE((SELECT tables_obj FROM tables_json), '{}'::json)".to_string());
    }
    if is_relations {
        let rel_escaped = included_relations.replace("'", "''");
        build_args.push(format!("'relations', '{}'::json", rel_escaped));
    }

    let sql_query = if is_tables && whitelist_str.is_some() {
        let wl_str = whitelist_str.unwrap_or("{}");
        let wl: IndexMap<String, Value> = serde_json::from_str(wl_str).unwrap_or_default();
        
        // Build table alias mapping from whitelist
        let mut table_mappings = HashMap::new();
        for (key, val) in &wl {
            let real = whitelist_key_real(key);
            let alias = whitelist_key_alias(key);
            
            let mut col_map = HashMap::new();
            let mut unrestricted_star = false;
            
            match val {
                Value::Object(obj) => {
                    for (k, v) in obj {
                        if let Some(v_str) = v.as_str() {
                            col_map.insert(k.clone(), v_str.to_string());
                        }
                    }
                }
                Value::Array(arr) => {
                    for v in arr {
                        if v.as_str() == Some("*") { unrestricted_star = true; break; }
                        if let Some(s) = v.as_str() { col_map.insert(s.to_string(), s.to_string()); }
                    }
                }
                Value::String(s) if s == "*" => {
                    unrestricted_star = true;
                }
                _ => {
                    unrestricted_star = true; // Fallback for complex structures or empty
                }
            }
            
            table_mappings.insert(alias.to_string(), TableMapping {
                real_name: real.to_string(),
                col_map,
                unrestricted_star,
            });
        }

        // Resolve macros and normal tables in whitelist
        let mut resolved_wl = IndexMap::new();
        for (key, val) in wl {
            let real_name = whitelist_key_real(&key);
            let alias = whitelist_key_alias(&key);

            let mut final_mappings = IndexMap::new();
            let is_macro = if let Some(macro_val) = macros.get(alias).or_else(|| macros.get(real_name)) {
                // It's a macro - Collect all exposed fields with their real table:col mapping
                final_mappings = collect_macro_fields(macro_val, &table_mappings);

                // Merge with whitelist's own fields for this macro alias
                let current_source = macro_val.get("@source").and_then(|v| v.as_str());
                let base_table_alias = current_source.and_then(|s| crate::parser::parse_source(s).ok()).map(|src| src.table_name).unwrap_or_else(|| alias.to_string());

                if let Some(tm) = table_mappings.get(&base_table_alias) {
                    process_fields(&val, tm, &mut final_mappings, false);
                } else {
                    let tm_dummy = TableMapping { real_name: base_table_alias, col_map: HashMap::new(), unrestricted_star: true };
                    process_fields(&val, &tm_dummy, &mut final_mappings, false);
                }
                true
            } else {
                // Normal table
                if let Some(tm) = table_mappings.get(alias) {
                    process_fields(&val, tm, &mut final_mappings, true);
                }
                false
            };

            let display_key = if is_macro {
                format!("{}(virtual)", alias)
            } else {
                alias.to_string()
            };
            resolved_wl.insert(display_key, json!(final_mappings));
        }

        // Filter tables if @tables[t1, t2, ...] specified
        if let Some(filter) = &table_filter {
            resolved_wl.retain(|k, _| {
                let clean = k.trim_end_matches("(virtual)").trim();
                filter.contains(&clean.to_string())
            });
        }

        // Build position tracking for whitelist-order preservation
        let mut table_pos_values: Vec<String> = Vec::new();
        let mut col_pos_values: Vec<String> = Vec::new();

        for (tbl_pos, (tbl_alias, cols_val)) in resolved_wl.iter().enumerate() {
            let tbl_alias_esc = tbl_alias.replace('\'', "''");
            table_pos_values.push(format!("('{}', {})", tbl_alias_esc, tbl_pos + 1));

            if let Some(cols_obj) = cols_val.as_object() {
                for (col_pos, col_alias) in cols_obj.keys().enumerate() {
                    if col_alias != "*" {
                        let col_alias_esc = col_alias.replace('\'', "''");
                        col_pos_values.push(format!(
                            "('{}', '{}', {})",
                            tbl_alias_esc, col_alias_esc, col_pos + 1
                        ));
                    }
                }
            }
        }

        let tbl_ord_cte = if table_pos_values.is_empty() {
            "tbl_ord(tbl_alias, tbl_pos) AS (SELECT NULL::text, NULL::int WHERE false)".to_string()
        } else {
            format!("tbl_ord(tbl_alias, tbl_pos) AS (VALUES {})", table_pos_values.join(", "))
        };

        let col_ord_cte = if col_pos_values.is_empty() {
            "col_ord(tbl_alias, col_key, col_pos) AS (SELECT NULL::text, NULL::text, NULL::int WHERE false)".to_string()
        } else {
            format!("col_ord(tbl_alias, col_key, col_pos) AS (VALUES {})", col_pos_values.join(", "))
        };

        let build_args_str = build_args.join(",\n    ");

        let wl_final_str = serde_json::to_string(&resolved_wl).unwrap();
        let wl_escaped = wl_final_str.replace("'", "''");

        format!(r#"WITH {tbl_ord},
{col_ord},
input_json AS (
    SELECT '{wl}'::jsonb AS data
),
parsed_tables AS (
    SELECT
        key AS table_alias,
        value AS col_data
    FROM input_json, jsonb_each(data)
),
parsed_columns AS (
    SELECT
        pt.table_alias,
        split_part(obj.value, ':', 1) AS table_name,
        substr(obj.value, length(split_part(obj.value, ':', 1)) + 2) AS real_col,
        obj.key AS col_alias
    FROM parsed_tables pt
    CROSS JOIN LATERAL jsonb_each_text(pt.col_data) obj
),
joined_schema AS (
    SELECT
        pc.table_alias,
        CASE
            WHEN pc.real_col = '*' THEN c.column_name
            ELSE pc.col_alias
        END AS final_col_alias,
        c.ordinal_position AS db_col_pos,
        CASE
            WHEN pc.real_col ~* 'THEN\s+(true|false)' THEN 'boolean'
            WHEN pc.real_col ~* '::boolean' THEN 'boolean'
            WHEN pc.real_col ~* '::(integer|int|bigint|smallint)' THEN 'integer'
            WHEN pc.real_col ~* '::(numeric|decimal|real|double)' THEN 'numeric'
            WHEN pc.real_col ~* '^(COUNT|SUM|AVG|MIN|MAX)\(' THEN 'numeric'
            WHEN pc.real_col = '____JSON____' THEN 'json'
            WHEN pc.real_col ~* '^EXISTS\s*\(' THEN 'boolean'
            WHEN pc.real_col ~* '^NOT\s+EXISTS\s*\(' THEN 'boolean'
            WHEN pc.real_col ~* '^(TO_CHAR|CONCAT|CONCAT_WS|UPPER|LOWER|TRIM|LTRIM|RTRIM|LPAD|RPAD|LEFT|RIGHT|REPLACE|SUBSTRING|INITCAP|REVERSE|REPEAT|MD5|FORMAT)\s*\(' THEN 'character varying'
            WHEN pc.real_col ~* '^(EXTRACT|DATE_PART|LENGTH|CHAR_LENGTH|POSITION|STRPOS|ASCII)\s*\(' THEN 'numeric'
            WHEN pc.real_col ~* '^(TO_TIMESTAMP|TO_DATE|NOW|CURRENT_TIMESTAMP|CURRENT_DATE)' THEN 'timestamp'
            WHEN pc.real_col ~* '^(ARRAY_AGG|ARRAY\[)' THEN 'array'
            WHEN pc.real_col ~* '^(JSONB_BUILD_OBJECT|JSONB_AGG|JSON_BUILD_OBJECT|JSON_AGG|ROW_TO_JSON|TO_JSONB|JSON_BUILD_ARRAY|JSONB_BUILD_ARRAY)\s*\(' THEN 'json'
            WHEN pc.real_col ~* '^(BOOL_AND|BOOL_OR|EVERY)\s*\(' THEN 'boolean'
            WHEN pc.real_col ~* '^COALESCE\s*\(' AND pc.real_col ~* '(true|false)' THEN 'boolean'
            WHEN pc.real_col ~ '[\(\s]' THEN 'virtual'
            ELSE COALESCE(c.data_type, 'virtual')
        END AS data_type,
        pc.real_col ~ '[\(\s]' AS is_expression
    FROM parsed_columns pc
    LEFT JOIN information_schema.columns c
      ON c.table_name = pc.table_name
      AND c.table_schema = 'public'
      AND (pc.real_col = '*' OR c.column_name = pc.real_col)
),
tables_json AS (
    SELECT json_object_agg(sub.table_alias, sub.cols ORDER BY sub.tbl_pos) AS tables_obj
    FROM (
        SELECT
            uniq.table_alias,
            json_object_agg(
                uniq.final_col_alias,
                CASE
                    WHEN uniq.is_expression AND uniq.table_alias NOT LIKE '%(virtual)'
                    THEN uniq.data_type || '(virtual)'
                    ELSE uniq.data_type
                END
                ORDER BY COALESCE(co.col_pos, uniq.db_col_pos, 9999)
            ) AS cols,
            COALESCE(to_.tbl_pos, 9999) AS tbl_pos
        FROM (
            SELECT DISTINCT ON (table_alias, final_col_alias)
                table_alias, final_col_alias, data_type, is_expression, db_col_pos
            FROM joined_schema
            WHERE final_col_alias IS NOT NULL
            ORDER BY table_alias, final_col_alias
        ) uniq
        LEFT JOIN tbl_ord to_ ON to_.tbl_alias = uniq.table_alias
        LEFT JOIN col_ord co ON co.tbl_alias = uniq.table_alias AND co.col_key = uniq.final_col_alias
        GROUP BY uniq.table_alias, to_.tbl_pos
    ) sub
)
SELECT json_build_object(
    {build_args}
) AS result;"#,
            tbl_ord = tbl_ord_cte,
            col_ord = col_ord_cte,
            wl = wl_escaped,
            build_args = build_args_str
        )
    } else {
        let build_args_str = if build_args.is_empty() {
            "'result', '{}'::json".to_string()
        } else {
            build_args.join(",\n    ")
        };
        format!(r#"SELECT json_build_object(
    {}
) AS result;"#, build_args_str)
    };

    info_result.insert("sql".to_string(), json!(sql_query));

    let mut result = json!({
        "isOk": true,
        "sql": null,
        "params": null,
        "message": "info"
    });
    
    if let Some(sql_val) = info_result.get("sql") {
        result["sql"] = sql_val.clone();
    }

    result
}

fn process_fields(val: &Value, tm: &TableMapping, mappings: &mut IndexMap<String, String>, allow_star: bool) {
    match val {
        Value::Object(obj) => {
            for (fk, fv) in obj {
                if let Some(fv_str) = fv.as_str() {
                    let real_col = tm.col_map.get(fv_str).map(|s| s.as_str()).unwrap_or(fv_str);
                    mappings.insert(fk.clone(), format!("{}:{}", tm.real_name, real_col));
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(s) = v.as_str() { 
                    if s == "*" {
                        if allow_star { 
                            if tm.unrestricted_star {
                                mappings.insert("*".to_string(), format!("{}:*", tm.real_name)); 
                            } else {
                                // Expand * using the col_map from whitelist
                                for (fk, fv) in &tm.col_map {
                                    mappings.insert(fk.clone(), format!("{}:{}", tm.real_name, fv));
                                }
                            }
                        }
                    } else {
                        let real_col = tm.col_map.get(s).map(|s| s.as_str()).unwrap_or(s);
                        mappings.insert(s.to_string(), format!("{}:{}", tm.real_name, real_col)); 
                    }
                }
            }
        }
        Value::String(s) if s == "*" => {
            if allow_star { 
                if tm.unrestricted_star {
                    mappings.insert("*".to_string(), format!("{}:*", tm.real_name)); 
                } else {
                    for (fk, fv) in &tm.col_map {
                        mappings.insert(fk.clone(), format!("{}:{}", tm.real_name, fv));
                    }
                }
            }
        }
        _ => {
            if allow_star && mappings.is_empty() {
                if tm.unrestricted_star {
                    mappings.insert("*".to_string(), format!("{}:*", tm.real_name));
                } else {
                    for (fk, fv) in &tm.col_map {
                        mappings.insert(fk.clone(), format!("{}:{}", tm.real_name, fv));
                    }
                }
            }
        }
    }
}

fn find_connecting_relations(
    filter: &[String],
    rel_map: &IndexMap<String, String>,
) -> HashSet<String> {
    // Build undirected adjacency: table -> [(neighbor, relation_key)]
    let mut adj: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for key in rel_map.keys() {
        let (l, r) = relation_endpoints(key);
        adj.entry(l.clone()).or_default().push((r.clone(), key.clone()));
        adj.entry(r.clone()).or_default().push((l.clone(), key.clone()));
    }

    let mut included: HashSet<String> = HashSet::new();

    // Direct relations: both endpoints in filter
    for key in rel_map.keys() {
        let (l, r) = relation_endpoints(key);
        if filter.contains(&l) && filter.contains(&r) {
            included.insert(key.clone());
        }
    }

    // Bridge relations: BFS shortest path between each pair of filtered tables
    for i in 0..filter.len() {
        for j in (i + 1)..filter.len() {
            let start = &filter[i];
            let goal  = &filter[j];

            // skip if already directly connected
            if included.iter().any(|k| {
                let (l, r) = relation_endpoints(k);
                (l == *start && r == *goal) || (l == *goal && r == *start)
            }) {
                continue;
            }

            // BFS: (current_node, path of relation keys so far)
            let mut visited: HashSet<String> = HashSet::new();
            let mut queue: VecDeque<(String, Vec<String>)> = VecDeque::new();
            queue.push_back((start.clone(), vec![]));
            visited.insert(start.clone());

            'bfs: while let Some((node, path)) = queue.pop_front() {
                if node == *goal {
                    included.extend(path);
                    break 'bfs;
                }
                if let Some(neighbors) = adj.get(&node) {
                    for (nbr, rel_key) in neighbors {
                        if !visited.contains(nbr) {
                            visited.insert(nbr.clone());
                            let mut p = path.clone();
                            p.push(rel_key.clone());
                            queue.push_back((nbr.clone(), p));
                        }
                    }
                }
            }
        }
    }

    included
}

enum TableDirective {
    NotPresent,
    All,
    EmptyError,
    Filter(Vec<String>),
}

fn parse_tables_directive(info_arr: &[Value]) -> TableDirective {
    for v in info_arr {
        if let Some(s) = v.as_str() {
            if s == "@tables" {
                return TableDirective::EmptyError;
            }
            if s.starts_with("@tables[") && s.ends_with(']') {
                let inner = s["@tables[".len()..s.len() - 1].trim();
                if inner.is_empty() {
                    return TableDirective::EmptyError;
                }
                if inner == "*" {
                    return TableDirective::All;
                }
                let names: Vec<String> = inner
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
                if names.is_empty() {
                    return TableDirective::EmptyError;
                }
                return TableDirective::Filter(names);
            }
        }
    }
    TableDirective::NotPresent
}

/// Expands filter patterns against known aliases.
/// Patterns ending with `~` are treated as prefix matches.
/// Example: `"employee~"` matches `"employeeAction"`, `"employeeType"`, etc.
fn expand_table_filter(patterns: Vec<String>, all_aliases: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    for pattern in patterns {
        if let Some(prefix) = pattern.strip_suffix('~') {
            for alias in all_aliases {
                if alias.starts_with(prefix) && !result.contains(alias) {
                    result.push(alias.clone());
                }
            }
        } else if !result.contains(&pattern) {
            result.push(pattern);
        }
    }
    result
}

/// Extracts the effective alias from a whitelist key.
/// Handles: "table", "table:alias", "table[filter]", "table:alias[filter]"
fn whitelist_key_alias(key: &str) -> &str {
    let base = if let Some(pos) = key.find('[') { key[..pos].trim() } else { key.trim() };
    if let Some((_, alias)) = base.split_once(':') { alias.trim() } else { base }
}

/// Extracts the real table name from a whitelist key.
fn whitelist_key_real(key: &str) -> &str {
    let base = if let Some(pos) = key.find('[') { key[..pos].trim() } else { key.trim() };
    if let Some((real, _)) = base.split_once(':') { real.trim() } else { base }
}

fn relation_endpoints(key: &str) -> (String, String) {
    let (left, right) = if let Some(pos) = key.find("-><-") {
        (&key[..pos], &key[pos + 4..])
    } else if let Some(pos) = key.find("<->") {
        (&key[..pos], &key[pos + 3..])
    } else if let Some(pos) = key.find("<-") {
        (&key[..pos], &key[pos + 2..])
    } else if let Some(pos) = key.find("->") {
        (&key[..pos], &key[pos + 2..])
    } else {
        (key, "")
    };
    // Strip :node_name suffix from right side (e.g. "organization:parent_organization" → "organization")
    let right_table = right.split(':').next().unwrap_or(right).to_string();
    (left.to_string(), right_table)
}

fn annotate_relation(key: &str, template: &str) -> String {
    // Split key into left, operator, right
    let (left, op, right) = if let Some(pos) = key.find("-><-") {
        (&key[..pos], "-><-", &key[pos + 4..])
    } else if let Some(pos) = key.find("<->") {
        (&key[..pos], "<->", &key[pos + 3..])
    } else if let Some(pos) = key.find("<-") {
        (&key[..pos], "<-", &key[pos + 2..])
    } else if let Some(pos) = key.find("->") {
        (&key[..pos], "->", &key[pos + 2..])
    } else {
        return key.to_string();
    };

    // Extract first condition after ON
    let on_cond = template
        .to_uppercase()
        .find(" ON ")
        .map(|i| template[i + 4..].trim().to_string())
        .unwrap_or_default();
    let first_cond = on_cond.split(" AND ").next().unwrap_or("").trim().to_string();

    // Parse @N.col from both sides of =
    let eq_parts: Vec<&str> = first_cond.splitn(2, '=').collect();
    if eq_parts.len() < 2 {
        return key.to_string();
    }

    let lhs = eq_parts[0].trim();
    let rhs = eq_parts[1].split_whitespace().next().unwrap_or("");

    fn ref_col(s: &str) -> Option<(&str, &str)> {
        let s = s.trim_start_matches('(').trim_end_matches(')');
        let dot = s.find('.')?;
        let r = &s[..dot];
        let c = &s[dot + 1..];
        if r == "@1" || r == "@2" { Some((r, c)) } else { None }
    }

    fn cardinality(col: &str) -> &'static str {
        let c = col.to_lowercase();
        if c == "id" { "one" } else { "many" }
    }

    let (left_card, right_card) = match (ref_col(lhs), ref_col(rhs)) {
        (Some((lr, lc)), Some((_rr, rc))) => {
            let lc_card = cardinality(lc);
            let rc_card = cardinality(rc);
            // @1 maps to left table, @2 maps to right table
            if lr == "@1" {
                (lc_card, rc_card)
            } else {
                (rc_card, lc_card)
            }
        }
        _ => return key.to_string(),
    };

    match (left_card, right_card) {
        ("one", "many") => format!("{}(one)->{}(many)", left, right),
        ("many", "one") => format!("{}(one)<-{}(many)", right, left),
        _ => format!("{}({}){}{}({})", left, left_card, op, right, right_card),
    }
}

fn collect_macro_fields(
    macro_val: &Value, 
    table_mappings: &HashMap<String, TableMapping>
) -> IndexMap<String, String> {
    let mut fields = IndexMap::new();
    
    let current_source = macro_val.get("@source").and_then(|v| v.as_str());
    let current_table_alias = current_source.and_then(|s| crate::parser::parse_source(s).ok()).map(|src| src.table_name);
    
    if let Some(alias) = &current_table_alias {
        if let Some(tm) = table_mappings.get(alias) {
            if let Some(f) = macro_val.get("@fields") {
                process_fields(f, tm, &mut fields, true);
            }
        } else {
            if let Some(f) = macro_val.get("@fields") {
                 let dummy = TableMapping { real_name: alias.clone(), col_map: HashMap::new(), unrestricted_star: true };
                 process_fields(f, &dummy, &mut fields, true);
            }
        }
    }

    if let Some(obj) = macro_val.as_object() {
        // Children
        for (k, v) in obj {
            if !k.starts_with('@')
                && let Some(child_obj) = v.as_object() {
                    let is_flatten = child_obj.get("@flatten").and_then(|v| v.as_bool()).unwrap_or(false);
                    if is_flatten {
                        let child_fields = collect_macro_fields(v, table_mappings);
                        for (fk, fv) in child_fields {
                            fields.insert(fk, fv);
                        }
                    } else {
                        // Non-flattened child should be identified as json
                        fields.insert(k.clone(), "VIRTUAL:____JSON____".to_string());
                    }
                }
        }
    }
    fields
}
