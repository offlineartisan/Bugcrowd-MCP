use std::io::IsTerminal;

use anyhow::Result;
use bugcrowd_mcp::{
    catalog::{Api, Catalog, Toolset},
    client::{Client, Credentials},
    server::BugcrowdServer,
};
use clap::{Parser, builder::BoolishValueParser};
use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::EnvFilter;

/// MCP server for Bugcrowd, over stdio.
///
/// The API token is read from the BUGCROWD_API_TOKEN environment variable, or
/// from BUGCROWD_API_USERNAME and BUGCROWD_API_PASSWORD.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Which Bugcrowd API to use. It must match the kind of token you have.
    #[arg(long, env = "BUGCROWD_API", value_enum, default_value_t = Api::Customer)]
    api: Api,

    /// Expose only tools that cannot change anything on Bugcrowd.
    #[arg(long, env = "BUGCROWD_READ_ONLY", value_parser = BoolishValueParser::new())]
    read_only: bool,

    /// Expose only these groups of tools (comma-separated). Default: all.
    #[arg(
        long,
        env = "BUGCROWD_TOOLSETS",
        value_enum,
        value_delimiter = ',',
        value_name = "NAMES"
    )]
    toolsets: Vec<Toolset>,

    /// Value of the Bugcrowd-Version header (Customer API only). Default: the
    /// version the tools were generated from.
    #[arg(long, env = "BUGCROWD_API_VERSION", value_name = "VERSION")]
    api_version: Option<String>,

    /// Override the API URL, for example for the EU platform.
    #[arg(long, env = "BUGCROWD_API_BASE", value_name = "URL")]
    api_base: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Stdout carries the MCP protocol, so logs must go to stderr.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    let args = Args::parse();
    let mut catalog = Catalog::embedded(args.api)?;
    catalog.retain(args.read_only, &args.toolsets);

    let credentials = Credentials::from_env();
    if credentials.is_none() {
        tracing::warn!("no Bugcrowd credentials set; tools are listed but every call will fail");
    }
    let api_version = args.api_version.as_deref().unwrap_or(&catalog.api_version);
    let api_base = args.api_base.as_deref().unwrap_or(args.api.base_url());
    let client = Client::new(args.api, api_base, api_version, credentials.as_ref())?;

    BugcrowdServer::new(args.api, catalog, client)
        .serve(stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
