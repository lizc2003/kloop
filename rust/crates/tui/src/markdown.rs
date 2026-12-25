//! Markdown → ratatui lines for assistant messages (plan 38 slice 1).
//!
//! `pulldown-cmark` drives a small block/inline walker that emits styled
//! [`Line`]s: headings, emphasis, inline code, ordered/unordered lists, block
//! quotes, box-drawing tables, and indented code blocks. Fenced code blocks that
//! name a supported language are syntax-highlighted with `synoptic` (plan 38
//! slice 7, 关键决定 2): a tight styles.md-safe palette — see [`token_style`].
//!
//! Emphasis carries real weight (plan 114): a bold span is the brand accent, so
//! a conclusion the model marked up stands out from the prose it sits in, while
//! code spans stay one quiet colour and never outshine it.
//!
//! Streaming ([`StreamCache::assistant_stream`]) renders the part of the stream that ends on
//! a stable boundary (a blank line, a closed code fence, or the start of the
//! last block) as markdown and the still-forming tail raw, so a half-written
//! table never reflows mid-stream; a
//! stream that ends inside an open code fence renders whole, the code showing
//! as it is written. Alongside the lines it reports how many of them are
//! settled — rendered exactly as the finished message will render them — which
//! is what lets the viewport freeze a long answer into scrollback line by line
//! while it is still arriving (plan 215).
//!
//! That count rests on one property of [`markdown_lines`]: a boundary means the
//! same thing in a prefix as in the whole. So nothing may reach back across a
//! blank line and change what is above it — which is why a list's spacing
//! follows the blank lines in the source around each item, not whether the list
//! as a whole is loose: one blank line late in a list turns all of it loose, and
//! items already in scrollback would then need gaps they were frozen without.

use pulldown_cmark::Alignment;
use pulldown_cmark::CodeBlockKind;
use pulldown_cmark::Event;
use pulldown_cmark::HeadingLevel;
use pulldown_cmark::Options;
use pulldown_cmark::Parser;
use pulldown_cmark::Tag;
use pulldown_cmark::TagEnd;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;

use crate::render::BRAND;
use crate::text_layout::display_width;
use crate::text_layout::wrap;

/// Code (inline spans and fenced blocks) carries a foreground only. A filled
/// grey chip behind every span made dense technical prose read as a wall of
/// blocks — the `30s`/`status=0` noise outweighed the sentence's conclusion
/// (plan 114) — and the same fill padded each fence into a ragged rectangle.
const CODE_FG: Color = Color::Cyan;
const DIM: Style = Style::new().add_modifier(Modifier::DIM);
/// Fenced blocks are set off by an indent instead of that fill.
const CODE_INDENT: &str = "  ";
/// A thematic break (`---`) is a short left-aligned dash run, not a full-width
/// line. A review with four findings writes four of them, and full-width rules
/// at that density read as a stack of bars; short ones separate without
/// shouting, and they stay clearly distinct from the full-width rule that closes
/// a turn.
const RULE_WIDTH: usize = 16;
/// Bullets by nesting depth. A single `•` at every level flattened the nesting
/// the model wrote; `-` and `·` keep the levels apart the way cc/codex do.
const BULLETS: [&str; 3] = ["• ", "- ", "· "];
/// Tab stop for code blocks — passed to synoptic (which expands tabs) and used
/// to expand tabs in the unhighlighted path, so both keep indentation.
const TAB_WIDTH: usize = 4;

/// One character carrying the inline style it was emitted with. The inline
/// builder accumulates these, then wraps them into [`Line`]s at width.
type Chars = Vec<(char, Style)>;

// Parser runs on this thread. A frame must not parse the same tail more than
// once (plan 263), and a test asserts that by counting them; thread-local so
// parallel tests cannot see each other's parses.
#[cfg(test)]
thread_local! {
    static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Take and reset this thread's markdown parser count.
#[cfg(test)]
pub(crate) fn take_parse_count() -> usize {
    PARSES.with(|count| count.replace(0))
}

/// How long [`stream_cut`] takes: outside an open fence it runs the parser over
/// the whole text too, which [`take_parse_count`] does not see (plan 331).
#[cfg(test)]
pub(crate) fn time_stream_cut(text: &str) -> std::time::Duration {
    let began = std::time::Instant::now();
    std::hint::black_box(stream_cut(text));
    began.elapsed()
}

/// Render a complete (finalized) markdown string to styled lines. Used for a
/// sealed assistant cell — everything is stable, so the whole text is parsed.
pub fn markdown_lines(md: &str, width: usize) -> Vec<Line<'static>> {
    render_markdown(md, Renderer::new(width.max(1)))
}

/// `markdown_lines(md, width).len()` without the syntax highlighting, which is
/// most of what a long code block costs and never changes where a line breaks.
fn markdown_line_count(md: &str, width: usize) -> usize {
    let mut renderer = Renderer::new(width.max(1));
    renderer.highlight = false;
    render_markdown(md, renderer).len()
}

fn render_markdown(md: &str, mut r: Renderer) -> Vec<Line<'static>> {
    #[cfg(test)]
    PARSES.with(|count| count.set(count.get() + 1));
    let normalized = normalize_nested_fences(md);
    for (ev, range) in Parser::new_ext(&normalized, parser_options()).into_offset_iter() {
        // Table rows and cells, inline tags and text leave it alone: a table or
        // code block reads it at its end tag, and must see its own start's.
        let opens_block = matches!(
            ev,
            Event::Rule
                | Event::Start(
                    Tag::Paragraph
                        | Tag::Heading { .. }
                        | Tag::BlockQuote(_)
                        | Tag::CodeBlock(_)
                        | Tag::List(_)
                        | Tag::Item
                        | Tag::Table(_)
                        | Tag::HtmlBlock
                )
        );
        if opens_block {
            r.blank_before = line_above_is_blank(&normalized, range.start);
        }
        r.event(ev);
    }
    r.finish();
    r.out
}

fn parser_options() -> Options {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts
}

/// Whether the source line above the one holding `offset` is blank. Quote
/// markers count as blank, so `>` on its own line separates like an empty one.
fn line_above_is_blank(src: &str, offset: usize) -> bool {
    let Some(line_start) = src[..offset].rfind('\n') else {
        return false;
    };
    let above = &src[..line_start];
    let above = &above[above.rfind('\n').map_or(0, |i| i + 1)..];
    above.chars().all(|c| c == '>' || c.is_whitespace())
}

/// [`StreamCache::assistant_stream`] with nothing cached.
#[cfg(test)]
pub fn assistant_stream(text: &str, width: usize) -> (Vec<Line<'static>>, usize) {
    StreamCache::default().assistant_stream(text, width)
}

/// The last markdown parse of a streaming answer (plan 331). Its input repeats
/// far more often than the answer changes: the part above the cut stays put
/// until the cut moves, and the repaint after a commit draws the text the frame
/// already drew. Keyed by the parsed text itself, so nothing has to invalidate
/// it; one slot, because one answer streams at a time.
#[derive(Debug, Default)]
pub struct StreamCache {
    width: usize,
    text: String,
    lines: Vec<Line<'static>>,
    settled: usize,
}

