//! Bounded LRU session page store for `lookup-mcp` (`LKP-011`).
//!
//! Stores full fetched pages in memory capped by `max_session_pages` and
//! `max_session_bytes` so MCP `fetch` calls return compact UTF-8 slices while
//! `lookup-page://<id>` resources and `offset` continuations avoid re-fetching.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use lookup_core::fetch::FetchResult;

/// One page retained in an MCP session's bounded LRU store.
#[derive(Clone, Debug)]
pub struct StoredPage {
    /// Stable session-scoped page identifier (`p1`, `p2`, ...).
    pub id: String,
    /// Resource URI (`lookup-page://<id>`).
    pub uri: String,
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
        let uri = format!("lookup-page://{id}");
        let bytes = result.body.len() + result.url.len() + result.final_url.len();
        let retained = bytes <= self.max_bytes;
        let entry = StoredPage {
            id: id.clone(),
            uri,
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

    /// Retrieves a stored page by `id` (or `lookup-page://<id>` URI) and marks
    /// it most recently used.
    #[must_use]
    pub fn get(&self, id_or_uri: &str) -> Option<StoredPage> {
        let id = id_or_uri
            .strip_prefix("lookup-page://")
            .unwrap_or(id_or_uri);
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let page = state.pages.get(id)?.clone();
        if let Some(pos) = state.order.iter().position(|item| item == id) {
            state.order.remove(pos);
            state.order.push_back(id.to_owned());
        }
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
