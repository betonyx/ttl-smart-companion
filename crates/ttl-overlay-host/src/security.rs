//! Path-traversal defense and MIME-type mapping for static addon overlays.

use std::path::{Component, Path, PathBuf};

/// Maximum static overlay asset size served by `ttl-overlay-host` (16 MiB).
pub const MAX_OVERLAY_ASSET_BYTES: u64 = 16 * 1024 * 1024;

/// Validates an addon identifier for use in URLs and filesystem paths.
///
/// Permits strictly non-empty ASCII alphanumeric characters, `-`, and `_`.
/// Rejects `.`, `..`, path separators, and control characters.
#[must_use]
pub fn is_valid_addon_id(addon_id: &str) -> bool {
    !addon_id.is_empty()
        && addon_id.len() <= 64
        && addon_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Resolves a relative request path inside `canonical_root`, rejecting any
/// directory traversal (`..`), backslash injection, NUL bytes, or symlinks
/// escaping `canonical_root`.
///
/// Returns `Some(canonical_file_path)` only if the resolved file exists, is a
/// regular file, and resides strictly within `canonical_root`.
#[must_use]
pub fn resolve_safe_overlay_path(canonical_root: &Path, requested_rel: &str) -> Option<PathBuf> {
    if requested_rel.is_empty()
        || requested_rel.contains('\0')
        || requested_rel.contains('\\')
        || requested_rel.contains(':')
    {
        return None;
    }

    let trimmed = requested_rel.trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let mut rel_clean = PathBuf::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(seg) => rel_clean.push(seg),
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    if rel_clean.as_os_str().is_empty() {
        return None;
    }

    let candidate = canonical_root.join(rel_clean);
    let canonical_target = std::fs::canonicalize(&candidate).ok()?;
    if !canonical_target.starts_with(canonical_root) {
        return None;
    }
    let metadata = std::fs::metadata(&canonical_target).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_OVERLAY_ASSET_BYTES {
        return None;
    }

    Some(canonical_target)
}

/// Maps a file extension to a safe static `Content-Type` header value.
#[must_use]
pub fn content_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("ogg") => "audio/ogg",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    }
}