impl StreamCache {
    /// Give back the source and lines held for an answer that is no longer
    /// streaming: the slot outlives the session, and nothing else empties it.
    pub(crate) fn release(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub(crate) fn holds_nothing(&self) -> bool {
        self.text.capacity() == 0 && self.lines.capacity() == 0
    }

    /// `markdown_lines(text, width)`, and how many of those lines
    /// `text[..complete]` accounts for.
    fn parsed(&mut self, text: &str, complete: usize, width: usize) -> (Vec<Line<'static>>, usize) {
        // `complete` needs no place in the key: it is the end of the text's last
        // whole line, or all of a text that ends on one.
        if self.width != width || self.text != text {
            self.lines = markdown_lines(text, width);
            self.settled = if complete == text.len() {
                self.lines.len()
            } else {
                markdown_line_count(&text[..complete], width)
            };
            self.width = width;
            text.clone_into(&mut self.text);
        }
        (self.lines.clone(), self.settled)
    }

    /// Render a still-streaming assistant message, and say how many of the lines
    /// are settled: `markdown_lines` of the finished message — whatever it turns
    /// out to be — starts with exactly these lines, styles included. The viewport
    /// may freeze those into scrollback while the rest is still arriving (plan 215).
    ///
    /// Up to the last safe boundary the text is markdown and settled; the forming
    /// tail is shown raw so it cannot reflow, and settles once a boundary passes
    /// it — at the latest when the next block starts, so a tight list settles item
    /// by item. A stream ending inside an open code fence renders whole — code
    /// does not reflow, so every complete line of it is settled as soon as it
    /// arrives. The cut is recomputed from the text each frame; the cache only spares
    /// repeating the same parse, and never changes the result.
    pub fn assistant_stream(&mut self, text: &str, width: usize) -> (Vec<Line<'static>>, usize) {
        let width = width.max(1);
        match stream_cut(text) {
            StreamCut::Split(split) => {
                let (mut lines, settled) = self.parsed(&text[..split], split, width);
                // The tail is whatever has arrived since the last stable boundary.
                // Show it as plain wrapped text; it becomes markdown once it
                // stabilizes. It is set off where the source sets it off — after a
                // blank line or a closed fence, not under the list item above it.
                let tail = text[split..].trim_matches('\n');
                if !tail.is_empty() {
                    let above = line_before(text, split);
                    if !lines.is_empty()
                        && (above.trim().is_empty() || parse_fence_line(above).is_some())
                    {
                        lines.push(Line::default());
                    }
                    lines.extend(wrap(tail, width).into_iter().map(Line::from));
                }
                (lines, settled)
            }
            StreamCut::OpenFence { complete } => self.parsed(text, complete, width),
            // Nothing stable yet: the whole message is still forming, show it raw.
            // What the slot holds is an earlier answer's.
            StreamCut::Raw => {
                self.release();
                let lines = wrap(text.trim_matches('\n'), width)
                    .into_iter()
                    .map(Line::from)
                    .collect();
                (lines, 0)
            }
        }
    }
}

/// Accumulates markdown events into styled lines. Block elements push their
/// wrapped content onto `out`; inline elements build `inline` until a block
/// boundary flushes it.
struct Renderer {
    width: usize,
    out: Vec<Line<'static>>,
    /// The inline content of the current block (or the current table cell).
    inline: Chars,
    /// Active inline styles (Strong/Emphasis/Link/…); the effective style is
    /// their fold. A stack so nested emphasis composes.
    styles: Vec<Style>,
    /// Continuation prefix per open block level (list-item indent, quote bar).
    /// A wrapped block's non-first lines all carry this; the first line swaps
    /// the innermost level for `marker` when one is pending.
    prefix: Vec<Span<'static>>,
    /// The first-line marker (bullet / ordinal) for the innermost list item,
    /// consumed by the next flush so only that line shows it.
    marker: Option<Span<'static>>,
    /// Open list levels; `Some(n)` is an ordered list's next ordinal.
    lists: Vec<Option<u64>>,
    /// Items opened so far at each list level, so a list can tell its first
    /// item (which needs no gap above it) from the rest.
    list_items: Vec<u64>,
    /// The open list items, innermost last.
    items: Vec<OpenItem>,
    quote_depth: usize,
    /// Whether the source line above the block being opened is blank — the one
    /// thing the gaps inside a list follow. Local by design: the looseness
    /// pulldown reports is a property of the whole list, and can change when an
    /// item far below arrives (see the module doc).
    blank_before: bool,
    /// Whether any top-level block has been emitted, so the next one is
    /// preceded by a blank separator (blocks nested in lists/quotes are tight).
    blocks_emitted: bool,
    /// The fenced code block currently open (raw text accumulates here, not as
    /// inline styled chars).
    code: Option<String>,
    /// Destinations of the open links, so the URL can follow the link text —
    /// a terminal cannot click it, and dropping it loses the address entirely.
    link_urls: Vec<String>,
    /// The open code block's info string (its language, e.g. `rust`), used to
    /// pick a syntax highlighter at flush (plan 38 slice 7). None for an
    /// indented block or a bare fence.
    code_lang: Option<String>,
    /// The table currently open.
    table: Option<TableAcc>,
    /// Off when only the line count is wanted ([`markdown_line_count`]).
    highlight: bool,
}

/// One open list item: where its content starts in `out`, and the quote depth
/// it was opened at — a block inside a quote inside the item belongs to the
/// quote, which stays tight.
struct OpenItem {
    start: usize,
    quotes: usize,
}

/// A table under construction: alignments from the `Table` tag, the header
/// cells, then body rows. Cells are the inline styled chars of each `TableCell`.
struct TableAcc {
    aligns: Vec<Alignment>,
    head: Vec<Chars>,
    rows: Vec<Vec<Chars>>,
    in_head: bool,
    row: Vec<Chars>,
}

impl Renderer {
    fn new(width: usize) -> Self {
        Self {
            width,
            out: Vec::new(),
            inline: Vec::new(),
            styles: Vec::new(),
            prefix: Vec::new(),
            marker: None,
            lists: Vec::new(),
            list_items: Vec::new(),
            items: Vec::new(),
            quote_depth: 0,
            blank_before: false,
            blocks_emitted: false,
            link_urls: Vec::new(),
            code: None,
            code_lang: None,
            table: None,
            highlight: true,
        }
    }

    /// The folded effective style of the active inline stack.
    fn eff(&self) -> Style {
        let mut s = Style::default();
        for st in &self.styles {
            s = s.patch(*st);
        }
        s
    }

    /// Column width available to content after the current block prefix.
    fn content_width(&self) -> usize {
        let used: usize = self.prefix.iter().map(span_width).sum();
        self.width.saturating_sub(used).max(1)
    }

    /// Whether the inline buffer already ends with `text` — an autolink whose
    /// visible text is its own URL.
    fn inline_ends_with(&self, text: &str) -> bool {
        let tail: String = self
            .inline
            .iter()
            .rev()
            .take(text.chars().count())
            .map(|(c, _)| *c)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        tail == text
    }

    fn push_str(&mut self, s: &str, style: Style) {
        for c in s.chars() {
            self.inline.push((c, style));
        }
    }

