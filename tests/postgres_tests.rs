//! Generated SQL must be valid PostgreSQL, not just look right: each representative query is
//! PREPAREd and EXPLAINed (never executed) against TEMP tables inside a rolled-back transaction.
//! Needs `psql` and a connection URL; skipped otherwise:
//!   UAQ_TEST_PG_URL=postgres://user:pass@127.0.0.1:5432/db cargo test --test postgres_tests

use std::ffi::{CStr, CString};
use std::io::Write;
use std::process::{Command, Stdio};
use serde_json::Value;
use json_to_sql::{uaq_parse, uaq_free_string};

const WL: &str = r#"{"users:u": {"id":"id","name":"name","lname":"LOWER(name)"}, "orders:o": ["id","user_id","amount","status"], "items:i": ["id","user_id"], "pub": ["*"]}"#;
const REL: &str = r#"{"u->o": "@join @table ON @2.user_id = @1.id", "u-><-i": "@join @table ON @2.user_id = @1.id", "pub->o": "@join @table ON @2.id = @1.id"}"#;
const MACROS: &str = r#"{"card": {"@source": "u", "@fields": {"label": {"expression": "CONCAT(name, '!')"}, "id": "id"}}}"#;

const SCHEMA: &str = "
CREATE TEMP TABLE users (id int, name text, password_hash text);
CREATE TEMP TABLE orders (id int, user_id int, amount numeric, status int);
CREATE TEMP TABLE items (id int, user_id int);
CREATE TEMP TABLE pub (id int, title text, status int, created timestamp, parent_id int);
";

const QUERIES: &[&str] = &[
    // root subquery + DISTINCT ON (limit + inner and left joins), OR group, IN, between, order
    r#"{"@data[]":{"@source":"u[$or: [id: 1, name: x], id: in (1, 2), $limit: 5, $offset: 10, $order: name DESC]","@fields":{"x":"CONCAT(name, ' (', id, ')')","l":"lname"},"i":{"@source":"i","@fields":["id"]},"o":{"@source":"o[amount: 1..9]","@fields":["id"]}}}"#,
    // computed-field filter, lateral list, values mode, default limits
    r#"{"@data[]":{"@source":"u[lname: ali]","@fields":["id","lname"],"o[]":{"@source":"o[status: 1]","@fields":["id","amount"]},"v[]":{"@source":"o","@mode":"values","@fields":{"k":"id"}}}}"#,
    // local aggregates (correlated subqueries, skip_join)
    r#"{"@data[]":{"@source":"u[$limit: 3]","@fields":["id"],"cnt":{"@source":"o","@fields":{"n":"count(*)","s":"sum([status: 1].amount)","m":"max(amount)"}}}}"#,
    // expressions: CASE, cast, EXTRACT, nested functions, parents()
    r#"{"@data[]":{"@source":"pub[$limit: 3]","@fields":{"c":"CASE WHEN status = 1 THEN 'a' ELSE 'b' END","t":"id::text","y":"EXTRACT(YEAR FROM created)","n":"COALESCE(NULLIF(TRIM(title), ''), 'n/a')","p":"parents(parent_id, id, [title], 5)"}}}"#,
    // single object, macro raw expression, flatten
    r#"{"@data":{"@source":"card[id: 3]","@fields":["label","id"]}}"#,
    r#"{"@data":{"@source":"u[id: 1]","@fields":["id","amount"],"o":{"@source":"o","@flatten":true,"@fields":{"amount":"amount"}}}}"#,
];

fn compile(query: &str) -> Value {
    let (q, w, r, m) = (CString::new(query).unwrap(), CString::new(WL).unwrap(), CString::new(REL).unwrap(), CString::new(MACROS).unwrap());
    let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), r.as_ptr(), m.as_ptr()) };
    let v: Value = serde_json::from_str(&unsafe { CStr::from_ptr(out) }.to_string_lossy()).unwrap();
    unsafe { uaq_free_string(out) };
    assert_eq!(v["isOk"], true, "{query}\n{v}");
    v
}

fn literal(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        other => other.to_string(),
    }
}

