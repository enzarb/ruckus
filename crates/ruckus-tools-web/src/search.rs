use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ruckus_core::{Result, RuckusError, Tool, ToolContext, ToolDefinition, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    pub max_results: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    pub source: String,
}

#[async_trait]
pub trait SearchProvider: Send + Sync {
    fn name(&self) -> &str;
    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>>;
}

/// Brave Web Search API provider (`https://api.search.brave.com/res/v1/web/search`).
pub struct BraveSearchProvider {
    client: reqwest::Client,
    api_key: String,
    endpoint: String,
}

impl BraveSearchProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_endpoint(api_key, "https://api.search.brave.com/res/v1/web/search")
    }

    pub fn with_endpoint(api_key: impl Into<String>, endpoint: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        Self {
            client,
            api_key: api_key.into(),
            endpoint: endpoint.into(),
        }
    }
}

#[async_trait]
impl SearchProvider for BraveSearchProvider {
    fn name(&self) -> &str {
        "brave"
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>> {
        let resp = self
            .client
            .get(&self.endpoint)
            .header("Accept", "application/json")
            .header("X-Subscription-Token", &self.api_key)
            .query(&[
                ("q", query.query.as_str()),
                ("count", &query.max_results.clamp(1, 20).to_string()),
            ])
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(RuckusError::Tool {
                tool: "web_search".to_string(),
                message: format!("Brave Search HTTP {status}: {body}"),
            });
        }

        let payload: Value = resp.json().await?;
        let items = payload
            .pointer("/web/results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        Ok(items
            .into_iter()
            .take(query.max_results)
            .map(|item| SearchResult {
                title: item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                url: item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                snippet: item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                published_at: item
                    .get("age")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                source: "brave".to_string(),
            })
            .collect())
    }
}

/// Tavily Search API provider (`https://api.tavily.com/search`).
pub struct TavilySearchProvider {
    client: reqwest::Client,
    api_key: String,
    endpoint: String,
}

impl TavilySearchProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_endpoint(api_key, "https://api.tavily.com/search")
    }

    pub fn with_endpoint(api_key: impl Into<String>, endpoint: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        Self {
            client,
            api_key: api_key.into(),
            endpoint: endpoint.into(),
        }
    }
}

#[async_trait]
impl SearchProvider for TavilySearchProvider {
    fn name(&self) -> &str {
        "tavily"
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>> {
        let resp = self
            .client
            .post(&self.endpoint)
            .json(&json!({
                "api_key": self.api_key,
                "query": query.query,
                "max_results": query.max_results.clamp(1, 20),
                "search_depth": "basic"
            }))
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(RuckusError::Tool {
                tool: "web_search".to_string(),
                message: format!("Tavily Search HTTP {status}: {body}"),
            });
        }

        let payload: Value = resp.json().await?;
        let items = payload
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        Ok(items
            .into_iter()
            .take(query.max_results)
            .map(|item| SearchResult {
                title: item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                url: item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                snippet: item
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                published_at: item
                    .get("published_date")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                source: "tavily".to_string(),
            })
            .collect())
    }
}

/// Self-hosted SearXNG JSON API provider (`{base_url}/search?format=json`).
pub struct SearxngSearchProvider {
    client: reqwest::Client,
    base_url: String,
}

impl SearxngSearchProvider {
    pub fn new(base_url: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("reqwest client");
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }
}

#[async_trait]
impl SearchProvider for SearxngSearchProvider {
    fn name(&self) -> &str {
        "searxng"
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>> {
        let endpoint = format!("{}/search", self.base_url);
        let resp = self
            .client
            .get(&endpoint)
            .query(&[("q", query.query.as_str()), ("format", "json")])
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(RuckusError::Tool {
                tool: "web_search".to_string(),
                message: format!("SearXNG HTTP {status}: {body}"),
            });
        }

        let payload: Value = resp.json().await?;
        let items = payload
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        Ok(items
            .into_iter()
            .take(query.max_results)
            .map(|item| SearchResult {
                title: item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                url: item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                snippet: item
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                published_at: item
                    .get("publishedDate")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                source: "searxng".to_string(),
            })
            .collect())
    }
}

