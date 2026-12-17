use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use ruckus_core::{Result, RuckusError, Tool, ToolContext, ToolDefinition, ToolOutput};
use scraper::{ElementRef, Html, Node, Selector};
use serde_json::{Value, json};
use url::Url;

#[derive(Debug, Clone)]
pub struct WebFetchConfig {
    pub timeout_secs: u64,
    pub max_bytes: usize,
    pub user_agent: String,
    pub allow_private_ips: bool,
}

impl Default for WebFetchConfig {
    fn default() -> Self {
        Self {
            timeout_secs: 20,
            max_bytes: 2 * 1024 * 1024,
            user_agent: "RuckusAgent/0.1 (+https://ruck.io)".to_string(),
            allow_private_ips: false,
        }
    }
}

pub struct WebFetchTool {
    client: reqwest::Client,
    config: WebFetchConfig,
}

impl WebFetchTool {
    pub fn new(config: WebFetchConfig) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            .user_agent(config.user_agent.clone())
            .build()
            .expect("failed to construct reqwest client");
        Self { client, config }
    }

    async fn validate_url(&self, raw: &str) -> Result<Url> {
        let parsed = Url::parse(raw).map_err(|e| RuckusError::Tool {
            tool: "web_fetch".to_string(),
            message: format!("invalid URL '{raw}': {e}"),
        })?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(RuckusError::Tool {
                    tool: "web_fetch".to_string(),
                    message: format!("unsupported URL scheme '{other}'"),
                });
            }
        }
        if !self.config.allow_private_ips {
            let host = parsed.host_str().ok_or_else(|| RuckusError::Tool {
                tool: "web_fetch".to_string(),
                message: "URL missing host".to_string(),
            })?;
            if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") {
                return Err(RuckusError::Tool {
                    tool: "web_fetch".to_string(),
                    message: format!("blocked private/local host '{host}'"),
                });
            }
            if let Ok(ip) = host.parse::<IpAddr>()
                && is_private_ip(ip)
            {
                return Err(RuckusError::Tool {
                    tool: "web_fetch".to_string(),
                    message: format!("blocked private IP '{ip}'"),
                });
            }
            let port = parsed.port_or_known_default().unwrap_or(80);
            if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
                for addr in addrs {
                    if is_private_ip(addr.ip()) {
                        return Err(RuckusError::Tool {
                            tool: "web_fetch".to_string(),
                            message: format!("host '{host}' resolved to private IP '{}'", addr.ip()),
                        });
                    }
                }
            }
        }
        Ok(parsed)
    }
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_fetch".to_string(),
            description: "Fetch a web page or HTTP resource and convert HTML to clean Markdown.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTP or HTTPS URL to fetch" },
                    "max_chars": { "type": "integer", "minimum": 100, "description": "Max output characters (default 20000)" }
                },
                "required": ["url"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let raw_url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "web_fetch".to_string(),
                message: "missing 'url'".to_string(),
            })?;
        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(20_000) as usize;

        let url = self.validate_url(raw_url).await?;
        let resp = self.client.get(url.clone()).send().await?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let bytes = resp.bytes().await?;
        if bytes.len() > self.config.max_bytes {
            return Ok(ToolOutput::err(format!(
                "Response from '{url}' exceeded max size ({} > {} bytes)",
                bytes.len(),
                self.config.max_bytes
            )));
        }

        let body_text = String::from_utf8_lossy(&bytes).to_string();
        if !status.is_success() {
            return Ok(ToolOutput::err(format!(
                "HTTP {status} fetching '{url}': {}",
                truncate_chars(&body_text, 1000)
            )));
        }

        let rendered = if content_type.contains("text/html") || body_text.trim_start().starts_with('<') {
            html_to_markdown(&body_text)
        } else {
            body_text
        };

        Ok(ToolOutput::ok_with_metadata(
            truncate_chars(&rendered, max_chars),
            json!({
                "url": url.as_str(),
                "status": status.as_u16(),
                "content_type": content_type,
            }),
        ))
    }
}

