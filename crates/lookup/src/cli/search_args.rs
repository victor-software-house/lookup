//! Shared and provider-specific Clap argument groups flattened into
//! `lookup search` and `lookup synthesize`.

use ctl_core::prelude::*;
use lookup_core::{
    config::FirecrawlSearchLane,
    firecrawl_search::{FirecrawlSearchCategory, FirecrawlSearchSource},
    search::{ExaCategory, PerplexityRecency},
};

/// Shared domain and date filter flags flattened into `search` and
/// `synthesize`.
#[derive(Debug, Args)]
pub struct SearchFilterArgs {
    /// Maximum number of hits to return (1 to 20).
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=20))]
    pub limit: u64,
    /// Restrict results to one or more domains.
    #[arg(long = "include-domain")]
    pub include_domains: Vec<String>,
    /// Exclude results from one or more domains.
    #[arg(long = "exclude-domain")]
    pub exclude_domains: Vec<String>,
    /// Inclusive lower bound on publication date (`YYYY-MM-DD`).
    #[arg(long)]
    pub since: Option<String>,
    /// Inclusive upper bound on publication date (`YYYY-MM-DD`; Exa and
    /// Perplexity).
    #[arg(long)]
    pub until: Option<String>,
}

/// Shared Exa query-expansion, category, schema, and inline decision flags
/// flattened into `search` and `synthesize`.
#[derive(Debug, Args)]
pub struct ExaExpansionArgs {
    /// Extra query variants (up to 10; repeatable; Exa deep modes auto-route
    /// to `deep` when `--type` is omitted; also forwarded as Parallel
    /// `search_queries`).
    #[arg(long = "additional-query")]
    pub additional_queries: Vec<String>,
    /// Exa category filter (`company`, `publication`, `news`, `personal-site`,
    /// `financial-report`, `people`; Exa only).
    #[arg(long = "exa-category")]
    pub exa_category: Option<ExaCategory>,
    /// Custom JSON object `outputSchema` for Exa synthesis (enforces `<= 8`
    /// properties, depth `<= 5`, and no `format` key; Exa only).
    #[arg(long = "output-schema")]
    pub output_schema: Option<String>,
    /// Inclusive lower bound on Exa crawl date (`YYYY-MM-DD`; Exa only).
    #[arg(long = "crawled-since")]
    pub crawled_since: Option<String>,
    /// Inclusive upper bound on Exa crawl date (`YYYY-MM-DD`; Exa only).
    #[arg(long = "crawled-until")]
    pub crawled_until: Option<String>,
    /// Optional system prompt steering Exa deep search synthesis (Exa only).
    #[arg(long = "system-prompt")]
    pub system_prompt: Option<String>,
    /// Attach an Exa Decisions question (`[NAME=]QUESTION`, `noul:`, `choice:`,
    /// `score:`, or JSON; repeatable; Exa only).
    #[arg(long = "decision")]
    pub decisions: Vec<String>,
}

/// Perplexity-specific search filters flattened into `lookup search`.
#[derive(Debug, Args)]
pub struct PerplexitySearchArgs {
    /// Perplexity recency window (`hour`, `day`, `week`, `month`, `year`;
    /// Perplexity only).
    #[arg(long = "recency")]
    pub recency: Option<PerplexityRecency>,
    /// ISO-639-1 language code filter (repeatable; Perplexity only).
    #[arg(long = "lang")]
    pub languages: Vec<String>,
    /// ISO-3166-1 alpha-2 country code filter (for example `US`; Perplexity
    /// only).
    #[arg(long = "country")]
    pub country: Option<String>,
    /// Inclusive lower bound on page last-updated date (`YYYY-MM-DD`;
    /// Perplexity only).
    #[arg(long = "updated-since")]
    pub updated_since: Option<String>,
    /// Inclusive upper bound on page last-updated date (`YYYY-MM-DD`;
    /// Perplexity only).
    #[arg(long = "updated-until")]
    pub updated_until: Option<String>,
}

/// Firecrawl-specific search, Alexandria discovery, and vertical flags
/// flattened into `lookup search`.
#[derive(Debug, Args)]
pub struct FirecrawlSearchArgs {
    /// Firecrawl search sources (`web`, `news`, `images`, `papers`,
    /// `alexandria`; repeatable; Firecrawl only).
    #[arg(long = "source")]
    pub sources: Vec<FirecrawlSearchSource>,
    /// Firecrawl category filters (`developer`, `gov`, `research`, `pdf`;
    /// repeatable; Firecrawl only).
    #[arg(long = "category")]
    pub categories: Vec<FirecrawlSearchCategory>,
    /// Firecrawl search lane (`instant` or `ultra`; Firecrawl only).
    #[arg(long = "lane")]
    pub lane: Option<FirecrawlSearchLane>,
    /// Include 0-credit Alexandria tool contracts matched by returned web
    /// result domains (Firecrawl only).
    #[arg(long = "domain-tools")]
    pub domain_tools: bool,
    /// Restrict Firecrawl `/search/gov` to one jurisdiction (for example `us`
    /// or `us-ca`; Firecrawl only).
    #[arg(long = "gov-jurisdiction")]
    pub gov_jurisdiction: Option<String>,
    /// Restrict Firecrawl `/search/gov` to one `CourtListener` court ID (for
    /// example `scotus`; Firecrawl only).
    #[arg(long = "gov-court")]
    pub gov_court: Option<String>,
    /// Filter Firecrawl `/search/research/papers` by author substring
    /// (repeatable; Firecrawl only).
    #[arg(long = "paper-author")]
    pub paper_authors: Vec<String>,
    /// Filter Firecrawl `/search/research/papers` by arXiv category (for
    /// example `cs.LG`; repeatable; Firecrawl only).
    #[arg(long = "paper-category")]
    pub paper_categories: Vec<String>,
}
