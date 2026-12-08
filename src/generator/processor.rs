use crate::models::{QueryNode, SourceDef};
use indexmap::IndexMap;
use crate::guard::Guard;
use super::relation::extract_on_condition;
use super::SqlGenerator;
use std::collections::HashMap;

pub(crate) struct LateralResult {
    pub sql: String,
}

/// Scans a raw SQL expression for `alias.column` references and collects the
/// `alias` part of each. Used to discover which sibling tables a `__raw__:`
/// expression depends on, so those tables get JOINed even when they produce no
/// selected output. Numeric prefixes (e.g. `1.00`) are ignored.
fn collect_table_refs(expr: &str, out: &mut std::collections::HashSet<String>) {
    let mut word = String::new();
    for c in expr.chars() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            if c == '.'
                && !word.is_empty()
                && word.chars().next().is_some_and(|f| f.is_alphabetic() || f == '_')
            {
                out.insert(word.clone());
            }
            word.clear();
        }
    }
}

impl SqlGenerator {
    pub(crate) fn process_node(&mut self, node: &QueryNode, context: Option<(&str, &str)>) -> Result<Vec<String>, String> {
        let (current_alias, current_real) = if let Some(source) = &node.source {
            let real = self.guard.resolve_alias(&source.table_name)?;
            (source.table_name.clone(), real)
        } else if let Some((p_alias, p_real)) = context {
            (p_alias.to_string(), p_real.to_string())
        } else {
            (node.name.clone(), node.name.clone())
        };

        if let Some(source) = &node.source {
            self.guard.validate_table(&source.table_name)?;
            if let Some(order) = &source.order {
                self.guard.validate_order(&current_alias, order)?;
            }

            // A node of only local aggregates needs no JOIN: each subquery carries its own
            // correlation and every filter of the node (see `build_local_inline_agg`); a JOIN
            // would multiply the parent's rows, one per related record.
            let skip_join = context.is_some()
                && !node.is_list
                && node.children.is_empty()
                && self.all_fields_local_agg_check(&node.fields);

            if let Some((p_alias, p_real)) = context {
                if !node.is_list && !skip_join && !self.joined_aliases.contains(&current_alias) {
                    let is_numeric = node.name.chars().all(|c| c.is_numeric());
                    let rel_hint = if is_numeric { &source.table_name } else { &node.name };
                    let rel_name = source.rel.as_deref().unwrap_or(rel_hint);
                    let j_str = self.resolve_relation(p_alias, &current_alias, p_real, &current_real, rel_name)?;

                    if let Some(mut j) = j_str {
                        if let Some(jt) = &source.join_type {
                            j = Self::override_join_type(&j, jt);
                        }
                        self.joins.push(j);
                        self.joined_aliases.insert(current_alias.clone());
                    } else if let Some(path) = self.find_relation_path(p_alias, &current_alias) {
                        self.auto_join_path(&path, source.join_type.as_deref())?;
                    } else {
                        return Err(format!("No connection for {}->{}", p_alias, &current_alias));
                    }
                }
            } else {
                self.froms.push(format!("{} AS {}", current_real, current_alias));
                self.joined_aliases.insert(current_alias.clone());
            }

            if (context.is_none() || !node.is_list) && !skip_join {
                // For outer-join children (LEFT/RIGHT/FULL), source filters must go in the
                // JOIN ON clause — not WHERE — so that rows with no matching child still
                // appear (with NULL child columns) instead of being silently excluded.
                let append_to_on = context.is_some() && {
                    self.joins.last()
                        .map(|j| {
                            let u = j.trim().to_uppercase();
                            u.starts_with("LEFT JOIN") || u.starts_with("RIGHT JOIN") || u.starts_with("FULL JOIN")
                        })
                        .unwrap_or(false)
                };

                let mut conditions = self.source_conditions(&current_alias, source, Some(&node.fields))?;
                conditions.extend(self.default_conditions(&current_alias, &current_alias)?);

                if append_to_on {
                    if let Some(last_join) = self.joins.last_mut() {
                        for cond in conditions {
                            last_join.push_str(&format!(" AND {}", cond));
                        }
                    }
                } else {
                    self.wheres.extend(conditions.into_iter().map(|sql| super::Where { alias: current_alias.clone(), sql }));
                }
            }
        }
        
        let mut local_aliases = std::collections::HashMap::new();
        let mut processed_children = std::collections::HashMap::new();

        // Pre-compute has_star before PASS 1 (needed for macro child skip optimization)
        let has_star = node.fields.values().any(|v| v == "*");
        let is_strict_mode = !has_star && !node.fields.is_empty();

        let join_resolutions = resolve_join_types(&node.children);

        // Collect table aliases referenced as `alias.column` inside selected raw
        // (`__raw__:`) expressions of flattened macro children. Such sibling tables
        // must be JOINed even when they contribute no selected output of their own.
        let mut raw_referenced_aliases: std::collections::HashSet<String> = std::collections::HashSet::new();
        if is_strict_mode {
            for child in &node.children {
                if !child.from_macro || !child.flatten { continue; }
                let referenced = node.fields.values().any(|v| child.fields.contains_key(v.as_str()));
                if !referenced { continue; }
                for fv in child.fields.values() {
                    if let Some(raw) = fv.strip_prefix(crate::parser::RAW_PREFIX) {
                        collect_table_refs(raw, &mut raw_referenced_aliases);
                    }
                }
            }
        }

        // --- PASS 1: Child Processing ---
        // Children referenced only by a raw expression (not by @fields) are deferred
        // until after the main pass, so the sibling tables they hang off of are
        // already JOINed (their JOIN path may pass through other selected children).
        let mut deferred_children: Vec<&QueryNode> = Vec::new();
        for child in &node.children {
            // In strict mode, skip macro children not referenced in @fields.
            // This prevents unnecessary JOINs and avoids WHERE conditions from LEFT JOIN
            // tables that would incorrectly filter out parent rows.
            if is_strict_mode && child.from_macro {
                let child_referenced = if child.flatten {
                    // Flattened children merge their field keys into parent's local_aliases.
                    // Must process if any parent @fields value matches one of the child's field keys.
                    node.fields.values().any(|v| child.fields.contains_key(v.as_str()))
                } else {
                    // Non-flattened children are referenced by child name (key or value in @fields).
                    node.fields.contains_key(&child.name)
                        || node.fields.values().any(|v| v == &child.name)
                };
                if !child_referenced {
                    // Keep it (deferred) only if a selected raw expression references its
                    // table — that table must be JOINed for the expression to resolve.
                    let tbl = child.source.as_ref()
                        .map(|s| s.table_name.clone())
                        .unwrap_or_else(|| child.name.clone());
                    if raw_referenced_aliases.contains(&tbl) {
                        deferred_children.push(child);
                    }
                    continue;
                }
            }

            self.process_child_node(child, &current_alias, &current_real, &join_resolutions, &mut local_aliases, &mut processed_children)?;
        }

        for child in deferred_children {
            self.process_child_node(child, &current_alias, &current_real, &join_resolutions, &mut local_aliases, &mut processed_children)?;
        }
        
        let local_aliases_opt = if local_aliases.is_empty() { None } else { Some(&local_aliases) };
        let mut json_args = Vec::new();
        
        for (field_key, field_sql) in &node.fields {
            if field_sql == "*" {
                for (k, sql) in self.star_fields(field_key, &current_alias, local_aliases_opt)? {
                    json_args.push(format!("{}, {}", super::sql_text(&k), sql));
                }
            } else if let Some((parent_col, child_col, fields, is_json, max_depth)) = self.try_parse_parents_local(field_sql) {
                let col_ref = self.build_parents_local(&parent_col, &child_col, &fields, is_json, max_depth, &current_alias, &current_real)?;
                json_args.push(format!("{}, {}", super::sql_text(field_key), col_ref));
            } else if let Some((func, filter_str, col)) = self.try_parse_local_agg(field_sql) {
                let inline_sql = self.build_local_inline_agg(&func, filter_str, col, (&current_alias, &current_real), context, node.source.as_ref())?;
                json_args.push(format!("{}, ({})", super::sql_text(field_key), inline_sql));
            } else {
                self.guard.validate_field(&current_alias, field_sql, local_aliases_opt)?;
                let exp = self.guard.expand_mapped_fields(field_sql, &current_alias);
                let proc = Guard::auto_prefix_field(&exp, &current_alias, local_aliases_opt);
                json_args.push(format!("{}, {}", super::sql_text(field_key), proc));
            }
        }
        
        // --- FINAL ASSEMBLY ---
        let mut used_children = std::collections::HashSet::new();
        // Identify which non-list, non-flattened children were already used in @fields
        for (_, field_sql) in &node.fields {
            if let Some((name, _)) = processed_children.iter().find(|(k, (_, flat))| !*flat && field_sql == *k) {
                used_children.insert(name.clone());
            }
        }

        if has_star || node.fields.is_empty() {
            // Include everything from children that wasn't flattened OR was flattened but user asked for '*'
            for child in &node.children {
                if let Some((child_sql, is_flat)) = processed_children.get(&child.name) {
                    if *is_flat {
                        if (!child.from_macro || has_star) && !child_sql.is_empty() {
                            json_args.push(child_sql.clone());
                        }
                    } else if !used_children.contains(&child.name) {
                        json_args.push(format!("{}, {}", super::sql_text(&child.name), child_sql));
                    }
                }
            }
        } else {
            // Strict selection: only automatically include explicit nodes (not from macro)
            for child in &node.children {
                if let Some((child_sql, is_flat)) = processed_children.get(&child.name) {
                    if *is_flat {
                        if !child.from_macro && !child_sql.is_empty() {
                            json_args.push(child_sql.clone());
                        }
                    } else if !child.from_macro && !used_children.contains(&child.name) {
                        json_args.push(format!("{}, {}", super::sql_text(&child.name), child_sql));
                    }
                }
            }
        }
        Ok(json_args)
    }

