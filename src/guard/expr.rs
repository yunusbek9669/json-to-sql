//! Client SQL expressions (`@fields` values, computed filter fields) are validated
//! token by token against allowlists instead of a keyword blocklist: a blocklist is
//! bypassed by whitespace variants and string tricks, an allowlist is not.
//!
//! The word lists here are also what `auto_prefix_field` leaves unqualified, so the
//! validator and the prefixer agree on which words are columns.

use std::collections::HashMap;
use super::Guard;

/// Functions a client may call. Pure, side-effect-free built-ins only.
const FUNCTIONS: &[&str] = &[
    "CONCAT", "CONCAT_WS", "SUBSTR", "SUBSTRING", "LEFT", "RIGHT", "REPLACE", "UPPER", "LOWER",
    "TRIM", "LTRIM", "RTRIM", "LENGTH", "CHAR_LENGTH", "POSITION", "COUNT", "SUM", "AVG", "MAX",
    "MIN", "COALESCE", "NULLIF", "GREATEST", "LEAST", "DATE_FORMAT", "TO_CHAR", "TO_TIMESTAMP",
    "TO_DATE", "NOW", "DATE_TRUNC", "EXTRACT", "AGE", "CAST", "ROUND", "CEIL", "FLOOR", "ABS",
    "POWER", "SQRT", "MOD", "SIGN", "SPLIT_PART", "JSON_EXTRACT_PATH_TEXT",
    "JSONB_EXTRACT_PATH_TEXT", "JSON_BUILD_OBJECT",
];

/// Bare words a client may use. No word here can start a query (SELECT/TABLE/VALUES/WITH),
/// so FROM/FOR are safe: they only appear in EXTRACT/SUBSTRING/TRIM argument syntax.
const KEYWORDS: &[&str] = &[
    "CASE", "WHEN", "THEN", "ELSE", "END", "AS", "IN", "IS", "NULL", "AND", "OR", "NOT", "TRUE",
    "FALSE", "BETWEEN", "LIKE", "ILIKE", "DISTINCT", "FROM", "FOR", "INTERVAL", "CURRENT_DATE",
    "CURRENT_TIMESTAMP", "CURRENT_TIME", "LEADING", "TRAILING", "BOTH",
];

/// Allowed only as the first argument of EXTRACT(...): elsewhere they are column names.
const DATE_PARTS: &[&str] = &[
    "YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND", "EPOCH", "DOW", "DOY", "WEEK", "QUARTER",
];

/// Left unqualified for trusted SQL (macros, whitelist mappings) but never allowed in client
/// expressions. MALE/FEMALE: legacy unquoted enum labels in trusted expressions.
const TRUSTED_ONLY: &[&str] = &[
    "DESC", "ASC", "NULLS", "FIRST", "LAST", "ALL", "ANY", "EXISTS", "HAVING", "GROUP", "BY",
    "ORDER", "LIMIT", "OFFSET", "UNION", "INTERSECT", "EXCEPT", "FILTER", "OVER", "PARTITION",
    "WINDOW", "ROWS", "RANGE", "UNBOUNDED", "PRECEDING", "FOLLOWING", "MALE", "FEMALE", "SELECT",
    "WHERE", "ON", "JOIN", "INNER", "OUTER", "FULL", "WITH",
];

/// Cast targets (`x::type`, `CAST(x AS type)`), lower-case.
const TYPES: &[&str] = &[
    "text", "varchar", "char", "int", "int2", "int4", "int8", "integer", "bigint", "smallint",
    "numeric", "decimal", "real", "float4", "float8", "boolean", "bool", "date", "time",
    "timestamp", "timestamptz", "interval", "json", "jsonb", "uuid",
];

/// True when `word` is SQL vocabulary that `auto_prefix_field` must not qualify as a column.
pub(crate) fn is_sql_word(word: &str) -> bool {
    let upper = word.to_ascii_uppercase();
    let u = upper.as_str();
    FUNCTIONS.contains(&u) || KEYWORDS.contains(&u) || TRUSTED_ONLY.contains(&u)
}

/// True for an `EXTRACT(<part> FROM …)` field. Only in that position is it a word: elsewhere
/// `year`/`month`/`day` are column names (the validator and the prefixer agree on this).
pub(crate) fn is_date_part(word: &str) -> bool {
    DATE_PARTS.contains(&word.to_ascii_uppercase().as_str())
}

/// True when `word` is a cast target type (used after `::` or `AS`).
pub(crate) fn is_type(word: &str) -> bool {
    TYPES.contains(&word.to_ascii_lowercase().as_str())
}

