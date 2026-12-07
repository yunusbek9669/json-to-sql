use super::Guard;

impl Guard {
    pub fn validate_table(&self, context: &str) -> Result<(), String> {
        Self::check_global_threats(context)?;

        if !super::is_name(context) {
            return Err(format!("Invalid table name format: {}", context));
        }

        self.table_rule(context).map(|_| ())
    }

    pub fn validate_column(&self, context: &str, field: &str) -> Result<(), String> {
        Self::check_global_threats(field)?;

        let well_formed = match field.split_once('.') {
            Some((alias, col)) => super::is_name(alias) && super::is_name(col),
            None => super::is_name(field),
        };
        if !well_formed {
            return Err(format!("Invalid identifier format: {} in table {}", field, context));
        }

        // `alias.column` may only name the current table: the whitelist checked below is
        // `context`'s, so another alias would read a column that was never checked.
        let raw_field = match field.split_once('.') {
            Some((alias, col)) if alias == context => col,
            Some((alias, _)) => {
                return Err(format!("Column of '{}' cannot be referenced from table '{}'", alias, context));
            }
            None => field,
        };

        match self.table_rule(context)? {
            Some(rule) if !rule.is_allowed(raw_field) => {
                Err(format!("Column '{}' does not exist in table '{}'", raw_field, context))
            }
            _ => Ok(()),
        }
    }

    pub fn validate_field(&self, context: &str, field: &str, local_aliases: Option<&std::collections::HashMap<String, String>>) -> Result<(), String> {
        // Trusted raw expression from a backend macro (the parser rejects it in client input).
        // Only check global threats; skip all whitelist and format validation.
        if let Some(raw_expr) = field.strip_prefix(crate::parser::RAW_PREFIX) {
            return Self::check_global_threats(raw_expr);
        }
        self.table_rule(context)?;
        self.validate_expression(context, field, local_aliases)
    }

    /// Validates a client `$order` (format via `check_order_format`, every column via the whitelist).
    pub fn validate_order(&self, context: &str, order: &str) -> Result<(), String> {
        Self::check_order_format(order)?;
        for part in order.split(',') {
            if let Some(col) = part.split_whitespace().next() {
                self.validate_column(context, col)?;
            }
        }
        Ok(())
    }

    /// Format check of an ORDER BY list: `col [ASC|DESC]`, comma-separated.
    pub fn check_order_format(order: &str) -> Result<(), String> {
        Self::check_global_threats(order)?;
        for col_expr in order.split(',') {
            let parts: Vec<&str> = col_expr.split_whitespace().collect();
            if parts.is_empty() || parts.len() > 2 {
                return Err(format!("Invalid ORDER BY format: {}", order));
            }
            if !parts[0].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') {
                return Err(format!("Invalid ORDER BY identifier: {}", parts[0]));
            }
            if parts.len() == 2 && !parts[1].eq_ignore_ascii_case("ASC") && !parts[1].eq_ignore_ascii_case("DESC") {
                return Err("ORDER BY direction must be ASC or DESC".to_string());
            }
        }
        Ok(())
    }
}
