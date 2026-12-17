use anyhow::{bail, Context, Result};
use serde::Deserialize;
use walrus::{ir::Value, ConstExpr, DataKind, ExportItem, GlobalKind, Module};

use crate::walrus_ops::{bump_stack_global, get_active_data_segment};

/// A rule that allows outgoing HTTP requests. A request is allowed if it uses HTTPS and its
/// method, authority and path all match those of the rule.
///
/// In a config file, a rule gives its path as either `path` or `path-prefix`:
///
/// ```toml
/// [[http-allow-list]]
/// method = "GET"
/// authority = "api.example.com"
/// path = "/v1/score"
/// ```
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(try_from = "HttpAllowRuleConfig")]
pub struct HttpAllowRule {
    /// The request's method, such as `GET` or `POST`, matched exactly.
    pub method: String,
    /// The request's authority: its host, and its port if the request names one, such as
    /// `api.example.com` or `api.example.com:8443`. Matched exactly, ignoring case.
    pub authority: String,
    /// The request's path, or the start of it. The query is ignored, and a path with a `.` or
    /// `..` segment never matches.
    pub path: HttpPath,
}

/// The paths an [`HttpAllowRule`] allows.
///
/// | Rule                          | Path             | Matches |
/// |-------------------------------|------------------|---------|
/// | `Exact("/v1/score")`          | `/v1/score`      | yes     |
/// | `Exact("/v1/score")`          | `/v1/score?id=1` | yes     |
/// | `Exact("/v1/score")`          | `/v1/score/x`    | no      |
/// | `Prefix("/v1/score")`         | `/v1/score`      | yes     |
/// | `Prefix("/v1/score")`         | `/v1/score/x`    | yes     |
/// | `Prefix("/v1/score")`         | `/v1/scores`     | no      |
/// | `Prefix("/v1/score/")`        | `/v1/score/x`    | yes     |
/// | `Prefix("/v1/score/")`        | `/v1/score`      | no      |
/// | `Prefix("/v1/score")`         | `/v1/score/../x` | no      |
/// | `Prefix("/")`                 | any path         | yes     |
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpPath {
    /// Only this path. In a config file, `path`.
    Exact(String),
    /// This path and the paths below it. A prefix that does not end in `/` only matches whole
    /// path segments. In a config file, `path-prefix`.
    Prefix(String),
}

/// An [`HttpAllowRule`] as it is written in a config file, with its path given as either `path`
/// or `path-prefix`.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct HttpAllowRuleConfig {
    method: String,
    authority: String,
    path: Option<String>,
    path_prefix: Option<String>,
}

impl TryFrom<HttpAllowRuleConfig> for HttpAllowRule {
    type Error = String;

    fn try_from(config: HttpAllowRuleConfig) -> Result<Self, Self::Error> {
        let path = match (config.path, config.path_prefix) {
            (Some(path), None) => HttpPath::Exact(path),
            (None, Some(prefix)) => HttpPath::Prefix(prefix),
            _ => {
                return Err(
                    "an HTTP allow rule needs either `path` or `path-prefix`, but not both"
                        .to_string(),
                )
            }
        };
        Ok(HttpAllowRule {
            method: config.method,
            authority: config.authority,
            path,
        })
    }
}

/// How the adapter tells the kinds of [`HttpPath`] apart in the rule data. These values must
/// match those in `virtual-adapter/src/http_allow.rs`.
const PATH_EXACT: u32 = 0;
const PATH_PREFIX: u32 = 1;