    fn event(&mut self, ev: Event) {
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                if let Some(buf) = &mut self.code {
                    buf.push_str(&t);
                    return;
                }
                let st = self.eff();
                self.push_str(&t, st);
            }
            Event::Code(t) => {
                let st = self.eff().patch(Style::new().fg(CODE_FG));
                self.push_str(&t, st);
            }
            // A soft line break (single newline in the source) reflows as a
            // space; the wrapper re-breaks at width. A hard break forces a line.
            Event::SoftBreak => self.inline.push((' ', Style::default())),
            Event::HardBreak => self.inline.push(('\n', Style::default())),
            Event::Rule => {
                self.flush_para();
                self.block_gap();
                let w = RULE_WIDTH.min(self.content_width());
                self.out.push(prefixed(
                    &self.prefix,
                    vec![Span::styled("─".repeat(w), DIM)],
                ));
                self.blocks_emitted = true;
            }
            Event::TaskListMarker(done) => {
                let st = self.eff();
                self.push_str(if done { "[x] " } else { "[ ] " }, st);
            }
            // Raw HTML in assistant markdown is rare; show it dim rather than
            // dropping it, so a stray tag is at least visible.
            Event::Html(h) | Event::InlineHtml(h) => {
                if self.code.is_some() {
                    return;
                }
                let text = h.trim_end_matches('\n').to_string();
                let st = self.eff().patch(DIM);
                self.push_str(&text, st);
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            // A paragraph sitting directly under an item marker is the item's
            // first line; any gap above it was the item's to open.
            Tag::Paragraph => {
                if self.marker.is_none() {
                    self.block_gap();
                }
            }
            Tag::Heading { level, .. } => {
                self.flush_para();
                self.block_gap();
                self.styles.push(heading_style(level));
            }
            Tag::BlockQuote(_) => {
                self.flush_para();
                self.block_gap();
                self.prefix.push(Span::styled("│ ".to_string(), DIM));
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush_para();
                self.code = Some(String::new());
                self.code_lang = match kind {
                    CodeBlockKind::Fenced(info) => Some(info.to_string()),
                    CodeBlockKind::Indented => None,
                };
            }
            Tag::List(first) => {
                self.flush_para();
                self.block_gap();
                self.lists.push(first);
                self.list_items.push(0);
            }
            Tag::Item => {
                // Items the source set apart with a blank line read apart here
                // too, except the first (the gap before the list covers it).
                if let Some(n) = self.list_items.last_mut() {
                    if *n > 0 && self.blank_before {
                        self.out.push(Line::default());
                    }
                    *n += 1;
                }
                self.items.push(OpenItem {
                    start: self.out.len(),
                    quotes: self.quote_depth,
                });
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last().copied() {
                    Some(Some(n)) => {
                        if let Some(slot) = self.lists.last_mut() {
                            *slot = Some(n + 1);
                        }
                        format!("{n}. ")
                    }
                    _ => BULLETS[depth.min(BULLETS.len() - 1)].to_string(),
                };
                let w = display_width(&marker);
                // The outermost marker carries the accent; nested ones stay dim
                // so depth reads as receding, not as another thing to look at.
                let style = if depth == 0 {
                    Style::new().fg(BRAND)
                } else {
                    DIM
                };
                self.marker = Some(Span::styled(marker, style));
                self.prefix.push(Span::raw(" ".repeat(w)));
            }
            Tag::Emphasis => self
                .styles
                .push(Style::new().add_modifier(Modifier::ITALIC)),
            // Bold is how a model marks its verdict; give it the accent colour
            // so it carries across a screen of prose, not just a weight the
            // terminal may or may not render heavier.
            Tag::Strong => self
                .styles
                .push(Style::new().add_modifier(Modifier::BOLD).fg(BRAND)),
            Tag::Strikethrough => self
                .styles
                .push(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            // A link renders its text underlined and keeps its URL (appended at
            // the end tag). An image has no useful address to show, so its URL
            // is dropped.
            Tag::Link { dest_url, .. } => {
                self.link_urls.push(dest_url.to_string());
                self.styles
                    .push(Style::new().add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { .. } => self
                .styles
                .push(Style::new().add_modifier(Modifier::UNDERLINED)),
            Tag::Table(aligns) => {
                self.flush_para();
                self.table = Some(TableAcc {
                    aligns,
                    head: Vec::new(),
                    rows: Vec::new(),
                    in_head: false,
                    row: Vec::new(),
                });
            }
            Tag::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = true;
                }
                self.inline.clear();
            }
            Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.in_head = false;
                    t.row.clear();
                }
            }
            Tag::TableCell => self.inline.clear(),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush_para(),
            TagEnd::Heading(_) => {
                self.flush_para();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush_para();
                self.prefix.pop();
                self.quote_depth = self.quote_depth.saturating_sub(1);
            }
            TagEnd::CodeBlock => self.flush_code(),
            TagEnd::List(_) => {
                self.lists.pop();
                self.list_items.pop();
            }
            TagEnd::Item => {
                self.flush_para();
                self.prefix.pop();
                self.items.pop();
                self.marker = None;
            }
            TagEnd::Link => {
                self.styles.pop();
                // An autolink's text is already the URL; printing it twice is
                // noise, not information.
                if let Some(url) = self.link_urls.pop()
                    && !url.is_empty()
                    && !self.inline_ends_with(&url)
                {
                    self.push_str(&format!(" ({url})"), DIM);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Image => {
                self.styles.pop();
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.render_table(t);
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(t) = &mut self.table {
                    if t.in_head {
                        t.head.push(cell);
                    } else {
                        t.row.push(cell);
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(&mut self) {
        // A stream that ends mid-paragraph (no trailing block close) still has
        // pending inline; commit it.
        self.flush_para();
    }

    /// The blank line between two blocks. At the top level every pair gets one.
    /// Inside a list only a block the source set off with a blank line gets
    /// one, and only after content the same item already emitted — a gap above
    /// an item's first line would open a hole under its own bullet. Inside a
    /// quote blocks stay tight.
    fn block_gap(&mut self) {
        if !self.blocks_emitted {
            return;
        }
        let nested = !self.lists.is_empty() || self.quote_depth > 0;
        let item_gap = self.blank_before
            && self
                .items
                .last()
                .is_some_and(|item| item.quotes == self.quote_depth && self.out.len() > item.start);
        if !nested || item_gap {
            self.out.push(Line::default());
        }
    }

    /// Wrap and emit the accumulated inline content as a block. The first line
    /// carries the pending list marker (if any); wrapped continuations carry the
    /// plain prefix. A no-op when there is nothing to emit.
    fn flush_para(&mut self) {
        if self.inline.is_empty() && self.marker.is_none() {
            return;
        }
        let chars = std::mem::take(&mut self.inline);
        let content_w = self.content_width();
        let wrapped = wrap_words(&chars, content_w);
        let mut marker = self.marker.take();
        for line_chars in wrapped {
            let prefix = match marker.take() {
                Some(m) => first_prefix(&self.prefix, m),
                None => self.prefix.clone(),
            };
            self.out.push(prefixed(&prefix, coalesce(line_chars)));
        }
        self.blocks_emitted = true;
    }

    /// Emit the open code block: syntax-highlighted source (plan 38 slice 7)
    /// over a dim background, hard-wrapped to the content width and padded to a
    /// clean rectangle. Highlighting runs per source line via `synoptic` when the
    /// fence names a supported language; otherwise the source shows plain.
    fn flush_code(&mut self) {
        let buf = self.code.take().unwrap_or_default();
        let lang = self.code_lang.take().filter(|_| self.highlight);
        let body = buf.strip_suffix('\n').unwrap_or(&buf);
        if body.is_empty() {
            return;
        }
        self.block_gap();
        // Set off by an indent, not by a filled rectangle: a grey slab sized to
        // the longest line drew the eye before the prose explaining it did.
        self.prefix.push(Span::raw(CODE_INDENT.to_string()));
        let avail = self.content_width();
        // One styled `Chars` per source line, then hard-wrap each to width
        // (code never reflows on spaces), preserving per-token styles.
        let frags: Vec<Chars> = highlight_code(body, lang.as_deref())
            .into_iter()
            .flat_map(|line| hard_wrap_chars(&line, avail))
            .collect();
        for frag in frags {
            self.out.push(prefixed(&self.prefix, coalesce(frag)));
        }
        self.prefix.pop();
        self.blocks_emitted = true;
    }

    /// Render a collected table with box-drawing borders. Column widths grow to
    /// fit content, then shrink (widest first) to fit the available width; cells
    /// that still overflow are truncated with `…`.
    fn render_table(&mut self, t: TableAcc) {
        let ncols = t
            .aligns
            .len()
            .max(t.head.len())
            .max(t.rows.iter().map(Vec::len).max().unwrap_or(0));
        if ncols == 0 {
            return;
        }
        self.block_gap();

        let mut colw = vec![0usize; ncols];
        let mut fit = |cells: &[Chars]| {
            for (i, c) in cells.iter().enumerate() {
                colw[i] = colw[i].max(chars_width(c));
            }
        };
        fit(&t.head);
        for row in &t.rows {
            fit(row);
        }

        // Fit within the content width: 1 leading border + per column a border,
        // two padding spaces, and the content (`│ x │ y │` → 3*ncols + 1 chrome).
        let budget = self
            .content_width()
            .saturating_sub(3 * ncols + 1)
            .max(ncols);
        while colw.iter().sum::<usize>() > budget {
            let Some(i) = widest_col(&colw) else { break };
            if colw[i] <= 1 {
                break;
            }
            colw[i] -= 1;
        }

        let prefix = self.prefix.clone();
        self.out
            .push(prefixed(&prefix, vec![border('┌', '┬', '┐', &colw)]));
        if !t.head.is_empty() {
            let line = table_row(&t.head, &colw, &t.aligns, true);
            self.out.push(prefixed(&prefix, line));
            self.out
                .push(prefixed(&prefix, vec![border('├', '┼', '┤', &colw)]));
        }
        for row in &t.rows {
            let line = table_row(row, &colw, &t.aligns, false);
            self.out.push(prefixed(&prefix, line));
        }
        self.out
            .push(prefixed(&prefix, vec![border('└', '┴', '┘', &colw)]));
        self.blocks_emitted = true;
    }
}

fn heading_style(level: HeadingLevel) -> Style {
    // The top two levels carry the accent so a section title outranks the bold
    // spans inside it; deeper ones stay bold-only.
    let base = Style::new().add_modifier(Modifier::BOLD);
    match level {
        HeadingLevel::H1 | HeadingLevel::H2 => base.fg(BRAND),
        _ => base,
    }
}

/// The first-line prefix of a list item: the enclosing levels' indents with the
/// innermost swapped for the bullet/ordinal marker (same display width, so
/// continuation lines line up under the text).
fn first_prefix(prefix: &[Span<'static>], marker: Span<'static>) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = prefix.to_vec();
    match out.last_mut() {
        Some(last) => *last = marker,
        None => out.push(marker),
    }
    out
}

/// Prepend the block prefix to a line's content spans.
fn prefixed(prefix: &[Span<'static>], content: Vec<Span<'static>>) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = prefix.to_vec();
    spans.extend(content);
    Line::from(spans)
}

fn span_width(s: &Span) -> usize {
    display_width(&s.content)
}

/// One grapheme cluster in a [`Chars`] buffer: the chars it spans and the
/// columns it takes. Width is measured on the cluster's own string, never as a
/// per-char sum — a ZWJ family emoji is 2 columns, not 8, and `❤️` is 2, not 1.
/// `text_layout` measures the same unit, which is what keeps markdown's wrapping
/// and the composer's cursor in agreement.
struct Cluster {
    chars: std::ops::Range<usize>,
    width: usize,
}

fn clusters(chars: &Chars) -> Vec<Cluster> {
    if chars.is_empty() {
        return Vec::new();
    }
    let text: String = chars.iter().map(|(c, _)| *c).collect();
    // Where each char starts, plus one past the end: the bridge between
    // grapheme byte ranges and char-index ranges.
    let mut starts = Vec::with_capacity(chars.len() + 1);
    let mut byte = 0;
    for (c, _) in chars {
        starts.push(byte);
        byte += c.len_utf8();
    }
    starts.push(byte);
    text.grapheme_indices(true)
        .map(|(start, grapheme)| Cluster {
            chars: starts.partition_point(|&b| b < start)
                ..starts.partition_point(|&b| b < start + grapheme.len()),
            width: display_width(grapheme),
        })
        .collect()
}

fn chars_width(chars: &Chars) -> usize {
    // Plain text is one column per char and most of a transcript's; only build
    // the string when a cluster could measure differently.
    if chars
        .iter()
        .all(|(c, _)| c.is_ascii() && !c.is_ascii_control())
    {
        return chars.len();
    }
    let text: String = chars.iter().map(|(c, _)| *c).collect();
    display_width(&text)
}

/// Coalesce a wrapped line's styled chars into the minimal run of spans (one
/// per maximal same-style run).
fn coalesce(chars: Chars) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut cur: Option<Style> = None;
    for (c, st) in chars {
        match cur {
            Some(s) if s == st => buf.push(c),
            _ => {
                if let Some(s) = cur {
                    spans.push(Span::styled(std::mem::take(&mut buf), s));
                }
                buf.push(c);
                cur = Some(st);
            }
        }
    }
    if let Some(s) = cur {
        spans.push(Span::styled(buf, s));
    }
    spans
}

/// Word-wrap styled chars to `width` display columns: break at spaces, hard-break
/// words longer than a line, and honour forced newlines (`\n`, from hard breaks).
/// CJK runs have no spaces, so they hard-break per character — matching the
/// transcript's CJK-aware wrapping.
fn wrap_words(chars: &Chars, width: usize) -> Vec<Chars> {
    let width = width.max(1);
    let mut out: Vec<Chars> = Vec::new();
    let mut seg: Chars = Vec::new();
    for &(c, st) in chars {
        if c == '\n' {
            out.extend(wrap_segment(&seg, width));
            seg.clear();
        } else {
            seg.push((c, st));
        }
    }
    out.extend(wrap_segment(&seg, width));
    out
}

/// Wrap one newline-free segment. Always returns at least one (possibly empty)
/// line so a blank paragraph / empty list item still occupies a row.
fn wrap_segment(chars: &Chars, width: usize) -> Vec<Chars> {
    let words = split_words(chars);
    let mut lines: Vec<Chars> = Vec::new();
    let mut cur: Chars = Vec::new();
    let mut cur_w = 0usize;
    for word in words {
        let ww = chars_width(&word);
        if ww > width {
            // A single word longer than a line: flush, then hard-break it.
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            let mut chunk: Chars = Vec::new();
            let mut chunk_w = 0usize;
            for cluster in clusters(&word) {
                if chunk_w + cluster.width > width && !chunk.is_empty() {
                    lines.push(std::mem::take(&mut chunk));
                    chunk_w = 0;
                }
                chunk.extend_from_slice(&word[cluster.chars]);
                chunk_w += cluster.width;
            }
            cur = chunk;
            cur_w = chunk_w;
            continue;
        }
        let sep = usize::from(!cur.is_empty());
        if cur_w + sep + ww > width {
            lines.push(std::mem::take(&mut cur));
            cur = word;
            cur_w = ww;
        } else {
            if sep == 1 {
                // Carry the run's own style across the space when both sides
                // agree, so a bold phrase stays one span; at a style boundary
                // the separator stays plain (an underline must not stretch).
                let style = match (cur.last(), word.first()) {
                    (Some((_, left)), Some((_, right))) if left == right => *left,
                    _ => Style::default(),
                };
                cur.push((' ', style));
                cur_w += 1;
            }
            cur.extend(word);
            cur_w += ww;
        }
    }
    lines.push(cur);
    lines
}

/// Split on ASCII spaces, dropping the spaces (runs collapse to one separator at
/// wrap time). Each word keeps its per-char styles.
fn split_words(chars: &Chars) -> Vec<Chars> {
    let mut words: Vec<Chars> = Vec::new();
    let mut w: Chars = Vec::new();
    for &(c, st) in chars {
        if c == ' ' {
            if !w.is_empty() {
                words.push(std::mem::take(&mut w));
            }
        } else {
            w.push((c, st));
        }
    }
    if !w.is_empty() {
        words.push(w);
    }
    words
}

/// Hard-wrap one source line of styled chars at `width` columns (CJK-aware),
/// breaking purely at the column boundary — code does not reflow on spaces.
/// Always yields at least one (possibly empty) line so a blank line keeps its row.
fn hard_wrap_chars(chars: &Chars, width: usize) -> Vec<Chars> {
    let width = width.max(1);
    let mut lines: Vec<Chars> = Vec::new();
    let mut line: Chars = Vec::new();
    let mut cols = 0usize;
    for cluster in clusters(chars) {
        if cols + cluster.width > width && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            cols = 0;
        }
        line.extend_from_slice(&chars[cluster.chars]);
        cols += cluster.width;
    }
    lines.push(line);
    lines
}

/// Syntax-highlight a code block body into one styled `Chars` per source line.
/// Each char carries its token colour; with no supported language (or a bare
/// fence) every char is plain.
fn highlight_code(body: &str, lang: Option<&str>) -> Vec<Chars> {
    let base = Style::default();
    let lines: Vec<String> = body.split('\n').map(str::to_string).collect();
    let highlighter = lang.and_then(lang_to_ext).map(|ext| {
        let mut h = synoptic::from_extension(ext, TAB_WIDTH).expect("from_extension is total");
        h.run(&lines);
        h
    });
    lines
        .iter()
        .enumerate()
        .map(|(y, raw)| match &highlighter {
            Some(h) => h
                .line(y, raw)
                .into_iter()
                .flat_map(|tok| {
                    let (text, style) = match tok {
                        synoptic::TokOpt::Some(t, kind) => (t, base.patch(token_style(&kind))),
                        synoptic::TokOpt::None(t) => (t, base),
                    };
                    text.chars().map(move |c| (c, style)).collect::<Chars>()
                })
                .collect(),
            // No highlighter: expand tabs to spaces to match synoptic's tab
            // handling (a raw '\t' is zero-width, so ratatui drops it and the
            // indentation vanishes — an unhighlighted block would otherwise lose
            // the indent a highlighted one keeps). Same reason toolrow sanitizes.
            None => raw
                .replace('\t', &" ".repeat(TAB_WIDTH))
                .chars()
                .map(|c| (c, base))
                .collect(),
        })
        .collect()
}

/// Map a synoptic token kind to a styles.md-safe style (plan 38 slice 7). The
/// palette is tight on purpose — cyan for structure, green for strings, magenta
/// for keywords, dim for comments — no yellow/blue/black/white foregrounds that
/// theme unreliably. Magenta does double duty as the brand accent, but inside an
/// indented code block it reads as a keyword, not chrome. Operators and digits
/// stay plain: colouring them lit up every `.`, `/` and `=1` in a shell block.
fn token_style(kind: &str) -> Style {
    match kind {
        "keyword" | "boolean" => Style::new().fg(Color::Magenta),
        "string" => Style::new().fg(Color::Green),
        "comment" => DIM,
        "function" | "struct" | "namespace" | "tag" | "attribute" | "type" | "key" | "header"
        | "heading" => Style::new().fg(Color::Cyan),
        _ => Style::default(),
    }
}

/// Normalize a fence info string (`rust`, `py`, `c++`, `bash,ignore`) to an
/// extension `synoptic::from_extension` recognizes, or `None` to skip
/// highlighting for unknown / bare-fence blocks.
fn lang_to_ext(lang: &str) -> Option<&'static str> {
    let first = lang
        .trim()
        .split([',', ' ', '\t'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(match first.as_str() {
        "rust" | "rs" => "rs",
        "python" | "py" => "py",
        "javascript" | "js" | "node" | "jsx" | "mjs" => "js",
        "typescript" | "ts" | "tsx" => "ts",
        "bash" | "sh" | "shell" | "zsh" | "console" => "sh",
        "c" | "h" => "c",
        "cpp" | "c++" | "cxx" | "cc" | "hpp" => "cpp",
        "csharp" | "cs" => "cs",
        "go" | "golang" => "go",
        "java" => "java",
        "kotlin" | "kt" => "kt",
        "ruby" | "rb" => "rb",
        "php" => "php",
        "swift" => "swift",
        "scala" => "scala",
        "lua" => "lua",
        "haskell" | "hs" => "hs",
        "json" => "json",
        "yaml" | "yml" => "yml",
        "toml" => "toml",
        "css" => "css",
        "html" | "htm" | "xhtml" => "html",
        "xml" => "xml",
        "sql" => "sql",
        "markdown" | "md" => "md",
        "diff" | "patch" => "diff",
        _ => return None,
    })
}

fn widest_col(colw: &[usize]) -> Option<usize> {
    colw.iter()
        .enumerate()
        .max_by_key(|(_, w)| **w)
        .map(|(i, _)| i)
}

/// A table border line (`┌───┬───┐` etc.) spanning `w+2` per column for the pad.
fn border(left: char, mid: char, right: char, colw: &[usize]) -> Span<'static> {
    let mut s = String::new();
    s.push(left);
    for (i, w) in colw.iter().enumerate() {
        s.push_str(&"─".repeat(w + 2));
        s.push(if i + 1 == colw.len() { right } else { mid });
    }
    Span::styled(s, DIM)
}

/// One table row: `│ ` (dim) + aligned/truncated cell + ` ` per column, closed
/// by `│`. Header cells render bold.
fn table_row(
    cells: &[Chars],
    colw: &[usize],
    aligns: &[Alignment],
    header: bool,
) -> Vec<Span<'static>> {
    let empty: Chars = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, &w) in colw.iter().enumerate() {
        spans.push(Span::styled("│ ".to_string(), DIM));
        let cell = cells.get(i).unwrap_or(&empty);
        let align = aligns.get(i).copied().unwrap_or(Alignment::None);
        spans.extend(fit_cell(cell, w, align, header));
        spans.push(Span::raw(" ".to_string()));
    }
    spans.push(Span::styled("│".to_string(), DIM));
    spans
}

/// Truncate a cell to `w` columns (with `…`), then pad per alignment. Header
/// cells get bold layered on.
fn fit_cell(cell: &Chars, w: usize, align: Alignment, header: bool) -> Vec<Span<'static>> {
    let mut chars = truncate_chars(cell, w);
    if header {
        for c in &mut chars {
            c.1 = c.1.patch(Style::new().add_modifier(Modifier::BOLD));
        }
    }
    let pad = w.saturating_sub(chars_width(&chars));
    let (left, right) = match align {
        Alignment::Right => (pad, 0),
        Alignment::Center => (pad / 2, pad - pad / 2),
        _ => (0, pad),
    };
    let mut spans = Vec::new();
    if left > 0 {
        spans.push(Span::raw(" ".repeat(left)));
    }
    spans.extend(coalesce(chars));
    if right > 0 {
        spans.push(Span::raw(" ".repeat(right)));
    }
    spans
}

/// Truncate styled chars to `w` display columns, replacing the cut with `…`.
fn truncate_chars(chars: &Chars, w: usize) -> Chars {
    if chars_width(chars) <= w {
        return chars.clone();
    }
    let w = w.max(1);
    let mut out: Chars = Vec::new();
    let mut used = 0usize;
    for cluster in clusters(chars) {
        if used + cluster.width > w.saturating_sub(1) {
            let style = chars[cluster.chars.start].1;
            out.push(('…', style));
            break;
        }
        out.extend_from_slice(&chars[cluster.chars]);
        used += cluster.width;
    }
    out
}

// ---------------------------------------------------------------------------
// Streaming safe boundary + nested-fence normalization (ported from claw-code's
// render.rs — the same logic, minus its ANSI specifics; see plan 38 参考结论).
// ---------------------------------------------------------------------------

/// Where a streaming message splits into what can be rendered as markdown and
/// what is still forming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamCut {
    /// No stable boundary yet: all of it is still forming.
    Raw,
    /// Markdown up to this byte offset, the rest still forming.
    Split(usize),
    /// The stream ends inside an open code fence that holds no fence lines of
    /// its own: all of it renders as markdown (the parser closes the fence at
    /// the end), and everything up to `complete` — the end of the last whole
    /// line — is settled.
    OpenFence { complete: usize },
}

