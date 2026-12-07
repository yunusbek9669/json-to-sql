pub mod threats;
pub mod validator;
pub mod formatter;
pub mod expr;

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use serde_json::value::RawValue;
use indexmap::{IndexMap, IndexSet};
use crate::models::FilterRule;

#[derive(Debug, Clone)]
pub enum WhitelistRule {
    /// ["id", "name", "*"] 
    Allowed(IndexSet<String>),
    /// {"unique": "id", "full_name": "CONCAT(...)"}
    Mapping(IndexMap<String, String>),
}

impl WhitelistRule {
    pub fn is_allowed(&self, field: &str) -> bool {
        match self {
            Self::Allowed(set) => set.contains("*") || set.contains(field),
            // Accept a virtual key (e.g. "lastNameUz") OR a real column that the mapping
            // already exposes as a bare value (e.g. "last_name"). Macro @fields may map an
            // alias straight to a real column name; that column is already whitelisted via
            // the mapping, so referencing it by its real name is safe. Expression-valued
            // mappings (e.g. "CONCAT(...)") never equal a single identifier, so their inner
            // columns are NOT incidentally exposed.
            Self::Mapping(map) => {
                map.contains_key("*")
                    || map.contains_key(field)
                    || map.values().any(|v| v == field)
            }
        }
    }
    
    pub fn get_mapping(&self, field: &str) -> Option<String> {
        match self {
            Self::Mapping(map) => {
                if let Some(m) = map.get(field) {
                    Some(m.clone())
                } else if map.contains_key("*") {
                    Some(field.to_string())
                } else {
                    None
                }
            },
            Self::Allowed(set) => {
                if set.contains("*") || set.contains(field) { 
                    Some(field.to_string()) 
                } else { 
                    None 
                }
            },
        }
    }
}

/// `[A-Za-z0-9_]+` — table names, aliases, `$rel`.
pub(crate) fn is_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `[A-Za-z_][A-Za-z0-9_]*` — a plain SQL identifier (no leading digit).
pub(crate) fn is_identifier(s: &str) -> bool {
    s.as_bytes().first().is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_') && is_name(s)
}

/// A whitelist table whose rule and key defaults are built on first use. A query touches a
/// handful of the hundreds of whitelisted tables; building them all up front was most of a
/// call's cost.
struct TableEntry {
    raw: Box<RawValue>,
    rule: OnceCell<WhitelistRule>,
    /// Text inside the key's `[...]`: backend default filters and `$order`.
    key_rules: Option<String>,
    defaults: OnceCell<(Vec<FilterRule>, Option<String>)>,
}

impl TableEntry {
    fn defaults(&self) -> &(Vec<FilterRule>, Option<String>) {
        self.defaults.get_or_init(|| match &self.key_rules {
            Some(fs) => (parse_default_filters(fs), parse_default_order_param(fs)),
            None => (Vec::new(), None),
        })
    }

    fn rule(&self) -> &WhitelistRule {
        self.rule.get_or_init(|| {
            // `raw` was validated as JSON when the whitelist was parsed.
            let val: serde_json::Value = serde_json::from_str(self.raw.get()).unwrap_or_default();
            WhitelistRule::from_value(&val)
        })
    }
}

