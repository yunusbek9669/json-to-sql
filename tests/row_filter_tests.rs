//! A whitelist key filter (`table:alias[col: v]`) is the backend's row restriction: rows that
//! fail it must not reach the client through ANY generated SQL — the node itself, `parents()`,
//! local aggregates, BFS intermediate tables or outer joins.

use json_to_sql::api::{uaq_free_string, uaq_parse};
use serde_json::Value;
use std::ffi::{CStr, CString};

const WL: &str = r#"{
  "employee:emp[status: 1]": ["id", "name", "status", "dept_id"],
  "department:dept[active: 1]": ["id", "name", "parent_id", "active"],
  "education:edu[deleted: 0]": ["id", "employee_id", "year", "deleted"],
  "position:pos[current: 1]": ["id", "employee_id", "org_id", "current"],
  "organization:org": ["id", "name"]
}"#;
const REL: &str = r#"{
  "emp->dept": "@join @table ON @2.id = @1.dept_id",
  "emp->edu": "@join @table ON @2.employee_id = @1.id",
  "emp->pos": "@join @table ON @2.employee_id = @1.id",
  "pos->org": "@join @table ON @2.id = @1.org_id"
}"#;
const MACROS: &str = r#"{"deptRight": {"@source": "dept[$join: right]", "@fields": ["name"]}}"#;

fn call(query: &str) -> Value {
    let c = |s: &str| CString::new(s).unwrap();
    let (q, w, r, m) = (c(query), c(WL), c(REL), c(MACROS));
    let out = unsafe { uaq_parse(q.as_ptr(), w.as_ptr(), r.as_ptr(), m.as_ptr()) };
    let s = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
    unsafe { uaq_free_string(out) };
    serde_json::from_str(&s).unwrap()
}

fn sql(query: &str) -> String {
    let v = call(query);
    assert_eq!(v["isOk"], true, "{v}");
    v["sql"].as_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn parents_does_not_climb_through_filtered_rows() {
    let s = sql(r#"{"@data":{"@source":"dept[id: 5]","@fields":{"p":"parents(parent_id, id, name)"}}}"#);
    let recursive = &s[s.find("UNION ALL").unwrap()..];
    assert!(recursive.contains("dept_r.active = :p"), "{s}");
}

#[test]
fn local_aggregate_counts_only_visible_rows_without_joining() {
    let s = sql(r#"{"@data[]":{"@source":"emp","@fields":["id"],"st":{"@source":"edu","@fields":{"n":"count(*)","m":"max(year)"}}}}"#);
    assert_eq!(s.matches("edu.deleted = :p").count(), 2, "each subquery filters: {s}");
    assert!(!s.contains("JOIN education"), "a JOIN multiplies root rows: {s}");
}

#[test]
fn local_aggregate_applies_node_and_or_filters() {
    let s = sql(r#"{"@data[]":{"@source":"emp","@fields":["id"],"st":{"@source":"edu[year: > 2000]","@fields":{"n":"count([$or: [year: 2001, year: 2002]])"}}}}"#);
    assert!(s.contains("edu.year > :p"), "node filter: {s}");
    assert!(s.contains("(edu.year = :p") && s.contains(" OR edu.year = :p"), "$or kept: {s}");
    assert!(!s.contains("JOIN education"), "{s}");
}

#[test]
fn bfs_intermediate_tables_keep_their_row_filter() {
    let obj = sql(r#"{"@data[]":{"@source":"emp","@fields":["id"],"o":{"@source":"org","@fields":["name"]}}}"#);
    assert!(obj.contains("JOIN position AS pos ON pos.employee_id = emp.id AND pos.current = :p"), "{obj}");
    let list = sql(r#"{"@data":{"@source":"emp[id: 1]","@fields":["id"],"o[]":{"@source":"org","@fields":["name"]}}}"#);
    assert!(list.contains("JOIN position AS pos ON org.id = pos.org_id AND pos.current = :p"), "{list}");
}

/// RIGHT/FULL/CROSS on a child returns child rows outside the root's filters (and CROSS JOIN
/// with ON is invalid SQL). A client may only choose `left` or `inner`; macros stay trusted.
#[test]
fn client_join_type_is_left_or_inner_only() {
    for jt in ["right", "full", "cross", "<-", "<->"] {
        let v = call(&format!(r#"{{"@data[]":{{"@source":"emp","@fields":["id"],"d":{{"@source":"dept[$join: {jt}]","@fields":["name"]}}}}}}"#));
        assert_eq!(v["isOk"], false, "{jt}: {v}");
    }
    for jt in ["left", "inner", "->", "-><-"] {
        sql(&format!(r#"{{"@data[]":{{"@source":"emp","@fields":["id"],"d":{{"@source":"dept[$join: {jt}]","@fields":["name"]}}}}}}"#));
    }
    assert!(sql(r#"{"@data[]":{"@source":"emp","@fields":["id"],"d":{"@source":"deptRight"}}}"#).contains("RIGHT JOIN"));
}

/// `year`/`month`/`day`… are words only as `EXTRACT(<part> FROM …)`; elsewhere they are
/// columns and must be qualified (unqualified, they may bind to another table's column).
#[test]
fn date_part_named_columns_are_qualified() {
    let s = sql(r#"{"@data[]":{"@source":"edu[year: > 2000]","@fields":{"y":"year","n":"year + 1","e":"EXTRACT(YEAR FROM NOW())"}}}"#);
    assert!(s.contains("WHERE edu.year > :p"), "{s}");
    assert!(s.contains("'y', edu.year") && s.contains("'n', edu.year + 1"), "{s}");
    assert!(s.contains("EXTRACT(YEAR FROM NOW())"), "{s}");
}
