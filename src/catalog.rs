//! The operations this server exposes, and how tool arguments map onto them.

use std::sync::Arc;

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::Deserialize;
use serde_json::{Map, Value};

/// Bugcrowd's two public APIs. A token for one does not work on the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Api {
    /// For organizations that run programs.
    Customer,
    /// For researchers.
    Hacker,
}

impl Api {
    pub fn base_url(self) -> &'static str {
        match self {
            Self::Customer => "https://api.bugcrowd.com",
            Self::Hacker => "https://hacker-api.bugcrowd.com",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Catalog {
    /// The Bugcrowd API version the catalog was generated from.
    pub api_version: String,
    pub operations: Vec<Operation>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Operation {
    pub name: String,
    pub title: String,
    pub description: String,
    pub toolset: Toolset,
    pub method: Method,
    pub path: String,
    pub content_type: Option<String>,
    /// Arguments that are sent in the request body, not the URL.
    pub body: Vec<String>,
    pub read_only: bool,
    pub destructive: bool,
    pub input_schema: Arc<Map<String, Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Toolset {
    Access,
    Credentials,
    Engagements,
    Logs,
    Programs,
    Rewards,
    Scans,
    Submissions,
    Targets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

/// A validated call, ready to send.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub content_type: Option<String>,
    pub body: Option<Value>,
    /// Whether sending the request twice is harmless.
    pub retryable: bool,
}

impl Catalog {
    pub fn embedded(api: Api) -> Result<Self> {
        let json = match api {
            Api::Customer => include_str!("catalog/customer.json"),
            Api::Hacker => include_str!("catalog/hacker.json"),
        };
        serde_json::from_str(json).context("parsing embedded catalog")
    }

    /// Drops operations the user did not ask for. No toolsets means all.
    pub fn retain(&mut self, read_only: bool, toolsets: &[Toolset]) {
        self.operations.retain(|op| {
            (op.read_only || !read_only) && (toolsets.is_empty() || toolsets.contains(&op.toolset))
        });
    }
}

impl Operation {
    /// Maps tool arguments onto an HTTP request. Errors are written for the
    /// model that made the call, so that it can correct itself.
    pub fn request(&self, mut arguments: Map<String, Value>) -> Result<Request, String> {
        // Models often send null for an argument they mean to omit.
        arguments.retain(|_, value| !value.is_null());
        check_keys("", &self.input_schema, &arguments)?;

        let mut path = self.path.clone();
        let mut query = Vec::new();
        let mut body = Map::new();
        for (name, value) in arguments {
            if let (Value::Object(group), Some(schema)) =
                (&value, self.input_schema["properties"][&name].as_object())
            {
                check_keys(&name, schema, group)?;
            }

            let placeholder = format!("{{{name}}}");
            if path.contains(&placeholder) {
                path = path.replace(&placeholder, path_segment(&name, &value)?);
            } else if self.body.contains(&name) {
                body.insert(name, value);
            } else if let Value::Object(group) = value {
                for (key, value) in group {
                    push_query(&mut query, format!("{name}[{key}]"), &value)?;
                }
            } else {
                push_query(&mut query, name, &value)?;
            }
        }

        Ok(Request {
            method: self.method,
            path,
            query,
            content_type: self.content_type.clone(),
            body: self.content_type.is_some().then_some(Value::Object(body)),
            retryable: self.read_only,
        })
    }
}

/// Rejects unknown and missing arguments. A misspelled filter that is silently
/// dropped would return unfiltered data. Values are left for the API to check.
fn check_keys(
    parent: &str,
    schema: &Map<String, Value>,
    arguments: &Map<String, Value>,
) -> Result<(), String> {
    let within = if parent.is_empty() {
        String::new()
    } else {
        format!(" in `{parent}`")
    };
    if let Some(properties) = schema.get("properties").and_then(Value::as_object)
        && let Some(unknown) = arguments.keys().find(|key| !properties.contains_key(*key))
    {
        let known: Vec<_> = properties.keys().map(String::as_str).collect();
        return Err(format!(
            "Unknown argument `{unknown}`{within}. Expected one of: {}.",
            known.join(", ")
        ));
    }
    let required = schema.get("required").and_then(Value::as_array);
    match required
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|name| !arguments.contains_key(*name))
    {
        Some(missing) => Err(format!("Missing required argument `{missing}`{within}.")),
        None => Ok(()),
    }
}

/// Every path parameter is a UUID. Refusing anything else keeps a value such as
/// `../teams` from reaching a different endpoint.
fn path_segment<'a>(name: &str, value: &'a Value) -> Result<&'a str, String> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .ok_or_else(|| format!("`{name}` must be a UUID string."))
}

fn push_query(
    query: &mut Vec<(String, String)>,
    name: String,
    value: &Value,
) -> Result<(), String> {
    let text = match value {
        Value::Null => return Ok(()),
        Value::Array(items) if items.is_empty() => return Ok(()),
        Value::Array(items) => items
            .iter()
            .map(|item| scalar(&name, item))
            .collect::<Result<Vec<_>, _>>()?
            .join(","),
        value => scalar(&name, value)?,
    };
    query.push((name, text));
    Ok(())
}

fn scalar(name: &str, value: &Value) -> Result<String, String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(flag) => Ok(flag.to_string()),
        _ => Err(format!("`{name}` must be a plain value or a list of them.")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;

    use super::*;

    const ID: &str = "10000000-0000-0000-0000-000000000000";

    fn request(name: &str, arguments: Value) -> Result<Request, String> {
        request_to(Api::Customer, name, arguments)
    }

    fn request_to(api: Api, name: &str, arguments: Value) -> Result<Request, String> {
        let catalog = Catalog::embedded(api).unwrap();
        let operation = catalog.operations.iter().find(|op| op.name == name);
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        operation.unwrap().request(arguments)
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    /// The Claude API rejects tools whose names or argument names use
    /// characters outside this set or exceed 64 bytes.
    fn is_valid_identifier(name: &str) -> bool {
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    }

    #[test]
    fn catalogs_are_well_formed() {
        for api in [Api::Customer, Api::Hacker] {
            check_catalog(&Catalog::embedded(api).unwrap());
        }
    }

    fn check_catalog(catalog: &Catalog) {
        let mut names = HashSet::new();
        for op in &catalog.operations {
            assert!(is_valid_identifier(&op.name), "{}", op.name);
            assert!(names.insert(&op.name), "duplicate tool {}", op.name);
            assert!(!op.description.is_empty(), "{}", op.name);

            let properties = op.input_schema["properties"].as_object().unwrap();
            for (key, schema) in properties {
                assert!(is_valid_identifier(key), "{}: {key}", op.name);
                for key in schema["properties"].as_object().into_iter().flatten() {
                    assert!(is_valid_identifier(key.0), "{}: {}", op.name, key.0);
                }
            }
            let required = op.input_schema.get("required").cloned().unwrap_or_default();
            for segment in op.path.split('/') {
                if let Some(name) = segment.strip_prefix('{') {
                    let name = name.trim_end_matches('}');
                    assert_eq!(properties[name]["format"], "uuid", "{}", op.name);
                    assert!(
                        required.as_array().unwrap().contains(&json!(name)),
                        "{}",
                        op.name
                    );
                }
            }
        }
    }

    #[test]
    fn read_only_leaves_no_writes() {
        let mut catalog = Catalog::embedded(Api::Customer).unwrap();
        catalog.retain(true, &[]);
        assert!(!catalog.operations.is_empty());
        for op in &catalog.operations {
            assert!(
                op.method == Method::Get || op.name == "search_submissions",
                "{} can write",
                op.name
            );
        }
    }

    #[test]
    fn hacker_requests_use_plain_query_parameters() {
        let arguments = json!({ "state": "triaged", "limit": 5, "needs_action": "true" });
        let request = request_to(Api::Hacker, "list_submissions", arguments).unwrap();
        assert_eq!(request.path, "/v1/submissions");
        assert_eq!(
            request.query.into_iter().collect::<HashSet<_>>(),
            HashSet::from([
                pair("limit", "5"),
                pair("needs_action", "true"),
                pair("state", "triaged"),
            ])
        );

        // The API would otherwise return every engagement at once.
        let error = request_to(Api::Hacker, "list_engagements", json!({})).unwrap_err();
        assert!(error.contains("`limit`"), "{error}");
    }

    #[test]
    fn toolsets_filter_operations() {
        let mut catalog = Catalog::embedded(Api::Customer).unwrap();
        catalog.retain(false, &[Toolset::Rewards]);
        assert!(!catalog.operations.is_empty());
        assert!(
            catalog
                .operations
                .iter()
                .all(|op| op.toolset == Toolset::Rewards)
        );
    }

    #[test]
    fn arguments_become_query_parameters() {
        let request = request(
            "list_submissions",
            json!({
                "fields": { "submission": ["title", "state"] },
                "filter": { "duplicate": false, "severity": [1, 2], "submitted": "from.2026-01-01" },
                "include": [],
                "page": { "limit": 10 },
                "sort": "severity-asc",
            }),
        )
        .unwrap();
        assert_eq!(request.path, "/submissions");
        assert_eq!(request.body, None);
        assert_eq!(
            request.query.into_iter().collect::<HashSet<_>>(),
            HashSet::from([
                pair("fields[submission]", "title,state"),
                pair("filter[duplicate]", "false"),
                pair("filter[severity]", "1,2"),
                pair("filter[submitted]", "from.2026-01-01"),
                pair("page[limit]", "10"),
                pair("sort", "severity-asc"),
            ])
        );
    }

    #[test]
    fn body_and_path_arguments_are_separated() {
        let data = json!({ "type": "submission", "attributes": { "severity": null } });
        let request = request("update_submission", json!({ "id": ID, "data": data })).unwrap();
        assert_eq!(request.method, Method::Patch);
        assert_eq!(request.path, format!("/submissions/{ID}"));
        assert_eq!(request.body, Some(json!({ "data": data })));
        assert!(request.query.is_empty());
        assert!(!request.retryable);
    }

    #[test]
    fn search_sends_filters_in_the_body() {
        let arguments = json!({ "filter": { "state": ["new"] }, "page": { "limit": 5 } });
        let request = request("search_submissions", arguments.clone()).unwrap();
        assert_eq!(request.body, Some(arguments));
        assert!(request.query.is_empty());
        assert!(request.retryable);
    }

    #[test]
    fn bad_arguments_are_explained() {
        let error = request("list_programs", json!({ "limit": 5 })).unwrap_err();
        assert!(
            error.contains("`limit`") && error.contains("page"),
            "{error}"
        );

        for tool in ["list_submissions", "search_submissions"] {
            let error = request(tool, json!({ "filter": { "status": "new" } }));
            assert!(error.unwrap_err().contains("in `filter`"), "{tool}");
        }

        let error = request("list_authorization_logs", json!({ "filter": {} }));
        assert!(error.unwrap_err().contains("in `filter`"));

        let error = request("get_program", json!({ "id": null })).unwrap_err();
        assert_eq!(error, "Missing required argument `id`.");
    }

    #[test]
    fn path_arguments_cannot_reach_other_endpoints() {
        for id in ["", "..", "../teams", "a/b", "a?b", "%2e%2e"] {
            assert!(
                request("delete_target", json!({ "id": id })).is_err(),
                "{id}"
            );
        }
    }
}
