use std::{fs, path::Path};

use anyhow::Result;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct RepoRouterConfig {
    pub routes: Vec<RepoRoute>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoRoute {
    pub label: Option<String>,
    pub chat_id: Option<String>,
    pub repo_path: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub default: bool,
}

#[derive(Clone)]
pub struct RepoRouter {
    config: RepoRouterConfig,
}

impl RepoRouter {
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        let config = toml::from_str::<RepoRouterConfig>(&raw)?;
        Ok(Self { config })
    }

    pub fn routes(&self) -> &[RepoRoute] {
        &self.config.routes
    }

    pub fn resolve(&self, chat_id: &str, transcript: &str) -> Option<&RepoRoute> {
        let transcript_lower = transcript.to_lowercase();

        self.config
            .routes
            .iter()
            .filter(|route| {
                route
                    .chat_id
                    .as_deref()
                    .is_none_or(|value| value == chat_id)
            })
            .max_by_key(|route| score_route(route, &transcript_lower))
            .filter(|route| score_route(route, &transcript_lower) > 0)
            .or_else(|| self.config.routes.iter().find(|route| route.default))
    }
}

fn score_route(route: &RepoRoute, transcript_lower: &str) -> usize {
    let mut score = 0;
    if route.chat_id.is_some() {
        score += 100;
    }

    for keyword in &route.keywords {
        if transcript_lower.contains(&keyword.to_lowercase()) {
            score += 10;
        }
    }

    if route.default {
        score += 1;
    }

    score
}

#[cfg(test)]
mod tests {
    use super::{RepoRoute, score_route};

    #[test]
    fn prefers_keyword_matches() {
        let route = RepoRoute {
            label: None,
            chat_id: Some("chat".to_string()),
            repo_path: "repo".to_string(),
            keywords: vec!["支付".to_string()],
            default: false,
        };

        assert!(score_route(&route, "支付失败 bug") > score_route(&route, "普通讨论"));
    }
}
