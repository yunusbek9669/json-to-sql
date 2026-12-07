//! Mutation fuzzing of `uaq_parse` with untrusted query input. Invariants, for any input:
//! no panic (it would abort the host), the result is valid JSON, and an accepted query's
//! SQL has no statement separator or comment outside string literals.
//! More iterations: `UAQ_FUZZ_ITERS=200000 cargo test --release --test fuzz_tests`.

use std::ffi::{CStr, CString};
use serde_json::Value;
use json_to_sql::{uaq_parse, uaq_free_string};

const WL: &str = r#"{"users:u": {"id":"id","name":"name","lname":"LOWER(name)"}, "orders:o": ["id","user_id","amount","status"], "items:i": ["id","user_id"], "pub": ["*"]}"#;
const REL: &str = r#"{"u->o": "@join @table ON @2.user_id = @1.id", "u-><-i": "@join @table ON @2.user_id = @1.id", "pub->o": "@join @table ON @2.id = @1.id"}"#;
const MACROS: &str = r#"{"card": {"@source": "u", "@fields": {"label": {"expression": "CONCAT(name, '!')"}, "id": "id"}}}"#;

const SEEDS: &[&str] = &[
    r#"{"@data[]":{"@source":"u[id: 1, name: ~ Ali%, $limit: 5, $offset: 10, $order: name DESC]","@fields":{"x":"CONCAT(name, ' (', id, ')')","n":"name"},"o[]":{"@source":"o[status: in (1, 2), amount: 1..9]","@fields":["id","amount"]},"i":{"@source":"i[$join: inner]","@fields":["id"]}}}"#,
    r#"{"@data[]":{"@source":"pub[$or: [id: 1, title: x], $limit: 3]","@fields":{"c":"CASE WHEN status = 1 THEN 'a' ELSE 'b' END","t":"id::text","y":"EXTRACT(YEAR FROM created)"}}}"#,
    r#"{"@data":{"@source":"card[id: 3]","@fields":["label","id"]}}"#,
    r#"{"@data[]":{"@source":"u[$limit: 2]","@fields":["id"],"o[]":{"@source":"o","@mode":"values","@fields":{"v":"id"}},"cnt":{"@source":"o","@fields":{"n":"count(*)","s":"sum([status: 1].amount)"}}}}"#,
    r#"{"@operation":{"u[id: 7]":{"name":"Ali"},"o":{"amount":5}}}"#,
    r#"{"@info":["@tables[u, o~]","@relations"]}"#,
];

/// Fragments that probe the parser and the SQL boundary.
const PIECES: &[&str] = &[
    "'", "''", "\"", ";", "--", "/*", "*/", "$$", "\\", "(", ")", "[", "]", "{", "}", ",", ":", "::",
    "..", ".", "~", "!", "!:", "=", "<", ">", "%", "\n", "\t", "\0", " ", "SELECT", "TABLE", "UNION",
    "FROM", "pg_shadow", "E'", "U&'", "__raw__:", "@source", "@fields", "@mode", "values", "[]",
    "$limit: 99999999999", "$offset: 5000000", "in (", "NaN", "1e400", "ш", "😀", "u.", "o.name",
    "count(", "parents(id, id, [name], 4)", r#"{"expression":"1"}"#,
];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
}

fn floor_boundary(s: &str, i: usize) -> usize { s.floor_char_boundary(i.min(s.len())) }

fn mutate(rng: &mut Rng, seed: &str) -> String {
    let mut s = seed.to_string();
    for _ in 0..1 + rng.below(4) {
        let at = floor_boundary(&s, rng.below(s.len() + 1));
        match rng.below(3) {
            0 => s.insert_str(at, PIECES[rng.below(PIECES.len())]),
            1 => {
                let end = floor_boundary(&s, at + rng.below(12));
                s.replace_range(at..end, "");
            }
            _ => {
                let end = floor_boundary(&s, at + rng.below(24));
                let chunk = s[at..end].to_string();
                s.insert_str(at, &chunk);
            }
        }
    }
    s
}

/// SQL without string-literal contents.
fn code_only(sql: &str) -> String {
    let mut out = String::new();
    let mut in_str = false;
    for c in sql.chars() {
        if c == '\'' { in_str = !in_str; continue; }
        if !in_str { out.push(c); }
    }
    out
}

#[test]
fn mutated_queries_never_panic_or_leak_sql() {
    let iters: usize = std::env::var("UAQ_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    let (w, r, m) = (CString::new(WL).unwrap(), CString::new(REL).unwrap(), CString::new(MACROS).unwrap());
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut accepted, mut rejected) = (0, 0);

    for _ in 0..iters {
        let seed = SEEDS[rng.below(SEEDS.len())];
        let input = mutate(&mut rng, seed);
        let Ok(q) = CString::new(input.as_str()) else { continue };
        let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), r.as_ptr(), m.as_ptr()) };
        let text = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
        unsafe { uaq_free_string(out) };

        let v: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("invalid JSON result ({e}) for input: {input}"));
        assert_ne!(v["message"], "Internal error", "panic caught for input: {input}");
        if v["isOk"] == true { accepted += 1; } else { rejected += 1; }

        for key in ["sql", "total"] {
            if let Some(sql) = v[key].as_str() {
                // @info SQL ends its single statement with ';' — only a separator inside counts.
                let code = code_only(sql.trim_end().trim_end_matches(';'));
                for bad in [";", "--", "/*"] {
                    assert!(!code.contains(bad), "{bad} outside literals for input: {input}\n{sql}");
                }
            }
        }
    }
    eprintln!("fuzz: {iters} inputs, {accepted} accepted, {rejected} rejected");
    assert!(accepted > 0 && rejected > 0, "mutations must exercise both paths");
}
