//! HTTP access to the Bugcrowd API.

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{
    StatusCode,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER},
    redirect::Policy,
};
use serde_json::Value;

use crate::catalog::{Api, Method, Request};

const MAX_ATTEMPTS: u32 = 3;
/// Beyond this it is better to tell the model than to keep it waiting.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(20);

/// An API token as `id:secret`.
pub struct Credentials(String);

impl Credentials {
    /// Accepts the value as Bugcrowd shows it, with or without the leading
    /// `Token`.
    pub fn from_token(token: &str) -> Self {
        let token = token.trim();
        let bare = token.strip_prefix("Token ").unwrap_or(token);
        Self(bare.trim_start().to_owned())
    }

    pub fn from_env() -> Option<Self> {
        let read = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        if let Some(token) = read("BUGCROWD_API_TOKEN") {
            return Some(Self::from_token(&token));
        }
        let username = read("BUGCROWD_API_USERNAME")?;
        let password = read("BUGCROWD_API_PASSWORD")?;
        Some(Self(format!("{username}:{password}")))
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    api: Api,
    base: String,
    authorization: Option<HeaderValue>,
}

impl Client {
    pub fn new(
        api: Api,
        base: &str,
        api_version: &str,
        credentials: Option<&Credentials>,
    ) -> Result<Self> {
        let mut headers = HeaderMap::new();
        match api {
            Api::Customer => {
                headers.insert(
                    ACCEPT,
                    HeaderValue::from_static("application/vnd.bugcrowd+json"),
                );
                headers.insert(
                    "bugcrowd-version",
                    HeaderValue::from_str(api_version).context("invalid API version")?,
                );
            }
            // Its version is part of the path.
            Api::Hacker => {
                headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
            }
        }
        let authorization = credentials
            .map(|Credentials(token)| {
                let mut value = HeaderValue::from_str(&format!("Token {token}"))
                    .context("credentials contain characters that are not allowed in a header")?;
                value.set_sensitive(true);
                anyhow::Ok(value)
            })
            .transpose()?;

        Ok(Self {
            http: reqwest::Client::builder()
                .user_agent(concat!("bugcrowd-mcp/", env!("CARGO_PKG_VERSION")))
                .default_headers(headers)
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()?,
            api,
            base: base.trim_end_matches('/').to_owned(),
            authorization,
        })
    }

    /// Sends a request and returns the response text, or an explanation of what
    /// went wrong for the model to read.
    pub async fn send(&self, request: &Request) -> Result<String, String> {
        let authorization = self.authorization.as_ref().ok_or(
            "No Bugcrowd credentials. Ask the user to set BUGCROWD_API_TOKEN in the environment \
             of this MCP server and restart it.",
        )?;

        let mut attempt = 1;
        loop {
            let result = self.build(request, authorization).send().await;
            let retry = attempt < MAX_ATTEMPTS
                && match &result {
                    // A rate-limited request was not processed, so writes are safe to repeat.
                    Ok(response) if response.status() == StatusCode::TOO_MANY_REQUESTS => true,
                    Ok(response) => {
                        request.retryable
                            && matches!(
                                response.status(),
                                StatusCode::BAD_GATEWAY
                                    | StatusCode::SERVICE_UNAVAILABLE
                                    | StatusCode::GATEWAY_TIMEOUT
                            )
                    }
                    Err(error) => (request.retryable || error.is_connect()) && !error.is_timeout(),
                };
            let delay = result
                .as_ref()
                .ok()
                .and_then(retry_after)
                .unwrap_or(Duration::from_secs(1 << (attempt - 1)));
            if retry && delay <= MAX_RETRY_DELAY {
                tracing::info!(attempt, ?delay, path = request.path, "retrying");
                tokio::time::sleep(delay).await;
                attempt += 1;
                continue;
            }

            let response = result.map_err(|error| failure(request, error))?;
            let status = response.status();
            let wait = retry_after(&response);
            let text = response
                .text()
                .await
                .map_err(|error| failure(request, error))?;
            return if status.is_success() {
                Ok(success_text(status, &text))
            } else {
                Err(error_text(self.api, status, wait, &text))
            };
        }
    }

    fn build(&self, request: &Request, authorization: &HeaderValue) -> reqwest::RequestBuilder {
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut builder = self
            .http
            .request(method, format!("{}{}", self.base, request.path))
            .header(AUTHORIZATION, authorization)
            .query(&request.query);
        if let Some(content_type) = &request.content_type {
            builder = builder.header(CONTENT_TYPE, content_type);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.to_string());
        }
        builder
    }
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let seconds = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    seconds.parse().ok().map(Duration::from_secs)
}

fn success_text(status: StatusCode, body: &str) -> String {
    if body.trim().is_empty() {
        return format!("Done (HTTP {}, no content).", status.as_u16());
    }
    // Reserialising drops whitespace, which would only cost tokens.
    serde_json::from_str::<Value>(body).map_or_else(|_| body.to_owned(), |json| json.to_string())
}

fn error_text(api: Api, status: StatusCode, wait: Option<Duration>, body: &str) -> String {
    let hint = match status {
        StatusCode::UNAUTHORIZED => match api {
            Api::Customer => {
                " The API token was rejected. Check the credentials and the token's IP allowlist. \
                 Researcher tokens only work with `--api hacker`."
            }
            Api::Hacker => {
                " The API token was rejected. Check that it has not expired and that it was \
                 created on this Bugcrowd platform (US or EU)."
            }
        }
        .to_owned(),
        StatusCode::FORBIDDEN => " The API token lacks permission for this.".to_owned(),
        StatusCode::TOO_MANY_REQUESTS => match wait {
            Some(wait) => format!(" Rate limited. Retry in {} seconds.", wait.as_secs()),
            None => " Rate limited (60 requests per minute). Wait a minute, then retry.".to_owned(),
        },
        _ => String::new(),
    };
    // Gateways answer with whole HTML pages; the start is enough.
    let body: String = body.trim().chars().take(4000).collect();
    format!("Bugcrowd returned HTTP {status}.{hint}\n{body}")
        .trim_end()
        .to_owned()
}

fn failure(request: &Request, error: reqwest::Error) -> String {
    let advice = if request.retryable || error.is_connect() {
        ""
    } else {
        " The change may or may not have been applied, so check before trying again."
    };
    // The URL can hold search terms and repeats what the caller already knows.
    format!(
        "Request to Bugcrowd failed: {:#}.{advice}",
        anyhow::Error::from(error.without_url())
    )
}
