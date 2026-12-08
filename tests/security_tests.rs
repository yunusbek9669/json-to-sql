//! Security regressions: untrusted query JSON must never reach SQL as code,
//! and no input may panic across the FFI boundary (a panic there aborts the host process).

use std::ffi::{CStr, CString};
use std::ptr;
use serde_json::Value;
use json_to_sql::{uaq_parse, uaq_free_string};
use json_to_sql::api::uaq_inject_base64_files;

const WL: &str = r#"{"users:u": {"id":"id","name":"name"}, "orders:o": ["id","user_id","amount","status"], "pub": ["*"]}"#;
const REL: &str = r#"{"u->o": "@join @table ON @2.user_id = @1.id"}"#;

fn opt_c(s: Option<&str>) -> Option<CString> {
    s.map(|v| CString::new(v).unwrap())
}

fn call(query: &str, wl: Option<&str>, macros: Option<&str>) -> Value {
    let q = CString::new(query).unwrap();
    let (w, r, m) = (opt_c(wl), opt_c(Some(REL)), opt_c(macros));
    let p = |c: &Option<CString>| c.as_ref().map_or(ptr::null(), |v| v.as_ptr());
    let out = unsafe { uaq_parse(q.as_ptr(), p(&w), p(&r), p(&m)) };
    let s = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
    unsafe { uaq_free_string(out) };
    serde_json::from_str(&s).unwrap()
}

fn parse(query: &str) -> Value {
    call(query, Some(WL), None)
}

fn assert_rejected(v: &Value) {
    assert_eq!(v["isOk"], false, "must be rejected, got: {v}");
}

/// SQL with every '...' string literal removed — what remains is executable code.
fn code_only(sql: &str) -> String {
    let mut out = String::new();
    let mut in_str = false;
    for c in sql.chars() {
        if c == '\'' { in_str = !in_str; continue; }
        if !in_str { out.push(c); }
    }
    out
}

// --- 1. No panic across FFI ------------------------------------------------

#[test]
fn malformed_source_returns_error_instead_of_aborting() {
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u-x","@fields":["id"]}}"#));
    assert_rejected(&parse("{\"@data[]\":{\"@source\":\"u[name: a\\nb]\",\"@fields\":[\"id\"]}}"));
}

