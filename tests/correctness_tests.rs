//! Correctness regressions in SQL routing, params and pagination.

use std::ffi::{CStr, CString};
use serde_json::{json, Value};
use json_to_sql::{uaq_parse, uaq_free_string};

const WL: &str = r#"{"users:u": {"id":"id","name":"name"}, "orders:o": ["id","user_id","amount","status"], "items:i": ["id","user_id"]}"#;
const REL: &str = r#"{"u->o": "@join @table ON @2.user_id = @1.id", "u-><-i": "@join @table ON @2.user_id = @1.id"}"#;

fn compile(query: &str) -> Value {
    let (q, w, r) = (CString::new(query).unwrap(), CString::new(WL).unwrap(), CString::new(REL).unwrap());
    let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), r.as_ptr(), std::ptr::null()) };
    let s = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
    unsafe { uaq_free_string(out) };
    serde_json::from_str(&s).unwrap()
}

fn parse(query: &str) -> Value {
    let (q, w, r) = (CString::new(query).unwrap(), CString::new(WL).unwrap(), CString::new(REL).unwrap());
    let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), r.as_ptr(), std::ptr::null()) };
    let s = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
    unsafe { uaq_free_string(out) };
    let v: Value = serde_json::from_str(&s).unwrap();
    assert_eq!(v["isOk"], true, "{v}");
    v
}

/// Text of the root subquery: between "FROM (" and ") AS u".
fn root_subquery(sql: &str) -> &str {
    let start = sql.find("SELECT u.*").expect("root subquery");
    &sql[start..sql[start..].find(") AS u").unwrap() + start]
}

