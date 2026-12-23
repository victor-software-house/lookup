//! Progressive `SKILL.md` declaration and command catalog metadata for
//! `lookup`.

use ctl_core::catalog::{CommandHints, CommandMeta, ErrorKindDoc, Exposure};
use ctl_core::prelude::*;

use crate::cli::Cli;

/// Builds the three-tier progressive skill document served by `lookup skill`.
#[must_use]
pub(crate) fn doc() -> SkillDoc {
    SkillDoc::new()
        .description(const {
            SkillDescription::from_static(
                "Search, fetch, scrape, crawl, map, answer, and evaluate web content from the terminal, trying free sources first. Use when reading documentation pages as Markdown, searching the web, running cited answers or typed decisions, or managing lookup auth, cache, daemon, and MCP.",
            )
        })
        .license("MIT")
        .compatibility(
            "Requires `lookup` on PATH; optional paid provider keys via `lookup auth` or environment variables.",
        )
        .allowed_tool("Bash(lookup:*)")
        .section(
            "Routing rules",
            doc! {
                ul {
                    li {
                        code { "lookup fetch" } " and " code { "lookup map" }
                        " try free sources first (" code { "llms.txt" }
                        ", content negotiation, HTML readability, and site handlers) before any paid fallback."
                    }
                    li {
                        "Pass " code { "--no-paid" }
                        " to forbid paid providers. A request with no free path fails and names the missing step."
                    }
                    li {
                        "Every result reports " code { "method" }
                        " in text and JSON output so you can verify whether a free or paid source answered."
                    }
                    li {
                        "Prefer " code { "--format markdown" }
                        " when piping page content into another tool, or " code { "--json" }
                        " for structured output (never contains ANSI escapes)."
                    }
                    li { "Secrets never appear in stdout, stderr, logs, or cache keys." }
                }
            },
        )
        .commands_slot()
        .example(
            "Fetch a page as clean Markdown (free sources first)",
            "lookup fetch https://docs.rs/clap --format markdown",
        )
        .example(
            "Search the web and emit structured JSON",
            r#"lookup search "rust clap subcommand examples" --json"#,
        )
        .example(
            "Get a cited web answer",
            r#"lookup answer "How does cargo workspace inheritance work?""#,
        )
        .example(
            "Synthesize a deep research brief with Exa",
            r#"lookup synthesize "Rust async runtime comparison""#,
        )
        .example(
            "Discover site URLs via llms.txt and sitemap",
            "lookup map https://docs.rs/clap --no-paid --json",
        )
        .example(
            "Check configured paid providers without printing keys",
            "lookup auth status --json",
        )
        .topic(providers_topic())
        .topic(auth_topic())
        .topic(decisions_topic())
        .topic(config_topic())
}

fn providers_topic() -> SkillTopic {
    SkillTopic::new(
        const { TopicSlug::from_static("providers") },
        "Free-first fetch order, paid fallbacks, search modes, and highlights",
        doc! {
            section("Free-first fetch order") {
                p {
                    code { "lookup fetch <url>" }
                    " probes free paths first: direct Markdown content negotiation ("
                    code { "Accept: text/markdown" } "), host " code { "llms.txt" }
                    " / site handlers, and HTML-to-Markdown readability extraction."
                }
            }
            section("Paid fallbacks and explicit providers") {
                ul {
                    li {
                        strong { "Fetch fallbacks" } " (default order " code { "exa" } ", "
                        code { "perplexity" } "; optional " code { "firecrawl" } ", "
                        code { "parallel" } "): override once with " code { "--provider <name>" }
                        " or skip all with " code { "--no-paid" } "."
                    }
                    li {
                        strong { "Search" } " (" code { "lookup search <query>" }
                        "): default order is " code { "exa" } " (" code { "lite" } "), "
                        code { "perplexity" } " (" code { "fast" } "), then free "
                        code { "duckduckgo" } " HTML. Optional " code { "parallel" }
                        " is supported via " code { "--provider parallel" } " or config."
                    }
                    li {
                        strong { "Deep synthesis" } " (" code { "lookup synthesize <query>" }
                        "): runs Exa " code { "deep" } " (or " code { "--type auto" }
                        ") and supports " code { "--additional-query" }
                        " (up to 10 variants) and inline " code { "--decision" } "."
                    }
                    li {
                        strong { "Cited answers" } " (" code { "lookup answer <question>" }
                        "): default order is " code { "perplexity" } " Agent, then "
                        code { "exa" } " " code { "/answer" } "."
                    }
                    li {
                        strong { "Subpages and highlights" } ": use "
                        code { "lookup fetch <url> --subpages <n>" }
                        " for depth-1 child fetches, or "
                        code { "--highlights-query <prompt>" }
                        " (mutually exclusive with " code { "--subpages" }
                        ") for focused passages."
                    }
                }
            }
        },
    )
    .alias("routing")
    .keyword("exa")
    .keyword("perplexity")
    .keyword("firecrawl")
    .keyword("parallel")
    .keyword("duckduckgo")
}