/// Scan a streaming message for its [`StreamCut`]. Only whole lines count: a
/// line still being written may yet turn into something else (`para\n ` gains
/// `more` and joins the paragraph; a closing fence gains an info string and
/// stops closing).
///
/// Outside a fence the cut is the later of the last blank line and the start
/// of the last block ([`last_block_line`]): a long tight list has no blank line
/// in it until it ends, and holding all of it back clipped its top.
///
/// Fences are paired exactly as [`normalize_nested_fences`] pairs them, so a
/// boundary here is a boundary in the finished message too. A fence line inside
/// an open fence is the one place where the two can still disagree — until its
/// outer fence closes, the prefix does not know it will be lengthened — so the
/// cut stops just above the first such line.
fn stream_cut(markdown: &str) -> StreamCut {
    let mut open: Vec<FenceLine> = Vec::new();
    // Start of the first fence line inside the outermost open fence.
    let mut nested_at: Option<usize> = None;
    let mut boundary: Option<usize> = None;
    let mut line_starts: Vec<usize> = Vec::new();
    let mut complete = 0usize;
    for line in markdown.split_inclusive('\n') {
        if !line.ends_with('\n') {
            break;
        }
        let start = complete;
        line_starts.push(start);
        complete += line.len();
        match parse_fence_line(line) {
            Some(fence) => {
                let closes = !fence.has_info
                    && open
                        .last()
                        .is_some_and(|top| top.ch == fence.ch && fence.len >= top.len);
                if closes {
                    open.pop();
                    if open.is_empty() {
                        boundary = Some(complete);
                        nested_at = None;
                    }
                } else {
                    if !open.is_empty() && nested_at.is_none() {
                        nested_at = Some(start);
                    }
                    open.push(fence);
                }
            }
            None if open.is_empty() && line.trim().is_empty() => boundary = Some(complete),
            None => {}
        }
    }
    match (open.is_empty(), nested_at) {
        (false, Some(at)) => StreamCut::Split(at),
        (false, None) => StreamCut::OpenFence { complete },
        (true, _) => {
            let block = last_block_line(&markdown[..complete])
                .and_then(|line| line_starts.get(line).copied());
            match boundary.max(block).filter(|&at| at > 0) {
                Some(at) => StreamCut::Split(at),
                None => StreamCut::Raw,
            }
        }
    }
}