/// Writes `rules` into the adapter's HTTP allow list and turns off `allow_all`, so that outgoing
/// requests that match no rule are refused.
pub(crate) fn create_http_virt(module: &mut Module, rules: &[HttpAllowRule]) -> Result<()> {
    // Find the address of the adapter's `http_allow_list` static, which the adapter exports as a
    // global holding that address.
    let allow_list_addr = {
        let export = module
            .exports
            .iter()
            .find(|export| export.name.as_str() == "http_allow_list")
            .context("Adapter 'http_allow_list' is not exported")?;
        let ExportItem::Global(global) = export.item else {
            bail!("Adapter 'http_allow_list' not a global");
        };
        let GlobalKind::Local(ConstExpr::Value(Value::I32(addr))) =
            &module.globals.get(global).kind
        else {
            bail!("Adapter 'http_allow_list' not a local I32 global value");
        };
        *addr as u32
    };

    let memory = module.get_memory_id()?;

    // Each rule is written as its method and authority, then a u32 saying how its path matches,
    // then its path. Each string is a u32 byte length followed by the string's bytes, padded to a
    // multiple of 4 bytes.
    let mut rule_data_bytes = Vec::new();
    for rule in rules {
        let (path_kind, path) = match &rule.path {
            HttpPath::Exact(path) => (PATH_EXACT, path),
            HttpPath::Prefix(prefix) => (PATH_PREFIX, prefix),
        };
        write_data_str(&mut rule_data_bytes, &rule.method);
        write_data_str(&mut rule_data_bytes, &rule.authority);
        rule_data_bytes.extend_from_slice(&path_kind.to_le_bytes());
        write_data_str(&mut rule_data_bytes, path);
    }
    // `bump_stack_global` needs a multiple of 8 bytes; the data is already a multiple of 4.
    if rule_data_bytes.len() % 8 != 0 {
        rule_data_bytes.resize(rule_data_bytes.len() + 4, 0);
    }

    let rule_data_addr = if !rule_data_bytes.is_empty() {
        // Offset the stack global by the rule data length, and place the data in the space made
        // at the top of the stack.
        let addr = bump_stack_global(module, rule_data_bytes.len() as i32)?;
        module.data.add(
            DataKind::Active {
                memory,
                offset: ConstExpr::Value(Value::I32(addr as i32)),
            },
            rule_data_bytes,
        );
        Some(addr)
    } else {
        None
    };

    // In the existing static data segment, fill in the allow list.
    //
    // From virtual-adapter/src/http_allow.rs:
    //
    // #[repr(C)]
    // pub struct HttpAllowList {
    //     /// [byte 0]
    //     allow_all: bool,
    //     /// [byte 4]
    //     rule_count: u32,
    //     /// [byte 8]
    //     rule_data: *const u8,
    // }
    let (data, data_offset) = get_active_data_segment(module, memory, allow_list_addr)?;
    let bytes = data.value.as_mut_slice();
    // `allow_all = false`: check requests against the rules.
    bytes[data_offset] = 0;
    // `rule_count`
    bytes[data_offset + 4..data_offset + 8].copy_from_slice(&(rules.len() as u32).to_le_bytes());
    // `rule_data`: point it at the rule data placed above. With no rules, it stays null and is
    // never read.
    if let Some(rule_data_addr) = rule_data_addr {
        bytes[data_offset + 8..data_offset + 12].copy_from_slice(&rule_data_addr.to_le_bytes());
    }

    Ok(())
}

/// Appends `string` to the rule data, where the adapter's `read_data_str` reads it.
fn write_data_str(rule_data_bytes: &mut Vec<u8>, string: &str) {
    // The string's length, so the adapter knows how many bytes to read.
    rule_data_bytes.extend_from_slice(&(string.len() as u32).to_le_bytes());
    // The string itself.
    rule_data_bytes.extend_from_slice(string.as_bytes());
    // Zeros up to the next multiple of 4 bytes, so whatever follows is aligned.
    let remainder = string.len() % 4;
    if remainder > 0 {
        rule_data_bytes.extend((0..4 - remainder).map(|_| 0));
    }
}

#[cfg(test)]
mod tests {
    use super::{HttpAllowRule, HttpPath};

    fn parse(toml: &str) -> Result<HttpAllowRule, toml::de::Error> {
        toml::from_str(toml)
    }

    #[test]
    fn path_is_an_exact_path() {
        let rule = parse("method = \"GET\"\nauthority = \"a.example\"\npath = \"/v1/score\"");
        assert_eq!(rule.unwrap().path, HttpPath::Exact("/v1/score".to_string()));
    }

    #[test]
    fn path_prefix_is_a_prefix() {
        let rule =
            parse("method = \"GET\"\nauthority = \"a.example\"\npath-prefix = \"/v1/score\"");
        assert_eq!(
            rule.unwrap().path,
            HttpPath::Prefix("/v1/score".to_string())
        );
    }

    #[test]
    fn a_rule_needs_a_path() {
        assert!(parse("method = \"GET\"\nauthority = \"a.example\"").is_err());
    }

    #[test]
    fn a_rule_cannot_have_both_paths() {
        let rule = parse(
            "method = \"GET\"\nauthority = \"a.example\"\npath = \"/a\"\npath-prefix = \"/a\"",
        );
        assert!(rule.is_err());
    }

    #[test]
    fn a_rule_cannot_have_unknown_keys() {
        let rule =
            parse("method = \"GET\"\nauthority = \"a.example\"\npath = \"/a\"\nscheme = \"https\"");
        assert!(rule.is_err());
    }
}
