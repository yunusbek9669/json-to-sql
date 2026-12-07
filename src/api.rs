use libc::c_char;
use std::ffi::{CStr, CString};
use serde_json::json;
use std::collections::HashMap;

use crate::parser;
use crate::generator;
use crate::info;
use crate::operation;
use crate::format::process_files_in_json;

use indexmap::IndexMap;

/// Size cap on the client query JSON (whitelist/relations/macros are trusted and not capped).
const MAX_QUERY_BYTES: usize = 1 << 20;

/// Parses a declarative JSON string and returns a parameterized SQL JSON result.
/// 
/// Returns a heap-allocated C string. Ownership is transferred to the caller.
/// The caller MUST free the string using `uaq_free_string`.
///
/// # Safety
/// Each argument is null or a NUL-terminated string valid for the duration of the call.
/// `json_input` and `whitelist_input` must not be null for a successful result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn uaq_parse(
    json_input: *const c_char, 
    whitelist_input: *const c_char, 
    relations_input: *const c_char,
    macros_input: *const c_char
) -> *mut c_char {
    ffi_guard(|| parse_impl(json_input, whitelist_input, relations_input, macros_input))
}

fn parse_impl(
    json_input: *const c_char,
    whitelist_input: *const c_char,
    relations_input: *const c_char,
    macros_input: *const c_char
) -> *mut c_char {
    if json_input.is_null() {
        return create_error_result("Input is null");
    }

    let c_str = unsafe { CStr::from_ptr(json_input) };
    let json_str = match c_str.to_str() {
        Ok(s) => s,
        Err(_) => return create_error_result("Invalid UTF-8 in input"),
    };
    if json_str.len() > MAX_QUERY_BYTES {
        return create_error_result(&format!("Query must not exceed {} bytes", MAX_QUERY_BYTES));
    }

    let parsed_json: serde_json::Value = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => return create_error_result("Invalid JSON format"),
    };

    let whitelist_str = if whitelist_input.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(whitelist_input).to_str().ok() }
    };

    let relations_str = if relations_input.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(relations_input).to_str().ok() }
    };

    let macros_str = if macros_input.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(macros_input).to_str().ok() }
    };

    // Check for @info request
    if let Some(info_arr) = parsed_json.get("@info").and_then(|v| v.as_array()) {
        let result = info::process_info_request(info_arr, whitelist_str, relations_str, macros_str);
        return encode_result(result);
    }

    // Fail closed: without a whitelist every table and column would be open.
    // Table rules stay raw JSON until a query touches them (see `guard::TableEntry`).
    let whitelist: IndexMap<String, Box<serde_json::value::RawValue>> = match whitelist_str.map(str::trim) {
        None | Some("") => return create_error_result("Whitelist is required"),
        Some(s) => match serde_json::from_str(s) {
            Ok(w) => w,
            Err(e) => return create_error_result(&format!("Whitelist Parse Error: {}", e)),
        },
    };

    let relations: Option<HashMap<String, String>> = if let Some(s) = relations_str {
        if s.trim().is_empty() {
             None
        } else {
             match serde_json::from_str(s) {
                 Ok(r) => Some(r),
                 Err(e) => return create_error_result(&format!("Relations Parse Error: {}", e)),
             }
        }
    } else {
        None
    };

    let macros: Option<IndexMap<String, serde_json::Value>> = if let Some(s) = macros_str {
        let cleaned = s.trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '"' || c == '\'');
        if cleaned.is_empty() || cleaned == "null" || cleaned == "[]" || cleaned == "{}" {
            None
        } else {
            // Garbled macros are an error: ignoring them turned every macro reference into a
            // misleading "table does not exist".
            match serde_json::from_str(s).or_else(|_| serde_json::from_str(cleaned)) {
                Ok(m) => Some(m),
                Err(e) => return create_error_result(&format!("Macros Parse Error: {}", e)),
            }
        }
    } else {
        None
    };

    let guard = crate::guard::Guard::from_raw(Some(whitelist));

    // Check for @operation request (after whitelist is parsed)
    if let Some(op_val) = parsed_json.get("@operation")
        && (op_val.is_object() || op_val.is_array()) {
            let result = operation::process_operation(op_val, &guard);
            return encode_result(result);
        }

    let root_node = match parser::parse_json(json_str, macros.as_ref()) {
        Ok(res) => res,
        Err(e) => return create_error_result(&format!("Parse Error: {}", e)),
    };

    let generator = generator::SqlGenerator::with_guard(guard, relations);
    let sql_result = match generator.generate(root_node) {
        Ok(res) => res,
        Err(e) => return create_error_result(&format!("Generation Error: {}", e)),
    };

    let serialized = match serde_json::to_string(&sql_result) {
        Ok(s) => s,
        Err(e) => return create_error_result(&format!("Serialization Error: {}", e)),
    };

    into_c_string(serialized)
}