fn auth_topic() -> SkillTopic {
    SkillTopic::new(
        const { TopicSlug::from_static("auth") },
        "Storing and checking paid provider API keys in the OS keystore or env",
        doc! {
            section("Supported providers and environment variables") {
                table {
                    head { "Provider", code("Keystore name"), code("Environment variable") }
                    row { "Exa", "exa", "EXA_API_KEY" }
                    row { "Perplexity", "perplexity", "PERPLEXITY_API_KEY" }
                    row { "Firecrawl", "firecrawl", "FIRECRAWL_API_KEY" }
                    row { "Parallel", "parallel", "PARALLEL_API_KEY" }
                    row { "TypeSafe", "typesafe", "TYPESAFE_API_KEY" }
                }
            }
            section("Safe credential management") {
                ul {
                    li {
                        "Inspect status without printing secrets: "
                        code { "lookup auth status --json" } "."
                    }
                    li {
                        "Store a key in the native OS keystore via stdin (never pass secrets as CLI arguments):"
                        code("sh") { r#"printf '%s' "$EXA_API_KEY" | lookup auth set exa"# }
                    }
                    li {
                        "Remove a stored key: " code { "lookup auth delete <provider>" } "."
                    }
                }
            }
        },
    )
    .alias("credentials")
    .alias("keys")
    .keyword("keystore")
    .keyword("secret")
    .keyword("token")
}

fn decisions_topic() -> SkillTopic {
    SkillTopic::new(
        const { TopicSlug::from_static("decisions") },
        "Typed System-1 decisions (noul, choice, score) and short/long routes",
        doc! {
            section("Typed decision questions") {
                p {
                    code { "lookup decide" }
                    " evaluates System-1 questions over inline text, a file, stdin, or a fetched URL."
                }
                ul {
                    li {
                        code { "noul:QUESTION" } " — calibrated yes/no probability ("
                        code { "unsettled" } " band configurable)."
                    }
                    li {
                        code { "choice:A|B|C:QUESTION" } " — selects one discrete choice."
                    }
                    li {
                        code { "score:QUESTION" } " — numeric score on a calibrated scale."
                    }
                }
            }
            section("Routing and inline usage") {
                ul {
                    li {
                        "Short context (" code { "<= 96 KiB" } ") routes to "
                        code { "typesafe" } " (" code { "jev-latest" } "), then "
                        code { "perplexity" } " (" code { "pplx-decider-flash-latest" } ")."
                    }
                    li {
                        "Long context (" code { "> 96 KiB" } ") routes to "
                        code { "perplexity" } " (" code { "pplx-decider-latest" }
                        "), then optional " code { "typesafe" } "."
                    }
                    li {
                        "Attach decisions directly to " code { "lookup fetch" } " or "
                        code { "lookup search" } " via repeatable "
                        code { "--decide <spec>" } " (standalone decider) or "
                        code { "--decision <spec>" } " (Exa inline)."
                    }
                }
            }
        },
    )
    .alias("decide")
    .keyword("typesafe")
    .keyword("noul")
    .keyword("choice")
    .keyword("score")
}

fn config_topic() -> SkillTopic {
    SkillTopic::new(
        const { TopicSlug::from_static("config") },
        "TOML configuration, disk cache, background daemon, and stdio MCP server",
        doc! {
            section("Configuration file") {
                p {
                    code { "lookup" } " reads TOML from "
                    code { "$XDG_CONFIG_HOME/lookup/config.toml" } " (or "
                    code { "~/.config/lookup/config.toml" } "). Override the path with "
                    code { "--config <PATH>" } " or " code { "LOOKUP_CONFIG" }
                    ". Unknown keys fail fast at load time."
                }
            }
            section("Cache and daemon") {
                ul {
                    li {
                        "Inspect or clean the on-disk " code { "unixd-cache" } " store with "
                        code { "lookup cache path" } ", " code { "lookup cache prune" } ", and "
                        code { "lookup cache clear" } "."
                    }
                    li {
                        "Bypass the cache for one run with " code { "--no-cache" }
                        ", or force re-fetch and update with " code { "--refresh" } "."
                    }
                    li {
                        "Manage the optional socket-activated background daemon with "
                        code { "lookup daemon status|run|install|uninstall" } "."
                    }
                }
            }
            section("Embedded MCP server") {
                p {
                    "Run " code { "lookup mcp" } " to serve " code { "fetch" } ", "
                    code { "search" } ", " code { "synthesize" } ", " code { "answer" } ", "
                    code { "decide" } ", " code { "map" } ", and " code { "crawl" }
                    " over stdio MCP. Tune output windows with "
                    code { "--default-read-chars" } ", " code { "--max-read-chars" }
                    ", or disable artifact snapshots with " code { "--no-artifacts" } "."
                }
            }
        },
    )
    .alias("cache")
    .alias("daemon")
    .alias("mcp")
    .keyword("toml")
    .keyword("socket")
}

/// Registers behavioral hints and common error kinds on the `lookup` command
/// catalog so `lookup describe` and `lookup skill` report accurate metadata.
#[must_use]
pub(crate) fn configure_meta(app: App<Cli>) -> App<Cli> {
    let network_read = CommandHints::new().read_only().idempotent().open_world();
    let local_read = CommandHints::new().read_only().idempotent();
    let invalid_config = ErrorKindDoc::new(
        "invalid_config",
        1,
        "TOML config failed to load or validate",
    );
    let auth_error = ErrorKindDoc::new("auth_error", 1, "OS keystore operation failed");
    let cache_error = ErrorKindDoc::new("cache_error", 1, "Local cache operation failed");

    app.command_meta(
        CommandMeta::new(["fetch"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["map"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["crawl"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["search"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["synthesize"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["answer"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["decide"])
            .hints(network_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["auth", "status"])
            .hints(local_read)
            .error(invalid_config.clone()),
    )
    .command_meta(
        CommandMeta::new(["auth", "set"])
            .hints(CommandHints::new().idempotent())
            .error(auth_error.clone()),
    )
    .command_meta(
        CommandMeta::new(["auth", "delete"])
            .hints(CommandHints::new().destructive().idempotent())
            .error(auth_error),
    )
    .command_meta(
        CommandMeta::new(["cache", "path"])
            .hints(local_read)
            .error(cache_error.clone()),
    )
    .command_meta(
        CommandMeta::new(["cache", "prune"])
            .hints(CommandHints::new().destructive().idempotent())
            .error(cache_error.clone()),
    )
    .command_meta(
        CommandMeta::new(["cache", "clear"])
            .hints(CommandHints::new().destructive().idempotent())
            .error(cache_error),
    )
    .command_meta(
        CommandMeta::new(["mcp"])
            .expose(Exposure::default().hide_from_mcp())
            .error(invalid_config),
    )
}