#[derive(Debug, PartialEq)]
enum Tok<'a> {
    /// Identifier or keyword, possibly dotted (`alias.column`).
    Word(&'a str),
    Num,
    Str,
    Op(&'a str),
}

const OPS2: &[&str] = &["::", "||", "<=", ">=", "<>", "!="];
const OPS1: &[&str] = &["(", ")", ",", "+", "-", "*", "/", "%", "=", "<", ">"];

fn lex(s: &str) -> Result<Vec<Tok<'_>>, String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let is_word_start = |c: u8| c.is_ascii_alphabetic() || c == b'_';
    let is_word_char = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if is_word_start(c) {
            let start = i;
            loop {
                while i < b.len() && is_word_char(b[i]) { i += 1; }
                if i + 1 < b.len() && b[i] == b'.' && is_word_start(b[i + 1]) { i += 1; } else { break; }
            }
            if b.get(i) == Some(&b'\'') || b.get(i) == Some(&b'&') {
                // E'..' honours backslash escapes, U&'..' unicode escapes: the quote we see as
                // the end of the literal may not be the end PostgreSQL sees.
                return Err("Prefixed string literals (E'', U&'', B'', X'') are not allowed".to_string());
            }
            out.push(Tok::Word(&s[start..i]));
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') { i += 1; }
            if i < b.len() && is_word_char(b[i]) {
                return Err(format!("Invalid number in expression: {}", s));
            }
            out.push(Tok::Num);
        } else if c == b'\'' {
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err("Unterminated string literal".to_string()),
                    Some(b'\'') if b.get(i + 1) == Some(&b'\'') => i += 2,
                    Some(b'\'') => { i += 1; break; }
                    // With standard_conforming_strings off, `\'` would not end the literal.
                    Some(b'\\') => return Err("Backslash is not allowed in string literals".to_string()),
                    Some(_) => i += 1,
                }
            }
            out.push(Tok::Str);
        } else {
            let rest = &s[i..];
            if rest.starts_with("--") || rest.starts_with("/*") {
                return Err("Comments are not allowed in expressions".to_string());
            }
            if let Some(op) = OPS2.iter().chain(OPS1).find(|op| rest.starts_with(**op)) {
                out.push(Tok::Op(op));
                i += op.len();
            } else {
                let ch = rest.chars().next().unwrap_or('?');
                return Err(format!("Character '{}' is not allowed in expressions", ch));
            }
        }
    }
    Ok(out)
}

impl Guard {
    /// Validates a client expression against `context`'s whitelist. Every word must be an
    /// allowed function (followed by `(`), keyword, cast type, local alias or a column of
    /// `context`; parentheses must balance so the expression cannot close the caller's.
    pub(crate) fn validate_expression(
        &self,
        context: &str,
        expr: &str,
        local_aliases: Option<&HashMap<String, String>>,
    ) -> Result<(), String> {
        let toks = lex(expr)?;
        let mut depth = 0i32;
        let mut prev_operand = false;
        for (i, tok) in toks.iter().enumerate() {
            let operand = match tok {
                Tok::Op("(") => { depth += 1; false }
                Tok::Op(")") => {
                    depth -= 1;
                    if depth < 0 { return Err(format!("Unbalanced parentheses in: {}", expr)); }
                    false
                }
                Tok::Op(_) => false,
                Tok::Num | Tok::Str => true,
                Tok::Word(w) => self.check_word(context, &toks, i, w, local_aliases)?,
            };
            // Two operands with no operator between them is never a valid expression here,
            // but PostgreSQL reads `x y` as an alias and `TABLE x` as a query.
            if operand && prev_operand {
                return Err(format!("Missing operator in: {}", expr));
            }
            prev_operand = operand;
        }
        if depth != 0 {
            return Err(format!("Unbalanced parentheses in: {}", expr));
        }
        Ok(())
    }

    fn check_word(
        &self,
        context: &str,
        toks: &[Tok],
        i: usize,
        word: &str,
        local_aliases: Option<&HashMap<String, String>>,
    ) -> Result<bool, String> {
        // Ok(true): the word is an operand (column or local alias); Ok(false): SQL vocabulary.
        let prev = i.checked_sub(1).map(|j| &toks[j]);
        let after_cast = matches!(prev, Some(Tok::Op("::")))
            || matches!(prev, Some(Tok::Word(p)) if p.eq_ignore_ascii_case("AS"));
        if after_cast {
            return if is_type(word) { Ok(false) } else { Err(format!("Type '{}' is not allowed", word)) };
        }

        let upper = word.to_ascii_uppercase();
        if toks.get(i + 1) == Some(&Tok::Op("(")) {
            return if !word.contains('.') && FUNCTIONS.contains(&upper.as_str()) {
                Ok(false)
            } else {
                Err(format!("Function '{}' is not allowed", word))
            };
        }
        if KEYWORDS.contains(&upper.as_str()) {
            return Ok(false);
        }
        let extract_arg = i >= 2
            && toks[i - 1] == Tok::Op("(")
            && matches!(toks[i - 2], Tok::Word(f) if f.eq_ignore_ascii_case("EXTRACT"));
        if extract_arg && is_date_part(word) {
            return Ok(false);
        }
        if let Some(alias_sql) = local_aliases.and_then(|a| a.get(word)) {
            // Substituted by auto_prefix_field; re-check the value as defense in depth.
            return Self::check_global_threats(alias_sql).map(|_| true);
        }
        if is_sql_word(word) {
            // auto_prefix_field would leave it unqualified, so it would not be a column of `context`.
            return Err(format!("'{}' is not allowed here", word));
        }
        self.validate_column(context, word).map(|_| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_literals_operators_and_dotted_words() {
        let toks = lex("CONCAT(u.name, 'it''s', 1.5)::text").unwrap();
        assert_eq!(toks, vec![
            Tok::Word("CONCAT"), Tok::Op("("), Tok::Word("u.name"), Tok::Op(","), Tok::Str,
            Tok::Op(","), Tok::Num, Tok::Op(")"), Tok::Op("::"), Tok::Word("text"),
        ]);
    }

    #[test]
    fn rejects_dangerous_lexemes() {
        for bad in ["a; b", "a -- x", "a /* x */", "\"q\"", "$$x$$", "E'x'", "U&'x'", "'open", "1abc", "a\\b", "ш"] {
            assert!(lex(bad).is_err(), "must reject: {bad}");
        }
    }
}
