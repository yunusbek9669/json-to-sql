use super::{Guard, WhitelistRule};

impl Guard {
    pub fn expand_mapped_fields(&self, field_sql: &str, context: &str) -> String {
        // Trusted raw expression — strip the sentinel prefix and return the SQL as-is.
        if let Some(raw) = field_sql.strip_prefix(crate::parser::RAW_PREFIX) {
            return raw.to_string();
        }
        let rule = match self.table_rule(context) {
            Ok(Some(r)) => r,
            _ => return field_sql.to_string(),
        };

        if matches!(rule, WhitelistRule::Allowed(_)) {
            return field_sql.to_string(); // No expressions mapping to do
        }

        let mut result = String::with_capacity(field_sql.len() + 20);
        let mut in_quotes = false;
        let mut current_word = String::new();
        
        let chars: Vec<char> = field_sql.chars().collect();
        let mut i = 0;
        
        while i < chars.len() {
            let c = chars[i];
            
            if c == '\'' {
                in_quotes = !in_quotes;
                if !current_word.is_empty() {
                    let raw_field = if let Some((_, col)) = current_word.split_once('.') { col } else { &current_word };
                    let mapped = rule.get_mapping(raw_field).unwrap_or(current_word.clone());
                    result.push_str(&mapped);
                    current_word.clear();
                }
                result.push(c);
            } else if !in_quotes && (c.is_alphanumeric() || c == '_') {
                current_word.push(c);
            } else {
                if !current_word.is_empty() {
                    let raw_field = if let Some((_, col)) = current_word.split_once('.') { col } else { &current_word };
                    let is_numeric = current_word.parse::<f64>().is_ok();
                    if !is_numeric {
                        if let Some(mapped) = rule.get_mapping(raw_field) {
                            result.push_str(&mapped);
                        } else {
                            result.push_str(&current_word);
                        }
                    } else {
                        result.push_str(&current_word);
                    }
                    current_word.clear();
                }
                result.push(c);
            }
            i += 1;
        }
        
        if !current_word.is_empty() {
            let raw_field = if let Some((_, col)) = current_word.split_once('.') { col } else { &current_word };
            let is_numeric = current_word.parse::<f64>().is_ok();
            if !is_numeric {
                 if let Some(mapped) = rule.get_mapping(raw_field) {
                     result.push_str(&mapped);
                 } else {
                     result.push_str(&current_word);
                 }
            } else {
                 result.push_str(&current_word);
            }
        }
        
        result
    }

    pub fn auto_prefix_field(field_sql: &str, table_alias: &str, local_aliases: Option<&std::collections::HashMap<String, String>>) -> String {
        let mut result = String::with_capacity(field_sql.len() + 20);
        let mut in_quotes = false;
        let mut word = String::new();

        for c in field_sql.chars() {
            if c == '\'' {
                in_quotes = !in_quotes;
                if !word.is_empty() {
                    result.push_str(&word);
                    word.clear();
                }
                result.push(c);
            } else if !in_quotes && (c.is_alphanumeric() || c == '_') {
                word.push(c);
            } else {
                if !word.is_empty() {
                    push_prefixed_word(&mut result, &word, c == '.', table_alias, local_aliases);
                    word.clear();
                }
                result.push(c);
            }
        }
        if !word.is_empty() {
            push_prefixed_word(&mut result, &word, false, table_alias, local_aliases);
        }
        result
    }
}

/// Appends `word` to `result`: a local alias is substituted, a column gets `table_alias.`,
/// SQL vocabulary, numbers, dotted parts and cast types are copied as-is.
fn push_prefixed_word(
    result: &mut String,
    word: &str,
    has_dot_after: bool,
    table_alias: &str,
    local_aliases: Option<&std::collections::HashMap<String, String>>,
) {
    if let Some(target) = local_aliases.and_then(|a| a.get(word)) {
        // Defense in depth: a dangerous alias value falls through to plain prefixing.
        if Guard::check_global_threats(target).is_ok() {
            result.push_str(target);
            return;
        }
    }
    let before = result.trim_end();
    let after_cast = before.ends_with("::") || ends_with_keyword(before, "AS");
    let extract_field = crate::guard::expr::is_date_part(word)
        && before.strip_suffix('(').is_some_and(|b| ends_with_keyword(b.trim_end(), "EXTRACT"));
    let keep = word.parse::<f64>().is_ok()
        || crate::guard::expr::is_sql_word(word)
        || extract_field
        || has_dot_after
        || result.ends_with('.')
        || after_cast;
    if keep {
        result.push_str(word);
    } else {
        result.push_str(table_alias);
        result.push('.');
        result.push_str(word);
    }
}

/// True when `s` ends with the standalone word `kw` (case-insensitive).
fn ends_with_keyword(s: &str, kw: &str) -> bool {
    s.len() >= kw.len()
        && s.is_char_boundary(s.len() - kw.len())
        && s[s.len() - kw.len()..].eq_ignore_ascii_case(kw)
        && !s[..s.len() - kw.len()].ends_with(|c: char| c.is_alphanumeric() || c == '_')
}
