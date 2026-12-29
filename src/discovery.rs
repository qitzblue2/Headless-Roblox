//! Read-only experience and server lookup. Needs no sign-in.
//!
//! Finding a server does not mean RCC can connect to it; see `session`.

use serde::Deserialize;

use crate::http::{ApiError, Http};

#[derive(Clone)]
pub struct Discovery {
    http: Http,
    apis: String,
    games: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Experience {
    #[serde(alias = "universeId")]
    pub id: u64,
    pub root_place_id: u64,
    pub name: String,
    #[serde(alias = "playerCount", default)]
    pub playing: u64,
    #[serde(default)]
    pub max_players: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: String,
    pub max_players: u32,
    /// Absent for a server that is still starting.
    #[serde(default)]
    pub playing: u32,
    #[serde(default)]
    pub ping: Option<u32>,
}

impl Server {
    pub fn free(&self) -> u32 {
        self.max_players.saturating_sub(self.playing)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerFilter {
    pub min_players: Option<u32>,
    pub max_players: Option<u32>,
    pub min_free: Option<u32>,
    pub ascending: bool,
}

impl ServerFilter {
    pub fn accepts(&self, server: &Server) -> bool {
        self.min_players.is_none_or(|n| server.playing >= n)
            && self.max_players.is_none_or(|n| server.playing <= n)
            && self.min_free.is_none_or(|n| server.free() >= n)
    }
}

pub struct ServerPage {
    pub servers: Vec<Server>,
    pub next: Option<String>,
}

impl Discovery {
    pub fn new(http: Http, apis: &str, games: &str) -> Self {
        Self { http, apis: apis.into(), games: games.into() }
    }

    pub async fn universe_of(&self, place: u64) -> Result<u64, ApiError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            universe_id: Option<u64>,
        }
        let url = format!("{}/universes/v1/places/{place}/universe", self.apis);
        let reply: Reply = self.http.json(self.http.client().get(url)).await?;
        reply.universe_id.ok_or(ApiError::NotFound)
    }

    pub async fn experience(&self, universe: u64) -> Result<Experience, ApiError> {
        #[derive(Deserialize)]
        struct Reply {
            data: Vec<Experience>,
        }
        let request =
            self.http.client().get(format!("{}/v1/games", self.games)).query(&[("universeIds", universe)]);
        let reply: Reply = self.http.json(request).await?;
        reply.data.into_iter().next().ok_or(ApiError::NotFound)
    }

    pub async fn search(&self, text: &str) -> Result<Vec<Experience>, ApiError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            search_results: Vec<Group>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Group {
            content_group_type: String,
            #[serde(default)]
            contents: Vec<serde_json::Value>,
        }
        let request = self.http.client().get(format!("{}/search-api/omni-search", self.apis)).query(&[
            ("searchQuery", text),
            ("pageType", "all"),
            ("sessionId", "0"),
        ]);
        let reply: Reply = self.http.json(request).await?;
        Ok(reply
            .search_results
            .into_iter()
            .filter(|g| g.content_group_type == "Game")
            .flat_map(|g| g.contents)
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect())
    }

    /// One page of up to 100 servers, before filtering.
    pub async fn servers(
        &self,
        place: u64,
        filter: &ServerFilter,
        cursor: Option<&str>,
    ) -> Result<ServerPage, ApiError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            next_page_cursor: Option<String>,
            data: Vec<Server>,
        }
        let order = if filter.ascending { "Asc" } else { "Desc" };
        let exclude_full = filter.min_free.is_some_and(|n| n > 0);
        let mut request = self
            .http
            .client()
            .get(format!("{}/v1/games/{place}/servers/Public", self.games))
            .query(&[("limit", "100"), ("sortOrder", order)])
            .query(&[("excludeFullGames", exclude_full)]);
        if let Some(cursor) = cursor {
            request = request.query(&[("cursor", cursor)]);
        }
        let reply: Reply = self.http.json(request).await?;
        Ok(ServerPage {
            servers: reply.data.into_iter().filter(|s| filter.accepts(s)).collect(),
            next: reply.next_page_cursor.filter(|c| !c.is_empty()),
        })
    }
}