/// Chains multiple search providers, falling back if a provider fails or returns no results.
pub struct FallbackSearchProvider {
    providers: Vec<Arc<dyn SearchProvider>>,
}

impl FallbackSearchProvider {
    pub fn new(providers: Vec<Arc<dyn SearchProvider>>) -> Self {
        Self { providers }
    }
}

#[async_trait]
impl SearchProvider for FallbackSearchProvider {
    fn name(&self) -> &str {
        "fallback"
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>> {
        let mut errors = Vec::new();
        for p in &self.providers {
            match p.search(query).await {
                Ok(results) if !results.is_empty() => return Ok(results),
                Ok(_) => errors.push(format!("{}: no results", p.name())),
                Err(e) => errors.push(format!("{}: {e}", p.name())),
            }
        }
        Err(RuckusError::Tool {
            tool: "web_search".to_string(),
            message: format!("All search providers failed: {}", errors.join("; ")),
        })
    }
}

pub fn build_search_provider_from_env() -> Option<Arc<dyn SearchProvider>> {
    let mut providers: Vec<Arc<dyn SearchProvider>> = Vec::new();
    if let Ok(key) = std::env::var("TAVILY_API_KEY")
        && !key.is_empty()
    {
        providers.push(Arc::new(TavilySearchProvider::new(key)));
    }
    if let Ok(key) = std::env::var("BRAVE_API_KEY")
        && !key.is_empty()
    {
        providers.push(Arc::new(BraveSearchProvider::new(key)));
    }
    if let Ok(url) = std::env::var("SEARXNG_URL")
        && !url.is_empty()
    {
        providers.push(Arc::new(SearxngSearchProvider::new(url)));
    }
    match providers.len() {
        0 => None,
        1 => Some(providers.remove(0)),
        _ => Some(Arc::new(FallbackSearchProvider::new(providers))),
    }
}

pub struct WebSearchTool {
    provider: Arc<dyn SearchProvider>,
}

impl WebSearchTool {
    pub fn new(provider: Arc<dyn SearchProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_search".to_string(),
            description: "Search the web using configured search providers (Brave, Tavily, SearXNG).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 20, "description": "Maximum number of results (default 5)" }
                },
                "required": ["query"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "web_search".to_string(),
                message: "missing 'query'".to_string(),
            })?
            .to_string();
        let max_results = args
            .get("max_results")
            .and_then(|v| v.as_u64())
            .unwrap_or(5) as usize;

        let results = self
            .provider
            .search(&SearchQuery { query, max_results })
            .await?;

        let formatted = if results.is_empty() {
            "No results found.".to_string()
        } else {
            results
                .iter()
                .enumerate()
                .map(|(i, r)| format!("{}. [{}]({})\n   {}", i + 1, r.title, r.url, r.snippet))
                .collect::<Vec<_>>()
                .join("\n\n")
        };

        Ok(ToolOutput::ok_with_metadata(
            formatted,
            serde_json::to_value(&results)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeProvider {
        name: &'static str,
        fail: bool,
    }

    #[async_trait]
    impl SearchProvider for FakeProvider {
        fn name(&self) -> &str {
            self.name
        }

        async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>> {
            if self.fail {
                return Err(RuckusError::Tool {
                    tool: "web_search".to_string(),
                    message: "boom".to_string(),
                });
            }
            Ok(vec![SearchResult {
                title: format!("Result for {}", query.query),
                url: "https://example.com".to_string(),
                snippet: "Example snippet".to_string(),
                published_at: None,
                source: self.name.to_string(),
            }])
        }
    }

    #[tokio::test]
    async fn fallback_provider_uses_second_on_failure() {
        let fb = FallbackSearchProvider::new(vec![
            Arc::new(FakeProvider {
                name: "primary",
                fail: true,
            }),
            Arc::new(FakeProvider {
                name: "secondary",
                fail: false,
            }),
        ]);

        let res = fb
            .search(&SearchQuery {
                query: "rust acp".to_string(),
                max_results: 3,
            })
            .await
            .unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].source, "secondary");
    }
}
