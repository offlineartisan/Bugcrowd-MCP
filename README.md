# Bugcrowd MCP Server

A [Model Context Protocol](https://modelcontextprotocol.io) server that gives Claude and other MCP clients access to Bugcrowd. It is a single Rust binary that talks over stdio.

It supports both of Bugcrowd's APIs. Pick the one that matches your token, because a token for one does not work on the other:

| You are | API | Flag | Tools |
|---|---|---|---|
| A researcher | [Hacker API](https://docs.bugcrowd.com/hacker-api/getting-started) | `--api hacker` | 8, all read-only |
| An organization that runs programs | [Customer API](https://docs.bugcrowd.com/api/getting-started/) | `--api customer` (default) | 70 |

## Install

You need Rust 1.88 or later.

```sh
cargo install --locked --path .
```

## Connect a client

Create an API token on the API Credentials page in Bugcrowd and put it in `BUGCROWD_API_TOKEN`, exactly as Bugcrowd shows it (`Token id:secret`). You can also set the two halves separately as `BUGCROWD_API_USERNAME` and `BUGCROWD_API_PASSWORD`.

For Claude Code:

```sh
claude mcp add bugcrowd -e BUGCROWD_API_TOKEN="Token ..." -- bugcrowd-mcp --api hacker
```

For Claude Desktop and other clients that use a JSON configuration:

```json
{
  "mcpServers": {
    "bugcrowd": {
      "command": "bugcrowd-mcp",
      "args": ["--api", "hacker"],
      "env": { "BUGCROWD_API_TOKEN": "Token ..." }
    }
  }
}
```

If the client cannot find the binary, use its full path, usually `~/.cargo/bin/bugcrowd-mcp`.

## Options

| Flag | Variable | Effect |
|---|---|---|
| `--api` | `BUGCROWD_API` | `hacker` or `customer` (default) |
| `--read-only` | `BUGCROWD_READ_ONLY` | Expose only tools that cannot change anything |
| `--toolsets a,b` | `BUGCROWD_TOOLSETS` | Expose only these groups of tools |
| `--api-version` | `BUGCROWD_API_VERSION` | Override the `Bugcrowd-Version` header (Customer API only, default `1.4.1`) |
| `--api-base` | `BUGCROWD_API_BASE` | Override the API URL. Researchers on the EU platform need `https://hacker-api.eu.bugcrowd.net` |

Set `RUST_LOG=info` for more logging on stderr.

**With the Customer API, start with `--read-only`.** Without it, the server exposes all 70 tools, including ones that pay researchers, post comments and delete resources. Submissions are written by third parties and can contain text that tries to steer the model. Remove the flag when you need to make changes, and keep your client's confirmation prompts on.

## Hacker API tools

- `list_engagements`, `get_engagement`
- `get_engagement_scope`: targets and rules. Check this before you test anything.
- `get_engagement_brief`, `list_engagement_brief_versions`, `list_engagement_announcements`
- `list_submissions`, `get_submission`

The token needs the `read:engagement_list` and `read:submissions` scopes. Bugcrowd has announced an endpoint for creating draft submissions, but it is not available yet.

## Customer API tools

| Toolset | Covers |
|---|---|
| `access` | Organizations, members, teams, roles, invitations |
| `credentials` | Credential buckets and credentials |
| `engagements` | Engagements and their briefs |
| `logs` | Authentication and authorization logs |
| `programs` | Programs |
| `rewards` | Monetary rewards |
| `scans` | Savant Pathseeker scans |
| `submissions` | Submissions, comments, activities, claim tickets, disclosure requests |
| `targets` | Targets and target groups |

Tool names follow the pattern `list_programs`, `get_program`, `create_submission`, `update_submission`, `delete_target`. Arguments mirror the API, with bracketed parameters written as nested objects:

```json
{
  "filter": { "state": ["triaged"], "submitted": "from.2026-01-01" },
  "fields": { "submission": ["title", "severity", "state"] },
  "sort": ["severity-asc"],
  "page": { "limit": 50 }
}
```

Write tools take a [JSON:API](https://jsonapi.org/format/) document in `data`:

```json
{
  "id": "SUBMISSION_UUID",
  "data": { "type": "submission", "attributes": { "state": "triaged" } }
}
```

The server retries rate-limited requests, and retries reads after a gateway error. It never repeats a write that may already have been applied.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tools come from `src/catalog/`, which is generated from Bugcrowd's OpenAPI specs. Do not edit them by hand. To move to a new API version, run the generator and review the diff:

```sh
cargo run --example gen_catalog -- customer 1.4.1
cargo run --example gen_catalog -- hacker 1.0.0
```

## Upgrading from the Python version

Version 0.2 replaces the Python server. The environment variables are unchanged, but the tools are not compatible:

- Tools have new names. For example, `get_programs` is now `list_programs`, and `post_submissions` is now `create_submission`.
- Tools for endpoints that are not in the current API are gone: reports, customer assets, users, external issues, and lists of payments, rewards and target groups.
- Comments and activities are now read per submission, with `list_submission_comments` and `list_submission_activities`.

## License

MIT