    /// `"*"` in `@fields`: (output key, SQL) pairs — `row_to_json` when the table allows `*`,
    /// otherwise every whitelisted column of `alias`.
    fn star_fields(&self, key: &str, alias: &str, local: Option<&HashMap<String, String>>) -> Result<Vec<(String, String)>, String> {
        let rule = self.guard.table_rule(alias)?.ok_or("Whitelist is required")?;
        if rule.is_allowed("*") {
            return Ok(vec![(key.to_string(), format!("row_to_json({})", alias))]);
        }
        let cols: Vec<(String, String)> = match rule {
            crate::guard::WhitelistRule::Mapping(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            crate::guard::WhitelistRule::Allowed(set) => set.iter().map(|k| (k.clone(), k.clone())).collect(),
        };
        Ok(cols.into_iter().map(|(k, sql)| {
            let exp = self.guard.expand_mapped_fields(&sql, alias);
            (k, Guard::auto_prefix_field(&exp, alias, local))
        }).collect())
    }

    /// Processes a single child node: resolves its JOIN type, then either builds a
    /// LATERAL subquery (list child) or recurses via `process_node` and folds its
    /// output into the parent's `local_aliases` / `processed_children`.
    fn process_child_node(
        &mut self,
        child: &QueryNode,
        current_alias: &str,
        current_real: &str,
        join_resolutions: &HashMap<String, (Option<String>, u8)>,
        local_aliases: &mut std::collections::HashMap<String, String>,
        processed_children: &mut std::collections::HashMap<String, (String, bool)>,
    ) -> Result<(), String> {
        let nc = with_resolved_join(child, join_resolutions);

        if nc.is_list {
            let list_result = self.build_lateral_subquery(&nc, current_alias, current_real)?;
            // Client keys never become SQL identifiers; the alias comes from the shared counter.
            self.param_counter += 1;
            let lateral_alias = format!("_lat{}", self.param_counter);
            self.joins.push(format!("LEFT JOIN LATERAL (\n  {}\n) {} ON true", list_result.sql, lateral_alias));
            processed_children.insert(nc.name.clone(), (format!("{}.array_data", lateral_alias), false));
        } else {
            let child_args = self.process_node(&nc, Some((current_alias, current_real)))?;
            let c_alias = nc.source.as_ref().map(|s| s.table_name.as_str()).unwrap_or(nc.name.as_str());

            if nc.flatten {
                for (f_k, f_v) in &nc.fields {
                    if f_v != "*" {
                        let expanded_f_v = self.guard.expand_mapped_fields(f_v, c_alias);
                        let processed = Guard::auto_prefix_field(&expanded_f_v, c_alias, None);
                        local_aliases.insert(f_k.clone(), processed);
                    }
                }
                processed_children.insert(nc.name.clone(), (child_args.join(", "), true));
            } else {
                let child_sql = format!("json_build_object({})", child_args.join(", "));
                local_aliases.insert(nc.name.clone(), child_sql.clone());
                processed_children.insert(nc.name.clone(), (child_sql, false));
            }
        }
        Ok(())
    }

    pub(crate) fn build_lateral_subquery(&mut self, node: &QueryNode, parent_alias: &str, parent_real: &str) -> Result<LateralResult, String> {
        let source = node.source.as_ref().ok_or("List node must have @source")?;
        let real_table = self.guard.resolve_alias(&source.table_name)?;
        let child_alias = &source.table_name;
        self.guard.validate_table(child_alias)?;
        if let Some(order) = &source.order {
            self.guard.validate_order(child_alias, order)?;
        }
        
        let mut inner_args = Vec::new();
        let mut inner_aliases = std::collections::HashSet::new();
        inner_aliases.insert(child_alias.to_string());
        
        let old_joins = std::mem::take(&mut self.joins);
        let old_wheres = std::mem::take(&mut self.wheres);
        let old_froms = std::mem::take(&mut self.froms);
        let old_aliases = std::mem::replace(&mut self.joined_aliases, inner_aliases);
        
        let join_resolutions = resolve_join_types(&node.children);
        for child in &node.children {
            let nc = with_resolved_join(child, &join_resolutions);
            let child_args = self.process_node(&nc, Some((child_alias, &real_table)))?;
            if nc.flatten { inner_args.extend(child_args); }
            else { inner_args.push(format!("{}, json_build_object({})", super::sql_text(&nc.name), child_args.join(", "))); }
        }
        
        
        // (output key, SQL value) pairs. Kept apart from the formatted args so `@mode: values`
        // can take the value without re-parsing SQL text (a quote in the key would break that).
        let mut field_pairs: Vec<(String, String)> = Vec::new();
        for (field_key, field_sql) in &node.fields {
            if field_sql == "*" {
                field_pairs.extend(self.star_fields(field_key, child_alias, None)?);
            } else if let Some((parent_col, child_col, fields, is_json, max_depth)) = self.try_parse_parents_local(field_sql) {
                let col_ref = self.build_parents_local(&parent_col, &child_col, &fields, is_json, max_depth, child_alias, &real_table)?;
                field_pairs.push((field_key.clone(), col_ref));
            } else if let Some((func, filter_str, col)) = self.try_parse_local_agg(field_sql) {
                let inline_sql = self.build_local_inline_agg(&func, filter_str, col, (child_alias, &real_table), Some((parent_alias, parent_real)), Some(source))?;
                field_pairs.push((field_key.clone(), format!("({})", inline_sql)));
            } else {
                self.guard.validate_field(child_alias, field_sql, None)?;
                let exp = self.guard.expand_mapped_fields(field_sql, child_alias);
                let proc = Guard::auto_prefix_field(&exp, child_alias, None);
                field_pairs.push((field_key.clone(), proc));
            }
        }
        
        // Resolve the join condition while still in the INNER context so that
        // intermediate tables discovered via BFS can push their JOINs into
        // self.joins — these will be captured as inner_joins below.
        let join_condition = {
            let res = self.resolve_relation(parent_alias, child_alias, parent_real, &real_table, &node.name)?;
            if let Some(r) = res {
                extract_on_condition(&r)?
            } else {
                // No direct relation — find the BFS path and build intermediate JOINs
                // inside the lateral, with the outer parent correlated via the first hop.
                let path = self.find_relation_path(parent_alias, child_alias)
                    .filter(|p| p.len() >= 2)
                    .ok_or_else(|| format!("No rel for {}->{}", parent_alias, child_alias))?;

                // Correlation: ON condition extracted from the first hop (parent → path[1])
                let first_real = self.guard.resolve_alias(&path[1])?;
                let first_join = self.resolve_relation(parent_alias, &path[1], parent_real, &first_real, &path[1])?
                    .ok_or_else(|| format!("No relation for path hop {}->{}", parent_alias, &path[1]))?;
                let corr = extract_on_condition(&first_join)?;

                // Intermediate JOINs: walk from the leaf (path[N-1], already FROM) back
                // toward the first intermediate (path[1]), joining each table to its
                // already-present neighbour.
                for k in (1..path.len() - 1).rev() {
                    let anchor = &path[k + 1];
                    let to_join = path[k].clone();
                    if self.joined_aliases.contains(&to_join) { continue; }
                    let anchor_real = self.guard.resolve_alias(anchor)?;
                    let to_real = self.guard.resolve_alias(&to_join)?;
                    self.guard.validate_table(&to_join)?;
                    let mut j = self.resolve_relation(anchor, &to_join, &anchor_real, &to_real, &to_join)?
                        .ok_or_else(|| format!("No relation for lateral inner join {}->{}", anchor, to_join))?;
                    for cond in self.default_conditions(&to_join, &to_join)? { j.push_str(&format!(" AND {}", cond)); }
                    self.joins.push(j);
                    self.joined_aliases.insert(to_join);
                }
                corr
            }
        };

        let inner_joins = std::mem::replace(&mut self.joins, old_joins);
        let inner_wheres = std::mem::replace(&mut self.wheres, old_wheres);
        self.froms = old_froms;
        self.joined_aliases = old_aliases;

        // @mode: "values" — emit a flat scalar array (json_agg of the raw value)
        // instead of json_agg of objects. Only applies when there is exactly one field
        // and no children; falls back to json_build_object otherwise.
        let json_obj = if node.mode.as_deref() == Some("values")
            && field_pairs.len() == 1
            && node.children.is_empty()
        {
            field_pairs.swap_remove(0).1
        } else {
            inner_args.extend(field_pairs.iter().map(|(k, v)| format!("{}, {}", super::sql_text(k), v)));
            format!("json_build_object({})", inner_args.join(", "))
        };
        let mut where_parts = vec![join_condition];
        where_parts.extend(self.source_conditions(child_alias, source, Some(&node.fields))?);
        where_parts.extend(self.default_conditions(child_alias, child_alias)?);
        where_parts.extend(inner_wheres.into_iter().map(|w| w.sql));
        
        let mut inner_sql = format!("SELECT {} AS item\n    FROM {} AS {}", json_obj, real_table, child_alias);
        for ij in &inner_joins { inner_sql.push_str(&format!("\n    {}", ij)); }
        inner_sql.push_str(&format!("\n    WHERE {}", where_parts.join(" AND ")));
        
        let effective_order = source.order.as_deref()
            .or_else(|| self.guard.get_default_order(child_alias));
        if let Some(order) = effective_order
            && Guard::check_order_format(order).is_ok() {
                inner_sql.push_str(&format!("\n    ORDER BY {}", self.build_order_by_clause(order, child_alias)));
            }
        let limit = source.limit.unwrap_or(crate::parser::MAX_QUERY_LIMIT);
        inner_sql.push_str(&format!("\n    LIMIT {}", limit));
        if let Some(offset) = source.offset { inner_sql.push_str(&format!("\n    OFFSET {}", offset)); }
        
        let sql = format!("SELECT COALESCE(json_agg(sub.item), '[]'::json) AS array_data\n  FROM (\n    {}\n  ) sub", inner_sql);
        Ok(LateralResult { sql })
    }

    fn all_fields_local_agg_check(&self, fields: &indexmap::IndexMap<String, String>) -> bool {
        !fields.is_empty() && fields.values().all(|v| self.try_parse_local_agg(v).is_some())
    }

    // Returns (parent_col, child_col, fields: Vec<(output_key, column_name)>, is_json, max_depth)
    //
    // Supported field syntaxes (3rd argument):
    //   [name]          → JSON array, key = column name         → [{"name": "..."}]
    //   [name, code]    → JSON array, multiple columns          → [{"name": "...", "code": "..."}]
    //   {nn:name}       → JSON array, custom key for column     → [{"nn": "..."}]
    //   {nn:name,kk:id} → JSON array, multiple custom mappings  → [{"nn": "...", "kk": "..."}]
    //   name            → plain string (string_agg)             → "root, ..., current"
    //
    // Optional 4th argument: max recursion depth (default = 50).
    //   parents(parent_id, id, [name])     → depth = 50
    //   parents(parent_id, id, [name], 5)  → depth = 5
    //
    // Keep this number as small as your real hierarchy depth + 1.
    // This is the primary protection against corrupted parent_id chains in the data.
    pub(crate) fn try_parse_parents_local(&self, field_sql: &str) -> Option<(String, String, Vec<(String, String)>, bool, u32)> {
        let text = field_sql.trim();
        let lower = text.to_lowercase();
        if !lower.starts_with("parents(") || !lower.ends_with(')') {
            return None;
        }
        let inner = text[8..text.len() - 1].trim();

        let parts = crate::parser::split_source_args(inner);

        if parts.len() < 3 || parts.len() > 4 {
            return None;
        }

        let parent_col  = parts[0].trim().to_string();
        let child_col   = parts[1].trim().to_string();
        let fields_str  = parts[2].trim().to_string();


        let (fields, is_json) = if fields_str.starts_with('{') && fields_str.ends_with('}') {
            // {nn:name, kk:code} → custom key mapping, always JSON array
            let inner = &fields_str[1..fields_str.len() - 1];
            let pairs: Vec<(String, String)> = inner.split(',')
                .filter_map(|p| {
                    let mut kv = p.splitn(2, ':');
                    let key = kv.next()?.trim().to_string();
                    let col = kv.next()?.trim().to_string();
                    // Key must be a valid identifier; silently drop invalid pairs.
                    if key.is_empty() || col.is_empty() || !crate::guard::is_identifier(&key) { return None; }
                    Some((key, col))
                })
                .collect();
            if pairs.is_empty() { return None; }
            (pairs, true)
        } else if fields_str.starts_with('[') && fields_str.ends_with(']') {
            // [name, code] → column name is also the output key
            let inner = &fields_str[1..fields_str.len() - 1];
            let pairs: Vec<(String, String)> = inner.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|s| (s.clone(), s))
                .collect();
            if pairs.is_empty() { return None; }
            (pairs, true)
        } else {
            // bare column name → string_agg output
            let col = fields_str.clone();
            (vec![(col.clone(), col)], false)
        };

        // Optional 4th parameter: max depth (positive integer, default = 50).
        let max_depth: u32 = if parts.len() == 4 {
            parts[3].trim().parse::<u32>().unwrap_or(50).max(1)
        } else {
            50
        };

        Some((parent_col, child_col, fields, is_json, max_depth))
    }

