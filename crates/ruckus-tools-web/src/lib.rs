pub mod fetch;
pub mod search;

use std::sync::Arc;

use ruckus_core::ToolRegistry;

pub use fetch::{WebFetchConfig, WebFetchTool, html_to_markdown};
pub use search::{
    BraveSearchProvider, FallbackSearchProvider, SearchProvider, SearchQuery, SearchResult,
    SearxngSearchProvider, TavilySearchProvider, WebSearchTool, build_search_provider_from_env,
};

#[derive(Debug, Clone)]
pub struct WebToolsConfig {
    pub fetch_enabled: bool,
    pub search_enabled: bool,
    pub fetch: WebFetchConfig,
    pub provider_order: Vec<String>,
    pub brave_api_key: Option<String>,
    pub tavily_api_key: Option<String>,
    pub searxng_base_url: Option<String>,
}

impl Default for WebToolsConfig {
    fn default() -> Self {
        Self {
            fetch_enabled: true,
            search_enabled: true,
            fetch: WebFetchConfig::default(),
            provider_order: vec![
                "tavily".to_string(),
                "brave".to_string(),
                "searxng".to_string(),
            ],
            brave_api_key: None,
            tavily_api_key: None,
            searxng_base_url: None,
        }
    }
}

pub fn register_web_tools(registry: &ToolRegistry, config: WebToolsConfig) {
    if config.fetch_enabled {
        registry.register(WebFetchTool::new(config.fetch));
    }

    if !config.search_enabled {
        return;
    }

    let order = if config.provider_order.is_empty() {
        vec![
            "tavily".to_string(),
            "brave".to_string(),
            "searxng".to_string(),
        ]
    } else {
        config.provider_order
    };

    let mut providers: Vec<Arc<dyn SearchProvider>> = Vec::new();
    for name in order {
        match name.to_ascii_lowercase().as_str() {
            "tavily" => {
                if let Some(key) = config.tavily_api_key.as_ref().filter(|k| !k.is_empty()) {
                    providers.push(Arc::new(TavilySearchProvider::new(key.clone())));
                }
            }
            "brave" => {
                if let Some(key) = config.brave_api_key.as_ref().filter(|k| !k.is_empty()) {
                    providers.push(Arc::new(BraveSearchProvider::new(key.clone())));
                }
            }
            "searxng" => {
                if let Some(url) = config.searxng_base_url.as_ref().filter(|u| !u.is_empty()) {
                    providers.push(Arc::new(SearxngSearchProvider::new(url.clone())));
                }
            }
            _ => {}
        }
    }

    if !providers.is_empty() {
        let provider: Arc<dyn SearchProvider> = if providers.len() == 1 {
            providers.remove(0)
        } else {
            Arc::new(FallbackSearchProvider::new(providers))
        };
        registry.register(WebSearchTool::new(provider));
    }
}
