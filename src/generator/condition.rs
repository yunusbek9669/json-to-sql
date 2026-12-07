use serde_json::{json, Value};
use crate::models::FilterRule;
use crate::guard::Guard;
use super::SqlGenerator;

/// Bound on `IN (...)` items: each one is a bound parameter.
const MAX_IN_ITEMS: usize = 1000;

/// A rule value bound as text: a `'...'` literal loses its quotes, anything else is verbatim.
fn text(val: &str) -> Value {
    Value::String(crate::parser::unquote(val).unwrap_or_else(|| val.to_string()))
}

impl SqlGenerator {
    pub(crate) fn build_condition(&mut self, table_alias: &str, filter: &FilterRule, node_fields: Option<&indexmap::IndexMap<String, String>>) -> Result<String, String> {
        let is_macro_field = node_fields.is_some_and(|f| f.contains_key(&filter.field));
        
        let expanded_field = if is_macro_field {
            let expr = node_fields.unwrap().get(&filter.field).unwrap();
            self.guard.validate_field(table_alias, expr, None)?;
            self.guard.expand_mapped_fields(expr, table_alias)
        } else {
            self.guard.validate_column(table_alias, &filter.field)?;
            self.guard.expand_mapped_fields(&filter.field, table_alias)
        };
        
        let column_ref = Guard::auto_prefix_field(&expanded_field, table_alias, None);
        self.build_comparison(&column_ref, filter)
    }

    /// Builds a WHERE condition for a backend-defined default filter.
    /// Skips whitelist column validation since this is a trusted backend condition.
    pub(crate) fn build_trusted_condition(&mut self, table_alias: &str, filter: &FilterRule) -> Result<String, String> {
        let column_ref = Guard::auto_prefix_field(&filter.field, table_alias, None);
        self.build_comparison(&column_ref, filter)
    }

    fn build_comparison(&mut self, column_ref: &str, filter: &FilterRule) -> Result<String, String> {
        match filter.operator.as_str() {
            "eq" => {
                let p = self.next_param(text(&filter.value));
                Ok(format!("{} = {}", column_ref, p))
            }
            "neq" => {
                let p = self.next_param(text(&filter.value));
                Ok(format!("{} != {}", column_ref, p))
            }
            "gt" => {
                let p = self.next_param_numeric_or_string(&filter.value);
                Ok(format!("{} > {}", column_ref, p))
            }
            "lt" => {
                let p = self.next_param_numeric_or_string(&filter.value);
                Ok(format!("{} < {}", column_ref, p))
            }
            "like" => {
                let p = self.next_param(text(&filter.value));
                Ok(format!("{} ILIKE {}", column_ref, p))
            }
            "in" => {
                let val = filter.value.trim();
                let val = val.strip_prefix('(').and_then(|v| v.strip_suffix(')')).unwrap_or(val);
                let parts = crate::parser::split_source_args(val);
                if parts.len() > MAX_IN_ITEMS {
                    return Err(format!("IN list must not exceed {} items", MAX_IN_ITEMS));
                }
                let param_names: Vec<String> = parts.iter()
                    .map(|part| self.next_param_numeric_or_string(part.trim()))
                    .collect();
                Ok(format!("{} IN ({})", column_ref, param_names.join(", ")))
            }
            "between" => {
                if let Some((start, end)) = filter.value.split_once("..") {
                    let p1 = self.next_param_numeric_or_string(start.trim());
                    let p2 = self.next_param_numeric_or_string(end.trim());
                    Ok(format!("{} BETWEEN {} AND {}", column_ref, p1, p2))
                } else {
                    Err(format!("Invalid between syntax: {}", filter.value))
                }
            }
            "is_null"     => Ok(format!("{} IS NULL", column_ref)),
            "is_not_null" => Ok(format!("{} IS NOT NULL", column_ref)),
            _ => Err(format!("Unsupported operator: {}", filter.operator))
        }
    }

    /// A canonical integer (`5`, `-7`) is bound as a JSON number; anything else is bound
    /// verbatim as text. Going through f64 dropped leading zeros (`0012` -> 12), rounded
    /// big integers and turned `NaN`/`inf` into null.
    pub(crate) fn next_param_numeric_or_string(&mut self, val: &str) -> String {
        if let Some(s) = crate::parser::unquote(val) {
            return self.next_param(Value::String(s));
        }
        match val.parse::<i64>() {
            Ok(n) if n.to_string() == val => self.next_param(json!(n)),
            _ => self.next_param(Value::String(val.to_string())),
        }
    }

    pub(crate) fn next_param(&mut self, val: Value) -> String {
        self.param_counter += 1;
        let param_name = format!("p{}", self.param_counter);
        let param_placeholder = format!(":{}", param_name);
        self.params.insert(param_name, val);
        param_placeholder
    }
}