/// The index of the line where the last block of `text` starts — a paragraph,
/// heading, code block, table, HTML block, rule, or list item (a tight item's
/// text comes with no paragraph around it). Everything above it is closed: a
/// block ends when the next one begins, and only the open one can still change
/// — a paragraph continued on the next line, a table gaining a row, a line
/// turned into a setext heading by the underline below it.
fn last_block_line(text: &str) -> Option<usize> {
    let normalized = normalize_nested_fences(text);
    let start = Parser::new_ext(&normalized, parser_options())
        .into_offset_iter()
        .filter(|(ev, _)| {
            matches!(
                ev,
                Event::Rule
                    | Event::Start(
                        Tag::Paragraph
                            | Tag::Heading { .. }
                            | Tag::CodeBlock(_)
                            | Tag::Table(_)
                            | Tag::HtmlBlock
                            | Tag::Item
                    )
            )
        })
        .map(|(_, range)| range.start)
        .last()?;
    // Normalizing only lengthens fence lines, so line numbers carry over.
    Some(normalized[..start].matches('\n').count())
}

/// The line that ends just before `at` (a line start), without its newline.
fn line_before(text: &str, at: usize) -> &str {
    let above = text[..at].strip_suffix('\n').unwrap_or(&text[..at]);
    &above[above.rfind('\n').map_or(0, |i| i + 1)..]
}

/// A line that opens or closes a code fence (up to three spaces of indent, then
/// three or more backticks or tildes).
struct FenceLine {
    ch: char,
    len: usize,
    has_info: bool,
    indent: usize,
}

