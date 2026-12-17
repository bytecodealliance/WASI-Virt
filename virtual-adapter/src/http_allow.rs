//! An allow list for outgoing HTTP requests.
//!
//! When the allow list is enabled, an outgoing request is passed through to the host only if it
//! uses HTTPS and matches one of the rules: its method, its authority (host and optional port) and
//! its path (exactly, or by prefix) must all match. Every other request is refused with
//! `HTTP-request-denied`, without reaching the host.
//!
//! The rules are written into the adapter when it is built; see `create_http_virt` in
//! `src/virt_http.rs`.

use crate::bindings::wasi::http::types as http_types;

#[repr(C)]
pub struct HttpAllowList {
    /// Whether every outgoing request is allowed, rather than only those that match a rule.
    /// This defaults to `true` so that the struct is not all zeros, which would place it in
    /// `.bss`, where `create_http_virt` cannot write to it.
    /// [byte 0]
    allow_all: bool,
    /// How many rules are defined in the rule data.
    /// [byte 4]
    rule_count: u32,
    /// For each rule, its method and authority, then a u32 saying how its path matches
    /// (`PATH_EXACT` or `PATH_PREFIX`), then its path. Each string is written as a u32 byte
    /// length followed by the string's bytes, padded to a multiple of 4 bytes.
    /// [byte 8]
    rule_data: *const u8,
}

/// How a rule's path matches. These values must match those in `src/virt_http.rs`.
const PATH_EXACT: u32 = 0;
const PATH_PREFIX: u32 = 1;

#[no_mangle]
pub static mut http_allow_list: HttpAllowList = HttpAllowList {
    allow_all: true,
    rule_count: 0,
    rule_data: 0 as *const u8,
};

/// Reads the string at `offset` in the rule data, and advances `offset` past it.
fn read_data_str(offset: &mut isize) -> &'static str {
    // Read the string's length.
    let data: *const u8 = unsafe { http_allow_list.rule_data.offset(*offset) };
    let byte_len = unsafe { (data as *const u32).read() } as usize;
    *offset += 4;
    // Read that many bytes of string.
    let data: *const u8 = unsafe { http_allow_list.rule_data.offset(*offset) };
    let str_data = unsafe { std::slice::from_raw_parts(data, byte_len) };
    *offset += byte_len as isize;
    // Skip the padding up to the next multiple of 4 bytes, where the next length starts.
    let remainder = *offset % 4;
    if remainder > 0 {
        *offset += 4 - remainder;
    }
    // The strings were written from Rust `String`s, so they are valid UTF-8.
    unsafe { core::str::from_utf8_unchecked(str_data) }
}

/// Reads the u32 at `offset` in the rule data, and advances `offset` past it.
fn read_data_u32(offset: &mut isize) -> u32 {
    let data: *const u8 = unsafe { http_allow_list.rule_data.offset(*offset) };
    *offset += 4;
    unsafe { (data as *const u32).read() }
}

/// Returns whether `request` may be passed through to the host.
///
/// A request without a scheme is set to use HTTPS, so that it cannot be sent over plain HTTP by
/// a host whose default is different.
pub(crate) fn allows(request: &http_types::OutgoingRequest) -> bool {
    if unsafe { http_allow_list.allow_all } {
        return true;
    }
    match request.scheme() {
        Some(http_types::Scheme::Https) => {}
        None => {
            if request
                .set_scheme(Some(&http_types::Scheme::Https))
                .is_err()
            {
                return false;
            }
        }
        Some(_) => return false,
    }
    let method = request.method();
    let method = method_name(&method);
    let Some(authority) = request.authority() else {
        return false;
    };
    let path_with_query = request.path_with_query().unwrap_or_else(|| "/".to_string());
    // Rules match the path only, so drop the query and any fragment.
    let path = path_with_query.split(['?', '#']).next().unwrap_or_default();
    if has_dot_segment(path) {
        return false;
    }

    // Walk the rule data, where each rule is its method, its authority, how its path matches and
    // its path, in a row.
    let mut offset: isize = 0;
    for _ in 0..unsafe { http_allow_list.rule_count } {
        let rule_method = read_data_str(&mut offset);
        let rule_authority = read_data_str(&mut offset);
        let rule_path_kind = read_data_u32(&mut offset);
        let rule_path = read_data_str(&mut offset);
        let path_matches = match rule_path_kind {
            PATH_EXACT => path == rule_path,
            PATH_PREFIX => path_has_prefix(path, rule_path),
            _ => false,
        };
        if rule_method == method && rule_authority.eq_ignore_ascii_case(&authority) && path_matches
        {
            return true;
        }
    }
    false
}

/// Returns whether `path` is `prefix` or lies under it. A prefix that does not end in `/` only
/// matches whole path segments: `/v1/score` matches `/v1/score` and `/v1/score/x`, but not
/// `/v1/scores`.
fn path_has_prefix(path: &str, prefix: &str) -> bool {
    match path.strip_prefix(prefix) {
        None => false,
        Some(rest) => prefix.ends_with('/') || rest.is_empty() || rest.starts_with('/'),
    }
}

/// Returns whether `path` has a `.` or `..` segment, written plainly or percent-encoded. A server
/// may resolve these, so that a path that starts with an allowed prefix, such as
/// `/v1/score/../../admin`, names a resource outside it.
fn has_dot_segment(path: &str) -> bool {
    path.split('/').any(|segment| {
        let segment = segment.to_ascii_lowercase().replace("%2e", ".");
        segment == "." || segment == ".."
    })
}

/// Returns the name of an HTTP method, as it is written in the rules.
fn method_name(method: &http_types::Method) -> &str {
    match method {
        http_types::Method::Get => "GET",
        http_types::Method::Head => "HEAD",
        http_types::Method::Post => "POST",
        http_types::Method::Put => "PUT",
        http_types::Method::Delete => "DELETE",
        http_types::Method::Connect => "CONNECT",
        http_types::Method::Options => "OPTIONS",
        http_types::Method::Trace => "TRACE",
        http_types::Method::Patch => "PATCH",
        http_types::Method::Other(other) => other,
    }
}