#[test]
fn total_params_match_placeholders_exactly() {
    // p1..p9 belong to a LEFT child; only p10 (INNER child) is in the total SQL
    let v = parse(r#"{"@data[]":{"@source":"u[$limit:5]","@fields":["id"],"o":{"@source":"o[id:1,id:2,id:3,id:4,id:5,id:6,id:7,id:8,id:9]","@fields":["id"]},"i":{"@source":"i[id: 10]","@fields":["id"]}}}"#);
    let keys: Vec<&String> = v["totalParams"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["p10"], "{v}");
}

#[test]
fn or_group_filters_root_before_limit_and_counts_in_total() {
    let v = parse(r#"{"@data[]":{"@source":"u[$or: [id: 1, id: 2], $limit: 5]","@fields":["id"],"i":{"@source":"i","@fields":["id"]}}}"#);
    let sql = v["sql"].as_str().unwrap();
    assert!(root_subquery(sql).contains("(u.id = :p1 OR u.id = :p2)"), "{sql}");
    assert!(v["total"].as_str().unwrap().contains("(u.id = :p1 OR u.id = :p2)"), "{v}");
}

#[test]
fn computed_field_filter_belongs_to_root() {
    let v = parse(r#"{"@data[]":{"@source":"u[lname: ali, $limit: 5]","@fields":{"lname":"LOWER(name)"},"i":{"@source":"i","@fields":["id"]}}}"#);
    let sql = v["sql"].as_str().unwrap();
    assert!(root_subquery(sql).contains("LOWER(u.name) = :p1"), "{sql}");
    assert!(v["total"].as_str().unwrap().contains("LOWER(u.name) = :p1"), "{v}");
}

#[test]
fn numeric_params_keep_their_exact_text() {
    let v = parse(r#"{"@data[]":{"@source":"u[id: in (0012, 5, -7, 9007199254740993, 99999999999999999999, 1.5, NaN), $limit: 5]","@fields":["id"]}}"#);
    let p = &v["params"];
    assert_eq!(p["p1"], "0012");
    assert_eq!(p["p2"], 5);
    assert_eq!(p["p3"], -7);
    assert_eq!(p["p4"].as_i64(), Some(9007199254740993), "exact, not rounded through f64");
    assert_eq!(p["p5"], "99999999999999999999", "beyond i64 stays text");
    assert_eq!(p["p6"], "1.5");
    assert_eq!(p["p7"], "NaN");
}

#[test]
fn deep_offset_is_kept_not_clamped() {
    let v = parse(r#"{"@data[]":{"@source":"u[$limit: 10, $offset: 50000]","@fields":["id"]}}"#);
    assert!(v["sql"].as_str().unwrap().contains("OFFSET 50000"), "{v}");
}

#[test]
fn offset_above_maximum_is_an_error() {
    let (q, w, r) = (
        CString::new(r#"{"@data[]":{"@source":"u[$limit: 10, $offset: 5000000]","@fields":["id"]}}"#).unwrap(),
        CString::new(WL).unwrap(), CString::new(REL).unwrap(),
    );
    let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), r.as_ptr(), std::ptr::null()) };
    let v: Value = serde_json::from_str(&unsafe { CStr::from_ptr(out) }.to_string_lossy()).unwrap();
    unsafe { uaq_free_string(out) };
    assert_eq!(v["isOk"], false, "{v}");
}

/// Every malformed `@source` rule is an error: silently dropping a filter returns more rows
/// than the client asked for, silently dropping $order/$limit returns the wrong page.
#[test]
fn malformed_source_rules_are_errors_not_ignored() {
    for rules in [
        "$limit: ten", "$limit: -5", "$offset: x", "$order: id; x", "$order: id SIDEWAYS",
        "$join: sideways", "$rel: a b", "status 1", "age > 18", "$or: [id 1, id: 2]",
    ] {
        let q = format!(r#"{{"@data[]":{{"@source":"u[{rules}]","@fields":["id"]}}}}"#);
        assert_eq!(compile(&q)["isOk"], false, "must reject: {rules}");
    }
}

#[test]
fn well_formed_source_rules_still_work() {
    let v = parse(r#"{"@data[]":{"@source":"u[id: > 18, name: ~ Ali%, id: !: 3, $limit: 5, $offset: 0, $order: id DESC]","@fields":["id"],"o":{"@source":"o[$join: inner, $rel: o]","@fields":["id"]}}}"#);
    let sql = v["sql"].as_str().unwrap();
    for part in ["u.id > :p1", "u.name ILIKE :p2", "u.id != :p3", "ORDER BY u.id DESC", "INNER JOIN orders"] {
        assert!(sql.contains(part), "{part}\n{sql}");
    }
}

/// A value in '...' is one literal: commas and brackets inside do not split rules, `''` is a
/// quote, and operator syntax inside (`..`, `null`, `>`) stays text. Lets a caller pass any
/// user text safely by quoting it.
#[test]
fn quoted_values_are_single_text_literals() {
    let cases: &[(&str, &str, Value)] = &[
        ("name: 'Ali, Vali'", "u.name = :p1", json!("Ali, Vali")),
        ("name: 'O''Brien'", "u.name = :p1", json!("O'Brien")),
        ("name: 'x, $limit: 1'", "u.name = :p1", json!("x, $limit: 1")),
        ("name: 'a]b[c(d'", "u.name = :p1", json!("a]b[c(d")),
        ("name: '1..5'", "u.name = :p1", json!("1..5")),
        ("name: 'null'", "u.name = :p1", json!("null")),
        ("name: '> 5'", "u.name = :p1", json!("> 5")),
        ("name: ~ 'Ali, %'", "u.name ILIKE :p1", json!("Ali, %")),
        ("name: !: 'a,b'", "u.name != :p1", json!("a,b")),
        ("id: in ('a,b', 'c', 7)", "u.id IN (:p1, :p2, :p3)", json!("a,b")),
        ("$or: [name: 'x]', name: 'y,z']", "(u.name = :p1 OR u.name = :p2)", json!("x]")),
    ];
    for (rules, sql_part, p1) in cases {
        let v = parse(&format!(r#"{{"@data[]":{{"@source":"u[{rules}]","@fields":["id"]}}}}"#));
        let sql = v["sql"].as_str().unwrap();
        assert!(sql.contains(sql_part), "{rules}\n{sql}");
        assert!(!sql.contains("LIMIT 1\n") && !sql.contains("LIMIT 1 "), "{rules}: rule injected\n{sql}");
        assert_eq!(&v["params"]["p1"], p1, "{rules}");
    }
    let v = parse(r#"{"@data[]":{"@source":"u[id: in ('a,b', 'c', 7)]","@fields":["id"]}}"#);
    assert_eq!(v["params"], json!({"p1": "a,b", "p2": "c", "p3": 7}));
}
