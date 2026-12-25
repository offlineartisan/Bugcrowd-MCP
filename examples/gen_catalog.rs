//! Regenerates `src/catalog/*.json` from Bugcrowd's published OpenAPI specs.
//!
//! ```sh
//! cargo run --example gen_catalog -- customer 1.4.1
//! cargo run --example gen_catalog -- hacker 1.0.0
//! ```

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

const ROOT: &str = "openapi.yml";
const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [api, version] = args.as_slice() else {
        bail!("usage: gen_catalog <customer|hacker> <api-version>");
    };
    // The first file is the root; the rest are files it refers to by name.
    let files = match api.as_str() {
        "customer" => vec![
            (
                ROOT,
                format!("https://bugcrowd.com/openapi/{version}/{ROOT}"),
            ),
            (
                "external_elements.yml",
                format!("https://bugcrowd.com/openapi/{version}/external_elements.yml"),
            ),
        ],
        "hacker" => vec![(
            ROOT,
            format!("https://docs.bugcrowd.com/hacker-api-specs/hacker-api-{version}.yml"),
        )],
        other => bail!("unknown API {other}"),
    };

    let mut spec = Spec::default();
    for (file, url) in files {
        let text = reqwest::get(&url).await?.error_for_status()?.text().await?;
        let document = yaml_serde::from_str(&text).with_context(|| format!("parsing {url}"))?;
        spec.documents.insert(file.to_owned(), document);
    }

    let mut operations = Vec::new();
    let paths = spec.documents[ROOT]["paths"]
        .as_object()
        .context("spec has no paths")?;
    for (path, item) in paths {
        for method in METHODS {
            if let Some(operation) = item.get(method) {
                // Documented ahead of release; calling it only fails.
                if operation["summary"]
                    .as_str()
                    .is_some_and(|s| s.contains("Coming Soon"))
                {
                    println!("skipping unreleased {method} {path}");
                    continue;
                }
                operations.push(
                    spec.operation(path, method, item, operation)
                        .with_context(|| format!("{method} {path}"))?,
                );
            }
        }
    }
    operations.sort_by_key(|op| {
        (
            op["toolset"].as_str().map(str::to_owned),
            op["name"].as_str().map(str::to_owned),
        )
    });

    let count = operations.len();
    let catalog = json!({ "api_version": version, "operations": operations });
    let output = concat!(env!("CARGO_MANIFEST_DIR"), "/src/catalog");
    let output = format!("{output}/{api}.json");
    std::fs::write(&output, serde_json::to_string_pretty(&catalog)? + "\n")?;
    println!("wrote {count} operations to {output}");
    Ok(())
}

#[derive(Default)]
struct Spec {
    documents: BTreeMap<String, Value>,
}