impl WhitelistRule {
    /// `[cols]` → Allowed, `{virtual: real}` → Mapping (string values only), else nothing allowed.
    fn from_value(val: &serde_json::Value) -> Self {
        if let Some(arr) = val.as_array() {
            Self::Allowed(arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        } else if let Some(obj) = val.as_object() {
            Self::Mapping(obj.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
        } else {
            Self::Allowed(IndexSet::new())
        }
    }
}

pub struct Guard {
    /// alias -> table rule (built lazily); `None` = no whitelist given
    whitelist: Option<IndexMap<String, TableEntry>>,
    /// alias -> real_table (e.g. "org" -> "structure_organization")
    pub alias_map: HashMap<String, String>,
    /// Set of real table names that have aliases (for enforcement)
    pub aliased_tables: HashSet<String>,
}

impl Guard {
    /// Parses whitelist keys with optional alias and optional default filters.
    ///
    /// Supported key formats:
    ///   "real_table"                   → no alias, no default filters
    ///   "real_table:alias"             → with alias, no default filters
    ///   "real_table[status:1]"         → no alias, with backend-defined default filter
    ///   "real_table:alias[status:1]"   → with alias and backend-defined default filter
    ///
    /// Default filters (inside `[...]`) are applied automatically to every query that uses
    /// the table. The filtered columns do NOT need to appear in the whitelist column list
    /// because these conditions are backend-defined, not user-supplied.
    pub fn new(whitelist: Option<IndexMap<String, serde_json::Value>>) -> Self {
        Self::from_raw(whitelist.map(|wl| {
            wl.into_iter()
                .map(|(k, v)| (k, serde_json::value::to_raw_value(&v).expect("a JSON value serializes")))
                .collect()
        }))
    }

    /// Like `new`, with table rules kept as unparsed JSON until a query touches them.
    pub fn from_raw(raw_whitelist: Option<IndexMap<String, Box<RawValue>>>) -> Self {
        let mut alias_map = HashMap::new();
        let mut aliased_tables = HashSet::new();
        let whitelist = raw_whitelist.map(|raw| {
            let mut tables = IndexMap::with_capacity(raw.len());
            for (key, val) in raw {
                // Extract optional "[filter]" suffix from the key
                let (base_key, filter_str) = match key.split_once('[') {
                    Some((base, rest)) => (base.trim(), Some(rest.strip_suffix(']').unwrap_or(rest).trim())),
                    None => (key.trim(), None),
                };

                // Parse optional ":alias" from base_key
                let effective_key = match base_key.split_once(':') {
                    Some((real_table, alias)) => {
                        let (real_table, alias) = (real_table.trim().to_string(), alias.trim().to_string());
                        alias_map.insert(alias.clone(), real_table.clone());
                        aliased_tables.insert(real_table);
                        alias
                    }
                    None => base_key.to_string(),
                };

                tables.insert(effective_key, TableEntry {
                    raw: val,
                    rule: OnceCell::new(),
                    key_rules: filter_str.filter(|fs| !fs.is_empty()).map(str::to_string),
                    defaults: OnceCell::new(),
                });
            }
            tables
        });

        Self { whitelist, alias_map, aliased_tables }
    }

    fn entry(&self, alias: &str) -> Option<&TableEntry> {
        self.whitelist.as_ref()?.get(alias)
    }

    pub fn has_whitelist(&self) -> bool {
        self.whitelist.is_some()
    }

    pub fn has_table(&self, alias: &str) -> bool {
        self.entry(alias).is_some()
    }

    /// The rule of `alias`: `Ok(None)` when no whitelist was given (callers that generate SQL
    /// refuse that case up front), `Err` when the table is not whitelisted.
    pub fn table_rule(&self, alias: &str) -> Result<Option<&WhitelistRule>, String> {
        match &self.whitelist {
            None => Ok(None),
            Some(wl) => wl.get(alias)
                .map(|t| Some(t.rule()))
                .ok_or_else(|| format!("Table '{}' does not exist", alias)),
        }
    }

    /// Returns the default filters for a given alias (or empty slice if none).
    pub fn get_default_filters(&self, alias: &str) -> &[FilterRule] {
        self.entry(alias).map_or(&[], |t| t.defaults().0.as_slice())
    }

    /// Returns the default ORDER BY for a given alias, if set in the whitelist key.
    /// User-supplied `$order` in `@source` always takes precedence over this.
    pub fn get_default_order(&self, alias: &str) -> Option<&str> {
        self.entry(alias).and_then(|t| t.defaults().1.as_deref())
    }

    /// Resolves an alias to a real table name.
    /// If the input is a real table name that has an alias, returns an error
    /// (frontend MUST use the alias, not the raw table name).
    pub fn resolve_alias(&self, name: &str) -> Result<String, String> {
        // Check if it's a valid alias
        if let Some(real) = self.alias_map.get(name) {
            return Ok(real.clone());
        }
        
        // If it's a real table name that should be aliased, block it
        if self.aliased_tables.contains(name) {
            return Err(format!("Table '{}' does not exist", name));
        }
        
        // No alias exists — use the name directly
        Ok(name.to_string())
    }
}

/// Extracts `$order` value from a whitelist filter string, e.g. "status:1, $order: col ASC".
/// Returns `None` if absent or value is not safe.
fn parse_default_order_param(filter_str: &str) -> Option<String> {
    crate::parser::split_source_args(filter_str).into_iter().find_map(|part| {
        let (field, rest) = part.split_once(':')?;
        let val = rest.trim();
        (field.trim() == "$order" && Guard::check_order_format(val).is_ok()).then(|| val.to_string())
    })
}

/// Parses a filter string like "status:1, type: !: 0" into FilterRule vec.
/// Used for backend-defined default filters in whitelist keys.
fn parse_default_filters(filter_str: &str) -> Vec<FilterRule> {
    crate::parser::split_source_args(filter_str).into_iter().filter_map(|part| {
        let (field, rest) = part.split_once(':')?;
        let field = field.trim();
        if field.is_empty() || field.starts_with('$') {
            return None;
        }
        let (operator, value) = crate::parser::parse_operator_and_value(rest);
        Some(FilterRule { field: field.to_string(), operator, value })
    }).collect()
}
