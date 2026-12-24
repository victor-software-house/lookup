//! Bounded LRU session resource stores for `lookup-mcp`.
//!
//! Retains:
//! - Full fetched Markdown pages under RFC 3986 `lookup://pages/{id}` URIs
//!   (also accepting legacy `lookup-page://{id}` and bare `{id}` on lookup).
//! - Secret-free structured JSON snapshots of MCP tool calls under
//!   `lookup://artifacts/{id}` URIs capped by `max_session_artifacts` and
//!   `max_session_artifact_bytes`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use lookup_core::fetch::FetchResult;
use rmcp::model::Annotations;
use serde_json::Value;

/// Canonical RFC 3986 URI prefix for retained session pages.
pub const PAGE_URI_PREFIX: &str = "lookup://pages/";

/// Legacy URI prefix still accepted on `page_id` and `resources/read` inputs.
pub const LEGACY_PAGE_URI_PREFIX: &str = "lookup-page://";

/// Canonical RFC 3986 URI prefix for retained session JSON call artifacts.
pub const ARTIFACT_URI_PREFIX: &str = "lookup://artifacts/";

fn now_rfc3339() -> String {
    Annotations::default()
        .with_timestamp_now()
        .last_modified
        .unwrap_or_default()
}

/// One page retained in an MCP session's bounded LRU store.
#[derive(Clone, Debug)]
pub struct StoredPage {
    /// Stable session-scoped page identifier (`p1`, `p2`, ...).
    pub id: String,
    /// Canonical RFC 3986 resource URI (`lookup://pages/<id>`).
    pub uri: String,
    /// RFC 3339 UTC timestamp recorded when this page was stored.
    pub created_at: String,
    /// Full fetch result.
    pub result: FetchResult,
    /// Approximate UTF-8 byte footprint.
    pub bytes: usize,
    /// Whether the page fit within `max_bytes` and was retained in the store.
    pub retained: bool,
}

/// One paginated slice returned from [`SessionPageStore::slice_body`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSlice {
    /// Sliced UTF-8 text segment.
    pub text: String,
    /// Starting character offset of this slice.
    pub offset: usize,
    /// Total character length of the full stored body.
    pub total_chars: usize,
    /// Next character offset when more content remains, or `None` at the end.
    pub next_offset: Option<usize>,
}

/// Thread-safe bounded LRU page store for one `lookup-mcp` server session.
#[derive(Debug)]
pub struct SessionPageStore {
    max_pages: usize,
    max_bytes: usize,
    inner: Mutex<StoreState>,
}

#[derive(Debug, Default)]
struct StoreState {
    next_id: u64,
    total_bytes: usize,
    order: VecDeque<String>,
    pages: HashMap<String, StoredPage>,
}

impl SessionPageStore {
    /// Creates an empty session store enforcing `max_pages` and `max_bytes`.
    #[must_use]
    pub fn new(max_pages: usize, max_bytes: usize) -> Self {
        Self {
            max_pages: max_pages.max(1),
            max_bytes: max_bytes.max(1),
            inner: Mutex::new(StoreState::default()),
        }
    }

