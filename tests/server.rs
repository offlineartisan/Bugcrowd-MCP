//! Drives the server through a real MCP client, with a mock Bugcrowd API.

use std::time::Duration;

use bugcrowd_mcp::{
    catalog::{Api, Catalog},
    client::{Client, Credentials},
    server::BugcrowdServer,
};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    service::RunningService,
};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, body_json, header, method, path, query_param},
};

const ID: &str = "10000000-0000-0000-0000-000000000000";

async fn connect(
    kind: Api,
    api: &MockServer,
    credentials: Option<Credentials>,
    read_only: bool,
) -> RunningService<RoleClient, ()> {
    let mut catalog = Catalog::embedded(kind).unwrap();
    catalog.retain(read_only, &[]);
    let client = Client::new(kind, &api.uri(), &catalog.api_version, credentials.as_ref()).unwrap();
    let server = BugcrowdServer::new(kind, catalog, client);
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move { server.serve(server_io).await.unwrap().waiting().await });
    ().serve(client_io).await.unwrap()
}

async fn connect_default(api: &MockServer) -> RunningService<RoleClient, ()> {
    let credentials = Credentials::from_token("user:hunter2");
    connect(Api::Customer, api, Some(credentials), false).await
}

async fn call(
    client: &RunningService<RoleClient, ()>,
    name: &'static str,
    arguments: Value,
) -> (bool, String) {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    let result: CallToolResult = client
        .call_tool(CallToolRequestParams::new(name).with_arguments(arguments))
        .await
        .unwrap();
    let text = result.content[0].as_text().unwrap().text.clone();
    (result.is_error == Some(true), text)
}

#[tokio::test]
async fn lists_annotated_tools() {
    let api = MockServer::start().await;
    let tools = connect_default(&api).await.list_all_tools().await.unwrap();
    assert_eq!(
        tools.len(),
        Catalog::embedded(Api::Customer).unwrap().operations.len()
    );

    let hints = |name: &str| {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let hints = tool.annotations.clone().unwrap();
        (hints.read_only_hint, hints.destructive_hint)
    };
    assert_eq!(hints("list_submissions"), (Some(true), Some(false)));
    assert_eq!(hints("create_comment"), (Some(false), Some(false)));
    assert_eq!(hints("create_monetary_reward"), (Some(false), Some(true)));
}

#[tokio::test]
async fn sends_authenticated_requests() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/programs"))
        .and(query_param("fields[program]", "name,code"))
        .and(query_param("page[limit]", "1"))
        .and(header("authorization", "Token user:hunter2"))
        .and(header("accept", "application/vnd.bugcrowd+json"))
        .and(header("bugcrowd-version", "1.4.1"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{ \"data\": [ ] }"))
        .expect(1)
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let arguments = json!({ "fields": { "program": ["name", "code"] }, "page": { "limit": 1 } });
    let result = call(&client, "list_programs", arguments).await;
    assert_eq!(result, (false, r#"{"data":[]}"#.to_owned()));
}

#[tokio::test]
async fn speaks_to_the_hacker_api() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/engagements/{ID}/scope")))
        // The token is pasted as Bugcrowd shows it, with the leading `Token`.
        .and(header("authorization", "Token id:secret"))
        .and(header("accept", "application/json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .expect(1)
        .mount(&api)
        .await;

    let credentials = Credentials::from_token(" Token id:secret\n");
    let client = connect(Api::Hacker, &api, Some(credentials), false).await;
    let tools = client.list_all_tools().await.unwrap();
    assert!(!tools.is_empty());
    for tool in tools {
        assert_eq!(tool.annotations.unwrap().read_only_hint, Some(true));
    }
    let result = call(&client, "get_engagement_scope", json!({ "id": ID })).await;
    assert_eq!(result, (false, "{}".to_owned()));
}

#[tokio::test]
async fn sends_json_api_bodies() {
    let api = MockServer::start().await;
    let arguments = json!({ "data": {
        "type": "comment",
        "attributes": { "body": "Thanks", "visibility_scope": "everyone" },
        "relationships": { "submission": { "data": { "type": "submission", "id": ID } } },
    } });
    Mock::given(method("POST"))
        .and(path("/comments"))
        .and(header("content-type", "application/vnd.bugcrowd.v4+json"))
        .and(body_json(&arguments))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "data": {} })))
        .expect(1)
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let (is_error, text) = call(&client, "create_comment", arguments).await;
    assert!(!is_error, "{text}");
}

#[tokio::test]
async fn handles_empty_responses() {
    let api = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path(format!("/targets/{ID}")))
        .respond_with(ResponseTemplate::new(204))
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let result = call(&client, "delete_target", json!({ "id": ID })).await;
    assert_eq!(result, (false, "Done (HTTP 204, no content).".to_owned()));
}

#[tokio::test]
async fn reports_api_errors_with_their_details() {
    let api = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(404).set_body_string(r#"{"errors":["No such thing"]}"#))
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let (is_error, text) = call(&client, "get_program", json!({ "id": ID })).await;
    assert!(is_error);
    assert!(
        text.contains("404") && text.contains("No such thing"),
        "{text}"
    );
}

#[tokio::test]
async fn retries_rate_limited_requests() {
    let api = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&api)
        .await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .expect(1)
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let result = call(&client, "list_programs", json!({})).await;
    assert_eq!(result, (false, "{}".to_owned()));
}

#[tokio::test]
async fn does_not_wait_out_long_rate_limits() {
    let api = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "600"))
        .expect(1)
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let call = call(&client, "list_programs", json!({}));
    let (is_error, text) = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .unwrap();
    assert!(is_error && text.contains("600 seconds"), "{text}");
}

#[tokio::test]
async fn never_repeats_a_write_that_may_have_landed() {
    let api = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(502))
        .expect(1)
        .mount(&api)
        .await;

    let client = connect_default(&api).await;
    let data =
        json!({ "data": { "type": "monetary_reward", "attributes": {}, "relationships": {} } });
    let (is_error, _) = call(&client, "create_monetary_reward", data).await;
    assert!(is_error);
}

#[tokio::test]
async fn read_only_mode_refuses_writes() {
    let api = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&api)
        .await;

    let client = connect(Api::Customer, &api, None, true).await;
    let arguments = json!({ "id": ID }).as_object().unwrap().clone();
    let result = client
        .call_tool(CallToolRequestParams::new("delete_target").with_arguments(arguments))
        .await;
    assert!(result.unwrap_err().to_string().contains("Unknown tool"));
}

#[tokio::test]
async fn explains_missing_credentials() {
    let api = MockServer::start().await;
    let client = connect(Api::Customer, &api, None, false).await;
    let (is_error, text) = call(&client, "list_programs", json!({})).await;
    assert!(is_error && text.contains("BUGCROWD_API_TOKEN"), "{text}");
}