/// Convert an HTML document into clean, readable Markdown.
pub fn html_to_markdown(html: &str) -> String {
    let doc = Html::parse_document(html);
    let mut out = String::new();

    if let Ok(title_sel) = Selector::parse("title")
        && let Some(title_el) = doc.select(&title_sel).next()
    {
        let title = collapse_ws(&title_el.text().collect::<String>());
        if !title.is_empty() {
            out.push_str("# ");
            out.push_str(&title);
            out.push_str("\n\n");
        }
    }

    let body_sel = Selector::parse("main, article, body").unwrap();
    if let Some(root) = doc.select(&body_sel).next() {
        render_element(root, &mut out, false);
    } else {
        out.push_str(&collapse_ws(&doc.root_element().text().collect::<String>()));
    }

    normalize_blank_lines(&out)
}

fn render_element(el: ElementRef<'_>, out: &mut String, in_pre: bool) {
    let tag = el.value().name();
    if matches!(
        tag,
        "script" | "style" | "noscript" | "svg" | "nav" | "footer" | "template" | "iframe"
    ) {
        return;
    }

    match tag {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag[1..].parse::<usize>().unwrap_or(2);
            out.push_str("\n\n");
            out.push_str(&"#".repeat(level));
            out.push(' ');
            render_children(el, out, false);
            out.push_str("\n\n");
        }
        "p" => {
            out.push_str("\n\n");
            render_children(el, out, false);
            out.push_str("\n\n");
        }
        "br" => out.push('\n'),
        "li" => {
            out.push_str("\n- ");
            render_children(el, out, false);
        }
        "blockquote" => {
            out.push_str("\n\n> ");
            render_children(el, out, false);
            out.push_str("\n\n");
        }
        "pre" => {
            out.push_str("\n\n```\n");
            render_children(el, out, true);
            out.push_str("\n```\n\n");
        }
        "code" if !in_pre => {
            out.push('`');
            render_children(el, out, true);
            out.push('`');
        }
        "a" => {
            let text = collapse_ws(&el.text().collect::<String>());
            if let Some(href) = el.value().attr("href")
                && !text.is_empty()
            {
                out.push_str(&format!("[{text}]({href})"));
                return;
            }
            render_children(el, out, in_pre);
        }
        _ => render_children(el, out, in_pre),
    }
}

fn render_children(el: ElementRef<'_>, out: &mut String, in_pre: bool) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                if in_pre {
                    out.push_str(t);
                } else {
                    let collapsed = collapse_ws(t);
                    if !collapsed.is_empty() {
                        if !out.is_empty()
                            && !out.ends_with(['\n', ' ', '(', '[', '`'])
                        {
                            out.push(' ');
                        }
                        out.push_str(&collapsed);
                    }
                }
            }
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    render_element(child_el, out, in_pre);
                }
            }
            _ => {}
        }
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_blank_lines(s: &str) -> String {
    let mut lines = Vec::new();
    let mut blanks = 0;
    for line in s.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blanks += 1;
            if blanks <= 1 {
                lines.push("");
            }
        } else {
            blanks = 0;
            lines.push(trimmed);
        }
    }
    lines.join("\n").trim().to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let truncated: String = s.chars().take(max_chars).collect();
    format!("{truncated}\n\n[truncated]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_html_and_strips_scripts() {
        let html = r#"
            <html>
              <head><title>Ruckus Docs</title><style>body{color:red}</style></head>
              <body>
                <nav>Skip Nav</nav>
                <main>
                  <h2>Getting Started</h2>
                  <p>Visit <a href="https://ruck.io">Ruck</a> for info.</p>
                  <script>alert('xss')</script>
                  <ul><li>Fast</li><li>Safe</li></ul>
                </main>
              </body>
            </html>
        "#;
        let md = html_to_markdown(html);
        assert!(md.contains("# Ruckus Docs"));
        assert!(md.contains("## Getting Started"));
        assert!(md.contains("[Ruck](https://ruck.io)"));
        assert!(md.contains("- Fast"));
        assert!(!md.contains("alert"));
        assert!(!md.contains("Skip Nav"));
    }
}