    // Generates a LATERAL JOIN for the parents() traversal and returns the column reference
    // (e.g. "_plat1.result") to embed in json_build_object.
    //
    // WHY LATERAL instead of a scalar subquery:
    //   PostgreSQL does not guarantee that a correlated reference inside a WITH RECURSIVE
    //   scalar subquery is re-evaluated per outer row — in practice the CTE can be
    //   materialised once, making `outer_alias.id` resolve to a stale or wrong value and
    //   causing a full-table scan.  A LATERAL subquery is explicitly re-evaluated for each
    //   row of the driving table, so the correlated reference is always correct.
    pub(crate) fn build_parents_local(
        &mut self,
        parent_col: &str,
        child_col: &str,
        fields: &[(String, String)],   // (output_key, column_name)
        is_json: bool,
        max_depth: u32,
        current_alias: &str,
        current_real: &str,
    ) -> Result<String, String> {
        self.guard.validate_column(current_alias, parent_col)?;
        self.guard.validate_column(current_alias, child_col)?;
        for (_, col) in fields { self.guard.validate_column(current_alias, col)?; }

        let ba  = format!("{}_base", current_alias);
        let ra  = format!("{}_r",    current_alias);
        let cte = format!("{}_tree", current_alias);

        self.param_counter += 1;
        let lat = format!("_plat{}", self.param_counter);

        // Expand the PK/FK column names through the whitelist mapping so that the
        // template SQL references the actual database column names.  The CTE column
        // aliases (used inside the CTE for self-referential JOINs) keep the original
        // logical key names so that {cte}.{pid} / {cte}.{id} resolve correctly.
        // Expand the PK column name through the whitelist mapping. The FK (parent_col)
        // is only referenced as a CTE alias inside the CTE, so it does not need expansion.
        let id_real = self.guard.expand_mapped_fields(child_col, current_alias);
        // An ancestor hidden by the whitelist row filter ends the chain: it must not be shown.
        let rec_filter: String = self.default_conditions(current_alias, &ra)?
            .iter().map(|c| format!("\n      AND {}", c)).collect();

        let mut base_sel: Vec<String> = Vec::new();
        let mut rec_sel:  Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();

        // Include parent_col and child_col for the recursive join, then the output columns.
        for col in std::iter::once(parent_col)
            .chain(std::iter::once(child_col))
            .chain(fields.iter().map(|(_, c)| c.as_str()))
        {
            if seen.insert(col.to_string()) {
                let exp = self.guard.expand_mapped_fields(col, current_alias);
                base_sel.push(format!("{} AS {}", Guard::auto_prefix_field(&exp, &ba, None), col));
                rec_sel .push(format!("{} AS {}", Guard::auto_prefix_field(&exp, &ra, None), col));
            }
        }

        // ORDER BY _depth DESC → root first in output (depth 1 = current, depth N = root).
        let agg = if is_json {
            let parts: Vec<String> = {
                let mut seen_keys = std::collections::HashSet::new();
                fields.iter()
                    .filter(|(k, _)| seen_keys.insert(k.to_string()))
                    .map(|(key, col)| format!("{}, {}", super::sql_text(key), col))
                    .collect()
            };
            format!("COALESCE(json_agg(json_build_object({}) ORDER BY _depth DESC), '[]'::json)", parts.join(", "))
        } else {
            if fields.len() > 1 {
                return Err("parents() string format supports only 1 field".to_string());
            }
            format!("COALESCE(string_agg({}::text, ', ' ORDER BY _depth DESC), '')", fields[0].1)
        };

        // Canonical recursive form: CTE reference first in FROM.
        //
        // Two termination guards work together:
        //   1. _depth < max_depth  — primary stop: user-specified limit (default 50).
        //      Set this to your real hierarchy depth + 1.  This is the cheapest check
        //      and stops bad-data traversals before they scan many rows.
        //   2. _seen array         — cycle stop: prevents revisiting the same ID.
        //      ::text cast makes the array type-independent (int, bigint, uuid, text).
        //
        // Ordering: depth check comes first in the ON clause so PostgreSQL can short-
        // circuit without evaluating the ANY() array scan for the common case.
        // Template uses two distinct "column name" concepts:
        //   {id_real} / {pid_real} — actual DB column names (after whitelist mapping),
        //                            used wherever we touch the physical table directly.
        //   {id} / {pid}           — CTE alias names (= the original logical key names),
        //                            used to reference columns inside the CTE result set.
        let lateral = format!(
            concat!(
                "LEFT JOIN LATERAL (\n",
                "  WITH RECURSIVE {cte} AS (\n",
                "    SELECT {base_sel}, 1 AS _depth, ARRAY[{ba}.{id_real}::text] AS _seen\n",
                "    FROM {real} AS {ba}\n",
                "    WHERE {ba}.{id_real} = {alias}.{id_real}\n",
                "    UNION ALL\n",
                "    SELECT {rec_sel}, {cte}._depth + 1 AS _depth,\n",
                "           {cte}._seen || {ra}.{id_real}::text\n",
                "    FROM {cte}\n",
                "    JOIN {real} AS {ra} ON {ra}.{id_real} = {cte}.{pid}\n",
                "      AND {cte}.{pid} IS NOT NULL\n",
                "      AND {cte}._depth < {mdepth}\n",
                "      AND NOT ({ra}.{id_real}::text = ANY({cte}._seen)){rec_filter}\n",
                "  )\n",
                "  SELECT {agg} AS result FROM {cte}\n",
                ") {lat} ON true"
            ),
            cte      = cte,
            base_sel = base_sel.join(", "),
            real     = current_real,
            ba       = ba,
            id_real  = id_real,
            alias    = current_alias,
            pid      = parent_col,
            rec_sel  = rec_sel.join(", "),
            ra       = ra,
            mdepth   = max_depth,
            rec_filter = rec_filter,
            agg      = agg,
            lat      = lat,
        );

        self.joins.push(lateral);
        Ok(format!("{}.result", lat))
    }