    /// Inserts `result` into the session store, evicting the least recently
    /// used entries when `max_pages` or `max_bytes` would be exceeded.
    ///
    /// A single page larger than `max_bytes` is still returned to the caller
    /// with an ID, without evicting the rest of the store past its cap (it is
    /// not retained in memory).
    #[must_use]
    pub fn insert(&self, result: FetchResult) -> StoredPage {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.next_id = state.next_id.saturating_add(1);
        let id = format!("p{}", state.next_id);
        let uri = format!("{PAGE_URI_PREFIX}{id}");
        let created_at = now_rfc3339();
        let bytes = result.body.len() + result.url.len() + result.final_url.len();
        let retained = bytes <= self.max_bytes;
        let entry = StoredPage {
            id: id.clone(),
            uri,
            created_at,
            result,
            bytes,
            retained,
        };
        if !retained {
            return entry;
        }
        while state.pages.len() >= self.max_pages
            || state.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            if let Some(removed) = state.pages.remove(&oldest) {
                state.total_bytes = state.total_bytes.saturating_sub(removed.bytes);
            }
        }
        state.total_bytes = state.total_bytes.saturating_add(bytes);
        state.order.push_back(id.clone());
        state.pages.insert(id, entry.clone());
        entry
    }

    /// Retrieves a stored page by `id`, `lookup://pages/<id>`, or legacy
    /// `lookup-page://<id>` URI and marks it most recently used.
    #[must_use]
    pub fn get(&self, id_or_uri: &str) -> Option<StoredPage> {
        let id = id_or_uri
            .strip_prefix(PAGE_URI_PREFIX)
            .or_else(|| id_or_uri.strip_prefix(LEGACY_PAGE_URI_PREFIX))
            .unwrap_or(id_or_uri);
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let page = state.pages.get(id)?.clone();
        if let Some(pos) = state.order.iter().position(|item| item == id) {
            state.order.remove(pos);
            state.order.push_back(id.to_owned());
        }
        drop(state);
        Some(page)
    }

    /// Lists all currently retained pages ordered from newest to oldest.
    #[must_use]
    pub fn list(&self) -> Vec<StoredPage> {
        let state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .order
            .iter()
            .rev()
            .filter_map(|id| state.pages.get(id).cloned())
            .collect()
    }

    /// Current total retained bytes across stored pages.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total_bytes
    }

    /// Slices `body` safely on Unicode scalar boundaries from `offset` for at
    /// most `length` characters.
    #[must_use]
    pub fn slice_body(body: &str, offset: usize, length: usize) -> PageSlice {
        let total_chars = body.chars().count();
        let clamped_offset = offset.min(total_chars);
        let take = length.max(1);
        let text: String = body.chars().skip(clamped_offset).take(take).collect();
        let end = clamped_offset.saturating_add(text.chars().count());
        let next_offset = (end < total_chars).then_some(end);
        PageSlice {
            text,
            offset: clamped_offset,
            total_chars,
            next_offset,
        }
    }

    /// Resolves the slice character length from optional `length` or exclusive
    /// `until` end offset, bounded to `1..=max_chars`.
    ///
    /// # Errors
    ///
    /// Returns an error message when both `length` and `until` are supplied, or
    /// when `until <= offset`.
    pub fn resolve_slice_length(
        offset: usize,
        length: Option<usize>,
        until: Option<usize>,
        default_chars: usize,
        max_chars: usize,
    ) -> Result<usize, String> {
        let bound = max_chars.max(1);
        if length.is_some() && until.is_some() {
            return Err("provide either `length` or `until`, not both".to_owned());
        }
        if let Some(end) = until {
            if end <= offset {
                return Err(format!(
                    "`until` ({end}) must be greater than `offset` ({offset})"
                ));
            }
            return Ok(end.saturating_sub(offset).clamp(1, bound));
        }
        Ok(length.unwrap_or(default_chars).clamp(1, bound))
    }
}

/// Lightweight metadata view of a retained session artifact used when
/// listing MCP resources without cloning the JSON payload.
#[derive(Clone, Debug)]
pub struct ArtifactMeta {
    /// Stable session-scoped artifact identifier (`a1`, `a2`, ...).
    pub id: String,
    /// Canonical RFC 3986 resource URI (`lookup://artifacts/<id>`).
    pub uri: String,
    /// MCP tool name that produced this artifact.
    pub tool: String,
    /// Short human-readable title describing the call.
    pub title: String,
    /// RFC 3339 UTC timestamp recorded when this artifact was stored.
    pub created_at: String,
    /// UTF-8 byte footprint of the serialized JSON payload.
    pub bytes: usize,
}

/// One secret-free structured JSON snapshot retained for inspection via
/// `lookup://artifacts/<id>`.
#[derive(Clone, Debug)]
pub struct StoredArtifact {
    /// Stable session-scoped artifact identifier (`a1`, `a2`, ...).
    pub id: String,
    /// Canonical RFC 3986 resource URI (`lookup://artifacts/<id>`).
    pub uri: String,
    /// MCP tool name that produced this artifact.
    pub tool: String,
    /// Short human-readable title describing the call.
    pub title: String,
    /// RFC 3339 UTC timestamp recorded when this artifact was stored.
    pub created_at: String,
    /// Serialized JSON payload (always free of credentials or headers).
    pub json: String,
    /// UTF-8 byte footprint of `json`.
    pub bytes: usize,
    /// Whether the artifact fit within `max_bytes` and was retained.
    pub retained: bool,
}