/// Frees a string returned by `uaq_parse` or `uaq_inject_base64_files`.
///
/// # Safety
/// `s` is null or a pointer returned by this library and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn uaq_free_string(s: *mut c_char) {
    if !s.is_null() {
        drop(unsafe { CString::from_raw(s) });
    }
}

pub(crate) fn create_error_result(msg: &str) -> *mut c_char {
    let err_json = json!({
        "isOk": false,
        "sql": null,
        "params": null,
        "message": msg
    });
    encode_result(err_json)
}

/// A utility function to convert string paths into base64 embedded files.
/// `json_result` should be the actual data from the database.
/// `root_files_path` absolute directory path for files (e.g. "/var/www/uploads")
/// `trigger_prefix` an exact string indicating which strings to process (e.g. "/web/uploads/")
///
/// # Safety
/// Each argument is null or a NUL-terminated string valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn uaq_inject_base64_files(
    json_result: *const c_char,
    root_files_path: *const c_char,
    trigger_prefix: *const c_char
) -> *mut c_char {
    ffi_guard(|| inject_impl(json_result, root_files_path, trigger_prefix))
}

fn inject_impl(
    json_result: *const c_char,
    root_files_path: *const c_char,
    trigger_prefix: *const c_char
) -> *mut c_char {
    if json_result.is_null() {
        return create_error_result("uaq_inject_base64_files: json_result is null — pass the DB query result as a JSON string");
    }
    if root_files_path.is_null() {
        return create_error_result("uaq_inject_base64_files: root_files_path is null");
    }
    if trigger_prefix.is_null() {
        return create_error_result("uaq_inject_base64_files: trigger_prefix is null");
    }

    let c_json = unsafe { CStr::from_ptr(json_result) };
    let json_str = match c_json.to_str() {
        Ok(s) => s,
        Err(_) => return create_error_result("uaq_inject_base64_files: json_result is not valid UTF-8"),
    };

    if json_str.is_empty() {
        return create_error_result("uaq_inject_base64_files: json_result is an empty string — DB query likely returned no rows (false/null)");
    }

    let mut parsed_json: serde_json::Value = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(e) => return create_error_result(&format!(
            "uaq_inject_base64_files: json_result is not valid JSON — {}. Received: {}",
            e,
            &json_str[..json_str.floor_char_boundary(80)]
        )),
    };

    if !parsed_json.is_object() && !parsed_json.is_array() {
        return create_error_result(&format!(
            "uaq_inject_base64_files: json_result must be a JSON object or array, got: {}",
            match &parsed_json {
                serde_json::Value::Null    => "null",
                serde_json::Value::Bool(_) => "boolean",
                serde_json::Value::Number(_) => "number",
                serde_json::Value::String(_) => "string",
                _ => "unknown",
            }
        ));
    }

    let c_root = unsafe { CStr::from_ptr(root_files_path) };
    let root_str = match c_root.to_str() {
        Ok(s) => s,
        Err(_) => return create_error_result("uaq_inject_base64_files: root_files_path is not valid UTF-8"),
    };

    let c_trigger = unsafe { CStr::from_ptr(trigger_prefix) };
    let trigger_str = match c_trigger.to_str() {
        Ok(s) => s,
        Err(_) => return create_error_result("uaq_inject_base64_files: trigger_prefix is not valid UTF-8"),
    };

    // Traverse the JSON and replace strings starting with trigger_str
    process_files_in_json(&mut parsed_json, root_str, trigger_str);

    let serialized = match serde_json::to_string(&parsed_json) {
        Ok(s) => s,
        Err(e) => return create_error_result(&format!("Serialization Error: {}", e)),
    };

    into_c_string(serialized)
}

/// A panic must never cross `extern "C"`: Rust aborts the whole host process
/// (e.g. a PHP-FPM worker) instead of unwinding. Turn it into an error result.
fn ffi_guard(f: impl FnOnce() -> *mut c_char) -> *mut c_char {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| create_error_result("Internal error"))
}

fn encode_result(val: serde_json::Value) -> *mut c_char {
    into_c_string(val.to_string())
}

/// serde_json escapes NUL as \u0000, so serialized JSON never contains an interior NUL.
fn into_c_string(s: String) -> *mut c_char {
    CString::new(s).expect("serialized JSON has no interior NUL").into_raw()
}
