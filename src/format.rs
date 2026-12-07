use serde_json::Value;
use std::path::{Path, PathBuf};
use base64::{Engine as _, engine::general_purpose::STANDARD};

/// Larger files stay as their path: the whole file is read into memory and grows by 4/3
/// as base64, so one huge file would exhaust the host process.
pub const MAX_INLINE_FILE_BYTES: u64 = 20 << 20;

pub fn process_files_in_json(json_val: &mut Value, root_dir: &str, trigger: &str) {
    // A missing root means no file can be inside it: leave every path untouched.
    if let Ok(root) = std::fs::canonicalize(root_dir) {
        inline_files(json_val, &root, trigger);
    }
}

fn inline_files(json_val: &mut Value, root: &Path, trigger: &str) {
    match json_val {
        Value::Object(map) => map.values_mut().for_each(|v| inline_files(v, root, trigger)),
        Value::Array(arr) => arr.iter_mut().for_each(|v| inline_files(v, root, trigger)),
        Value::String(s) if s.starts_with(trigger) => {
            if let Some(data_uri) = read_as_data_uri(root, s) {
                *s = data_uri;
            }
        }
        _ => {}
    }
}

fn read_as_data_uri(root: &Path, rel: &str) -> Option<String> {
    let mut path = PathBuf::from(root);
    path.push(rel.trim_start_matches(['/', '\\']).replace('\\', "/"));

    // Canonicalize resolves `..` and symlinks; the resolved path must stay inside root,
    // and it is the resolved path that is read (no re-resolution between check and read).
    let canonical = std::fs::canonicalize(&path).ok()?;
    if !canonical.starts_with(root) {
        return None;
    }
    let meta = std::fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > MAX_INLINE_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&canonical).ok()?;

    let ext = canonical.extension().and_then(|ex| ex.to_str()).unwrap_or("");
    let mime = match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    };
    Some(format!("data:{};base64,{}", mime, STANDARD.encode(&bytes)))
}