impl StoredArtifact {
    /// Clones only the resource metadata fields without copying `json`.
    #[must_use]
    pub fn meta(&self) -> ArtifactMeta {
        ArtifactMeta {
            id: self.id.clone(),
            uri: self.uri.clone(),
            tool: self.tool.clone(),
            title: self.title.clone(),
            created_at: self.created_at.clone(),
            bytes: self.bytes,
        }
    }
}

/// Thread-safe bounded LRU artifact store for one `lookup-mcp` server session.
#[derive(Debug)]
pub struct SessionArtifactStore {
    enabled: bool,
    max_artifacts: usize,
    max_bytes: usize,
    inner: Mutex<ArtifactStoreState>,
}

#[derive(Debug, Default)]
struct ArtifactStoreState {
    next_id: u64,
    total_bytes: usize,
    order: VecDeque<String>,
    artifacts: HashMap<String, StoredArtifact>,
}

impl SessionArtifactStore {
    /// Creates an enabled bounded session artifact store.
    #[must_use]
    pub fn new(max_artifacts: usize, max_bytes: usize) -> Self {
        Self {
            enabled: true,
            max_artifacts: max_artifacts.max(1),
            max_bytes: max_bytes.max(1),
            inner: Mutex::new(ArtifactStoreState::default()),
        }
    }

    /// Creates a disabled artifact store that retains nothing.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            max_artifacts: 1,
            max_bytes: 1,
            inner: Mutex::new(ArtifactStoreState::default()),
        }
    }

    /// Returns whether artifact retention is enabled for this session.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Serializes `payload` as formatted JSON and stores it when enabled and
    /// within `max_bytes`, evicting the least recently used artifacts as
    /// needed.
    #[must_use]
    pub fn insert(
        &self,
        tool: &str,
        title: impl Into<String>,
        payload: &Value,
    ) -> Option<StoredArtifact> {
        if !self.enabled {
            return None;
        }
        let json = serde_json::to_string_pretty(payload).ok()?;
        let bytes = json.len();
        let retained = bytes <= self.max_bytes;
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.next_id = state.next_id.saturating_add(1);
        let id = format!("a{}", state.next_id);
        let uri = format!("{ARTIFACT_URI_PREFIX}{id}");
        let entry = StoredArtifact {
            id: id.clone(),
            uri,
            tool: tool.to_owned(),
            title: title.into(),
            created_at: now_rfc3339(),
            json,
            bytes,
            retained,
        };
        if !retained {
            return Some(entry);
        }
        while state.artifacts.len() >= self.max_artifacts
            || state.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            if let Some(removed) = state.artifacts.remove(&oldest) {
                state.total_bytes = state.total_bytes.saturating_sub(removed.bytes);
            }
        }
        state.total_bytes = state.total_bytes.saturating_add(bytes);
        state.order.push_back(id.clone());
        state.artifacts.insert(id, entry.clone());
        drop(state);
        Some(entry)
    }

    /// Retrieves a retained artifact by `id` or `lookup://artifacts/<id>` URI
    /// and marks it most recently used.
    #[must_use]
    pub fn get(&self, id_or_uri: &str) -> Option<StoredArtifact> {
        let id = id_or_uri
            .strip_prefix(ARTIFACT_URI_PREFIX)
            .unwrap_or(id_or_uri);
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let artifact = state.artifacts.get(id)?.clone();
        if let Some(pos) = state.order.iter().position(|item| item == id) {
            state.order.remove(pos);
            state.order.push_back(id.to_owned());
        }
        drop(state);
        Some(artifact)
    }

    /// Lists metadata for all currently retained artifacts ordered from newest
    /// to oldest without copying serialized JSON bodies.
    #[must_use]
    pub fn list(&self) -> Vec<ArtifactMeta> {
        let state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .order
            .iter()
            .rev()
            .filter_map(|id| state.artifacts.get(id).map(StoredArtifact::meta))
            .collect()
    }

    /// Current total retained bytes across stored artifacts.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total_bytes
    }
}