/// (`PREPARE name AS <sql with $n>;`, `EXECUTE name(<args>)`) for named `:pN` params.
fn prepared(name: &str, sql: &str, params: &Value) -> (String, String) {
    static RE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(^|[^:]):(p\d+)\b").unwrap());
    let mut order: Vec<String> = Vec::new();
    let positional = RE.replace_all(sql, |c: &regex::Captures| {
        let key = c[2].to_string();
        let idx = order.iter().position(|k| *k == key).unwrap_or_else(|| { order.push(key); order.len() - 1 });
        format!("{}${}", &c[1], idx + 1)
    });
    let args: Vec<String> = order.iter().map(|k| literal(&params[k.as_str()])).collect();
    let exec = if args.is_empty() { format!("EXECUTE {name}") } else { format!("EXECUTE {name}({})", args.join(", ")) };
    (format!("PREPARE {name} AS {positional};"), exec)
}

fn prepare_and_explain(name: &str, sql: &str, params: &Value) -> String {
    let (prepare, exec) = prepared(name, sql, params);
    format!("{prepare}\nEXPLAIN {exec};\n")
}

/// Runs `script` in psql (tuples only, unaligned); `None` when no database is configured.
fn run_psql(script: &str) -> Option<std::process::Output> {
    let Ok(url) = std::env::var("UAQ_TEST_PG_URL") else {
        eprintln!("SKIPPED: set UAQ_TEST_PG_URL to check generated SQL against PostgreSQL");
        return None;
    };
    let mut child = Command::new("psql")
        .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-d", &url])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().expect("psql must be installed");
    child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    Some(child.wait_with_output().unwrap())
}

fn psql(script: &str) -> Option<String> {
    let out = run_psql(script)?;
    assert!(out.status.success(), "PostgreSQL rejected generated SQL:\n{}\n--- script ---\n{script}",
        String::from_utf8_lossy(&out.stderr));
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn generated_sql_is_valid_postgresql() {
    let mut script = format!("\\set ON_ERROR_STOP 1\nBEGIN;\n{SCHEMA}");
    for (i, q) in QUERIES.iter().enumerate() {
        let v = compile(q);
        script.push_str(&prepare_and_explain(&format!("q{i}"), v["sql"].as_str().unwrap(), &v["params"]));
        if let Some(total) = v["total"].as_str() {
            script.push_str(&prepare_and_explain(&format!("t{i}"), total, &v["totalParams"]));
        }
    }
    script.push_str("ROLLBACK;\n");
    psql(&script);
}

/// Client output keys reach the SQL as text literals; they must come back unchanged whether
/// `standard_conforming_strings` is on or off (off: `\'` in a plain literal is a quote).
#[test]
fn output_keys_survive_both_string_modes() {
    let key = r"a\'b";
    let q = format!(r#"{{"@data":{{"@source":"u[id: 1]","@fields":{{{}:"id"}},{}:{{"@source":"o","@fields":["id"]}}}}}}"#,
        Value::from(key), Value::from(format!("{key}c")));
    let v = compile(&q);
    // PostgreSQL 19+ refuses `off`; older servers still accept it, so test it where possible.
    let Some(probe) = run_psql("SET standard_conforming_strings = off;") else { return };
    let modes: &[&str] = if probe.status.success() { &["off", "on"] } else { &["on"] };
    let mut script = format!("BEGIN;\n{SCHEMA}INSERT INTO users VALUES (1, 'n', NULL);\n");
    for mode in modes {
        let (prepare, exec) = prepared(&format!("k_{mode}"), v["sql"].as_str().unwrap(), &v["params"]);
        script.push_str(&format!("SET LOCAL standard_conforming_strings = {mode};\n{prepare}\n{exec};\n"));
    }
    script.push_str("ROLLBACK;\n");
    let Some(out) = psql(&script) else { return };
    let rows: Vec<Value> = out.lines().filter(|l| !l.is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), modes.len(), "{out}");
    for row in rows {
        assert_eq!(row[key], 1, "{row}");
        assert!(row.get(format!("{key}c")).is_some(), "{row}");
    }
}