    /// A client `@source`'s filters and `$or` groups as SQL conditions on `alias`.
    fn source_conditions(&mut self, alias: &str, src: &SourceDef, fields: Option<&IndexMap<String, String>>) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for filter in &src.filters {
            out.push(self.build_condition(alias, filter, fields)?);
        }
        for group in &src.or_groups {
            let parts = group.iter().map(|f| self.build_condition(alias, f, fields)).collect::<Result<Vec<_>, _>>()?;
            if !parts.is_empty() { out.push(format!("({})", parts.join(" OR "))); }
        }
        Ok(out)
    }

    /// The whitelist row filter of `alias` (`table:alias[col: v]`), qualified by `prefix` — the
    /// name the table has in the SQL being built. Every SQL that reads the table must apply it.
    pub(crate) fn default_conditions(&mut self, alias: &str, prefix: &str) -> Result<Vec<String>, String> {
        self.guard.get_default_filters(alias).to_vec().iter()
            .map(|f| self.build_trusted_condition(prefix, f))
            .collect()
    }

    pub(crate) fn try_parse_local_agg(&self, field_sql: &str) -> Option<(String, Option<String>, Option<String>)> {
        let text = field_sql.trim();
        let lower = text.to_lowercase();
        let func = if lower.starts_with("count(") { "COUNT" }
                   else if lower.starts_with("sum(") { "SUM" }
                   else if lower.starts_with("max(") { "MAX" }
                   else if lower.starts_with("min(") { "MIN" }
                   else if lower.starts_with("avg(") { "AVG" }
                   else { return None; };

        if !text.ends_with(')') { return None; }

        let inner = text[text.find('(').unwrap() + 1..text.len() - 1].trim();

        if inner == "*" {
            return Some((func.to_string(), None, None));
        }

        let mut filter = None;
        let mut col = None;

        if inner.starts_with('[') {
            // The matching `]`, not the first one: the filter may hold `$or: [...]`.
            let mut depth = 0;
            let close = inner.char_indices().find(|&(_, c)| {
                depth += match c { '[' => 1, ']' => -1, _ => 0 };
                depth == 0
            });
            if let Some((close_idx, _)) = close {
                filter = Some(inner[1..close_idx].to_string());
                let rem = inner[close_idx+1..].trim();
                if let Some(c) = rem.strip_prefix('.') {
                    col = Some(c.trim().to_string());
                } else if !rem.is_empty() {
                    col = Some(rem.to_string());
                }
            } else { return None; }
        } else {
            // Reject patterns like "education.col" or "education[filter]" where the first
            // token is a known table alias — these are not valid column names for local agg.
            let first_token = inner.split('.').next().unwrap_or(inner);
            let base_name   = first_token.split('[').next().unwrap_or(first_token);
            if self.guard.has_table(base_name) {
                return None;
            }
            col = Some(inner.to_string());
        }

        Some((func.to_string(), filter, col))
    }

    /// `node_source` is the aggregate node's own `@source`: its filters, `$or` and the whitelist
    /// row filter belong in every subquery, since the node itself is not JOINed.
    pub(crate) fn build_local_inline_agg(
        &mut self,
        func: &str,
        filter_str: Option<String>,
        col: Option<String>,
        (current_alias, current_real): (&str, &str),
        context: Option<(&str, &str)>,
        node_source: Option<&SourceDef>,
    ) -> Result<String, String> {
        let (parent_alias, parent_real) = context.ok_or_else(|| format!("Cannot use local aggregate {} at root level", func))?;

        if func != "COUNT" && col.is_none() {
            return Err(format!("Column is required for local aggregate {}", func));
        }

        let agg_expr = if let Some(c) = col {
            self.guard.validate_column(current_alias, &c)?;
            let expanded = self.guard.expand_mapped_fields(&c, current_alias);
            let prefixed = Guard::auto_prefix_field(&expanded, current_alias, None);
            format!("{}({})", func, prefixed)
        } else {
            "COUNT(*)".to_string()
        };

        let rel_result = self.resolve_relation(parent_alias, current_alias, parent_real, current_real, current_alias)?;
        let on_condition = match rel_result {
            Some(r) => extract_on_condition(&r)?,
            None => {
                if let Some(path) = self.find_relation_path(parent_alias, current_alias) {
                    if path.len() == 2 {
                        let from_real = self.guard.resolve_alias(&path[0])?;
                        let to_real   = self.guard.resolve_alias(&path[1])?;
                        let r = self.resolve_relation(&path[0], &path[1], &from_real, &to_real, &path[1])?
                            .ok_or_else(|| format!("No relation for local agg {}->{}", path[0], path[1]))?;
                        extract_on_condition(&r)?
                    } else {
                        return Err(format!("Local agg: multi-hop path not supported for {}->{}", parent_alias, current_alias));
                    }
                } else {
                    return Err(format!("No relation found for local agg: {}->{}", parent_alias, current_alias));
                }
            }
        };

        let mut wheres = vec![on_condition];
        if let Some(src) = node_source {
            wheres.extend(self.source_conditions(current_alias, src, None)?);
        }
        wheres.extend(self.default_conditions(current_alias, current_alias)?);
        if let Some(f) = filter_str {
            let src = crate::parser::parse_source(&format!("{}[{}]", current_alias, f))?;
            wheres.extend(self.source_conditions(current_alias, &src, None)?);
        }
        let where_clause = wheres.join(" AND ");

        let table_expr = if current_real == current_alias {
            current_real.to_string()
        } else {
            format!("{} AS {}", current_real, current_alias)
        };

        Ok(format!("SELECT {} FROM {} WHERE {}", agg_expr, table_expr, where_clause))
    }
}


/// Join priority when several children target the same table:
/// explicit client `$join` > macro `$join` > the relation's default.
fn resolve_join_types(children: &[QueryNode]) -> HashMap<String, (Option<String>, u8)> {
    let mut best: HashMap<String, (Option<String>, u8)> = HashMap::new();
    for child in children {
        if let (Some(src), false) = (&child.source, child.is_list) {
            let priority = match (src.join_type.is_some(), src.from_macro) {
                (true, false) => 1,
                (true, true) => 2,
                (false, _) => 3,
            };
            let entry = best.entry(src.table_name.clone()).or_insert((src.join_type.clone(), priority));
            if priority < entry.1 { *entry = (src.join_type.clone(), priority); }
        }
    }
    best
}

fn with_resolved_join(child: &QueryNode, resolved: &HashMap<String, (Option<String>, u8)>) -> QueryNode {
    let mut nc = child.clone();
    if let Some(src) = &mut nc.source
        && let Some((Some(jt), _)) = resolved.get(&src.table_name) {
            src.join_type = Some(jt.clone());
        }
    nc
}
