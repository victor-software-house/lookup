//! Output formats for `lookup`: `text`, `json`, and body-only `markdown`.

use std::io::{self, Write as _};

use ctl_core::document::Block;
use ctl_core::format::{Format, FormatName, Formats, JSON, MARKDOWN, Output, Sink};

/// `text`: body with a short header (`url`, `final_url`, `content_type`,
/// `method`, `notes`).
pub const TEXT_FORMAT: FormatName = FormatName::new("text");

/// Static [`TextFormat`] instance registered on [`Formats`].
pub static TEXT: TextFormat = TextFormat;

/// Static [`BodyMarkdownFormat`] instance registered as `markdown` on
/// [`Formats`].
pub static BODY_MARKDOWN: BodyMarkdownFormat = BodyMarkdownFormat;

/// Builds the [`Formats`] registry for `lookup` (`text`, `json`, `markdown`),
/// defaulting to `text` on both terminals and pipes.
#[must_use]
pub fn formats() -> Formats {
    Formats::builtin()
        .remove(FormatName::PRETTY)
        .remove(FormatName::TSV)
        .remove(FormatName::CSV)
        .add(&TEXT)
        .add(&JSON)
        .add(&BODY_MARKDOWN)
        .terminal_default(TEXT_FORMAT)
        .piped_default(TEXT_FORMAT)
}

/// Human-readable text output: header fields followed by the body.
#[derive(Clone, Copy, Debug)]
pub struct TextFormat;

impl Format for TextFormat {
    fn name(&self) -> FormatName {
        TEXT_FORMAT
    }

    fn about(&self) -> &'static str {
        "Body with a short header (URL, final URL, content type, method, notes)"
    }

    fn machine(&self) -> bool {
        false
    }

    fn write(&self, output: &Output<'_>, sink: &mut Sink<'_>) -> io::Result<()> {
        let rendered = sink.render(output.document());
        sink.write_all(rendered.as_bytes())
    }
}

/// Machine-friendly Markdown output: writes the verbatim body alone for piping
/// into another tool, falling back to ctl-core's Markdown document renderer
/// when a command has no verbatim body.
#[derive(Clone, Copy, Debug)]
pub struct BodyMarkdownFormat;

impl Format for BodyMarkdownFormat {
    fn name(&self) -> FormatName {
        FormatName::MARKDOWN
    }

    fn about(&self) -> &'static str {
        "Body markdown alone, for piping into another tool"
    }

    fn write(&self, output: &Output<'_>, sink: &mut Sink<'_>) -> io::Result<()> {
        let document = output.document();
        let verbatim = document.blocks().iter().find_map(|block| {
            if let Block::Verbatim(text) = block {
                Some(text.as_str())
            } else {
                None
            }
        });
        if let Some(body) = verbatim {
            sink.write_all(body.as_bytes())?;
            if !body.ends_with('\n') {
                sink.write_all(b"\n")?;
            }
            return Ok(());
        }
        MARKDOWN.write(output, sink)
    }
}