impl Spec {
    fn operation(&self, path: &str, method: &str, item: &Value, op: &Value) -> Result<Value> {
        let name = tool_name(op["operationId"].as_str().context("no operationId")?);
        let mut properties = Map::new();
        let mut required = Vec::new();

        let parameters = [item, op]
            .into_iter()
            .filter_map(|v| v.get("parameters")?.as_array())
            .flatten();
        for parameter in parameters {
            let (parameter, file) = self.resolve(parameter, ROOT)?;
            let full_name = parameter["name"].as_str().context("unnamed parameter")?;
            let is_required = parameter["required"].as_bool().unwrap_or(false);
            if parameter["in"] == "header" {
                continue;
            }
            let mut schema = self.schema(&parameter["schema"], file)?;
            if let Some(text) = parameter["description"].as_str()
                && !full_name.starts_with("fields[")
                && !full_name.starts_with("page[")
            {
                schema["description"] = json!(one_line(text));
            }

            // `filter[state]` becomes `state` inside a `filter` object: the
            // Claude API rejects property names that contain brackets.
            let Some((group, key)) = full_name
                .strip_suffix(']')
                .and_then(|name| name.split_once('['))
            else {
                if is_required {
                    required.push(json!(full_name));
                }
                properties.insert(full_name.to_owned(), schema);
                continue;
            };
            if is_date_range(key) {
                date_range(&mut schema);
            }
            let object = properties
                .entry(group)
                .or_insert_with(|| group_schema(group));
            object["properties"][key] = schema;
            if is_required {
                match object["required"].as_array_mut() {
                    Some(names) => names.push(json!(key)),
                    None => object["required"] = json!([key]),
                }
                if !required.contains(&json!(group)) {
                    required.push(json!(group));
                }
            }
        }

        // Without a limit this returns every engagement, which can flood a model.
        if path == "/v1/engagements" {
            required.push(json!("limit"));
            properties["limit"]["description"] = json!("Number of results per page (max 100).");
        }

        let mut content_type = Value::Null;
        let mut body = Vec::new();
        if let Some(request) = op.get("requestBody") {
            let (request, file) = self.resolve(request, ROOT)?;
            let (media_type, content) = request["content"]
                .as_object()
                .and_then(|content| content.iter().next())
                .context("request body has no content")?;
            content_type = json!(media_type);
            let schema = self.schema(&content["schema"], file)?;
            for (key, mut value) in schema["properties"]
                .as_object()
                .context("request body is not an object")?
                .clone()
            {
                ensure!(!properties.contains_key(&key), "duplicate argument {key}");
                if key == "filter" {
                    for (key, value) in value["properties"].as_object_mut().into_iter().flatten() {
                        if is_date_range(key) {
                            date_range(value);
                        }
                    }
                }
                body.push(json!(key));
                properties.insert(key, value);
            }
            required.extend(schema["required"].as_array().into_iter().flatten().cloned());
        }

        let mut input_schema = json!({
            "type": "object",
            "properties": properties,
            "additionalProperties": false,
        });
        if !required.is_empty() {
            input_schema["required"] = json!(required);
        }

        let read_only = method == "get" || name == "search_submissions";
        // Rewards pay out real money, so clients should confirm them too.
        let destructive = !read_only && (method != "post" || name == "create_monetary_reward");
        Ok(json!({
            "title": title(&name),
            "description": description(path, &name, op),
            "toolset": toolset(path)?,
            "name": name,
            "method": method.to_uppercase(),
            "path": path,
            "content_type": content_type,
            "body": body,
            "read_only": read_only,
            "destructive": destructive,
            "input_schema": input_schema,
        }))
    }

    /// Follows `$ref`s, returning the target and the file it was found in.
    fn resolve<'a>(&'a self, mut node: &'a Value, file: &'a str) -> Result<(&'a Value, &'a str)> {
        let mut file = file;
        while let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            let (url, pointer) = reference.split_once('#').context("ref has no fragment")?;
            if !url.is_empty() {
                file = url.rsplit('/').next().unwrap_or(url);
            }
            node = self
                .documents
                .get(file)
                .and_then(|document| document.pointer(pointer))
                .with_context(|| format!("unresolved ref {reference}"))?;
        }
        Ok((node, file))
    }

    /// Inlines references and converts OpenAPI 3.0 schema to JSON Schema,
    /// dropping keywords that cost tokens without helping a model.
    fn schema(&self, node: &Value, file: &str) -> Result<Value> {
        let (node, file) = self.resolve(node, file)?;
        let source = node.as_object().context("schema is not an object")?;
        let mut out = Map::new();
        for (key, value) in source {
            let value = match key.as_str() {
                "properties" => {
                    let mut properties = Map::new();
                    for (name, schema) in value.as_object().context("bad properties")? {
                        properties.insert(name.clone(), self.schema(schema, file)?);
                    }
                    Value::Object(properties)
                }
                "items" => self.schema(value, file)?,
                "additionalProperties" if value.is_object() => self.schema(value, file)?,
                "oneOf" => {
                    let types: Option<Vec<_>> = value
                        .as_array()
                        .context("bad oneOf")?
                        .iter()
                        .map(|option| option.get("type").cloned())
                        .collect();
                    out.insert("type".into(), json!(types.context("unsupported oneOf")?));
                    continue;
                }
                "description" if value == "Unique identifier for the resource" => continue,
                "description" => json!(one_line(value.as_str().unwrap_or_default())),
                "format"
                    if !matches!(
                        value.as_str(),
                        Some("uuid" | "date" | "date-time" | "email")
                    ) =>
                {
                    continue;
                }
                "example"
                    if source.contains_key("enum")
                        || source.get("format") == Some(&json!("uuid")) =>
                {
                    continue;
                }
                "example" => {
                    out.insert("examples".into(), json!([value]));
                    continue;
                }
                "nullable" | "uniqueItems" | "x-example-only" => continue,
                "type"
                | "enum"
                | "format"
                | "required"
                | "additionalProperties"
                | "default"
                | "minimum"
                | "maximum"
                | "minItems"
                | "maxItems"
                | "minLength"
                | "maxLength"
                | "pattern" => value.clone(),
                other => bail!("unhandled schema keyword {other}"),
            };
            out.insert(key.clone(), value);
        }
        if out
            .get("items")
            .is_some_and(|items| items.get("enum").is_some())
        {
            out.remove("maxItems");
        }
        if source.get("nullable") == Some(&json!(true)) {
            let kind = out.get("type").context("nullable without type")?;
            out.insert("type".into(), json!([kind, "null"]));
            if let Some(values) = out.get_mut("enum").and_then(Value::as_array_mut) {
                values.push(Value::Null);
            }
        }
        Ok(Value::Object(out))
    }
}