#[test]
fn malformed_operation_source_returns_error() {
    assert_rejected(&parse(r#"{"@operation":{"u x[id: 1]":{"name":"a"}}}"#));
}

#[test]
fn list_child_of_same_table_without_relation_returns_error() {
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":["id"],"self[]":{"@source":"u","@fields":["id"]}}}"#));
}

#[test]
fn inject_error_message_truncation_is_utf8_safe() {
    let bad_json = CString::new(format!("{{\"a\": \"{}", "ш".repeat(100))).unwrap();
    let (root, prefix) = (CString::new("/tmp").unwrap(), CString::new("/x/").unwrap());
    let out = unsafe { uaq_inject_base64_files(bad_json.as_ptr(), root.as_ptr(), prefix.as_ptr()) };
    let v: Value = serde_json::from_str(&unsafe { CStr::from_ptr(out) }.to_string_lossy()).unwrap();
    unsafe { uaq_free_string(out) };
    assert_rejected(&v);
}

// --- 2. Raw SQL only from backend macros ------------------------------------

#[test]
fn client_expression_object_is_rejected() {
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":{"x":{"expression":"(SELECT\tpublic.s.token\tFROM\tpublic.s)"}}}}"#));
}

#[test]
fn client_raw_sentinel_string_is_rejected() {
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":{"x":"__raw__:(SELECT\npublic.s.token\nFROM\npublic.s)"}}}"#));
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":["__raw__:(SELECT\npublic.s.token\nFROM\npublic.s)"]}}"#));
}

#[test]
fn client_raw_in_nested_child_is_rejected() {
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":["id"],"o[]":{"@source":"o","@fields":{"x":{"expression":"1"}}}}}"#));
}

#[test]
fn macro_expression_still_allowed() {
    let macros = r#"{"userCard": {"@source": "u", "@fields": {"label": {"expression": "CONCAT(name, '!')"}}}}"#;
    let v = call(r#"{"@data[]":{"@source":"userCard[$limit: 5]","@fields":["label"]}}"#, Some(WL), Some(macros));
    assert_eq!(v["isOk"], true, "{v}");
    assert!(v["sql"].as_str().unwrap().contains("CONCAT(u.name, '!')"));
}

// --- 3. Client names never become SQL identifiers ---------------------------

#[test]
fn list_child_key_cannot_inject_sql() {
    let v = parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":["id"],"o ON true CROSS JOIN pg_shadow x[]":{"@source":"o","@fields":["id"]}}}"#);
    assert_eq!(v["isOk"], true, "{v}");
    assert!(!code_only(v["sql"].as_str().unwrap()).contains("pg_shadow"), "{}", v["sql"]);
}

#[test]
fn values_mode_key_cannot_inject_sql() {
    let v = parse(r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":["id"],"o[]":{"@source":"o","@mode":"values","@fields":{"a', 1) AS item FROM pg_shadow --":"id"}}}}"#);
    assert_eq!(v["isOk"], true, "{v}");
    let sql = v["sql"].as_str().unwrap();
    assert!(!code_only(sql).contains("pg_shadow"), "{sql}");
    assert!(sql.contains("SELECT o.id AS item"), "{sql}");
}

// --- 4. Fail closed ---------------------------------------------------------

#[test]
fn missing_whitelist_is_rejected() {
    let q = r#"{"@data[]":{"@source":"pg_authid","@fields":["rolname","rolpassword"]}}"#;
    assert_rejected(&call(q, None, None));
    assert_rejected(&call(q, Some(""), None));
    assert_rejected(&call(q, Some("null"), None));
    assert_rejected(&call(r#"{"@operation":{"pg_authid[rolname: x]":{"rolpassword":"y"}}}"#, None, None));
}

#[test]
fn operation_on_unlisted_table_is_rejected() {
    assert_rejected(&parse(r#"{"@operation":{"pg_authid[rolname: x]":{"rolpassword":"y"}}}"#));
}

#[test]
fn operation_filter_on_unlisted_column_is_rejected() {
    assert_rejected(&parse(r#"{"@operation":{"u[password_hash: x]":{"name":"y"}}}"#));
}

#[test]
fn operation_rejects_non_identifier_columns_on_star_table() {
    let v = parse(r#"{"@operation":{"pub[id: 1]":{"name = 'x', role":"admin","title":"ok"}}}"#);
    assert_eq!(v["isOk"], true, "{v}");
    let update = &v["data"]["update"][0]["pub"];
    assert_eq!(update.as_object().unwrap().len(), 1, "{v}");
    assert_eq!(update["title"], "ok");
    assert_eq!(v["rejected"][0], "name = 'x', role");
    assert_rejected(&parse(r#"{"@operation":{"pub[id = 1 OR 1: 1]":{"title":"ok"}}}"#));
}

#[test]
fn operation_maps_whitelisted_columns() {
    let v = parse(r#"{"@operation":{"u[id: 7]":{"name":"Ali","secret":"x"}}}"#);
    assert_eq!(v["isOk"], true, "{v}");
    assert_eq!(v["data"]["update"][0]["filter"]["id"], 7);
    assert_eq!(v["data"]["update"][0]["users"]["name"], "Ali");
    assert_eq!(v["rejected"][0], "secret");
}

// --- 5. Client expressions: every token is allowlisted ----------------------

fn sql_of(v: &Value) -> &str {
    assert_eq!(v["isOk"], true, "{v}");
    v["sql"].as_str().unwrap()
}

fn field(table: &str, expr: &str) -> Value {
    let q = serde_json::json!({"@data[]": {"@source": format!("{table}[$limit: 5]"), "@fields": {"x": expr}}});
    parse(&q.to_string())
}

#[test]
fn nested_function_outside_allowlist_is_rejected() {
    assert_rejected(&field("pub", "CONCAT(lo_get(1), 'a')"));
    assert_rejected(&field("pub", "COALESCE(public.secret_fn(1), 'a')"));
}

#[test]
fn subquery_forms_are_rejected_even_on_star_table() {
    assert_rejected(&field("pub", "COALESCE((TABLE secrets), 1)"));
    assert_rejected(&field("pub", "COALESCE((SELECT\nid\nFROM\nsecrets), 1)"));
    assert_rejected(&field("pub", "COALESCE((VALUES (1)), 1)"));
}

#[test]
fn unbalanced_parentheses_are_rejected() {
    assert_rejected(&field("pub", "COALESCE(id, 1)), (1"));
    assert_rejected(&field("pub", "(id"));
}

#[test]
fn escape_and_dollar_strings_and_quoted_identifiers_are_rejected() {
    assert_rejected(&field("pub", r"CONCAT(E'\'', id)"));
    assert_rejected(&field("pub", "CONCAT($$x$$, id)"));
    assert_rejected(&field("pub", r#"CONCAT("secret", id)"#));
}

#[test]
fn cross_table_dotted_reference_is_rejected() {
    // u allows "name", but o.name / o.amount belong to another table
    let q = r#"{"@data[]":{"@source":"u[$limit: 5]","@fields":{"x":"o.name"},"o":{"@source":"o","@fields":["id"]}}}"#;
    assert_rejected(&parse(q));
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[o.name: 1, $limit: 5]","@fields":["id"]}}"#));
}

#[test]
fn order_by_unlisted_column_is_rejected() {
    assert_rejected(&parse(r#"{"@data[]":{"@source":"u[$limit: 5, $order: password_hash DESC]","@fields":["id"]}}"#));
    let ok = parse(r#"{"@data[]":{"@source":"u[$limit: 5, $order: u.name DESC]","@fields":["id"]}}"#);
    assert!(sql_of(&ok).contains("ORDER BY u.name DESC"), "{ok}");
}

#[test]
fn legit_expressions_still_work() {
    assert!(sql_of(&field("u", "CONCAT(name, ' (', id, ')')")).contains("CONCAT(u.name, ' (', u.id, ')')"));
    assert!(sql_of(&field("pub", "id::text")).contains("pub.id::text"));
    assert!(sql_of(&field("pub", "EXTRACT(YEAR FROM created)")).contains("EXTRACT(YEAR FROM pub.created)"));
    assert!(sql_of(&field("o", "CASE WHEN status = 1 THEN 'a' ELSE 'b' END")).contains("CASE WHEN o.status = 1"));
    // keywords inside string literals are data, not SQL
    assert!(sql_of(&field("u", "CONCAT(name, ' select from; -- ')")).contains("' select from; -- '"));
    assert!(sql_of(&field("pub", "COALESCE(NULLIF(TRIM(title), ''), 'n/a')")).contains("TRIM(pub.title)"));
}

// --- 6. Resource limits -------------------------------------------------------

#[test]
fn root_and_lateral_lists_get_a_default_limit() {
    let sql = sql_of(&parse(r#"{"@data[]":{"@source":"u","@fields":["id"],"o[]":{"@source":"o","@fields":["id"]}}}"#)).to_string();
    assert_eq!(sql.matches("LIMIT 10000").count(), 2, "{sql}");
}

#[test]
fn oversized_in_list_is_rejected() {
    let ids: Vec<String> = (0..1001).map(|i| i.to_string()).collect();
    let q = format!(r#"{{"@data[]":{{"@source":"u[id: in ({}), $limit: 5]","@fields":["id"]}}}}"#, ids.join(", "));
    assert_rejected(&parse(&q));
}

#[test]
fn too_many_nodes_is_rejected() {
    let children: Vec<String> = (0..300).map(|i| format!(r#""c{i}[]":{{"@source":"o","@fields":["id"]}}"#)).collect();
    let q = format!(r#"{{"@data[]":{{"@source":"u[$limit: 5]","@fields":["id"],{}}}}}"#, children.join(","));
    assert_rejected(&parse(&q));
}

#[test]
fn oversized_query_is_rejected() {
    let q = format!(r#"{{"@data[]":{{"@source":"u[$limit: 5]","@fields":["id"],"pad":"{}"}}}}"#, "x".repeat(2 << 20));
    assert_rejected(&parse(&q));
}

#[test]
fn oversized_file_is_not_inlined() {
    let dir = std::env::temp_dir().join(format!("uaq_big_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("up")).unwrap();
    let f = std::fs::File::create(dir.join("up/big.png")).unwrap();
    f.set_len(64 << 20).unwrap(); // sparse — no real disk use
    std::fs::write(dir.join("up/small.png"), b"png").unwrap();
    let json = CString::new(r#"{"a":"/up/big.png","b":"/up/small.png"}"#).unwrap();
    let (root, prefix) = (CString::new(dir.to_str().unwrap()).unwrap(), CString::new("/up/").unwrap());
    let out = unsafe { uaq_inject_base64_files(json.as_ptr(), root.as_ptr(), prefix.as_ptr()) };
    let v: Value = serde_json::from_str(&unsafe { CStr::from_ptr(out) }.to_string_lossy()).unwrap();
    unsafe { uaq_free_string(out) };
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(v["a"], "/up/big.png", "big file must stay a path");
    assert_eq!(v["b"], "data:image/png;base64,cG5n");
}

/// Each file under the per-file cap is not enough: a list of many paths would still read
/// gigabytes into the host process. Past the total budget, paths stay paths.
#[test]
fn inlined_files_share_a_total_budget() {
    let dir = std::env::temp_dir().join(format!("uaq_total_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("up")).unwrap();
    for i in 0..4 {
        std::fs::File::create(dir.join(format!("up/{i}.png"))).unwrap().set_len(19 << 20).unwrap();
    }
    let json = CString::new(r#"["/up/0.png","/up/1.png","/up/2.png","/up/3.png"]"#).unwrap();
    let (root, prefix) = (CString::new(dir.to_str().unwrap()).unwrap(), CString::new("/up/").unwrap());
    let out = unsafe { uaq_inject_base64_files(json.as_ptr(), root.as_ptr(), prefix.as_ptr()) };
    let v: Value = serde_json::from_str(&unsafe { CStr::from_ptr(out) }.to_string_lossy()).unwrap();
    unsafe { uaq_free_string(out) };
    std::fs::remove_dir_all(&dir).unwrap();
    let inlined = v.as_array().unwrap().iter().filter(|x| x.as_str().unwrap().starts_with("data:")).count();
    assert_eq!(inlined, 3, "64 MiB budget fits three 19 MiB files");
    assert_eq!(v[3], "/up/3.png");
}

#[test]
fn operation_values_are_data_not_sql() {
    // Values are bound by the caller as prepared-statement params, so SQL-looking text is
    // ordinary data and must pass through unchanged (a blocklist here only causes false positives).
    let v = parse(r#"{"@operation":{"u[name: a--b; select 1]":{"name":"Please select one; thanks -- /* ok */"}}}"#);
    assert_eq!(v["isOk"], true, "{v}");
    assert_eq!(v["data"]["update"][0]["users"]["name"], "Please select one; thanks -- /* ok */");
    assert_eq!(v["data"]["update"][0]["filter"]["name"], "a--b; select 1");
}

#[test]
fn garbled_macros_are_an_error() {
    let (q, w, m) = (CString::new(r#"{"@data":{"@source":"u","@fields":["id"]}}"#).unwrap(),
        CString::new(r#"{"users:u":["id"]}"#).unwrap(), CString::new("{not json").unwrap());
    let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), std::ptr::null(), m.as_ptr()) };
    let v: Value = serde_json::from_str(&unsafe { CStr::from_ptr(out) }.to_string_lossy()).unwrap();
    unsafe { uaq_free_string(out) };
    assert_eq!(v["isOk"], false);
    assert!(v["message"].as_str().unwrap().contains("Macros Parse Error"), "{v}");
}

/// `@operation` filters become the caller's `WHERE col = value`: only equality can be expressed,
/// so another operator is an error (it silently became `=`), and values follow the same literal
/// rules as `@data` (quoted → text, canonical integer → number, never a lossy float/null).
#[test]
fn operation_filters_are_exact_equality() {
    for bad in ["u[id: 1, $or: [id: 2, id: 3]]", "u[id: > 5]", "u[id: in (1, 2)]", "u[id: 1..9]", "u[id: null]", "u[name: ~ a%]"] {
        let v = parse(&format!(r#"{{"@operation":{{"{bad}":{{"name":"x"}}}}}}"#));
        assert_eq!(v["isOk"], false, "must reject: {bad} → {v}");
    }
    let v = parse(r#"{"@operation":{"u[id: 42, name: 'a,b']":{"name":"x"}}}"#);
    assert_eq!(v["data"]["update"][0]["filter"], serde_json::json!({"id": 42, "name": "a,b"}), "{v}");
    for (raw, want) in [("NaN", "NaN"), ("1e400", "1e400"), ("007", "007"), ("1.5", "1.5")] {
        let v = parse(&format!(r#"{{"@operation":{{"u[name: {raw}]":{{"name":"x"}}}}}}"#));
        assert_eq!(v["data"]["update"][0]["filter"]["name"], want, "{raw}: {v}");
    }
}

/// SQL text the engine writes must mean the same with `standard_conforming_strings` on or off:
/// with it off, `\'` inside a plain `'...'` is an escaped quote and the literal ends elsewhere.
#[test]
fn literals_do_not_depend_on_standard_conforming_strings() {
    // Client literal with a backslash: rejected (its end depends on the server setting).
    let v = call(r#"{"@data":{"@source":"u[id: 1]","@fields":{"x":"CONCAT(name, 'a\\', name)"}}}"#, Some(WL), None);
    assert_eq!(v["isOk"], false, "{v}");
    // Output keys / child names are written as E'' literals: `\` and `'` both escaped.
    let v = parse(r#"{"@data":{"@source":"u[id: 1]","@fields":{"a\\'b":"id"},"c\\'":{"@source":"o","@fields":["id"]}}}"#);
    let sql = v["sql"].as_str().unwrap();
    assert!(sql.contains(r"E'a\\''b', u.id"), "{sql}");
    assert!(sql.contains(r"E'c\\''', json_build_object"), "{sql}");
    assert!(!sql.contains(r"'a\''b'"), "{sql}");
}