fn parse_fence_line(line: &str) -> Option<FenceLine> {
    let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
    let indent = trimmed.chars().take_while(|c| *c == ' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &trimmed[indent..];
    let ch = rest.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = rest.chars().take_while(|c| *c == ch).count();
    if len < 3 {
        return None;
    }
    let after = &rest[len..];
    // A backtick fence's info string may not contain a backtick.
    if ch == '`' && after.contains('`') {
        return None;
    }
    Some(FenceLine {
        ch,
        len,
        has_info: !after.trim().is_empty(),
        indent,
    })
}

/// Wrap a fenced code block whose body contains fence markers of equal-or-greater
/// length in a longer fence, so `CommonMark` doesn't treat the inner marker as
/// the close. LLMs emit nested triple-backtick examples constantly; without this
/// the outer block breaks at the first inner fence.
fn normalize_nested_fences(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.split_inclusive('\n').collect();
    let info: Vec<Option<FenceLine>> = lines.iter().map(|l| parse_fence_line(l)).collect();

    // Pair openers with closers via a stack; a labelled fence is always an
    // opener, a bare fence closes a compatible top-of-stack or else opens.
    // [`stream_cut`] pairs the same way.
    let mut stack: Vec<usize> = Vec::new();
    let mut pairs: Vec<(usize, usize, usize)> = Vec::new(); // (opener, closer, max inner len)
    for (i, fi) in info.iter().enumerate() {
        let Some(fl) = fi else { continue };
        if fl.has_info {
            stack.push(i);
            continue;
        }
        let closes = stack.last().is_some_and(|&top| {
            let t = info[top].as_ref().unwrap();
            t.ch == fl.ch && fl.len >= t.len
        });
        if closes {
            let opener = stack.pop().unwrap();
            let inner_max = info[opener + 1..i]
                .iter()
                .filter_map(|f| f.as_ref().map(|f| f.len))
                .max()
                .unwrap_or(0);
            pairs.push((opener, i, inner_max));
        } else {
            stack.push(i);
        }
    }

    // A pair needs rewriting when its fence isn't longer than the longest fence
    // nested inside it.
    let mut new_len: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (opener, closer, inner_max) in pairs {
        let fl = info[opener].as_ref().unwrap();
        if fl.len <= inner_max {
            new_len.insert(opener, inner_max + 1);
            new_len.insert(closer, inner_max + 1);
        }
    }
    if new_len.is_empty() {
        return markdown.to_string();
    }

    let mut out = String::with_capacity(markdown.len() + new_len.len() * 4);
    for (i, line) in lines.iter().enumerate() {
        match new_len.get(&i) {
            Some(&len) => {
                let fl = info[i].as_ref().unwrap();
                let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
                let tail_info = &trimmed[fl.indent + fl.len..];
                let trailing = &line[trimmed.len()..];
                out.push_str(&" ".repeat(fl.indent));
                out.push_str(&fl.ch.to_string().repeat(len));
                out.push_str(tail_info);
                out.push_str(trailing);
            }
            None => out.push_str(line),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flatten a line to its plain text (styles dropped), for structural checks.
    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn texts(lines: &[Line]) -> Vec<String> {
        lines.iter().map(text).collect()
    }

    #[test]
    fn paragraph_reflows_soft_breaks_and_wraps_cjk() {
        // A single newline inside a paragraph is a soft break → space (reflow).
        assert_eq!(
            texts(&markdown_lines("hello\nworld", 40)),
            vec!["hello world"]
        );
        // CJK counts as width 2 and hard-breaks per char at the boundary.
        assert_eq!(texts(&markdown_lines("你好世界", 4)), vec!["你好", "世界"]);
    }

    #[test]
    fn emphasis_and_inline_code_carry_styles() {
        let lines = markdown_lines("a **b** `c`", 40);
        assert_eq!(texts(&lines), vec!["a b c"]);
        // Spans: "a " (plain), "b" (bold accent), " " (plain), "c" (code fg).
        let spans = &lines[0].spans;
        let bold = spans.iter().find(|s| s.content.as_ref() == "b").unwrap();
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(bold.style.fg, Some(BRAND));
        let code = spans.iter().find(|s| s.content.as_ref() == "c").unwrap();
        assert_eq!(code.style.fg, Some(CODE_FG));
        // No filled chip behind a code span: the colour alone marks it.
        assert_eq!(code.style.bg, None);
    }

    #[test]
    fn headings_are_bold_and_separated() {
        let lines = markdown_lines("# Title\n\nbody", 40);
        assert_eq!(texts(&lines), vec!["Title", "", "body"]);
        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        // The top two levels take the accent; deeper ones are bold only.
        assert_eq!(lines[0].spans[0].style.fg, Some(BRAND));
        assert_eq!(markdown_lines("### Sub", 40)[0].spans[0].style.fg, None);
        assert!(
            !lines[2].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn bullet_and_ordered_lists_get_markers_and_indent() {
        let lines = markdown_lines("- one\n- two", 40);
        assert_eq!(texts(&lines), vec!["• one", "• two"]);

        let lines = markdown_lines("1. first\n2. second", 40);
        assert_eq!(texts(&lines), vec!["1. first", "2. second"]);
    }

    /// A wrapped list item indents its continuation under the text, not the
    /// marker, so the bullet column stays clean.
    #[test]
    fn list_item_wraps_with_hanging_indent() {
        let lines = markdown_lines("- alpha beta gamma", 9);
        assert_eq!(texts(&lines), vec!["• alpha", "  beta", "  gamma"]);
    }

    /// A thematic break separates without shouting: a short dash run, dim, and
    /// never the full width — a four-finding review writes four of these.
    #[test]
    fn thematic_break_is_a_short_dim_rule() {
        let lines = markdown_lines("a\n\n---\n\nb", 80);
        let rule = "─".repeat(16);
        assert_eq!(texts(&lines), vec!["a", "", &rule, "", "b"]);
        assert!(lines[2].spans[0].style.add_modifier.contains(Modifier::DIM));
        // A terminal narrower than the rule keeps it inside the frame.
        assert_eq!(texts(&markdown_lines("---", 9))[0], "─".repeat(9));
    }

    #[test]
    fn block_quote_gets_a_dim_bar() {
        let lines = markdown_lines("> quoted", 40);
        assert_eq!(texts(&lines), vec!["│ quoted"]);
        assert!(lines[0].spans[0].style.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn code_block_is_indented_and_keeps_source() {
        let lines = markdown_lines("```rust\nlet x = 1;\n```", 40);
        assert_eq!(texts(&lines), vec!["  let x = 1;"]);
        // Set off by the indent alone — no filled rectangle behind it.
        assert!(lines[0].spans.iter().all(|s| s.style.bg.is_none()));
    }

    /// A fenced block with a supported language is syntax-highlighted (plan 38
    /// slice 7): keyword magenta, string green, comment dim, no background.
    #[test]
    fn code_block_syntax_highlights_by_language() {
        let lines = markdown_lines("```rust\nlet s = \"hi\"; // note\n```", 40);
        let spans = &lines[0].spans;
        let find = |needle: &str| {
            spans
                .iter()
                .find(|s| s.content.contains(needle))
                .unwrap_or_else(|| panic!("span with {needle:?}: {spans:?}"))
        };
        assert_eq!(find("let").style.fg, Some(Color::Magenta));
        assert_eq!(find("hi").style.fg, Some(Color::Green));
        assert!(find("note").style.add_modifier.contains(Modifier::DIM));
        assert!(spans.iter().all(|s| s.style.bg.is_none()));
        assert!(spans.iter().all(|s| s.style.fg != Some(Color::Yellow)));
    }

    /// A bare fence (no language) or an unknown language is not highlighted —
    /// every span is plain.
    #[test]
    fn code_block_without_language_is_plain() {
        for md in ["```\nlet x = 1;\n```", "```nope\nlet x = 1;\n```"] {
            let lines = markdown_lines(md, 40);
            assert!(
                lines[0].spans.iter().all(|s| s.style.fg.is_none()),
                "unhighlighted: {md}"
            );
            assert!(lines[0].spans.iter().all(|s| s.style.bg.is_none()));
        }
    }

    /// An unhighlighted (unknown-language / bare) code block expands tabs to
    /// spaces so its indentation survives — a raw '\t' is zero-width and would
    /// otherwise be dropped, unlike a highlighted block where synoptic expands
    /// tabs. Both keep the indent, consistently.
    #[test]
    fn unhighlighted_code_block_expands_tabs() {
        let lines = markdown_lines("```makefile\n\tall:\n```", 40);
        assert_eq!(
            texts(&lines)[0],
            "      all:",
            "two-column indent + a tab expanded to 4 spaces"
        );
    }

    #[test]
    fn lang_to_ext_normalizes_names_and_rejects_unknown() {
        assert_eq!(lang_to_ext("rust"), Some("rs"));
        assert_eq!(lang_to_ext("python"), Some("py"));
        assert_eq!(lang_to_ext("c++"), Some("cpp"));
        // Info strings carry attributes after the language name.
        assert_eq!(lang_to_ext("bash,ignore"), Some("sh"));
        assert_eq!(lang_to_ext("TypeScript"), Some("ts"));
        assert_eq!(lang_to_ext("brainfuck"), None);
        assert_eq!(lang_to_ext(""), None);
    }

    #[test]
    fn token_style_uses_the_safe_palette() {
        assert_eq!(token_style("keyword").fg, Some(Color::Magenta));
        assert_eq!(token_style("string").fg, Some(Color::Green));
        assert_eq!(token_style("type").fg, Some(Color::Cyan));
        // Punctuation and numbers keep the plain foreground — see the doc above.
        assert_eq!(token_style("operator"), Style::default());
        assert_eq!(token_style("digit"), Style::default());
        assert!(token_style("comment").add_modifier.contains(Modifier::DIM));
        assert_eq!(token_style("whatever"), Style::default());
        // No banned foregrounds anywhere in the map.
        for kind in ["keyword", "string", "function", "comment", "type"] {
            let fg = token_style(kind).fg;
            assert!(fg != Some(Color::Yellow) && fg != Some(Color::Blue));
        }
    }

    /// Nesting reads as nesting: each level gets its own glyph, so a sub-point
    /// is visibly subordinate instead of another `•` at a different indent.
    #[test]
    fn nested_bullets_change_glyph_by_depth() {
        let lines = markdown_lines("- a\n  - b\n    - c\n      - d", 40);
        assert_eq!(texts(&lines), vec!["• a", "  - b", "    · c", "      · d"]);
        // The outer marker is the accent, deeper ones recede.
        assert_eq!(lines[0].spans[0].style.fg, Some(BRAND));
        assert!(lines[1].spans[1].style.add_modifier.contains(Modifier::DIM));
    }

    /// A loose list (blank lines in the source) keeps them; a tight one stays
    /// tight. Same markup, same rhythm the model wrote.
    #[test]
    fn loose_list_keeps_its_blank_lines_and_tight_stays_tight() {
        assert_eq!(texts(&markdown_lines("- a\n- b", 40)), vec!["• a", "• b"]);
        assert_eq!(
            texts(&markdown_lines("- a\n\n- b", 40)),
            vec!["• a", "", "• b"]
        );
    }

    /// A list with one blank line in it is loose as a whole, but the gaps
    /// follow the source line by line: `a` and `b` were already on screen
    /// (maybe in scrollback) before the blank line under them arrived, and must
    /// not need a gap between them afterwards (plan 215).
    #[test]
    fn list_gaps_follow_the_blank_lines_in_the_source() {
        assert_eq!(
            texts(&markdown_lines("- a\n- b\n\n- c", 40)),
            vec!["• a", "• b", "", "• c"]
        );
        assert_eq!(
            texts(&markdown_lines("1. a\n2. b\n\n3. c", 40)),
            vec!["1. a", "2. b", "", "3. c"]
        );
        // A tight sublist stays tight under a list that turns loose later.
        assert_eq!(
            texts(&markdown_lines("- a\n  - b\n- c\n\n- d", 40)),
            vec!["• a", "  - b", "• c", "", "• d"]
        );
        // Quote markers alone on a line separate like a blank line.
        assert_eq!(
            texts(&markdown_lines("> - a\n>\n> - b", 40)),
            vec!["│ • a", "", "│ • b"]
        );
    }

    /// A quote inside an item takes one gap above it, not one for the quote
    /// and another for the paragraph inside it.
    #[test]
    fn a_quote_in_an_item_is_set_off_once() {
        assert_eq!(
            texts(&markdown_lines("- a\n\n  > q", 40)),
            vec!["• a", "", "  │ q"]
        );
    }

    /// A second block inside one item — a nested list, another paragraph — is
    /// separated from the item's first line, which is what makes a long review
    /// item readable instead of one slab.
    #[test]
    fn blocks_inside_an_item_are_separated() {
        let lines = markdown_lines("- head\n\n  - sub\n\n    detail", 40);
        assert_eq!(
            texts(&lines),
            vec!["• head", "", "  - sub", "", "    detail"]
        );
    }

    /// A link keeps its address (a terminal cannot click the text), but an
    /// autolink whose text is already the URL does not print it twice.
    #[test]
    fn links_keep_their_url_without_repeating_an_autolink() {
        assert_eq!(
            texts(&markdown_lines("see [docs](https://x.dev/a)", 40)),
            vec!["see docs (https://x.dev/a)"]
        );
        assert_eq!(
            texts(&markdown_lines("<https://x.dev/a>", 40)),
            vec!["https://x.dev/a"]
        );
    }

    /// A code fence containing a nested triple-backtick example is upgraded to a
    /// longer fence so the whole block stays one unit.
    #[test]
    fn nested_fences_stay_one_block() {
        let md = "````\n```\ninner\n```\n````";
        let lines = markdown_lines(md, 40);
        // The inner backticks render as literal code content, not a broken
        // block; every line carries the block indent and nothing else.
        assert_eq!(texts(&lines), vec!["  ```", "  inner", "  ```"]);
        assert!(
            lines
                .iter()
                .all(|l| l.spans.iter().all(|s| s.style.bg.is_none()))
        );
    }

    #[test]
    fn table_renders_box_drawing_with_aligned_cells() {
        let md = "| A | B |\n|---|---|\n| 1 | 22 |";
        let lines = markdown_lines(md, 40);
        assert_eq!(
            texts(&lines),
            vec![
                "┌───┬────┐",
                "│ A │ B  │",
                "├───┼────┤",
                "│ 1 │ 22 │",
                "└───┴────┘",
            ]
        );
        // Header cell is bold.
        let header = &lines[1];
        let a = header
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "A")
            .unwrap();
        assert!(a.style.add_modifier.contains(Modifier::BOLD));
    }

    /// A grapheme with a per-char width sum that disagrees with the terminal
    /// ("❤️" is two columns, its chars say 1+0) used to leave the borders one
    /// column off and hard-wrap a row that still fit.
    #[test]
    fn table_borders_measure_graphemes_like_the_terminal() {
        let md = "| a | b |\n|---|---|\n| ❤️ | x |";
        let lines = markdown_lines(md, 40);
        let widths: Vec<usize> = lines
            .iter()
            .map(|line| display_width(&text(line)))
            .collect();
        assert!(
            widths.windows(2).all(|pair| pair[0] == pair[1]),
            "ragged table {widths:?}: {:?}",
            texts(&lines)
        );
        // The cluster is one cell, never split across the border.
        assert!(text(&lines[3]).contains("❤️"), "{:?}", texts(&lines));
    }

    #[test]
    fn right_alignment_pads_on_the_left() {
        let md = "| n |\n|--:|\n| 5 |\n| 100 |";
        let lines = markdown_lines(md, 40);
        assert_eq!(
            texts(&lines),
            vec![
                "┌─────┐",
                "│   n │",
                "├─────┤",
                "│   5 │",
                "│ 100 │",
                "└─────┘"
            ]
        );
    }

    #[test]
    fn empty_input_renders_nothing() {
        assert!(markdown_lines("", 40).is_empty());
        assert!(markdown_lines("   \n  ", 40).is_empty());
    }

    #[test]
    fn stream_cut_stops_at_whole_blank_lines_and_closed_fences() {
        // Boundary after the blank line; the second paragraph is still forming.
        assert_eq!(stream_cut("para one\n\npara two"), StreamCut::Split(10));
        // A line of spaces still being written is not a blank line yet: `more`
        // may follow and continue the paragraph.
        assert_eq!(stream_cut("para one\n  "), StreamCut::Raw);
        // A closed fence is a boundary once its closing line is whole.
        let closed = "```\ncode\n```\n";
        assert_eq!(stream_cut(closed), StreamCut::Split(closed.len()));
        assert_eq!(
            stream_cut("```\ncode\n```"),
            StreamCut::OpenFence { complete: 9 }
        );
        // Inside an open fence, settled runs to the end of the last whole line.
        assert_eq!(
            stream_cut("x\n\n```\ncode\nmore"),
            StreamCut::OpenFence { complete: 12 }
        );
        // Nothing stable yet.
        assert_eq!(stream_cut("half a line"), StreamCut::Raw);
    }

    /// A tight list has no blank line in it until it ends; each item settles
    /// when the next one starts, so a list taller than the screen does not
    /// hold its top back.
    #[test]
    fn a_tight_list_settles_item_by_item() {
        assert_eq!(stream_cut("- a\n- b\n- c"), StreamCut::Split(4));
        let (lines, settled) = assistant_stream("Items:\n- a\n- b\n- c", 40);
        // The forming item sits right under the settled one, as in the source.
        assert_eq!(texts(&lines), vec!["Items:", "", "• a", "- b", "- c"]);
        assert_eq!(settled, 3);
    }

    /// A fence line inside an open fence means the outer one will be lengthened
    /// once it closes, which the prefix cannot know yet; the cut stops just
    /// above that line. Once the outer fence closes it is a boundary again.
    #[test]
    fn stream_cut_stops_above_a_fence_nested_in_an_open_one() {
        let md = "```md\nintro\n```sh\necho\n```\n";
        assert_eq!(stream_cut(md), StreamCut::Split(12));
        let closed = format!("{md}```\n\nafter");
        assert_eq!(stream_cut(&closed), StreamCut::Split(md.len() + 5));
    }

    /// Streaming shows the stable prefix as markdown and the forming tail raw,
    /// so a half-written block never reflows. The tail's `**` is literal until
    /// the stream stabilizes, and only the prefix is settled.
    #[test]
    fn stream_renders_stable_prefix_and_raw_tail() {
        let text = "# Done\n\nnow **bol";
        let (lines, settled) = assistant_stream(text, 40);
        assert_eq!(texts(&lines), vec!["Done", "", "now **bol"]);
        assert_eq!(settled, 1);
        // The heading is bold (markdown), proving the prefix went through the
        // parser while the tail stayed literal.
        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn stream_is_all_raw_and_unsettled_before_first_boundary() {
        let (lines, settled) = assistant_stream("still forming a sentence", 40);
        assert_eq!(texts(&lines), vec!["still forming a sentence"]);
        assert_eq!(settled, 0);
    }

    /// Code inside an open fence shows highlighted as it is written, and each
    /// whole line of it is settled at once — a long code block can go into
    /// scrollback while it is still being written.
    #[test]
    fn an_open_fence_renders_as_code_and_settles_line_by_line() {
        let text = "Here:\n\n```rust\nfn main() {\n    let x";
        let (lines, settled) = assistant_stream(text, 40);
        assert_eq!(
            texts(&lines),
            vec!["Here:", "", "  fn main() {", "      let x"]
        );
        assert_eq!(settled, 3);
        let keyword = lines[2].spans.iter().find(|s| s.content.as_ref() == "fn");
        assert_eq!(keyword.map(|s| s.style.fg), Some(Some(Color::Magenta)));
    }

    /// The cache is invisible (plan 331): whatever sizes the text arrives in, and
    /// whatever was drawn before, each frame is the one an empty cache gives —
    /// and an open fence settles as many lines as its whole lines render to.
    #[test]
    fn a_cached_stream_frame_equals_an_uncached_one() {
        // A fixed-seed xorshift: random cuts that fail the same way twice.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        // Shared by every document, so switching answers is covered too.
        let mut cache = StreamCache::default();
        let tabs = (
            "wrapped code with tabs",
            "Intro\n\n```rust\nfn main() {\n\tlet s = \"a string long enough to wrap 世界\"; /* open\n\n\t\tstill */ call(s);\n}\n```\n\nDone.\n",
        );
        for (name, doc) in STREAM_CORPUS.iter().chain([&tabs]) {
            for _ in 0..20 {
                let mut end = 0;
                while end < doc.len() {
                    end = doc.ceil_char_boundary((end + 1 + random(24)).min(doc.len()));
                    let text = &doc[..end];
                    let width = [20, 80][usize::from(random(8) > 0)];
                    let cached = cache.assistant_stream(text, width);
                    assert_eq!(
                        cached,
                        assistant_stream(text, width),
                        "{name} w{width} cut {end}"
                    );
                    let (lines, settled) = cached;
                    if let StreamCut::OpenFence { complete } = stream_cut(text) {
                        assert_eq!(lines, markdown_lines(text, width), "{name} cut {end}");
                        assert_eq!(
                            settled,
                            markdown_lines(&text[..complete], width).len(),
                            "{name} w{width} cut {end}"
                        );
                    }
                }
            }
        }
    }

    /// An answer with nothing stable in it has no parse to reuse, so the slot
    /// does not keep the previous answer's.
    #[test]
    fn a_raw_stream_frame_releases_the_previous_answer() {
        let mut cache = StreamCache::default();
        cache.assistant_stream("# Done\n\ntail", 40);
        assert!(!cache.holds_nothing());
        cache.assistant_stream("a new answer", 40);
        assert!(cache.holds_nothing());
    }

    /// The property plan 215 rests on: cut a message anywhere, and the lines
    /// the stream calls settled are exactly the first lines of the finished
    /// render, styles included — and cutting later never settles fewer.
    #[test]
    fn settled_lines_are_the_finished_render_at_every_cut() {
        for (name, doc) in STREAM_CORPUS {
            for width in [40, 80] {
                let full = markdown_lines(doc, width);
                let mut prev = 0;
                for (k, _) in doc.char_indices().chain([(doc.len(), ' ')]) {
                    let (lines, settled) = assistant_stream(&doc[..k], width);
                    assert!(
                        settled <= lines.len() && settled <= full.len(),
                        "{name} w{width} cut {k}: settled {settled} of {} / {}",
                        lines.len(),
                        full.len()
                    );
                    assert_eq!(
                        lines[..settled],
                        full[..settled],
                        "{name} w{width} cut {k}: {:?}",
                        &doc[..k]
                    );
                    assert!(
                        settled >= prev,
                        "{name} w{width} cut {k}: settled fell {prev} -> {settled}"
                    );
                    prev = settled;
                }
            }
        }
    }

    /// Shapes models write, each ending the way a finished answer does.
    const STREAM_CORPUS: &[(&str, &str)] = &[
        (
            "lists",
            "Summary of the change:\n\n- first item\n- second item with `code` and **bold\n  text** across a soft break\n\n- third item after a blank line\n- fourth\n\n1. one\n2. two\n\n3. three\n\nDone.\n",
        ),
        (
            "nested",
            "# Plan\n\n- top level\n  - nested tight\n  - nested two\n\n  - nested after blank\n- back at top\n\n  A second paragraph inside the item, long enough to wrap at forty columns for sure.\n\n1. Step with code:\n\n   ```rust\n   fn main() {\n       println!(\"hi\");\n   }\n   ```\n\n2. Next step\n   - sub\n\n     detail under sub\n",
        ),
        (
            "fences",
            "Here is the file:\n\n```rust\n/* a block comment\n   spanning lines */\nfn main() {\n    let s = \"multi\nline string\";\n\n    let t = 1;\n}\n```\nRight after the fence.\n\nA nested example:\n\n````markdown\n```sh\necho hi\n```\n````\n\n```md\nOuter\n```py\nprint(1)\n```\nstill outer\n```\n\nEnd.\n",
        ),
        (
            "blocks",
            "## 结果 Results\n\n| 名字 | value |\n|---|--:|\n| 甲 | 1 |\n| beta | 22 |\n\n> 引用一段话，which mixes 中文 and English\n> across two lines.\n>\n> Second quoted paragraph.\n\n---\n\n**结论**:改动是安全的，因为 *every* path goes through `freeze_target`,\n而且 ~~没有~~ 例外。\n\nSetext title\n============\n\n    indented code\n\n    more of it\n\nLast [link](https://x.dev/a) and <https://x.dev/b>.\n",
        ),
        (
            "tight",
            "Files touched:\n- src/a.rs\n- src/b.rs with a longer description that wraps at forty\n- src/c.rs\n  - nested one\n  - nested two\n    - deeper\n- src/d.rs\nlazy continuation of d\n1. first\n2. second **bold\n   across** lines\n3. third\n\n# Heading\nText right under it.\nMore text.\n- list after text\n- two\n  ---\n- three\n\n| h | n |\n|---|---|\n| 1 | 2 |\ntext row\n\nParagraph one\nstill one\n> quoted\nlazy quote\n- [ ] task\n- [x] done\n\nEnd.\n",
        ),
        (
            "long code",
            "```python\nimport os\n\n\ndef walk(root):\n    for dirpath, dirnames, filenames in os.walk(root):\n        for name in filenames:\n            # a comment that is long enough to wrap at forty columns\n            yield os.path.join(dirpath, name)\n\n\nif __name__ == \"__main__\":\n    for path in walk(\".\"):\n        print(path)\n```\n",
        ),
    ];
}