fn group_schema(group: &str) -> Value {
    let description = match group {
        "filter" => "Narrow the results.",
        "fields" => {
            "Limit which attributes and relationships are returned, per resource type. Use this to keep responses small."
        }
        "page" => "Offset pagination.",
        _ => "",
    };
    json!({
        "type": "object",
        "description": description,
        "properties": {},
        "additionalProperties": false,
    })
}

/// These are declared as plain dates, but the usage docs define a range syntax
/// for them: https://docs.bugcrowd.com/api/usage/
fn is_date_range(filter: &str) -> bool {
    matches!(
        filter,
        "submitted" | "updated" | "last_activity_feed_item_created_at"
    )
}

fn date_range(schema: &mut Value) {
    if let Some(schema) = schema.as_object_mut() {
        schema.remove("format");
        schema.insert(
            "description".into(),
            json!("Date, timestamp or range, e.g. `from.2026-01-01,to.2026-01-31`. Either bound may be omitted."),
        );
    }
}

fn tool_name(operation_id: &str) -> String {
    match operation_id {
        "GetSubComments" => return "list_submission_comments".into(),
        "GetSubActivities" => return "list_submission_activities".into(),
        "deleteOrgMember" => return "delete_organization_member".into(),
        _ => {}
    }
    let mut name = String::new();
    for c in operation_id.chars() {
        if c.is_ascii_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.push(c.to_ascii_lowercase());
    }
    for (from, to) in [("index_", "list_"), ("show_", "get_")] {
        if let Some(rest) = name.strip_prefix(from) {
            return format!("{to}{rest}");
        }
    }
    name
}

fn title(name: &str) -> String {
    let title = name.replace('_', " ");
    title[..1].to_uppercase() + &title[1..]
}

fn description(path: &str, name: &str, op: &Value) -> String {
    // The spec's own text for these is wrong or says too little.
    if path == "/v1/engagements" {
        return "Lists engagements the authenticated hacker can take part in, public and private, newest first. Requires the `read:engagement_list` scope.".into();
    }
    match name {
        "get_team" => return "Returns a single team by UUID.".into(),
        "get_team_member" => return "Returns a single team member by UUID.".into(),
        "create_monetary_reward" => {
            return "Create a new monetary reward for a submission. This pays the researcher real money.".into();
        }
        _ => {}
    }
    one_line(op["description"].as_str().unwrap_or_default())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn toolset(path: &str) -> Result<&'static str> {
    let path = path.strip_prefix("/v1").unwrap_or(path);
    if path.split('/').any(|segment| segment == "targets") {
        return Ok("targets");
    }
    Ok(match path.split('/').nth(1).unwrap_or_default() {
        "access_invitations" | "organizations" | "teams" => "access",
        "authentication_logs" | "authorization_logs" => "logs",
        "claim_tickets" | "comments" | "disclosure_requests" | "submissions" => "submissions",
        "credential_buckets" | "credentials" => "credentials",
        "engagements" | "engagement_briefs" => "engagements",
        "monetary_rewards" => "rewards",
        "programs" => "programs",
        "scan_configurations" => "scans",
        "target_groups" => "targets",
        other => bail!("no toolset for {other}; add it to toolset()"),
    })
}
