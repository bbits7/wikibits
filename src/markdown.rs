//! Renders Markdown into styled, word-wrapped terminal lines, remembering where every link and
//! image ended up so the UI can select, click, and draw them.

use std::path::{Path, PathBuf};

use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, HeadingLevel, LinkType, Parser, Tag, TagEnd,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::wiki::{
    ImageSize, LinkTarget, escape_link_pipes, link_anchor, parser_options, source_offset, wiki_dest,
};

pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    pub links: Vec<Link>,
    pub images: Vec<ImageSlot>,
    /// Links and images in document order: what `n`/`p` step through.
    pub items: Vec<Item>,
    /// Headings in document order, for the table of contents.
    pub headings: Vec<Heading>,
    pub tasks: Vec<TaskSlot>,
    /// What the page keeps out of sight until asked: `<details>` blocks and `||text||`.
    pub spoilers: Vec<Spoiler>,
    /// Hidden anchors (`{#name}`), each with the line it marks.
    pub anchors: Vec<(String, usize)>,
    /// For each line, where in the Markdown it comes from (a byte offset, never falling from
    /// one line to the next). The same page drawn at another width has other lines from the
    /// same places, which is how the reader's place is kept when the width changes.
    pub sources: Vec<usize>,
}

pub struct Heading {
    /// 1 for `#`, 2 for `##`, and so on.
    pub level: u8,
    pub text: String,
    /// Line the heading starts on.
    pub line: usize,
}

/// Something on the page that can be selected and activated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// Index into [`Rendered::links`].
    Link(usize),
    /// Index into [`Rendered::images`].
    Image(usize),
    /// Index into [`Rendered::tasks`].
    Task(usize),
    /// Index into [`Rendered::spoilers`].
    Spoiler(usize),
}

/// A part of the page that is out of sight until asked for: a `<details>` block, whose
/// `<summary>` stays on show, or `||text||` within a line.
pub struct Spoiler {
    /// Where it starts in the Markdown: what the app remembers a shown one by.
    pub id: usize,
    pub shown: bool,
    /// `(line index, span index)` of every span a click on which shows or hides it: the
    /// summary of a block, the text (or what stands in for it) of an inline one.
    pub spans: Vec<(usize, usize)>,
}

/// A task-list checkbox: where its marker is drawn and where it lives in the source.
pub struct TaskSlot {
    pub line: usize,
    /// Index of the marker span in that line.
    pub span: usize,
    /// Byte range of `[ ]` / `[x]` in the Markdown source.
    pub source: std::ops::Range<usize>,
}

pub struct Link {
    pub target: LinkTarget,
    /// The heading or anchor after `#` in the link, to scroll to once the page is open.
    pub anchor: Option<String>,
    /// `(line index, span index)` of every span that belongs to this link.
    pub spans: Vec<(usize, usize)>,
}

/// An image on the page, drawn inside a one-cell frame. The frame occupies lines
/// `line ..= line + height + 1` and columns `x - 1 ..= x + width`; the image itself is drawn at
/// `(x, line + 1)`.
pub struct ImageSlot {
    pub path: PathBuf,
    /// First line of the frame.
    pub line: usize,
    /// Column the image starts at (after the frame's left edge).
    pub x: u16,
    pub width: u16,
    pub height: u16,
    /// The size the page asks for, and the bounds the image was prepared for (the cache key).
    pub size: ImageSize,
    pub max_width: u16,
    pub max_height: u16,
}

/// What the renderer needs from the outside world.
pub trait Context {
    fn resolve(&self, raw: &str) -> LinkTarget;
    fn title(&self, id: &str) -> String;
    /// Folder that relative image paths count from (the page's folder).
    fn image_path(&self, raw: &str) -> Option<PathBuf>;
    /// Prepare the image for drawing at `size` (its own size when nothing is asked for) within
    /// `max_width` x `max_height` cells, scaled down to fit when it is bigger, and return its
    /// size in cells, or `None` if it cannot be shown.
    fn image_size(
        &mut self,
        path: &Path,
        size: ImageSize,
        max_width: u16,
        max_height: u16,
    ) -> Option<(u16, u16)>;
    /// Whether the hidden part starting at `id` in the Markdown is on show. `open` is how the
    /// page asks for it to start (`<details open>`).
    fn spoiler_shown(&self, _id: usize, open: bool) -> bool {
        open
    }
}

/// Render `markdown` for a page area `width` columns wide and `height` rows tall (the height
/// only bounds images; the page itself scrolls).
pub fn render(markdown: &str, width: u16, height: u16, ctx: &mut dyn Context) -> Rendered {
    let mut r = Renderer {
        width: width.max(10) as usize,
        height: height.max(5),
        ctx,
        lines: Vec::new(),
        cur: Vec::new(),
        cur_width: 0,
        cur_prefix: 0,
        at_line_start: true,
        need_blank: false,
        prefixes: Vec::new(),
        first_prefix: None,
        styles: vec![Style::default()],
        marks: 0,
        spoiler: None,
        spoilers: Vec::new(),
        details: Vec::new(),
        html_depth: 0,
        no_gap: false,
        nested: false,
        links: Vec::new(),
        cur_link: None,
        images: Vec::new(),
        items: Vec::new(),
        headings: Vec::new(),
        heading: None,
        line_fill: None,
        diagram: None,
        tasks: Vec::new(),
        lists: Vec::new(),
        in_code_block: false,
        blank_after_nested: false,
        image_alt: None,
        skip_text: false,
        hiding_title: false,
        table: None,
        anchors: Vec::new(),
        pending_anchors: Vec::new(),
        held: None,
        block_start: 0,
        block_blank: false,
        source: 0,
        sources: Vec::new(),
    };
    r.start_line();
    // `[[page|label]]` keeps its pipe out of the table parser; source ranges (task boxes)
    // are mapped back to the Markdown as written.
    // A blank line after each `<details>` / `<summary>` line makes what follows Markdown
    // rather than more of the HTML block.
    let (markdown, spaced) = space_details(markdown);
    let (markdown, added) = escape_link_pipes(&markdown);
    let at = |offset: usize| source_offset(&spaced, source_offset(&added, offset));
    let events = inline_events(&markdown)
        .into_iter()
        .map(|(event, range)| (event, at(range.start)..at(range.end)))
        .collect();
    let steps = details_steps(events);
    let mut next = 0;
    while let Some(step) = steps.get(next) {
        next += 1;
        match step {
            Step::Event(event, range) => r.event(event.clone(), range.clone()),
            Step::Markdown(text, at) => r.nested(text, *at),
            Step::Open { id, open, close } => r.details_open(*id, *open, *close),
            // A hidden block is skipped, up to where it closes.
            Step::SummaryEnd => next = r.summary_end().unwrap_or(next),
            Step::Close => r.details_close(),
        }
    }
    if let Some(held) = r.held.take() {
        r.text(&held);
    }
    r.finish_line();
    while r.lines.last().is_some_and(|l| l.width() == 0) {
        r.lines.pop();
    }
    r.note_sources();
    Rendered {
        lines: r.lines,
        links: r.links,
        images: r.images,
        items: r.items,
        headings: r.headings,
        tasks: r.tasks,
        spoilers: r.spoilers,
        anchors: r.anchors,
        sources: r.sources,
    }
}

/// The Markdown source as-is, one text line per line, long lines wrapped at `width` columns.
/// `#` heading lines (outside fenced code blocks) still feed the outline.
pub fn render_raw(text: &str, width: u16) -> Rendered {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(10) as usize;
    let mut lines = Vec::new();
    let mut sources = Vec::new();
    let mut headings = Vec::new();
    let mut in_fence = false;
    for (number, source) in text.lines().enumerate() {
        let trimmed = source.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        } else if !in_fence && let Some((level, heading)) = source_heading(trimmed) {
            headings.push(Heading {
                level,
                text: heading,
                line: lines.len(),
            });
        }
        let source = source.replace('\t', "    ");
        let mut line = String::new();
        let mut used = 0;
        for ch in source.chars() {
            let w = ch.width().unwrap_or(0);
            if used + w > width {
                lines.push(Line::raw(std::mem::take(&mut line)));
                used = 0;
            }
            line.push(ch);
            used += w;
        }
        lines.push(Line::raw(line));
        // Here a line's place is the number of the source line it is (part of).
        sources.resize(lines.len(), number);
    }
    Rendered {
        lines,
        links: Vec::new(),
        images: Vec::new(),
        items: Vec::new(),
        headings,
        tasks: Vec::new(),
        spoilers: Vec::new(),
        anchors: Vec::new(),
        sources,
    }
}

/// The places on a page a `[[#name]]` link can point at, from its source: each heading as
/// `(level, text)` and each hidden `{#name}` anchor as `(0, name)`, in the order written.
pub fn sections(text: &str) -> Vec<(u8, String)> {
    let mut found = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        } else if !in_fence {
            let (shown, _) = strip_anchors(trimmed);
            if let Some((level, heading)) = source_heading(&shown) {
                found.push((level, heading));
            }
            // An anchor written as `code` is being talked about, not set.
            let outside_code: String = trimmed.split('`').step_by(2).collect::<Vec<_>>().join(" ");
            let (_, names) = strip_anchors(&outside_code);
            found.extend(names.into_iter().map(|name| (0, name)));
        }
    }
    found
}

/// Level and text of a `# Heading` source line, if it is one.
fn source_heading(line: &str) -> Option<(u8, String)> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    let text = rest.trim().trim_end_matches('#').trim();
    (!text.is_empty()).then(|| (hashes as u8, text.to_string()))
}

#[derive(Clone)]
struct Chunk {
    text: String,
    style: Style,
    link: Option<usize>,
    /// The inline spoiler it is part of (an index into the renderer's spoilers).
    spoiler: Option<usize>,
}

/// One table cell: inline text, and possibly an image (an index into the renderer's images)
/// that is drawn in the cell with the rest of the row laid out beside it.
#[derive(Default)]
struct Cell {
    chunks: Vec<Chunk>,
    image: Option<usize>,
    /// Hidden anchors written in the cell: they mark the row's first line.
    anchors: Vec<String>,
}

struct Table {
    rows: Vec<Vec<Cell>>,
    header_rows: usize,
    /// How each column's cells sit in it, from the colons of the `|:--|:-:|--:|` row.
    aligns: Vec<Alignment>,
}

/// `text` with its `{#name}` anchors taken out (a `{#name|text}` leaves its text in place),
/// and the names.
fn strip_anchors(text: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{#") {
        let after = &rest[start + 2..];
        let anchor = after.find('}').and_then(|end| {
            let body = &after[..end];
            let (name, shown) = body
                .split_once('|')
                .map_or((body, None), |(n, t)| (n, Some(t)));
            let valid = !name.is_empty()
                && !name.chars().any(|c| c.is_whitespace() || c == '{')
                && !body.contains('{');
            valid.then_some((end, name, shown))
        });
        match anchor {
            Some((end, name, shown)) => {
                out.push_str(&rest[..start]);
                names.push(name.to_string());
                rest = &after[end + 1..];
                match shown {
                    Some(shown) => out.push_str(shown),
                    // Not two spaces where the anchor sat between words.
                    None => {
                        if (out.is_empty() || out.ends_with(' ')) && rest.starts_with(' ') {
                            rest = &rest[1..];
                        }
                    }
                }
            }
            _ => {
                out.push_str(&rest[..start + 2]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    (out, names)
}

/// Whether an inline HTML tag is a line break: `<br>`, `<br/>` or `<br />`, any case.
fn is_br(html: &str) -> bool {
    let tag = html.trim().to_ascii_lowercase();
    let tag = tag.strip_suffix('>').and_then(|t| t.strip_prefix("<br"));
    tag.is_some_and(|rest| rest.trim_end().trim_end_matches('/').trim().is_empty())
}

/// An `<img>` tag on its own: its `src`, its `alt` and the size its `width` and `height` ask
/// for. A number is pixels (`width="300"`, `300px`); a percent is of the image's own size.
fn img_tag(html: &str) -> Option<(String, String, ImageSize)> {
    let tag = html.trim();
    let body = tag.strip_prefix('<')?.strip_suffix('>')?;
    let body = body.strip_suffix('/').unwrap_or(body);
    if body.contains(['<', '>']) || !body.get(..3)?.eq_ignore_ascii_case("img") {
        return None;
    }
    let mut rest = &body[3..];
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (mut src, mut alt, mut width, mut height) = (None, String::new(), None, None);
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''));
            (value, rest) = match quote {
                Some(q) => {
                    let close = after[1..].find(q)?;
                    (&after[1..1 + close], &after[close + 2..])
                }
                None => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
            };
        }
        match name.as_str() {
            "src" => src = Some(value.trim().to_string()),
            "alt" => alt = value.trim().to_string(),
            "width" => width = ImageSize::parse(value),
            "height" => height = ImageSize::parse(&format!("x{}", value.trim())),
            _ => {}
        }
    }
    // `height="50%"` reads as `x50%`, which is no size: a percent goes in `width`.
    let size = match (width, height) {
        (Some(w), _) if w.scale.is_some() => w,
        (w, h) => ImageSize {
            scale: None,
            width: w.and_then(|w| w.width),
            height: h.and_then(|h| h.height),
        },
    };
    Some((src.filter(|s| !s.is_empty())?, alt, size))
}

/// Whether an inline HTML tag opens (`Some(true)`) or closes (`Some(false)`) a highlight:
/// `<mark>`, `</mark>`, any case, attributes ignored.
fn mark_tag(html: &str) -> Option<bool> {
    let tag = html.trim().to_ascii_lowercase();
    let tag = tag.strip_prefix('<')?.strip_suffix('>')?;
    let (open, tag) = match tag.strip_prefix('/') {
        Some(rest) => (false, rest),
        None => (true, tag),
    };
    let rest = tag.strip_prefix("mark")?;
    (rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace())).then_some(open)
}

/// Whether an inline tag opens (`Some(true)`) or closes (`Some(false)`) hidden text: what
/// `inline_events` turns a pair of `||` into.
fn spoiler_tag(html: &str) -> Option<bool> {
    match html {
        SPOILER_OPEN => Some(true),
        SPOILER_CLOSE => Some(false),
        _ => None,
    }
}

const SPOILER_OPEN: &str = "<spoiler>";
const SPOILER_CLOSE: &str = "</spoiler>";

/// `text` with every character that is not a space replaced by a block as wide.
fn mask(text: &str) -> String {
    use unicode_width::UnicodeWidthChar;
    let mut out = String::with_capacity(text.len() * 3);
    for c in text.chars() {
        if c.is_whitespace() {
            out.push(c);
        } else {
            (0..c.width().unwrap_or(0)).for_each(|_| out.push('▒'));
        }
    }
    out
}

/// Whether a source line opens or closes a `<details>` block or its `<summary>`, so that
/// what follows it should be read as Markdown. A `<summary>` whose text runs on to the next
/// line is left alone until it closes.
fn is_details_line(line: &str) -> bool {
    let line = line.trim_start().to_ascii_lowercase();
    let tag = |name: &str| {
        line.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(|c: char| c == '>' || c.is_whitespace()))
    };
    tag("<details")
        || tag("</details")
        || tag("</summary")
        || (tag("<summary") && line.contains("</summary"))
}

/// `text` with a blank line after every `<details>` / `<summary>` line that has none
/// (outside fenced code): without one, the lines that follow are part of the HTML block and
/// their Markdown is not read. Returns the text and the byte offsets (in that text) of the
/// bytes added, for `source_offset` to map offsets back.
fn space_details(text: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(text.len());
    let mut added = Vec::new();
    let mut in_fence = false;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        }
        out.push_str(line);
        if !in_fence
            && line.ends_with('\n')
            && is_details_line(line)
            && lines.peek().is_some_and(|next| !next.trim().is_empty())
        {
            added.push(out.len());
            out.push('\n');
        }
    }
    (out, added)
}

type Events<'a> = Vec<(Event<'a>, std::ops::Range<usize>)>;

/// Whether a tag is part of a line of text rather than a block of its own.
fn is_inline(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }
    )
}

fn is_inline_end(tag: &TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image
    )
}

/// The Markdown's events, with each pair of `||` around hidden text turned into a
/// `<spoiler>` / `</spoiler>` pair of inline tags.
///
/// The first `||` has text right after it and the second has text right before it, both in
/// the same paragraph (or heading, list item, table cell), so `a || b` is left as written.
/// Not in code. In a table row, where `||` spans cells, they are written `\|\|`.
fn inline_events(markdown: &str) -> Events<'_> {
    // Text the parser split (an escaped pipe makes its own event) is put back together.
    let mut events: Events = Vec::new();
    for (event, range) in Parser::new_ext(markdown, parser_options()).into_offset_iter() {
        if let (Event::Text(text), Some((Event::Text(last), last_range))) =
            (&event, events.last_mut())
        {
            *last = format!("{last}{text}").into();
            last_range.end = range.end;
        } else {
            events.push((event, range));
        }
    }
    // Every `||`: its event, where in the text, and whether it can open and close.
    let mut marks: Vec<(usize, usize, bool, bool)> = Vec::new();
    // The marks that pair up, as `(event, place, opens)`.
    let mut paired: Vec<(usize, usize, bool)> = Vec::new();
    let mut pair_up = |marks: &mut Vec<(usize, usize, bool, bool)>| {
        let mut open = None;
        for (n, &(event, place, opens, closes)) in marks.iter().enumerate() {
            match open {
                None if opens && marks[n + 1..].iter().any(|m| m.3) => open = Some((event, place)),
                Some((e, p)) if closes => {
                    paired.push((e, p, true));
                    paired.push((event, place, false));
                    open = None;
                }
                _ => {}
            }
        }
        marks.clear();
    };
    let mut literal = 0;
    for (n, (event, _)) in events.iter().enumerate() {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::MetadataBlock(_)) => literal += 1,
            Event::End(TagEnd::CodeBlock | TagEnd::MetadataBlock(_)) => literal -= 1,
            _ => {}
        }
        match event {
            Event::Start(tag) if !is_inline(tag) => pair_up(&mut marks),
            Event::End(tag) if !is_inline_end(tag) => pair_up(&mut marks),
            Event::Text(text) if literal == 0 => {
                let mut from = 0;
                while let Some(found) = text[from..].find("||") {
                    let place = from + found;
                    from = place + 2;
                    let opens = match text[from..].chars().next() {
                        Some(c) => !c.is_whitespace(),
                        None => {
                            matches!(
                                events.get(n + 1),
                                Some((Event::Start(tag), _)) if is_inline(tag)
                            ) || matches!(
                                events.get(n + 1),
                                Some((Event::Code(_) | Event::InlineHtml(_), _))
                            )
                        }
                    };
                    let closes = match text[..place].chars().next_back() {
                        Some(c) => !c.is_whitespace(),
                        None => n.checked_sub(1).is_some_and(|before| {
                            matches!(
                                &events[before],
                                (Event::End(tag), _) if is_inline_end(tag)
                            ) || matches!(
                                &events[before],
                                (Event::Code(_) | Event::InlineHtml(_), _)
                            )
                        }),
                    };
                    marks.push((n, place, opens, closes));
                }
            }
            _ => {}
        }
    }
    pair_up(&mut marks);
    if paired.is_empty() {
        return events;
    }
    let mut out: Events = Vec::with_capacity(events.len() + paired.len() * 2);
    let mut paired = paired.into_iter().peekable();
    for (n, (event, range)) in events.into_iter().enumerate() {
        let Event::Text(text) = &event else {
            out.push((event, range));
            continue;
        };
        let mut from = 0;
        while let Some((_, place, opens)) = paired.next_if(|p| p.0 == n) {
            if place > from {
                let piece = text[from..place].to_string();
                out.push((Event::Text(piece.into()), range.start + from..range.end));
            }
            let tag = if opens { SPOILER_OPEN } else { SPOILER_CLOSE };
            out.push((
                Event::InlineHtml(tag.into()),
                range.start + place..range.end,
            ));
            from = place + 2;
        }
        if from < text.len() {
            let piece = text[from..].to_string();
            out.push((Event::Text(piece.into()), range.start + from..range.end));
        }
    }
    out
}

/// What the renderer is handed in turn: the Markdown's events, with the `<details>` blocks
/// found in its HTML made into steps of their own.
enum Step<'a> {
    Event(Event<'a>, std::ops::Range<usize>),
    /// Markdown found inside a `<details>` block's own HTML (a `<summary>`'s text, or text
    /// on a line with a tag), and where it is in the source.
    Markdown(String, usize),
    /// A `<details>` block opens. Its summary follows, up to `SummaryEnd`; `close` is the
    /// index of its `Close` step.
    Open {
        id: usize,
        open: bool,
        close: usize,
    },
    SummaryEnd,
    Close,
}

pub(crate) enum Piece<'a> {
    /// `<details>`, and whether it has the `open` attribute.
    Open(bool),
    Close,
    Summary,
    SummaryEnd,
    Text(&'a str),
}

/// A piece of HTML cut at its `<details>` and `<summary>` tags, each piece with where it
/// starts.
pub(crate) fn details_pieces(html: &str) -> Vec<(usize, Piece<'_>)> {
    // Lower case of the same length, so places in it are places in `html`.
    let lower = html.to_ascii_lowercase();
    let mut pieces = Vec::new();
    let (mut text_from, mut at) = (0, 0);
    while let Some(found) = lower[at..].find('<') {
        let start = at + found;
        let closing = lower[start + 1..].starts_with('/');
        let name_at = start + 1 + closing as usize;
        let name = ["details", "summary"].into_iter().find(|name| {
            lower[name_at..].strip_prefix(name).is_some_and(|rest| {
                rest.starts_with(|c: char| c == '>' || c == '/' || c.is_whitespace())
            })
        });
        let (Some(name), Some(end)) = (name, lower[start..].find('>')) else {
            at = start + 1;
            continue;
        };
        let end = start + end + 1;
        if start > text_from {
            pieces.push((text_from, Piece::Text(&html[text_from..start])));
        }
        let attributes = &lower[name_at + name.len()..end - 1];
        let piece = match (name, closing) {
            ("details", false) => Piece::Open(
                attributes
                    .split_whitespace()
                    .any(|a| a == "open" || a.starts_with("open=")),
            ),
            ("details", true) => Piece::Close,
            (_, false) => Piece::Summary,
            (_, true) => Piece::SummaryEnd,
        };
        pieces.push((start, piece));
        (text_from, at) = (end, end);
    }
    if text_from < html.len() {
        pieces.push((text_from, Piece::Text(&html[text_from..])));
    }
    pieces
}

/// What a `<details>` block shows for a summary when it has none of its own.
pub(crate) const NO_SUMMARY: &str = "Details";

/// The events as steps: see `Step`. A block's `<summary>` is the first thing in it; one
/// without gets "Details". A block left open closes at the end of the page.
fn details_steps(events: Events<'_>) -> Vec<Step<'_>> {
    /// How far the summary of an open block has been read.
    #[derive(PartialEq)]
    enum Summary {
        Awaited,
        Open,
        Done,
    }
    let mut steps: Vec<Step> = Vec::with_capacity(events.len());
    // The blocks open: the index of each one's `Open` step.
    let mut open: Vec<(usize, Summary)> = Vec::new();
    // Something that is not a summary follows: the innermost block's summary is over.
    fn content(steps: &mut Vec<Step>, open: &mut [(usize, Summary)]) {
        if let Some((_, summary)) = open.last_mut()
            && *summary == Summary::Awaited
        {
            steps.push(Step::Markdown(NO_SUMMARY.into(), 0));
            steps.push(Step::SummaryEnd);
            *summary = Summary::Done;
        }
    }
    fn close(steps: &mut Vec<Step>, (index, summary): (usize, Summary)) {
        match summary {
            Summary::Awaited => {
                steps.push(Step::Markdown(NO_SUMMARY.into(), 0));
                steps.push(Step::SummaryEnd);
            }
            Summary::Open => steps.push(Step::SummaryEnd),
            Summary::Done => {}
        }
        let at = steps.len();
        if let Step::Open { close, .. } = &mut steps[index] {
            *close = at;
        }
        steps.push(Step::Close);
    }
    for (event, range) in events {
        let html = match &event {
            Event::Html(html) | Event::InlineHtml(html) => Some(html),
            _ => None,
        };
        let tagged = html.is_some_and(|html| {
            let lower = html.to_ascii_lowercase();
            lower.contains("<details")
                || !open.is_empty() && lower.contains("details")
                || !open.is_empty() && lower.contains("summary")
        });
        let Some(html) = html.filter(|_| tagged || !open.is_empty()) else {
            if !matches!(
                event,
                Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock)
            ) {
                content(&mut steps, &mut open);
            }
            steps.push(Step::Event(event, range));
            continue;
        };
        if spoiler_tag(html).is_some() || img_tag(html).is_some() || is_br(html) {
            content(&mut steps, &mut open);
            steps.push(Step::Event(event, range));
            continue;
        }
        for (place, piece) in details_pieces(html) {
            let at = range.start + place;
            match piece {
                Piece::Open(shown) => {
                    content(&mut steps, &mut open);
                    open.push((steps.len(), Summary::Awaited));
                    steps.push(Step::Open {
                        id: at,
                        open: shown,
                        close: usize::MAX,
                    });
                }
                Piece::Summary => {
                    if let Some((_, summary)) = open.last_mut()
                        && *summary == Summary::Awaited
                    {
                        *summary = Summary::Open;
                    }
                }
                Piece::SummaryEnd => {
                    if let Some((_, summary)) = open.last_mut()
                        && *summary == Summary::Open
                    {
                        *summary = Summary::Done;
                        steps.push(Step::SummaryEnd);
                    }
                }
                Piece::Close => {
                    if let Some(block) = open.pop() {
                        close(&mut steps, block);
                    }
                }
                Piece::Text(text) if text.trim().is_empty() => {}
                Piece::Text(text) if open.is_empty() => {
                    let event = match &event {
                        Event::Html(_) => Event::Html(text.to_string().into()),
                        _ => Event::InlineHtml(text.to_string().into()),
                    };
                    steps.push(Step::Event(event, range.clone()));
                }
                Piece::Text(text) => {
                    content(&mut steps, &mut open);
                    steps.push(Step::Markdown(text.to_string(), at));
                }
            }
        }
    }
    while let Some(block) = open.pop() {
        close(&mut steps, block);
    }
    steps
}

/// A `<details>` block being drawn.
struct Details {
    /// Index into the renderer's spoilers.
    spoiler: usize,
    /// The step it closes at.
    close: usize,
    /// First line of its summary, and how many prefixes there were outside it.
    line: usize,
    prefixes: usize,
}

/// Narrowest a text column is squeezed to when a table is wider than the page.
const MIN_TABLE_COLUMN: usize = 10;

struct Renderer<'a> {
    width: usize,
    /// Rows available for one image (frame included).
    height: u16,
    ctx: &'a mut dyn Context,
    lines: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    cur_width: usize,
    /// How many of the line's first spans are its prefix (indent, quote bar, bullet).
    cur_prefix: usize,
    at_line_start: bool,
    need_blank: bool,
    /// One continuation prefix per open list item / block quote.
    prefixes: Vec<Span<'static>>,
    /// Replaces the innermost prefix on the next line only (the list bullet).
    first_prefix: Option<Span<'static>>,
    styles: Vec<Style>,
    /// How many `<mark>` tags are open; text written meanwhile is highlighted.
    marks: usize,
    /// The inline spoiler being written (an index into `spoilers`), and whether it is shown.
    spoiler: Option<(usize, bool)>,
    spoilers: Vec<Spoiler>,
    /// The `<details>` blocks open, innermost last.
    details: Vec<Details>,
    /// How many HTML blocks are open.
    html_depth: usize,
    /// The HTML block being read ends with a shown block's summary: no blank line between
    /// that and what it hides.
    no_gap: bool,
    /// Markdown from inside a `<details>` block's own HTML is being drawn. Its places in the
    /// source are rough, so its task boxes cannot be ticked.
    nested: bool,
    links: Vec<Link>,
    cur_link: Option<usize>,
    images: Vec<ImageSlot>,
    items: Vec<Item>,
    headings: Vec<Heading>,
    tasks: Vec<TaskSlot>,
    /// Style to pad the rest of each line with while set (heading bands and underlines).
    line_fill: Option<Style>,
    /// Source of a ```diaBits block being collected.
    diagram: Option<String>,
    /// The heading being written: level, first line, and its text so far.
    heading: Option<(u8, usize, String)>,
    /// `None` for bullet lists, `Some(next number)` for ordered ones.
    lists: Vec<Option<u64>>,
    in_code_block: bool,
    /// A nested list just ended: separate the next item of the outer list with a blank line.
    blank_after_nested: bool,
    /// The image tag being read: its path, its alt text so far, and the size after the path.
    image_alt: Option<(String, String, ImageSize)>,
    /// Ignore text events (used for wiki links that show the page title instead).
    skip_text: bool,
    /// The page's leading `# Title` is being read for the outline but not drawn: the
    /// breadcrumbs already show it.
    hiding_title: bool,
    table: Option<Table>,
    anchors: Vec<(String, usize)>,
    /// Anchors read but not yet placed: they mark the next line something is written on.
    pending_anchors: Vec<String>,
    /// Text ending in an unfinished `{#anchor`, waiting for the rest.
    held: Option<String>,
    /// `lines.len()` when the current block began, and whether `start_block` put a blank
    /// line before it (a block that then draws nothing, like a lone `{#anchor}`, takes it
    /// back so the page does not get a double gap).
    block_start: usize,
    block_blank: bool,
    /// Where in the Markdown the event being drawn starts (the furthest so far), and that
    /// place for each line written: see `Rendered::sources`.
    source: usize,
    sources: Vec<usize>,
}

pub const PAGE_LINK: Style = Style::new()
    .fg(Color::Cyan)
    .add_modifier(Modifier::UNDERLINED);
pub const MISSING_LINK: Style = Style::new()
    .fg(Color::Red)
    .add_modifier(Modifier::UNDERLINED);
pub const EXTERNAL_LINK: Style = Style::new()
    .fg(Color::Blue)
    .add_modifier(Modifier::UNDERLINED);
const CODE: Style = Style::new().fg(Color::Magenta);
/// Text between `<mark>` and `</mark>`. It replaces the text's own colour (a link's, a code
/// span's) so the words stay readable on yellow; bold, underline and the rest are kept.
const MARK: Style = Style::new().fg(Color::Black).bg(Color::Yellow);
/// First of the private-use characters that stand in for links in a diagram's source.
const DIAGRAM_LINK_MARK: u32 = 0xE000;
const DIM: Style = Style::new().add_modifier(Modifier::DIM);
/// Inline text that was hidden and is now shown: a band behind it says where it starts and
/// ends, and that a click hides it again.
const REVEALED: Style = Style::new().bg(Color::DarkGray);
/// The triangle before a `<details>` block's summary.
const DETAILS_MARK: Style = Style::new().fg(Color::Yellow);
/// Lines and shapes of a diaBits diagram.
const DIAGRAM: Style = Style::new().fg(Color::Cyan);
/// The frame around an image; the UI recolors it when the image is selected.
pub const FRAME: Style = Style::new().add_modifier(Modifier::DIM);

impl Renderer<'_> {
    fn style(&self) -> Style {
        *self.styles.last().unwrap()
    }

    fn push_style(&mut self, patch: Style) {
        let s = self.style().patch(patch);
        self.styles.push(s);
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn prefix_width(&self) -> usize {
        self.prefixes.iter().map(|p| p.width()).sum()
    }

    fn start_line(&mut self) {
        let mut spans = self.prefixes.clone();
        // The bullet stays pending until a line carrying it is written, so a loose list item
        // (whose text starts a new paragraph) still gets it.
        if let Some(first) = &self.first_prefix
            && let Some(last) = spans.last_mut()
        {
            *last = first.clone();
        }
        self.cur_width = spans.iter().map(|s| s.width()).sum();
        self.cur_prefix = spans.len();
        self.cur = spans;
        self.at_line_start = true;
    }

    fn newline(&mut self) {
        if let Some(fill) = self.line_fill
            && self.cur_width < self.width
        {
            self.cur
                .push(Span::styled(" ".repeat(self.width - self.cur_width), fill));
        }
        let line = Line::from(std::mem::take(&mut self.cur));
        self.lines.push(line);
        self.first_prefix = None;
        self.start_line();
    }

    /// End the current line if anything was written on it.
    fn finish_line(&mut self) {
        if !self.at_line_start {
            self.newline();
        }
    }

    fn blank_line(&mut self) {
        let mut spans = self.prefixes.clone();
        if let Some(last) = spans.last_mut() {
            last.content = last.content.trim_end().to_string().into();
        }
        self.lines.push(Line::from(spans));
    }

    /// Called before a block element: separates it from the previous block.
    fn start_block(&mut self) {
        self.finish_line();
        self.block_blank = self.need_blank && !self.lines.is_empty();
        if self.block_blank {
            self.blank_line();
        }
        self.block_start = self.lines.len();
        self.need_blank = false;
        self.no_gap = false;
        self.start_line();
    }

    fn end_block(&mut self) {
        self.finish_line();
        if self.block_blank && self.at_line_start && self.lines.len() == self.block_start {
            // Nothing was drawn for the block: no gap for it either.
            self.lines.pop();
        }
        self.block_blank = false;
        self.need_blank = true;
    }

    fn emit(&mut self, text: &str, style: Style, link: Option<usize>) {
        if text.is_empty() {
            return;
        }
        let style = if self.marks > 0 && text != "\n" {
            style.patch(MARK)
        } else {
            style
        };
        for name in self.pending_anchors.drain(..) {
            self.anchors.push((name, self.lines.len()));
        }
        if let Some((_, _, heading_text)) = &mut self.heading {
            heading_text.push_str(text);
        }
        if let Some(table) = &mut self.table {
            if let Some(cell) = table.rows.last_mut().and_then(|r| r.last_mut()) {
                cell.chunks.push(Chunk {
                    text: text.to_string(),
                    style,
                    link,
                    spoiler: self.spoiler.map(|(spoiler, _)| spoiler),
                });
            }
            return;
        }
        self.cur.push(Span::styled(text.to_string(), style));
        self.cur_width += text.width();
        self.at_line_start = false;
        if let Some((spoiler, _)) = self.spoiler {
            self.spoilers[spoiler]
                .spans
                .push((self.lines.len(), self.cur.len() - 1));
        }
        if let Some(link) = link {
            self.links[link]
                .spans
                .push((self.lines.len(), self.cur.len() - 1));
        }
    }

    /// Write inline text, wrapping at word boundaries.
    fn write(&mut self, text: &str) {
        let style = self.style();
        self.write_styled(text, style);
    }

    /// Write inline text in `style`, wrapping at word boundaries; a word wider than the line
    /// is broken across lines.
    fn write_styled(&mut self, text: &str, style: Style) {
        use unicode_width::UnicodeWidthChar;
        let link = self.cur_link;
        // Hidden text is drawn as blocks of the same width; shown again, on a band.
        let masked;
        let (text, style) = match self.spoiler {
            Some((_, false)) => {
                masked = mask(text);
                (masked.as_str(), DIM)
            }
            Some((_, true)) => (text, style.patch(REVEALED)),
            None => (text, style),
        };
        if self.table.is_some() {
            self.emit(&text.replace('\n', " "), style, link);
            return;
        }
        for word in text.split_inclusive(' ') {
            let w = word.trim_end().width();
            if !self.at_line_start && self.cur_width + w > self.width {
                self.wrap_before(w);
            }
            if self.at_line_start && word.trim().is_empty() {
                continue;
            }
            if self.cur_width + w <= self.width {
                self.emit(word, style, link);
                continue;
            }
            let (mut piece, mut piece_width) = (String::new(), 0);
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if self.cur_width + piece_width + cw > self.width
                    && !(piece.is_empty() && self.at_line_start)
                {
                    self.emit(&piece, style, link);
                    (piece, piece_width) = (String::new(), 0);
                    self.newline();
                    if c == ' ' {
                        continue;
                    }
                }
                piece.push(c);
                piece_width += cw;
            }
            self.emit(&piece, style, link);
        }
    }

    /// Start a new line for a word `w` columns wide that does not fit on this one. A word is
    /// what stands between two spaces, however it is styled: when the line ends part-way
    /// through one (`(` before a link, a link before its `,` or `)`), that part goes to the new
    /// line too, so the word stays whole. Not when it would not fit there either.
    fn wrap_before(&mut self, w: usize) {
        let line = self.lines.len();
        let mut tail: Vec<(String, Style, Option<usize>, Option<usize>)> = Vec::new();
        let mid_word = self.cur.len() > self.cur_prefix
            && self.cur.last().is_some_and(|s| !s.content.ends_with(' '));
        // The last span with a space in it: the word starts after that space.
        let cut = (self.cur_prefix..self.cur.len())
            .rev()
            .find_map(|i| self.cur[i].content.rfind(' ').map(|at| (i, at + 1)));
        if mid_word && let Some((i, at)) = cut {
            let prefix: usize = self.cur[..self.cur_prefix].iter().map(|s| s.width()).sum();
            let width = self.cur[i].content[at..].width()
                + self.cur[i + 1..].iter().map(|s| s.width()).sum::<usize>();
            if prefix + width + w <= self.width {
                let link_of = |links: &[Link], span: usize| {
                    links.iter().position(|l| l.spans.contains(&(line, span)))
                };
                let spoiler_of = |spoilers: &[Spoiler], span: usize| {
                    spoilers
                        .iter()
                        .position(|s| s.spans.contains(&(line, span)))
                };
                if at < self.cur[i].content.len() {
                    let link = link_of(&self.links, i);
                    tail.push((
                        self.cur[i].content[at..].to_string(),
                        self.cur[i].style,
                        link,
                        spoiler_of(&self.spoilers, i),
                    ));
                }
                for j in i + 1..self.cur.len() {
                    let link = link_of(&self.links, j);
                    tail.push((
                        self.cur[j].content.to_string(),
                        self.cur[j].style,
                        link,
                        spoiler_of(&self.spoilers, j),
                    ));
                }
                for link in &mut self.links {
                    link.spans.retain(|&(l, span)| !(l == line && span > i));
                }
                for spoiler in &mut self.spoilers {
                    spoiler.spans.retain(|&(l, span)| !(l == line && span > i));
                }
                self.cur.truncate(i + 1);
                let kept = self.cur[i].content[..at].to_string();
                self.cur[i].content = kept.into();
                self.cur_width -= width;
            }
        }
        self.trim_trailing_space();
        self.newline();
        for (text, style, link, spoiler) in tail {
            self.cur_width += text.width();
            self.cur.push(Span::styled(text, style));
            self.at_line_start = false;
            let span = (self.lines.len(), self.cur.len() - 1);
            if let Some(link) = link {
                self.links[link].spans.push(span);
            }
            if let Some(spoiler) = spoiler {
                self.spoilers[spoiler].spans.push(span);
            }
        }
    }

    /// Start a new line within the paragraph, or within the table cell being written.
    fn line_break(&mut self) {
        if self.table.is_some() {
            let style = self.style();
            self.emit("\n", style, None);
            return;
        }
        self.trim_trailing_space();
        self.at_line_start = false;
        self.newline();
    }

    fn trim_trailing_space(&mut self) {
        if let Some(last) = self.cur.last_mut() {
            let trimmed = last.content.trim_end().to_string();
            self.cur_width -= last.content.width() - trimmed.width();
            last.content = trimmed.into();
        }
    }

    fn write_code_block(&mut self, text: &str) {
        let style = self.style().patch(CODE);
        for piece in text.split_inclusive('\n') {
            let body = piece.strip_suffix('\n');
            self.emit(body.unwrap_or(piece), style, None);
            if body.is_some() {
                self.at_line_start = false;
                self.newline();
            }
        }
    }

    fn link_style(target: &LinkTarget) -> Style {
        match target {
            LinkTarget::Page(_) | LinkTarget::Image(_) => PAGE_LINK,
            LinkTarget::Missing(_) => MISSING_LINK,
            LinkTarget::External(_) => EXTERNAL_LINK,
        }
    }

    fn start_link(&mut self, link_type: LinkType, dest: &str) {
        if matches!(self.spoiler, Some((_, false))) {
            // In hidden text a link is not one: where it goes would give it away.
            self.push_style(Style::default());
            return;
        }
        let dest = wiki_dest(link_type, dest);
        let target = self.ctx.resolve(dest);
        let style = Self::link_style(&target);
        let is_wiki = matches!(link_type, LinkType::WikiLink { .. });
        let show_title = matches!(link_type, LinkType::WikiLink { has_pothole: false });
        self.links.push(Link {
            target: target.clone(),
            anchor: link_anchor(dest),
            spans: Vec::new(),
        });
        self.cur_link = Some(self.links.len() - 1);
        self.items.push(Item::Link(self.links.len() - 1));
        self.push_style(style);
        if show_title {
            let text = match &target {
                LinkTarget::Page(id) => self.ctx.title(id),
                _ => dest.to_string(),
            };
            self.write(&text);
            self.skip_text = true;
        } else if is_wiki && matches!(target, LinkTarget::Missing(_)) {
            // Piped link to a page that does not exist yet: keep the label, the color says it all.
        }
    }

    fn end_link(&mut self) {
        self.skip_text = false;
        self.cur_link = None;
        self.pop_style();
    }

    fn end_image(&mut self) {
        let Some((dest, alt, size)) = self.image_alt.take() else {
            return;
        };
        // `![alt|300x200](pic.png)`: a size closing the alt text is not part of the caption.
        let sized = alt
            .rsplit_once('|')
            .and_then(|(alt, size)| Some((alt.trim_end().to_string(), ImageSize::parse(size)?)));
        let (alt, size) = match sized {
            Some((alt, alt_size)) if size == ImageSize::default() => (alt, alt_size),
            Some((alt, _)) => (alt, size),
            None => (alt, size),
        };
        self.image(&dest, &alt, size);
    }

    /// An image on the page: `dest` as written, shown at `size`.
    fn image(&mut self, dest: &str, alt: &str, size: ImageSize) {
        let placeholder = if alt.is_empty() {
            format!("[image: {dest}]")
        } else {
            format!("[image: {alt}]")
        };
        if matches!(self.spoiler, Some((_, false))) {
            // Hidden with the text it is in.
            self.write("image");
            return;
        }
        let Some(path) = self.ctx.image_path(dest) else {
            self.write(&placeholder);
            return;
        };
        let x = self.prefix_width();
        if self.table.is_some() {
            self.table_image(path, size, &placeholder, x);
            return;
        }
        // Leave room for the one-cell frame around the image.
        let max_width = self.width.saturating_sub(x + 2).max(1) as u16;
        let max_height = self.height.saturating_sub(2).max(1);
        match self.ctx.image_size(&path, size, max_width, max_height) {
            Some((width, height)) => {
                self.finish_line();
                self.images.push(ImageSlot {
                    path,
                    line: self.lines.len(),
                    x: x as u16 + 1,
                    width,
                    height,
                    size,
                    max_width,
                    max_height,
                });
                self.items.push(Item::Image(self.images.len() - 1));
                let w = width as usize;
                self.frame_line(&format!("╭{}╮", "─".repeat(w)));
                for _ in 0..height {
                    self.frame_line(&format!("│{}│", " ".repeat(w)));
                }
                self.frame_line(&format!("╰{}╯", "─".repeat(w)));
                if !alt.is_empty() {
                    let style = self.style().patch(DIM.add_modifier(Modifier::ITALIC));
                    self.emit(alt, style, None);
                    self.newline();
                }
            }
            _ => {
                let style = self.style().patch(DIM);
                self.emit(&placeholder, style, None);
            }
        }
    }

    /// Draw a diaBits block, or show its source with the problem when it does not parse.
    fn end_diagram(&mut self, source: &str) {
        self.finish_line();
        let (marked, links) = self.mark_diagram_links(source);
        // Its labels wrap when it would be wider than the room left on the page.
        let room = self.width.saturating_sub(self.prefix_width());
        match crate::diabits::render(&marked, Some(room)) {
            Ok(lines) => {
                let mut drawn: Vec<(Option<usize>, usize)> = vec![(None, 0); links.len()];
                for line in lines {
                    self.diagram_line(&line, &links, &mut drawn);
                    self.newline();
                }
            }
            Err(problem) => {
                let style = self.style().patch(CODE);
                for line in source.lines() {
                    self.emit(line, style, None);
                    self.newline();
                }
                self.emit(&format!("diaBits: {problem}"), MISSING_LINK, None);
                self.newline();
            }
        }
        self.need_blank = true;
    }

    /// Each `[[page]]` / `[[page|label]]` in a diagram's source is replaced by a run of one
    /// private-use character (a different one per link) as wide as the text it shows, so
    /// the diagram is laid out around the text without ever parsing it. The spaces between
    /// the words of that text stay spaces: a label can wrap inside a link. Returns the
    /// marked source and, per link, its text and target; `diagram_line` swaps the runs back.
    #[allow(clippy::type_complexity)]
    fn mark_diagram_links(
        &self,
        source: &str,
    ) -> (String, Vec<(String, LinkTarget, Option<String>)>) {
        use unicode_width::UnicodeWidthChar;
        let mut out = String::with_capacity(source.len());
        let mut links = Vec::new();
        let mut rest = source;
        while !rest.is_empty() {
            // `a[[[page]]]`: the link starts at the last of the opening brackets.
            if let Some(inner) = rest.strip_prefix("[[")
                && !inner.starts_with('[')
                && let Some(close) = inner.find("]]")
                && !inner[..close].contains('\n')
            {
                let body = &inner[..close];
                let (raw, label) = body
                    .split_once('|')
                    .map_or((body, None), |(t, l)| (t, Some(l)));
                let target = self.ctx.resolve(raw);
                let text = match (label, &target) {
                    (Some(label), _) => label.to_string(),
                    (None, LinkTarget::Page(id)) => self.ctx.title(id),
                    (None, _) => raw.to_string(),
                };
                let mark = char::from_u32(DIAGRAM_LINK_MARK + links.len() as u32).unwrap();
                let words: Vec<&str> = text.split_whitespace().collect();
                let text = if words.is_empty() {
                    out.extend(std::iter::repeat_n(mark, text.width().max(1)));
                    text
                } else {
                    for (i, word) in words.iter().enumerate() {
                        if i > 0 {
                            out.push(' ');
                        }
                        let columns: usize = word.chars().filter_map(|c| c.width()).sum();
                        out.extend(std::iter::repeat_n(mark, columns));
                    }
                    words.join(" ")
                };
                links.push((text, target, link_anchor(raw)));
                rest = &inner[close + 2..];
            } else {
                let c = rest.chars().next().unwrap();
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        (out, links)
    }

    /// One drawn line of a diagram: the drawing itself, with each run of a link's marker
    /// written as the words of that link's text it stands for. A link wrapped over several
    /// rows of its shape is one link in several pieces; `drawn` keeps, per link, its index
    /// once it has one and how much of its text is written.
    fn diagram_line(
        &mut self,
        line: &str,
        links: &[(String, LinkTarget, Option<String>)],
        drawn: &mut [(Option<usize>, usize)],
    ) {
        use unicode_width::UnicodeWidthChar;
        let mut plain = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            let k = (c as u32).wrapping_sub(DIAGRAM_LINK_MARK) as usize;
            if (c as u32) < DIAGRAM_LINK_MARK || k >= links.len() {
                plain.push(c);
                continue;
            }
            // The columns of marker in this piece: its words, and the spaces between them.
            let mut columns = 1usize;
            loop {
                while chars.peek() == Some(&c) {
                    chars.next();
                    columns += 1;
                }
                let mut ahead = chars.clone();
                if ahead.next() != Some(' ') || ahead.next() != Some(c) {
                    break;
                }
                chars.next();
            }
            self.emit(&plain, DIAGRAM, None);
            plain.clear();
            let (text, target, anchor) = &links[k];
            let index = *drawn[k].0.get_or_insert_with(|| {
                self.links.push(Link {
                    target: target.clone(),
                    anchor: anchor.clone(),
                    spans: Vec::new(),
                });
                self.items.push(Item::Link(self.links.len() - 1));
                self.links.len() - 1
            });
            // That many columns of the text from where the last piece ended, with the
            // spaces among them (the one a break fell on is passed over).
            let rest = text[drawn[k].1..].trim_start();
            let start = text.len() - rest.len();
            let mut end = rest.len();
            for (i, ch) in rest.char_indices() {
                let width = ch.width().unwrap_or(0);
                if columns == 0 && (width > 0 || ch.is_whitespace()) {
                    end = i;
                    break;
                }
                if !ch.is_whitespace() {
                    columns = columns.saturating_sub(width);
                }
            }
            drawn[k].1 = start + end;
            self.emit(&rest[..end], Self::link_style(target), Some(index));
        }
        self.emit(&plain, DIAGRAM, None);
        self.at_line_start = false;
    }

    /// One line of an image frame, after any list or quote prefix.
    fn frame_line(&mut self, text: &str) {
        self.start_line();
        self.cur.push(Span::styled(text.to_string(), FRAME));
        self.at_line_start = false;
        self.newline();
    }

    /// An image inside a table cell.
    ///
    /// Kept for `end_table` to lay out: the frame goes in the cell, the row grows to the frame's
    /// height, and the text in the other cells wraps beside it — which is how a page puts a
    /// picture on the left and its details on the right. The image is bounded to half the page
    /// so there is always room for the text. Its slot is registered now, with the position filled
    /// in when the table is drawn, so `n`/`p` reach it in document order.
    fn table_image(&mut self, path: PathBuf, size: ImageSize, placeholder: &str, x: usize) {
        let max_width = (self.width.saturating_sub(x) / 2).saturating_sub(2).max(1) as u16;
        let max_height = self.height.saturating_sub(2).max(1);
        let Some((width, height)) = self.ctx.image_size(&path, size, max_width, max_height) else {
            self.write(placeholder);
            return;
        };
        let cell = self
            .table
            .as_mut()
            .and_then(|t| t.rows.last_mut())
            .and_then(|r| r.last_mut());
        match cell {
            Some(cell) if cell.image.is_none() => {
                self.images.push(ImageSlot {
                    path,
                    line: 0,
                    x: 0,
                    width,
                    height,
                    size,
                    max_width,
                    max_height,
                });
                self.items.push(Item::Image(self.images.len() - 1));
                cell.image = Some(self.images.len() - 1);
            }
            // A second image in one cell, or no cell to put it in: say so rather than lose it.
            _ => self.write(placeholder),
        }
    }

    /// Lay a cell's chunks out in lines no wider than `width`, handing `put` each piece of text
    /// in turn with the chunk it is from, and `None` where a new line starts. A word is what
    /// stands between two spaces, however many chunks it is made of (`(`, a link, `,`): it
    /// wraps whole. A word longer than the width is broken across lines, so the column stays
    /// straight, and a `\n` (from `<br>`) always starts a new line.
    fn lay_cell<'a>(
        chunks: &'a [Chunk],
        width: usize,
        put: &mut dyn FnMut(Option<(usize, &'a str)>),
    ) {
        let mut used = 0usize;
        let mut word: Vec<(usize, &'a str)> = Vec::new();
        let place = |word: &mut Vec<(usize, &'a str)>,
                     used: &mut usize,
                     put: &mut dyn FnMut(Option<(usize, &'a str)>)| {
            let full: usize = word.iter().map(|(_, part)| part.width()).sum();
            let trailing = word
                .last()
                .map_or(0, |(_, part)| part.width() - part.trim_end().width());
            if full - trailing <= width {
                if *used > 0 && *used + full - trailing > width {
                    put(None);
                    *used = 0;
                }
                if *used == 0 && full == trailing {
                    word.clear();
                    return;
                }
                for part in word.drain(..) {
                    put(Some(part));
                }
                *used += full;
                return;
            }
            // Too long for any line: broken where it must be.
            for (chunk, part) in word.drain(..) {
                for piece in Self::break_word(part, width) {
                    let w = piece.trim_end().width();
                    if *used > 0 && *used + w > width {
                        put(None);
                        *used = 0;
                    }
                    if *used == 0 && piece.trim().is_empty() {
                        continue;
                    }
                    put(Some((chunk, piece)));
                    *used += piece.width();
                }
            }
        };
        for (n, chunk) in chunks.iter().enumerate() {
            for (i, segment) in chunk.text.split('\n').enumerate() {
                if i > 0 {
                    place(&mut word, &mut used, put);
                    put(None);
                    used = 0;
                }
                for part in segment.split_inclusive(' ') {
                    word.push((n, part));
                    if part.ends_with(' ') {
                        place(&mut word, &mut used, put);
                    }
                }
            }
        }
        place(&mut word, &mut used, put);
    }

    /// Word-wrap a cell's chunks into lines no wider than `width` (see `lay_cell`), keeping
    /// each chunk's style and link.
    fn wrap_cell(chunks: &[Chunk], width: usize) -> Vec<Vec<Chunk>> {
        let mut lines: Vec<Vec<Chunk>> = vec![Vec::new()];
        let trim = |lines: &mut Vec<Vec<Chunk>>| {
            if let Some(last) = lines.last_mut().and_then(|l| l.last_mut()) {
                last.text = last.text.trim_end().to_string();
            }
        };
        Self::lay_cell(chunks, width, &mut |piece| {
            let Some((n, text)) = piece else {
                trim(&mut lines);
                lines.push(Vec::new());
                return;
            };
            let chunk = &chunks[n];
            let line = lines.last_mut().expect("a line is always open");
            match line.last_mut() {
                Some(last)
                    if last.style == chunk.style
                        && last.link == chunk.link
                        && last.spoiler == chunk.spoiler =>
                {
                    last.text.push_str(text);
                }
                _ => line.push(Chunk {
                    text: text.to_string(),
                    style: chunk.style,
                    link: chunk.link,
                    spoiler: chunk.spoiler,
                }),
            }
        });
        trim(&mut lines);
        lines
    }

    /// How many lines `wrap_cell` would wrap the chunks to, without building them.
    fn cell_lines(chunks: &[Chunk], width: usize) -> usize {
        let mut lines = 1;
        Self::lay_cell(chunks, width, &mut |piece| {
            if piece.is_none() {
                lines += 1;
            }
        });
        lines
    }

    /// A word as pieces no wider than `width` (its trailing space rides on the last piece).
    fn break_word(word: &str, width: usize) -> Vec<&str> {
        use unicode_width::UnicodeWidthChar;
        let mut pieces = Vec::new();
        let (mut start, mut used) = (0, 0);
        for (i, ch) in word.trim_end().char_indices() {
            let w = ch.width().unwrap_or(0);
            if used > 0 && used + w > width {
                pieces.push(&word[start..i]);
                (start, used) = (i, 0);
            }
            used += w;
        }
        pieces.push(&word[start..]);
        pieces
    }

    /// Draw the table: columns as wide as their widest cell, squeezed to the page and wrapped
    /// when they would not fit, and rows as tall as their tallest cell — an image's frame, or
    /// the wrapped text beside it.
    ///
    /// Cells can span. A cell holding only `^^` is merged into the cell above it, and one
    /// holding only `<<` into the cell to its left, so a picture can sit beside two rows of
    /// text, or a heading run across the table. A marker with nothing to merge into is drawn
    /// as an empty cell.
    fn end_table(&mut self) {
        let Some(table) = self.table.take() else {
            return;
        };
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let rows = table.rows.len();
        let marker = |cell: &Cell| -> Option<&'static str> {
            // Only as plain text: in `code` (or bold, or a link) the mark is itself shown.
            if cell.image.is_some() || cell.chunks.iter().any(|c| c.style != Style::default()) {
                return None;
            }
            let text: String = cell.chunks.iter().map(|c| c.text.as_str()).collect();
            match text.trim() {
                "^^" | "^" => Some("^^"),
                "<<" | "<" => Some("<<"),
                _ => None,
            }
        };
        let empty = Cell::default();
        let at = |r: usize, c: usize| table.rows[r].get(c).unwrap_or(&empty);

        // Which cell owns each grid position, and how far each owning cell spans.
        struct Placed {
            row: usize,
            col: usize,
            rows: usize,
            cols: usize,
            /// A merge marker that found nothing to merge into: drawn as an empty cell.
            blank: bool,
        }
        let mut placed: Vec<Placed> = Vec::new();
        let mut owner: Vec<Vec<Option<usize>>> = vec![vec![None; columns]; rows];
        for r in 0..rows {
            for c in 0..columns {
                if owner[r][c].is_some() {
                    continue;
                }
                let mark = marker(at(r, c));
                let merged = match mark {
                    Some("<<") if c > 0 => {
                        owner[r][c - 1].filter(|&o| placed[o].row == r).map(|o| {
                            placed[o].cols += 1;
                            o
                        })
                    }
                    Some("^^") if r > 0 => owner[r - 1][c]
                        .filter(|&o| placed[o].col == c && placed[o].row + placed[o].rows == r)
                        .map(|o| {
                            placed[o].rows += 1;
                            for cc in c..(c + placed[o].cols).min(columns) {
                                owner[r][cc] = Some(o);
                            }
                            o
                        }),
                    _ => None,
                };
                if let Some(o) = merged {
                    owner[r][c] = Some(o);
                } else {
                    placed.push(Placed {
                        row: r,
                        col: c,
                        rows: 1,
                        cols: 1,
                        blank: mark.is_some(),
                    });
                    owner[r][c] = Some(placed.len() - 1);
                }
            }
        }
        let cell_of = |p: &Placed| if p.blank { &empty } else { at(p.row, p.col) };
        let natural = |cell: &Cell| -> usize {
            let text: String = cell.chunks.iter().map(|c| c.text.as_str()).collect();
            let text = text.split('\n').map(|l| l.width()).max().unwrap_or(0);
            match cell.image {
                Some(i) => text.max(self.images[i].width as usize + 2),
                None => text,
            }
        };

        // Column widths: the widest single-column cell, then widened where a spanning cell
        // needs more than its columns give it.
        let mut widths = vec![0usize; columns];
        let mut has_image = vec![false; columns];
        for p in &placed {
            let cell = cell_of(p);
            if cell.image.is_some() {
                has_image[p.col] = true;
            }
            if p.cols == 1 {
                widths[p.col] = widths[p.col].max(natural(cell));
            }
        }
        for p in placed.iter().filter(|p| p.cols > 1) {
            let last = (p.col + p.cols).min(columns) - 1;
            let have: usize = widths[p.col..=last].iter().sum::<usize>() + 3 * (last - p.col);
            let need = natural(cell_of(p));
            if need > have {
                widths[last] += need - have;
            }
        }
        // The longest word in each column: squeezed narrower than that, a word would be broken.
        let mut longest_word = vec![0usize; columns];
        for p in placed.iter().filter(|p| p.cols == 1) {
            let text: String = cell_of(p).chunks.iter().map(|c| c.text.as_str()).collect();
            let longest = text
                .split([' ', '\n'])
                .map(|w| w.width())
                .max()
                .unwrap_or(0);
            longest_word[p.col] = longest_word[p.col].max(longest);
        }
        // Fit the table to the page. Image columns keep their width: a frame cannot wrap.
        // Text columns first keep room for their longest word; only when the page is too
        // narrow even for that do they go down to MIN_TABLE_COLUMN, breaking the words that
        // no longer fit.
        let available = self
            .width
            .saturating_sub(self.prefix_width() + 3 * (columns - 1));
        let floors_for = |least: &dyn Fn(usize) -> usize| -> Vec<usize> {
            (0..columns)
                .map(|i| {
                    if has_image[i] {
                        widths[i]
                    } else {
                        widths[i].min(least(i))
                    }
                })
                .collect()
        };
        let whole_words = floors_for(&|i| longest_word[i].max(MIN_TABLE_COLUMN));
        let floors = if whole_words.iter().sum::<usize>() <= available {
            whole_words
        } else {
            floors_for(&|_| MIN_TABLE_COLUMN)
        };

        let span_width = |widths: &[usize], p: &Placed| -> usize {
            let last = (p.col + p.cols).min(columns) - 1;
            widths[p.col..=last].iter().sum::<usize>() + 3 * (last - p.col)
        };
        // How many lines a text cell wraps to at a width; remembered, as the layout below
        // tries many widths.
        let wrapped_lines = std::cell::RefCell::new(vec![Vec::<usize>::new(); placed.len()]);
        let tall = |o: usize, width: usize| -> usize {
            let cell = cell_of(&placed[o]);
            if let Some(img) = cell.image {
                return self.images[img].height as usize + 2;
            }
            let mut known = wrapped_lines.borrow_mut();
            let known = &mut known[o];
            if known.len() <= width {
                known.resize(width + 1, 0);
            }
            if known[width] == 0 {
                known[width] = Self::cell_lines(&cell.chunks, width);
            }
            known[width]
        };
        // Row heights: the tallest single-row cell, then stretched where a cell spanning rows
        // needs more than its rows (and the blank lines between them) give it.
        let row_heights = |widths: &[usize], gaps: bool| -> Vec<usize> {
            let mut heights = vec![1usize; rows];
            for (i, p) in placed.iter().enumerate() {
                if p.rows == 1 {
                    heights[p.row] = heights[p.row].max(tall(i, span_width(widths, p)));
                }
            }
            for (i, p) in placed.iter().enumerate().filter(|(_, p)| p.rows > 1) {
                let last = (p.row + p.rows).min(rows) - 1;
                let between = if gaps { last - p.row } else { 0 };
                let have: usize = heights[p.row..=last].iter().sum::<usize>() + between;
                let need = tall(i, span_width(widths, p));
                if need > have {
                    heights[last] += need - have;
                }
            }
            heights
        };
        let total = |widths: &[usize]| -> usize { row_heights(widths, false).iter().sum() };

        if widths.iter().sum::<usize>() > available {
            // Too wide: start every column at its floor, then hand out the spare width where
            // it saves the most lines per column of width, so the table is as short as it can
            // be rather than squeezing whichever column happens to be widest.
            let natural = std::mem::replace(&mut widths, floors);
            let mut spare = available.saturating_sub(widths.iter().sum());
            let mut height = total(&widths);
            while spare > 0 {
                let mut best: Option<(usize, usize, usize)> = None; // (column, extra, lines)
                for i in 0..columns {
                    let room = natural[i].saturating_sub(widths[i]).min(spare);
                    let mut trial = widths.clone();
                    for extra in 1..=room {
                        trial[i] = widths[i] + extra;
                        // The table only gets shorter where a cell in this column does.
                        let shrinks = placed.iter().enumerate().any(|(o, p)| {
                            (p.col..p.col + p.cols).contains(&i)
                                && tall(o, span_width(&trial, p)) < tall(o, span_width(&widths, p))
                        });
                        if !shrinks {
                            continue;
                        }
                        let h = total(&trial);
                        if h < height {
                            let saved = height - h;
                            // Most lines saved per column given.
                            if best.is_none_or(|(_, e, s)| saved * e > s * extra) {
                                best = Some((i, extra, saved));
                            }
                            break;
                        }
                    }
                }
                // A row held up by more than one cell only gets shorter when they all widen
                // together: try taking each row a line shorter.
                let mut best_row: Option<(Vec<usize>, usize, usize)> = None; // (widths, extra, lines)
                let shorter = row_heights(&widths, false);
                let mut tried = std::collections::HashSet::new();
                for (r, &h) in shorter.iter().enumerate().filter(|&(_, &h)| h > 1) {
                    let mut trial = widths.clone();
                    let fits = placed
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| p.row == r && p.rows == 1 && p.cols == 1)
                        .all(|(o, p)| {
                            let c = p.col;
                            let Some(w) = (widths[c]..=natural[c]).find(|&w| tall(o, w) < h) else {
                                return false;
                            };
                            trial[c] = trial[c].max(w);
                            true
                        });
                    let extra = trial.iter().sum::<usize>() - widths.iter().sum::<usize>();
                    if !fits || extra == 0 || extra > spare || !tried.insert(trial.clone()) {
                        continue;
                    }
                    let h = total(&trial);
                    if h < height {
                        let saved = height - h;
                        if best_row
                            .as_ref()
                            .is_none_or(|(_, e, s)| saved * e > s * extra)
                        {
                            best_row = Some((trial, extra, saved));
                        }
                    }
                }
                let (trial, extra, saved) = match (best, best_row) {
                    (Some((_, e, s)), Some((t, re, rs))) if rs * e > s * re => (t, re, rs),
                    (Some((i, e, s)), _) => {
                        let mut t = widths.clone();
                        t[i] += e;
                        (t, e, s)
                    }
                    (None, Some(row)) => row,
                    (None, None) => break,
                };
                widths = trial;
                spare -= extra;
                height -= saved;
            }
            // Width that saves no lines goes to the columns furthest from their natural width.
            while spare > 0 {
                let Some(i) = (0..columns)
                    .filter(|&i| widths[i] < natural[i])
                    .max_by_key(|&i| natural[i] - widths[i])
                else {
                    break;
                };
                widths[i] += 1;
                spare -= 1;
            }
        }

        // Markdown insists on a header row; a page that does not want one leaves it empty
        // (`| | |`), and then neither the row nor the rule under it is drawn.
        let header_rows = table.header_rows.min(rows);
        let blank_header = (0..header_rows).all(|r| {
            (0..columns).all(|c| {
                let cell = at(r, c);
                cell.image.is_none() && cell.chunks.iter().all(|ch| ch.text.trim().is_empty())
            })
        });
        // When any cell of the body takes more than one line, a blank line between rows shows
        // where one ends and the next begins.
        let gaps = placed.iter().enumerate().any(|(i, p)| {
            p.row >= header_rows && p.rows == 1 && tall(i, span_width(&widths, p)) > 1
        });
        let heights = row_heights(&widths, gaps);
        let starts: Vec<usize> = (0..columns)
            .map(|i| widths[..i].iter().sum::<usize>() + 3 * i)
            .collect();

        // Wrap every text cell at its span's width; an image cell is drawn as its frame.
        let wrapped: Vec<Vec<Vec<Chunk>>> = placed
            .iter()
            .map(|p| {
                let cell = cell_of(p);
                if cell.image.is_some() {
                    Vec::new()
                } else {
                    Self::wrap_cell(&cell.chunks, span_width(&widths, p))
                }
            })
            .collect();

        // The lines to draw: each row's own lines, `None` for a blank line after a row.
        let mut drawn: Vec<(usize, Option<usize>)> = Vec::new();
        for (r, &height) in heights.iter().enumerate() {
            if blank_header && r < header_rows {
                continue;
            }
            drawn.extend((0..height).map(|k| (r, Some(k))));
            if gaps && r >= header_rows && r + 1 < rows {
                drawn.push((r, None));
            }
        }
        let left = self.prefix_width();
        // The spaces in front of what a cell draws on a line, `spare` columns narrower than
        // the cell: none in a left-aligned column, all of them in a right-aligned one.
        let lead = |p: &Placed, spare: usize| -> usize {
            match table.aligns.get(p.col) {
                Some(Alignment::Right) => spare,
                Some(Alignment::Center) => spare / 2,
                _ => 0,
            }
        };
        // Whether row `r` has a column line left of column `c`: not inside a spanning cell.
        let divided = |r: usize, c: usize| owner[r][c] != owner[r][c - 1];
        // The table line each cell starts on.
        let mut first_line = vec![0usize; placed.len()];
        for (n, &(r, k)) in drawn.iter().enumerate() {
            if k == Some(0) {
                let top = self.lines.len();
                for (o, p) in placed.iter().enumerate().filter(|(_, p)| p.row == r) {
                    first_line[o] = n;
                    for name in &cell_of(p).anchors {
                        self.anchors.push((name.clone(), top));
                    }
                    if let Some(img) = cell_of(p).image {
                        let slot = &mut self.images[img];
                        slot.line = top;
                        let spare = span_width(&widths, p).saturating_sub(slot.width as usize + 2);
                        slot.x = (left + starts[p.col] + lead(p, spare) + 1) as u16;
                    }
                }
            }
            for c in 0..columns {
                // A blank line between rows is still crossed by a cell spanning both.
                let owner = match k {
                    Some(_) => owner[r][c],
                    None => {
                        owner[r][c].filter(|&o| owner.get(r + 1).is_some_and(|n| n[c] == Some(o)))
                    }
                };
                let Some(o) = owner else {
                    // Between two rows a column line is drawn only where both rows have
                    // one: under or over a cell spanning columns it would cut the span off.
                    if c > 0 && divided(r, c) && divided(r + 1, c) {
                        self.emit(" │ ", DIM, None);
                    } else if c > 0 {
                        self.emit("   ", Style::default(), None);
                    }
                    self.emit(&" ".repeat(widths[c]), Style::default(), None);
                    continue;
                };
                let p = &placed[o];
                if p.col != c {
                    // Covered by a cell spanning columns: it drew across this one.
                    continue;
                }
                if c > 0 {
                    self.emit(" │ ", DIM, None);
                }
                let line = n - first_line[o];
                let width = span_width(&widths, p);
                let cell = cell_of(p);
                // How wide this line of the cell is, to set it left, right or in the middle.
                let used = match cell.image {
                    Some(img) if line <= self.images[img].height as usize + 1 => {
                        self.images[img].width as usize + 2
                    }
                    Some(_) => 0,
                    None => wrapped[o]
                        .get(line)
                        .map_or(0, |chunks| chunks.iter().map(|c| c.text.width()).sum()),
                };
                let before = lead(p, width.saturating_sub(used));
                if before > 0 {
                    self.emit(&" ".repeat(before), Style::default(), None);
                }
                let used = used + before;
                if let Some(img) = cell.image {
                    let (w, h) = (
                        self.images[img].width as usize,
                        self.images[img].height as usize,
                    );
                    let frame = if line == 0 {
                        Some(format!("╭{}╮", "─".repeat(w)))
                    } else if line <= h {
                        Some(format!("│{}│", " ".repeat(w)))
                    } else if line == h + 1 {
                        Some(format!("╰{}╯", "─".repeat(w)))
                    } else {
                        None
                    };
                    if let Some(frame) = frame {
                        self.emit(&frame, FRAME, None);
                    }
                } else if let Some(chunks) = wrapped[o].get(line) {
                    for chunk in chunks {
                        let style = if r < header_rows {
                            chunk.style.add_modifier(Modifier::BOLD)
                        } else {
                            chunk.style
                        };
                        self.spoiler = chunk.spoiler.map(|spoiler| (spoiler, true));
                        self.emit(&chunk.text, style, chunk.link);
                        self.spoiler = None;
                    }
                }
                if used < width {
                    self.emit(&" ".repeat(width - used), Style::default(), None);
                }
            }
            self.at_line_start = false;
            self.newline();
            if r + 1 == header_rows && k == Some(heights[r] - 1) && !blank_header {
                // The rule meets a column line only where there is one: `┴` over a body
                // cell spanning columns, `┬` under a spanning heading, plain where both span.
                let mut rule = String::new();
                for (c, w) in widths.iter().enumerate() {
                    if c > 0 {
                        let below = r + 1 < rows && divided(r + 1, c);
                        rule.push_str(match (divided(r, c), below) {
                            (true, true) => "─┼─",
                            (true, false) => "─┴─",
                            (false, true) => "─┬─",
                            (false, false) => "───",
                        });
                    }
                    rule.push_str(&"─".repeat(*w));
                }
                self.emit(&rule, DIM, None);
                self.newline();
            }
        }
    }

    /// Markdown from inside a `<details>` block's own HTML, found at `at` in the source.
    fn nested(&mut self, text: &str, at: usize) {
        let was = std::mem::replace(&mut self.nested, true);
        for (event, range) in inline_events(text) {
            self.event(event, at + range.start..at + range.end);
        }
        if let Some(held) = self.held.take() {
            self.text(&held);
        }
        self.nested = was;
    }

    /// A `<details>` block opens: its summary follows, after a triangle that says whether
    /// the rest is on show.
    fn details_open(&mut self, id: usize, open: bool, close: usize) {
        self.finish_line();
        if self.need_blank && !self.lines.is_empty() {
            self.blank_line();
        }
        self.need_blank = false;
        let shown = self.ctx.spoiler_shown(id, open);
        self.spoilers.push(Spoiler {
            id,
            shown,
            spans: Vec::new(),
        });
        self.items.push(Item::Spoiler(self.spoilers.len() - 1));
        self.details.push(Details {
            spoiler: self.spoilers.len() - 1,
            close,
            line: self.lines.len(),
            prefixes: self.prefixes.len(),
        });
        self.prefixes.push(Span::raw("  "));
        let mark = if shown { "▼ " } else { "▶ " };
        self.first_prefix = Some(Span::styled(mark, DETAILS_MARK));
        self.start_line();
    }

    /// The summary of the innermost `<details>` block is written. When the block is hidden,
    /// a band of blocks stands for the rest and the step to go on from is returned.
    fn summary_end(&mut self) -> Option<usize> {
        self.finish_line();
        let details = self.details.last()?;
        let (spoiler, close, first, outside) = (
            details.spoiler,
            details.close,
            details.line,
            details.prefixes,
        );
        let drawn = |lines: &[Line]| lines[first..].iter().any(|l| l.spans.len() > outside + 1);
        if !drawn(&self.lines) {
            self.write(NO_SUMMARY);
            self.finish_line();
        }
        let shown = self.spoilers[spoiler].shown;
        if !shown {
            let band = |width: usize| Span::styled("▒".repeat(width), DIM);
            let last = self.lines.len() - 1;
            let used = self.lines[last].width();
            let framed = self.lines[last]
                .spans
                .last()
                .is_some_and(|s| s.style == FRAME);
            if !framed && used + 5 <= self.width {
                // On the summary's last line when there is room for it.
                self.lines[last].spans.push(Span::raw(" "));
                self.lines[last].spans.push(band(self.width - used - 1));
            } else {
                self.start_line();
                self.cur
                    .push(band(self.width.saturating_sub(self.cur_width).max(1)));
                self.at_line_start = false;
                self.newline();
            }
        }
        // A click anywhere on the summary (or the band) shows or hides the block.
        for line in first..self.lines.len() {
            for span in outside..self.lines[line].spans.len() {
                if !self.lines[line].spans[span].content.trim().is_empty() {
                    self.spoilers[spoiler].spans.push((line, span));
                }
            }
        }
        self.first_prefix = None;
        if !shown {
            return Some(close);
        }
        // What it hides is drawn beside a dotted line, right under the summary.
        if self.prefixes.len() > outside {
            self.prefixes.truncate(outside + 1);
            self.prefixes[outside] = Span::styled("┊ ", DIM);
        }
        self.start_line();
        self.need_blank = false;
        self.no_gap = self.html_depth > 0;
        None
    }

    fn details_close(&mut self) {
        let Some(details) = self.details.pop() else {
            return;
        };
        self.finish_line();
        self.prefixes.truncate(details.prefixes);
        self.first_prefix = None;
        self.spoiler = None;
        self.no_gap = false;
        self.start_line();
        self.need_blank = true;
    }

    /// A run of text, with its anchors and `\\n` breaks.
    fn text(&mut self, text: &str) {
        if self.hiding_title {
            let (text, names) = strip_anchors(text);
            self.pending_anchors.extend(names);
            if let Some((_, _, heading)) = &mut self.heading {
                heading.push_str(&text);
            }
        } else if let Some((_, alt, _)) = &mut self.image_alt {
            alt.push_str(text);
        } else if let Some(diagram) = &mut self.diagram {
            diagram.push_str(text);
        } else if self.in_code_block {
            self.write_code_block(text);
        } else if !self.skip_text {
            // A hidden `{#anchor}` marks the line and is not drawn; in a table it
            // marks its row.
            let (text, names) = strip_anchors(text);
            match self
                .table
                .as_mut()
                .and_then(|t| t.rows.last_mut()?.last_mut())
            {
                Some(cell) => cell.anchors.extend(names),
                None => self.pending_anchors.extend(names),
            }
            // A literal `\n` in the text breaks the line, as `<br>` does.
            for (i, piece) in text.split("\\n").enumerate() {
                if i > 0 {
                    self.line_break();
                }
                self.write(piece);
            }
        }
    }

    /// The lines written since the last call come from the event drawn since then.
    fn note_sources(&mut self) {
        self.sources.resize(self.lines.len(), self.source);
    }

    fn event(&mut self, event: Event, range: std::ops::Range<usize>) {
        self.note_sources();
        self.source = self.source.max(range.start);
        if !matches!(event, Event::Text(_))
            && let Some(held) = self.held.take()
        {
            self.text(&held);
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                // An anchor the parser split (an escaped pipe in a table cell makes its own
                // text event) waits for its closing brace.
                let text = match self.held.take() {
                    Some(mut held) => {
                        held.push_str(&text);
                        held
                    }
                    None => text.to_string(),
                };
                let open = text.rfind("{#").is_some_and(|at| !text[at..].contains('}'));
                if open && !self.in_code_block && self.diagram.is_none() {
                    self.held = Some(text);
                } else {
                    self.text(&text);
                }
            }
            Event::Code(code) => {
                // A code span wraps at its spaces like any text (it keeps its colour).
                let style = self.style().patch(CODE);
                self.write_styled(&code, style);
            }
            Event::SoftBreak => self.write(" "),
            Event::HardBreak => self.line_break(),
            Event::Rule => {
                self.start_block();
                let rule = "─".repeat(self.width.saturating_sub(self.prefix_width()));
                self.emit(&rule, DIM, None);
                self.end_block();
            }
            Event::TaskListMarker(done) => {
                // The checkbox replaces the list bullet, and the item's continuation lines
                // indent to match its width.
                let mark = if done { "✅ " } else { "⬛ " };
                let indent = " ".repeat(mark.width());
                if let Some(bullet) = self.prefixes.last_mut() {
                    *bullet = Span::raw(indent);
                }
                self.first_prefix = Some(Span::raw(mark));
                if self.at_line_start {
                    self.start_line();
                }
                if !self.nested {
                    self.tasks.push(TaskSlot {
                        line: self.lines.len(),
                        span: self.prefixes.len().saturating_sub(1),
                        source: range,
                    });
                    self.items.push(Item::Task(self.tasks.len() - 1));
                }
            }
            Event::InlineHtml(html) if spoiler_tag(&html).is_some() => {
                if spoiler_tag(&html) == Some(false) {
                    self.spoiler = None;
                } else if self.spoiler.is_none() {
                    let shown = self.ctx.spoiler_shown(range.start, false);
                    self.spoilers.push(Spoiler {
                        id: range.start,
                        shown,
                        spans: Vec::new(),
                    });
                    self.items.push(Item::Spoiler(self.spoilers.len() - 1));
                    self.spoiler = Some((self.spoilers.len() - 1, shown));
                }
            }
            Event::InlineHtml(html) if is_br(&html) => self.line_break(),
            Event::InlineHtml(html) if mark_tag(&html).is_some() => {
                if mark_tag(&html) == Some(true) {
                    self.marks += 1;
                } else {
                    self.marks = self.marks.saturating_sub(1);
                }
            }
            Event::Html(html) | Event::InlineHtml(html) if img_tag(&html).is_some() => {
                if let Some((src, alt, size)) = img_tag(&html) {
                    self.image(&src, &alt, size);
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                let style = self.style().patch(DIM);
                let link = self.cur_link;
                self.emit(html.trim_end(), style, link);
            }
            Event::FootnoteReference(name) => {
                let style = self.style().patch(DIM);
                self.emit(&format!("[^{name}]"), style, None);
            }
            Event::InlineMath(m) | Event::DisplayMath(m) => self.write(&m),
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.start_block(),
            Tag::Heading { level, .. } if level == HeadingLevel::H1 && self.lines.is_empty() => {
                // The first thing on the page is its title heading: outline only.
                self.hiding_title = true;
                self.heading = Some((1, 0, String::new()));
            }
            Tag::Heading { level, .. } => {
                self.start_block();
                // `#` and `##` are a band in the theme colour across the whole line (reverse
                // video, so the text takes the terminal's background colour); deeper headings
                // are underlined across the whole line.
                let style = match level {
                    HeadingLevel::H1 => Style::new()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD | Modifier::REVERSED),
                    HeadingLevel::H2 => Style::new()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD | Modifier::REVERSED),
                    HeadingLevel::H3 => Style::new()
                        .fg(Color::Blue)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    _ => Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                };
                self.push_style(style);
                self.line_fill = Some(style);
                if matches!(level, HeadingLevel::H1 | HeadingLevel::H2) {
                    self.emit(" ", style, None);
                }
                let number = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                self.heading = Some((number, self.lines.len(), String::new()));
            }
            Tag::BlockQuote(_) => {
                self.start_block();
                self.prefixes
                    .push(Span::styled("│ ", Style::new().fg(Color::Green)));
                self.start_line();
            }
            Tag::CodeBlock(kind) => {
                self.start_block();
                if let CodeBlockKind::Fenced(lang) = &kind
                    && lang.trim().eq_ignore_ascii_case("diabits")
                {
                    // Drawn when the block closes; see `end_diagram`.
                    self.diagram = Some(String::new());
                    return;
                }
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    self.emit(&format!("{lang} "), DIM, None);
                    self.newline();
                }
                self.prefixes.push(Span::raw("  "));
                self.start_line();
                self.in_code_block = true;
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.start_block();
                } else {
                    self.finish_line();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.finish_line();
                if self.blank_after_nested {
                    self.blank_line();
                    self.blank_after_nested = false;
                }
                self.need_blank = false;
                let bullet = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let s = format!("{n}. ");
                        *n += 1;
                        s
                    }
                    _ => "• ".to_string(),
                };
                let indent = " ".repeat(bullet.width());
                self.prefixes.push(Span::raw(indent));
                self.first_prefix = Some(Span::styled(bullet, Style::new().fg(Color::Yellow)));
                self.start_line();
            }
            Tag::Emphasis => self.push_style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => self.start_link(link_type, &dest_url),
            Tag::Image {
                dest_url, title, ..
            } => {
                // `![alt](pic.png =300x200)` reaches here with its size as the title.
                let size = title
                    .strip_prefix('=')
                    .and_then(ImageSize::parse)
                    .unwrap_or_default();
                self.image_alt = Some((dest_url.to_string(), String::new(), size));
            }
            Tag::Table(aligns) => {
                self.start_block();
                self.table = Some(Table {
                    rows: Vec::new(),
                    header_rows: 0,
                    aligns,
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(Cell::default());
                }
            }
            Tag::FootnoteDefinition(name) => {
                self.start_block();
                let style = self.style().patch(DIM);
                self.emit(&format!("[^{name}]: "), style, None);
            }
            Tag::MetadataBlock(_) => self.skip_text = true,
            Tag::HtmlBlock => {
                self.html_depth += 1;
                self.start_block();
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        // A `<mark>` left open ends with its paragraph, heading, list item or table cell.
        if matches!(
            tag,
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::TableCell
        ) {
            self.marks = 0;
            self.spoiler = None;
        }
        match tag {
            TagEnd::Paragraph | TagEnd::FootnoteDefinition => self.end_block(),
            TagEnd::HtmlBlock => {
                self.html_depth = self.html_depth.saturating_sub(1);
                self.end_block();
                if std::mem::take(&mut self.no_gap) {
                    self.need_blank = false;
                }
            }
            TagEnd::Heading(_) => {
                if let Some((level, line, text)) = self.heading.take() {
                    self.headings.push(Heading {
                        level,
                        text: text.split_whitespace().collect::<Vec<_>>().join(" "),
                        line,
                    });
                }
                if self.hiding_title {
                    self.hiding_title = false;
                } else {
                    self.finish_line();
                    self.line_fill = None;
                    self.pop_style();
                    self.end_block();
                }
            }
            TagEnd::BlockQuote(_) => {
                self.finish_line();
                self.prefixes.pop();
                self.need_blank = true;
                self.start_line();
            }
            TagEnd::CodeBlock => {
                if let Some(source) = self.diagram.take() {
                    self.end_diagram(&source);
                    return;
                }
                self.finish_line();
                self.in_code_block = false;
                self.prefixes.pop();
                self.need_blank = true;
                self.start_line();
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.finish_line();
                self.need_blank = self.lists.is_empty();
                // Back at an outer level: the next outer item gets a blank line before it.
                self.blank_after_nested = !self.lists.is_empty();
            }
            TagEnd::Item => {
                self.finish_line();
                self.prefixes.pop();
                self.first_prefix = None;
                self.need_blank = false;
                self.start_line();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Link => self.end_link(),
            TagEnd::Image => self.end_image(),
            TagEnd::Table => {
                self.end_table();
                self.end_block();
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.header_rows = t.rows.len();
                }
            }
            TagEnd::MetadataBlock(_) => self.skip_text = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ctx;
    impl Context for Ctx {
        fn resolve(&self, raw: &str) -> LinkTarget {
            match raw.split('#').next().unwrap_or(raw) {
                "a/b" => LinkTarget::Page("a/b".into()),
                r if r.contains("://") => LinkTarget::External(r.into()),
                r => LinkTarget::Missing(r.into()),
            }
        }
        fn title(&self, _id: &str) -> String {
            "Page B".into()
        }
        fn image_path(&self, raw: &str) -> Option<PathBuf> {
            Some(PathBuf::from(raw))
        }
        fn image_size(&mut self, _: &Path, _: ImageSize, w: u16, h: u16) -> Option<(u16, u16)> {
            Some((10.min(w), 3.min(h)))
        }
    }

    fn text(r: &Rendered) -> Vec<String> {
        r.lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn raw_view_keeps_source_lines() {
        let r = render_raw("# T\n\n- [[a/b]] and *more*\n0123456789abc", 10);
        assert_eq!(
            text(&r),
            vec!["# T", "", "- [[a/b]] ", "and *more*", "0123456789", "abc"]
        );
        assert!(r.links.is_empty());
    }

    #[test]
    fn raw_view_still_finds_headings() {
        let r = render_raw(
            "# Top\n\n```\n# not a heading\n```\n## Two ##\n#nope\n###### Six",
            80,
        );
        let got: Vec<(u8, &str, usize)> = r
            .headings
            .iter()
            .map(|h| (h.level, h.text.as_str(), h.line))
            .collect();
        assert_eq!(got, vec![(1, "Top", 0), (2, "Two", 5), (6, "Six", 7)]);
    }

    #[test]
    fn the_title_heading_is_in_the_outline_but_not_drawn() {
        let r = render("# Title here\n\ntext\n\n# Another h1", 80, 40, &mut Ctx);
        assert_eq!(text(&r)[..2], ["text", ""]);
        assert_eq!(text(&r)[2].trim(), "Another h1");
        assert_eq!(r.lines[2].width(), 80, "a heading band spans the line");
        let got: Vec<(u8, &str, usize)> = r
            .headings
            .iter()
            .map(|h| (h.level, h.text.as_str(), h.line))
            .collect();
        assert_eq!(got, vec![(1, "Title here", 0), (1, "Another h1", 2)]);
    }

    #[test]
    fn headings_are_collected_with_their_lines() {
        let r = render(
            "intro\n\n# Top\n\ntext\n\n## Two *words*\n\n### Deep",
            80,
            40,
            &mut Ctx,
        );
        let got: Vec<(u8, &str, usize)> = r
            .headings
            .iter()
            .map(|h| (h.level, h.text.as_str(), h.line))
            .collect();
        assert_eq!(
            got,
            vec![(1, "Top", 2), (2, "Two words", 6), (3, "Deep", 8)]
        );
    }

    #[test]
    fn diabits_blocks_are_drawn() {
        let r = render(
            "before\n\n```diaBits\na[One]\nb[Two]\na --> b\n```\n\nafter",
            80,
            40,
            &mut Ctx,
        );
        let lines = text(&r);
        assert_eq!(lines[0], "before");
        assert_eq!(lines[2].trim(), "┌─────┐");
        assert_eq!(lines[5].trim(), "│");
        assert_eq!(lines[6].trim(), "▼");
        assert_eq!(lines.last().unwrap(), "after");

        let r = render("```diabits\na[One]\na --> nope\n```", 80, 40, &mut Ctx);
        assert!(
            text(&r)
                .iter()
                .any(|l| l.starts_with("diaBits: line 2: no shape named 'nope'"))
        );
    }

    #[test]
    fn links_carry_their_heading_and_hidden_anchors_mark_a_line() {
        let src = "# Title {#top}\n\nSee [[a/b#Usage]] and [x](a/b#set-up).\n\n{#middle}\n\nA paragraph {#here} with an anchor.\n\n## Later {#later}\n\n{#x}";
        let r = render(src, 80, 40, &mut Ctx);
        let lines = text(&r);
        println!("{}", lines.join("\n"));
        assert_eq!(
            lines,
            vec![
                "See Page B and x.",
                "",
                "A paragraph with an anchor.",
                "",
                " Later                                                                          ",
            ]
        );
        assert_eq!(r.links[0].anchor.as_deref(), Some("Usage"));
        assert_eq!(r.links[1].anchor.as_deref(), Some("set-up"));
        assert_eq!(r.headings[0].text, "Title");
        assert_eq!(r.headings[1].text, "Later");
        assert_eq!(
            r.anchors,
            vec![
                ("top".to_string(), 0),
                ("middle".to_string(), 2),
                ("here".to_string(), 2),
                ("later".to_string(), 4),
            ]
        );
        assert_eq!(
            strip_anchors("a {#b c} d {# } {#ok}e").0,
            "a {#b c} d {# } e"
        );
        assert_eq!(strip_anchors("{#a} b {#c} d {#e}").0, "b d ");
        assert_eq!(
            strip_anchors("{#a|Shown} b {#c|} d {#e|x y}"),
            (
                "Shown b  d x y".to_string(),
                vec!["a".into(), "c".into(), "e".into()]
            )
        );
        assert_eq!(strip_anchors("{#a b|c} {#|d}").0, "{#a b|c} {#|d}");
    }

    #[test]
    fn anchors_and_heading_links_work_in_tables() {
        let src = "| H | I |\n|---|---|\n| one | [[a/b#Sec]] |\n| {#second} two | {#third|Third} |\n| three | x |";
        let r = render(src, 80, 40, &mut Ctx);
        let lines = text(&r);
        println!("{}", lines.join("\n"));
        assert_eq!(r.links[0].anchor.as_deref(), Some("Sec"));
        let row2 = lines.iter().position(|l| l.starts_with("two")).unwrap();
        assert!(lines[row2].contains("Third"), "the anchor's text is drawn");
        assert_eq!(
            r.anchors,
            vec![("second".to_string(), row2), ("third".to_string(), row2)]
        );
    }

    #[test]
    fn mark_tags_highlight_their_text() {
        let marked = |r: &Rendered| -> Vec<String> {
            r.lines
                .iter()
                .flat_map(|l| l.spans.iter())
                .filter(|s| s.style.bg == Some(Color::Yellow))
                .map(|s| s.content.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let src = "plain <mark>one **two** [[a/b|three]]</mark> after <MARK>four\n\nnot this\n\n\
                   | H |\n|---|\n| a <mark>cell</mark> b |\n\n`<mark>code</mark>` </mark>x";
        let r = render(src, 80, 40, &mut Ctx);
        let lines = text(&r);
        println!("{}", lines.join("\n"));
        assert_eq!(marked(&r), ["one", "two", "three", "four", "cell"]);
        assert_eq!(lines[0].trim_end(), "plain one two three after four");
        assert!(lines.iter().any(|l| l.contains("<mark>code</mark>")));
        let two = r.lines[0]
            .spans
            .iter()
            .find(|s| s.content.trim() == "two")
            .unwrap();
        assert_eq!(two.style.fg, Some(Color::Black));
        assert!(two.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn piped_links_work_in_table_cells() {
        let src = "| H | I |\n|---|---|\n| [[a/b|that]] | see [[a/b|that]] |\n\n- [ ] [[a/b|x]] [[a/b]]\n- [ ] two";
        let r = render(src, 80, 40, &mut Ctx);
        let lines = text(&r);
        println!("{}", lines.join("\n"));
        assert_eq!(lines[2].trim_end(), "that │ see that");
        assert_eq!(r.links.len(), 4);
        assert!(
            r.links
                .iter()
                .all(|l| l.target == LinkTarget::Page("a/b".into()))
        );
        // Task boxes still point at the right bytes of the source as written.
        assert_eq!(&src[r.tasks[0].source.clone()], "[ ]");
        assert_eq!(&src[r.tasks[1].source.clone()], "[ ]");
        assert_eq!(r.tasks[1].source.start, src.rfind("[ ]").unwrap());
    }

    #[test]
    fn wraps_words() {
        let r = render("one two three four five", 10, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["one two", "three four", "five"]);
        // A word wider than the line breaks across lines.
        let r = render("abcdefghijklmnopqrstuvwxyz end", 10, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["abcdefghij", "klmnopqrst", "uvwxyz end"]);
    }

    #[test]
    fn code_spans_wrap_like_text() {
        let r = render("> `one two three four five`", 12, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["│ one two", "│ three four", "│ five"]);
        let r = render("a `b c` d", 20, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["a b c d"]);
        assert_eq!(r.lines[0].spans[1].style, CODE);
    }

    #[test]
    fn diagram_labels_can_hold_links() {
        let src = "```diaBits\na[Go to [[a/b]]]\nb([[nope|Missing]])\na --> b | see [[a/b|B]]\n```";
        let r = render(src, 80, 40, &mut Ctx);
        let lines = text(&r);
        println!("{}", lines.join("\n"));
        assert_eq!(lines[1], "│ Go to Page B │");
        assert!(lines.iter().any(|l| l.contains("see B")));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("│  Missing  │") || l.contains("│ Missing │"))
        );
        // Links are numbered in drawing order: the line's label sits above the second box.
        assert_eq!(r.links.len(), 3);
        assert_eq!(r.links[0].target, LinkTarget::Page("a/b".into()));
        assert_eq!(r.links[1].target, LinkTarget::Page("a/b".into()));
        assert_eq!(r.links[2].target, LinkTarget::Missing("nope".into()));
        let (line, span) = r.links[0].spans[0];
        assert_eq!(r.lines[line].spans[span].content, "Page B");
        assert_eq!(r.items.len(), 3);
    }

    #[test]
    fn every_line_knows_where_in_the_source_it_comes_from() {
        let src = "# Title\n\nSome *words* and [[a/b]] that go on for long enough to wrap over lines.\n\n\
                   - one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```diaBits\na[One]\nb[Two]\na --> b\n```\n\nThe end.";
        for width in [20, 40, 80] {
            let r = render(src, width, 40, &mut Ctx);
            assert_eq!(r.sources.len(), r.lines.len());
            assert!(r.sources.is_sorted());
            // Each block is its own place: the diagram's lines share one, after the table's.
            let line = |needle: &str| text(&r).iter().position(|l| l.contains(needle)).unwrap();
            assert!(r.sources[line("┌─────┐")] > r.sources[line("1")]);
            assert_eq!(r.sources[line("┌─────┐")], r.sources[line("│ Two │")]);
            assert!(r.sources[line("The end.")] > r.sources[line("│ Two │")]);
        }
        let raw = render_raw(src, 20);
        assert_eq!(raw.sources.len(), raw.lines.len());
        assert!(raw.sources.is_sorted());
    }

    #[test]
    fn a_link_in_a_diagram_wraps_with_its_label() {
        let src =
            "```diaBits\na[Before you start read [[a/b|the whole of the other page]] twice]\n```";
        // Wide enough, the label is one line and the link one piece.
        let wide = render(src, 80, 40, &mut Ctx);
        assert_eq!(
            text(&wide)[1],
            "│ Before you start read the whole of the other page twice │"
        );
        assert_eq!(wide.links[0].spans.len(), 1);
        // On a narrow page the label breaks inside the link: one link, a piece on each row.
        let r = render(src, 30, 40, &mut Ctx);
        let lines = text(&r);
        assert_eq!(
            lines,
            vec![
                "┌──────────────────────┐",
                "│   Before you start   │",
                "│  read the whole of   │",
                "│ the other page twice │",
                "└──────────────────────┘",
            ]
        );
        assert_eq!(r.links.len(), 1);
        assert_eq!(r.items.len(), 1);
        let pieces: Vec<&str> = r.links[0]
            .spans
            .iter()
            .map(|&(line, span)| r.lines[line].spans[span].content.as_ref())
            .collect();
        assert_eq!(pieces, vec!["the whole of", "the other page"]);
    }

    #[test]
    fn wiki_links_show_titles_and_are_tracked() {
        let r = render(
            "See [[a/b]] and [[a/b|that]] or [[nope]].",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(text(&r), vec!["See Page B and that or nope."]);
        assert_eq!(r.links.len(), 3);
        assert_eq!(r.links[0].target, LinkTarget::Page("a/b".into()));
        assert_eq!(r.links[2].target, LinkTarget::Missing("nope".into()));
        let (line, span) = r.links[1].spans[0];
        assert_eq!(r.lines[line].spans[span].content, "that");
    }

    #[test]
    fn a_blank_line_follows_a_nested_list() {
        let r = render(
            "* One\n* Two\n  * Two A\n  * Two B\n* Three\n* Four\n\n1. Main\n2. Parent\n   1. Child\n   2. Child\n3. Main\n4. Main",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            vec![
                "• One",
                "• Two",
                "  • Two A",
                "  • Two B",
                "",
                "• Three",
                "• Four",
                "",
                "1. Main",
                "2. Parent",
                "   1. Child",
                "   2. Child",
                "",
                "3. Main",
                "4. Main",
            ]
        );
    }

    #[test]
    fn nested_list_at_the_end_adds_no_blank() {
        let r = render("* One\n  * Deep\n\nAfter", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["• One", "  • Deep", "", "After"]);
    }

    #[test]
    fn task_items_use_checkbox_bullets() {
        let src = "- [ ] open item\n- [x] done item here";
        let r = render(src, 14, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["⬛ open item", "✅ done item", "   here"]);
        assert_eq!(r.items, vec![Item::Task(0), Item::Task(1)]);
        let t = &r.tasks[1];
        assert_eq!((t.line, &src[t.source.clone()]), (1, "[x]"));
        assert_eq!(r.lines[t.line].spans[t.span].content, "✅ ");
    }

    #[test]
    fn loose_list_items_keep_their_bullets() {
        let r = render("- one\n\n- [x] two\n\n  more", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["• one", "✅ two", "", "   more"]);
    }

    #[test]
    fn lists_and_quotes_get_prefixes() {
        let r = render(
            "- one\n- two\n  - nested\n\n> quoted\n> text",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            vec!["• one", "• two", "  • nested", "", "│ quoted text"]
        );
    }

    #[test]
    fn images_get_a_frame_and_join_the_items() {
        let r = render(
            "before [[a/b]]\n\n![alt](pic.png)\n\nafter",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(r.images.len(), 1);
        let slot = &r.images[0];
        assert_eq!((slot.line, slot.x, slot.width, slot.height), (2, 1, 10, 3));
        assert_eq!(
            text(&r),
            vec![
                "before Page B",
                "",
                "╭──────────╮",
                "│          │",
                "│          │",
                "│          │",
                "╰──────────╯",
                "alt",
                "",
                "after"
            ]
        );
        assert_eq!(r.items, vec![Item::Link(0), Item::Image(0)]);
    }

    /// Reports whatever bound it is given, like a huge image scaled down to fit.
    struct Huge;
    impl Context for Huge {
        fn resolve(&self, raw: &str) -> LinkTarget {
            Ctx.resolve(raw)
        }
        fn title(&self, id: &str) -> String {
            Ctx.title(id)
        }
        fn image_path(&self, raw: &str) -> Option<PathBuf> {
            Ctx.image_path(raw)
        }
        fn image_size(&mut self, _: &Path, _: ImageSize, w: u16, h: u16) -> Option<(u16, u16)> {
            Some((w, h))
        }
    }

    /// Notes the size each image asks for; every image is 10 by 3 cells.
    #[derive(Default)]
    struct Sizes(Vec<(String, ImageSize)>);
    impl Context for Sizes {
        fn resolve(&self, raw: &str) -> LinkTarget {
            Ctx.resolve(raw)
        }
        fn title(&self, id: &str) -> String {
            Ctx.title(id)
        }
        fn image_path(&self, raw: &str) -> Option<PathBuf> {
            Ctx.image_path(raw)
        }
        fn image_size(&mut self, p: &Path, s: ImageSize, w: u16, h: u16) -> Option<(u16, u16)> {
            self.0.push((p.display().to_string(), s));
            Some((10.min(w), 3.min(h)))
        }
    }

    fn size(scale: Option<u32>, width: Option<u32>, height: Option<u32>) -> ImageSize {
        ImageSize {
            scale,
            width,
            height,
        }
    }

    #[test]
    fn an_image_size_can_be_written_three_ways() {
        let mut ctx = Sizes::default();
        let r = render(
            "![one](a.png =300x200)\n\n![two|x120](b.png)\n\n<img src=\"c.png\" alt=\"three\" width=\"40\">\n\n\
             text ![four](d.png =50%) and <img src='e.png' width=\"150%\"/> then ![five|80](f.png)\n\n\
             ![six | not a size](g.png)\n\n![seven](h.png)",
            80,
            40,
            &mut ctx,
        );
        assert_eq!(
            ctx.0,
            vec![
                ("a.png".to_string(), size(None, Some(300), Some(200))),
                ("b.png".to_string(), size(None, None, Some(120))),
                ("c.png".to_string(), size(None, Some(40), None)),
                ("d.png".to_string(), size(Some(500), None, None)),
                ("e.png".to_string(), size(Some(1500), None, None)),
                ("f.png".to_string(), size(None, Some(80), None)),
                ("g.png".to_string(), ImageSize::default()),
                ("h.png".to_string(), ImageSize::default()),
            ]
        );
        assert_eq!(r.images[0].size, size(None, Some(300), Some(200)));
        let lines = text(&r);
        // The size is not part of the caption; a pipe that is not a size stays.
        for caption in ["one", "two", "three", "six | not a size", "seven"] {
            assert!(lines.iter().any(|l| l == caption), "{caption}: {lines:?}");
        }
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("300") || l.contains("x120"))
        );
    }

    #[test]
    fn a_sized_image_in_a_table_keeps_its_cell() {
        let mut ctx = Sizes::default();
        let r = render(
            "| pic | what |\n|---|---|\n| ![a|60x40](a.png) | left |\n| ![b](b.png =25%) | right |",
            80,
            40,
            &mut ctx,
        );
        assert_eq!(
            ctx.0,
            vec![
                ("a.png".to_string(), size(None, Some(60), Some(40))),
                ("b.png".to_string(), size(Some(250), None, None)),
            ]
        );
        let lines = text(&r);
        assert!(lines.iter().any(|l| l.contains("left")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("right")), "{lines:?}");
    }

    #[test]
    fn a_size_in_code_is_left_as_written() {
        let r = render("`![a](a.png =300x)`", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["![a](a.png =300x)"]);
    }

    #[test]
    fn images_are_bounded_by_the_page_area_minus_the_frame() {
        let r = render("![alt](pic.png)", 80, 6, &mut Huge);
        assert_eq!((r.images[0].width, r.images[0].height), (78, 4));
        assert_eq!(r.lines[0].to_string().len(), "╭╮".len() + 78 * "─".len());
    }

    #[test]
    fn tables_line_up() {
        let r = render("| a | bb |\n|---|---|\n| ccc | d |", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["a   │ bb", "────┼───", "ccc │ d "]);
    }

    #[test]
    fn colons_in_the_rule_row_align_a_tables_columns() {
        let src = "| left | mid | right | plain |\n|:--|:-:|--:|--|\n| a | b | c | d |\n| aaaaaa | bbbbbbb | ccccccc | dddddd |";
        let r = render(src, 80, 40, &mut Ctx);
        assert_eq!(
            text(&r),
            vec![
                "left   │   mid   │   right │ plain ",
                "───────┼─────────┼─────────┼───────",
                "a      │    b    │       c │ d     ",
                "aaaaaa │ bbbbbbb │ ccccccc │ dddddd",
            ]
        );
        // Each line of a wrapped cell is set on its own, and a spanning cell goes by the
        // column it starts in.
        let src = "| a | b |\n|--:|:-:|\n| one two three four five six | x |\n| wide | << |";
        let r = render(src, 22, 40, &mut Ctx);
        let lines = text(&r);
        assert_eq!(lines[2], "one two three four │ x");
        assert_eq!(lines[3], "          five six │  ");
        assert_eq!(lines[5], "                  wide");
    }

    #[test]
    fn cells_span_with_single_marks_and_doubled_pipes() {
        let long = render(
            "| a | b | c |\n|---|---|---|\n| 1 | wide | << |\n| ^^ | x | y |",
            80,
            40,
            &mut Ctx,
        );
        for src in [
            "| a | b | c |\n|---|---|---|\n| 1 | wide | < |\n| ^ | x | y |",
            "| a | b | c |\n|---|---|---|\n| 1 | wide ||\n| ^ | x | y |",
        ] {
            assert_eq!(text(&render(src, 80, 40, &mut Ctx)), text(&long), "{src}");
        }
        assert_eq!(text(&long)[2], "1 │ wide ");
        // `|||` spans three columns. A mark written as `code` is shown, not acted on.
        let r = render(
            "| a | b | c |\n|---|---|---|\n| all three |||\n| `^` | `<` | `^^` |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(text(&r)[2..], ["all three ", "^ │ < │ ^^"]);
    }

    #[test]
    fn a_pages_sections_are_its_headings_and_anchors() {
        let src = "# Top {#top}\n`{#shown}` but {#real}\n```\n## fenced {#no}\n```\n### Deep";
        let found = sections(src);
        let names: Vec<(u8, &str)> = found.iter().map(|(l, n)| (*l, n.as_str())).collect();
        assert_eq!(names, [(1, "Top"), (0, "top"), (0, "real"), (3, "Deep")]);
    }

    #[test]
    fn a_word_made_of_several_styles_wraps_whole() {
        // The bracket, the link and the comma are one word: none is left behind or sent on
        // alone, in a table cell or in a paragraph.
        let src =
            "| n | where |\n|---|---|\n| 2 | (**3367**, **3371**) and (**3369**, **2702b**) |";
        let rows = |width: u16| -> Vec<String> {
            let r = render(src, width, 40, &mut Ctx);
            text(&r)[2..]
                .iter()
                .map(|l| l.trim_end().to_string())
                .collect()
        };
        assert_eq!(rows(21), ["2 │ (3367, 3371) and", "  │ (3369, 2702b)"]);
        assert_eq!(
            rows(16),
            ["2 │ (3367, 3371)", "  │ and (3369,", "  │ 2702b)"]
        );
        let r = render(
            "see (**3367**, **3371**) and [Page B](b.md), then",
            14,
            40,
            &mut Ctx,
        );
        assert_eq!(text(&r), ["see (3367,", "3371) and Page", "B, then"]);
        // The link carried to the new line is still the link's.
        let spans: Vec<&str> = r.links[0]
            .spans
            .iter()
            .map(|&(line, span)| r.lines[line].spans[span].content.as_ref())
            .collect();
        assert_eq!(spans.concat().replace(' ', ""), "PageB");
        let r = render("> one (**two**) x", 9, 40, &mut Ctx);
        assert_eq!(text(&r), ["│ one", "│ (two) x"]);
    }

    #[test]
    fn br_and_backslash_n_break_lines() {
        let r = render("one<br>two\\nthree<BR />four `a\\nb`", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["one", "two", "three", "four a\\nb"]);
    }

    #[test]
    fn br_and_backslash_n_break_lines_in_table_cells() {
        let r = render(
            "| a | b |\n|---|---|\n| one<br/>two | x\\nlonger y |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            vec![
                "a   │ b       ",
                "────┼─────────",
                "one │ x       ",
                "two │ longer y"
            ]
        );
    }

    #[test]
    fn width_goes_where_it_saves_the_most_lines() {
        // Squeezing the widest column would wrap the note into a narrow ribbon; the short
        // hints column gives way instead, and the rows wrapping get a blank line between them.
        let r = render(
            "| Note | Hints |\n|---|---|\n\
             | one two three four five six seven eight nine ten | go: north, look: door |\n\
             | short | ask: plate |",
            40,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            vec![
                "Note                        │ Hints     ",
                "────────────────────────────┼───────────",
                "one two three four five six │ go: north,",
                "seven eight nine ten        │ look: door",
                "                            │           ",
                "short                       │ ask: plate",
            ]
        );
    }

    #[test]
    fn counting_a_cells_lines_agrees_with_wrapping_it() {
        let texts = [
            "a bb ccc dddd eeeee",
            "superlongwordhere and more",
            "  lead and trail  ",
            "x\ny z\n\nw",
            "日本語のテキスト です",
            "",
        ];
        for text in texts {
            let chunks = [
                Chunk {
                    text: text.into(),
                    style: Style::default(),
                    link: None,
                    spoiler: None,
                },
                Chunk {
                    text: " more words".into(),
                    style: DIM,
                    link: None,
                    spoiler: None,
                },
            ];
            for width in 1..30 {
                assert_eq!(
                    Renderer::cell_lines(&chunks, width),
                    Renderer::wrap_cell(&chunks, width).len(),
                    "{text:?} at {width}"
                );
            }
        }
    }

    #[test]
    fn an_empty_header_row_is_not_drawn() {
        let r = render("| | |\n|---|---|\n| a | b |\n| c | d |", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec!["a │ b", "c │ d"]);
    }

    #[test]
    fn a_cell_of_two_carets_merges_with_the_cell_above() {
        let r = render(
            "| | |\n|---|---|\n| x | one |\n| ^^ | two |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(text(&r), vec!["x │ one", "  │ two"]);
    }

    #[test]
    fn a_cell_of_two_chevrons_merges_with_the_cell_to_its_left() {
        let r = render(
            "| | | |\n|---|---|---|\n| p | q | r |\n| wide | << | c |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(text(&r), vec!["p │ q │ r", "wide  │ c"]);
    }

    #[test]
    fn a_marker_with_nothing_to_merge_into_is_an_empty_cell() {
        let r = render("| | |\n|---|---|\n| ^^ | a |\n| << | b |", 80, 40, &mut Ctx);
        assert_eq!(text(&r), vec![" │ a", " │ b"]);
    }

    #[test]
    fn an_image_can_span_two_rows_of_text() {
        // Ctx frames are 12 by 5: the facts row is one line, so the text row below is
        // stretched to fill the rest of the frame.
        let r = render(
            "| | |\n|---|---|\n| ![](p.png) | facts |\n| ^^ | printed text |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            vec![
                "╭──────────╮ │ facts       ",
                "│          │ │ printed text",
                "│          │ │             ",
                "│          │ │             ",
                "╰──────────╯ │             ",
            ]
        );
        assert_eq!((r.images[0].line, r.images[0].x), (0, 1));
    }

    #[test]
    fn a_table_wider_than_the_page_wraps_its_widest_column() {
        let r = render(
            "| k | v |\n|---|---|\n| key | one two three four five six |",
            24,
            40,
            &mut Ctx,
        );
        // 24 columns minus the separator leaves 21: "key" keeps its 3, the value wraps in 18.
        assert_eq!(
            text(&r),
            vec![
                "k   │ v                 ",
                "────┼───────────────────",
                "key │ one two three four",
                "    │ five six          ",
            ]
        );
    }

    #[test]
    fn a_squeezed_column_keeps_room_for_its_longest_word() {
        let r = render(
            "| # | Region | Seal |\n|---|---|---|\n| 6 | Port Scuttlebutt (south-east) | Honesty |",
            30,
            40,
            &mut Ctx,
        );
        // 30 less two separators leaves 24: "#" keeps 1 and "Seal" its 7, so "Region" gets 16
        // and wraps between words.
        assert_eq!(
            text(&r),
            vec![
                "# │ Region           │ Seal   ",
                "──┼──────────────────┼────────",
                "6 │ Port Scuttlebutt │ Honesty",
                "  │ (south-east)     │        ",
            ]
        );

        // Too narrow for the old ten-column floor: "(south-east)" needs 12, and gets it.
        let r = render(
            "| # | Region | Taught in |\n|---|---|---|\n| 6 | Port Scuttlebutt (south-east) | the deep archive under Grudgehold |",
            30,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            vec![
                "# │ Region       │ Taught in  ",
                "──┼──────────────┼────────────",
                "6 │ Port         │ the deep   ",
                "  │ Scuttlebutt  │ archive    ",
                "  │ (south-east) │ under      ",
                "  │              │ Grudgehold ",
            ]
        );

        let r = render(
            "| # | Region |\n|---|---|\n| 6 | Scuttlebutt-and-then-some |",
            20,
            40,
            &mut Ctx,
        );
        // 20 less the separator leaves 17: "#" keeps 1 and the region squeezes to 16, too
        // narrow for its one word, which is broken rather than pushing the divider out.
        assert_eq!(
            text(&r),
            vec![
                "# │ Region          ",
                "──┼─────────────────",
                "6 │ Scuttlebutt-and-",
                "  │ then-some       ",
            ]
        );
    }

    #[test]
    fn an_image_in_a_cell_draws_beside_the_text_which_wraps() {
        // Ctx makes every image 10 wide and 3 tall: a frame of 12 by 5.
        let r = render(
            "| pic | details |\n|---|---|\n| ![Axe](axe.png) | **Deck:** silver, a weapon that is worth a few words |",
            40,
            40,
            &mut Ctx,
        );
        // 40 columns less the frame's 12 and the separator's 3 leaves 25 for the details.
        assert_eq!(
            text(&r),
            vec![
                "pic          │ details                  ",
                "─────────────┼──────────────────────────",
                "╭──────────╮ │ Deck: silver, a weapon   ",
                "│          │ │ that is worth a few words",
                "│          │ │                          ",
                "│          │ │                          ",
                "╰──────────╯ │                          ",
            ]
        );
        let slot = &r.images[0];
        assert_eq!((slot.line, slot.x, slot.width, slot.height), (2, 1, 10, 3));
        assert_eq!(r.items, vec![Item::Image(0)]);
    }

    #[test]
    fn a_row_taller_than_its_image_pads_the_frame_column() {
        let r = render(
            "| pic | words |\n|---|---|\n| ![](p.png) | a b c d e f g h i j k l m n o p q r s t u v w x y z a b c d e f g h |",
            30,
            40,
            &mut Ctx,
        );
        let lines = text(&r);
        // 30 minus the frame's 12 and the separator's 3 leaves 15 for the text: eight letters a
        // line, so thirty-four letters take five lines — the frame's height — and the header
        // and rule make seven.
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[2], "╭──────────╮ │ a b c d e f g h");
        assert_eq!(lines[6], "╰──────────╯ │ g h            ");

        // A row taller than its frame pads the frame's column with spaces.
        let r = render(
            "| pic | words |\n|---|---|\n| ![](p.png) | a b c d e f g h i j k l m n o p q r s t u v w x y z a b c d e f g h i j k l m n o p |",
            30,
            40,
            &mut Ctx,
        );
        let lines = text(&r);
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[7], "             │ o p            ");
    }
    #[test]
    fn column_lines_stop_where_a_cell_spans() {
        // The rule under the header joins only the column lines there are: none where the
        // heading and the row under it both span, `┬` and `┴` where one of them does.
        let r = render(
            "| a || b | c |\n|---|---|---|---|\n| one || x | y z |\n| p | q | wide ||",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r),
            [
                "a     │ b │ c  ",
                "──────┼───┼────",
                "one   │ x │ y z",
                "p │ q │ wide   "
            ]
        );
        let r = render("| a || b |\n|---|---|---|\n| p | q | r |", 80, 40, &mut Ctx);
        assert_eq!(text(&r)[1], "──┬───┼──");
        let r = render(
            "| a | b | c |\n|---|---|---|\n| wide || r |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(text(&r)[1], "──┴───┼──");
        // The blank line between two rows has a column line only where both rows do.
        let r = render(
            "| a | b | c |\n|---|---|---|\n| one<br>two | x | y |\n| wide || z |\n| all |||\n| p | q | r |",
            80,
            40,
            &mut Ctx,
        );
        assert_eq!(
            text(&r)[2..],
            [
                "one │ x │ y",
                "two │   │  ",
                "        │  ",
                "wide    │ z",
                "           ",
                "all        ",
                "           ",
                "p   │ q │ r",
            ]
        );
    }

    /// Shows what the page hides: everything, or the parts starting at the places given.
    struct Showing(Option<Vec<usize>>);
    impl Context for Showing {
        fn resolve(&self, raw: &str) -> LinkTarget {
            Ctx.resolve(raw)
        }
        fn title(&self, id: &str) -> String {
            Ctx.title(id)
        }
        fn image_path(&self, raw: &str) -> Option<PathBuf> {
            Ctx.image_path(raw)
        }
        fn image_size(&mut self, p: &Path, s: ImageSize, w: u16, h: u16) -> Option<(u16, u16)> {
            Ctx.image_size(p, s, w, h)
        }
        fn spoiler_shown(&self, id: usize, open: bool) -> bool {
            open || self.0.as_ref().is_none_or(|ids| ids.contains(&id))
        }
    }

    /// The page with everything hidden as it starts, and with all of it shown.
    fn hidden_and_shown(page: &str) -> (Rendered, Rendered) {
        (
            render(page, 40, 40, &mut Ctx),
            render(page, 40, 40, &mut Showing(None)),
        )
    }

    #[test]
    fn a_details_block_is_hidden_behind_its_summary() {
        let page = "before\n\n<details>\n<summary>Gore: the photo</summary>\n\n![injury](pic.png)\n\nSome **text** [[a/b]].\n\n</details>\n\nafter";
        let (hidden, shown) = hidden_and_shown(page);
        assert_eq!(
            text(&hidden),
            vec![
                "before",
                "",
                "▶ Gore: the photo ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒",
                "",
                "after"
            ]
        );
        // What is hidden is not on the page at all: no image to draw, no link to follow.
        assert_eq!(hidden.items, vec![Item::Spoiler(0)]);
        assert!(hidden.images.is_empty() && hidden.links.is_empty());
        assert_eq!(
            text(&shown),
            vec![
                "before",
                "",
                "▼ Gore: the photo",
                "┊ ╭──────────╮",
                "┊ │          │",
                "┊ │          │",
                "┊ │          │",
                "┊ ╰──────────╯",
                "┊ injury",
                "┊",
                "┊ Some text Page B.",
                "",
                "after"
            ]
        );
        assert_eq!(
            shown.items,
            vec![Item::Spoiler(0), Item::Image(0), Item::Link(0)]
        );
        // It is known by where it starts in the source, and a click on its summary (the
        // triangle, the words, the band) is a click on it.
        assert_eq!((hidden.spoilers[0].id, shown.spoilers[0].id), (8, 8));
        assert!(hidden.spoilers[0].spans.iter().all(|&(line, _)| line == 2));
        assert_eq!(hidden.spoilers[0].spans.len(), 5);
        // One part shown by its place, as the app does it.
        let one = render(page, 40, 40, &mut Showing(Some(vec![8])));
        assert_eq!(text(&one), text(&shown));
    }

    #[test]
    fn details_need_no_blank_lines_and_take_markdown() {
        let page = "before\n<details>\n<summary>Spoiler</summary>\nThe butler did it.\n- [ ] one\n- two\n</details>\nafter";
        let (hidden, shown) = hidden_and_shown(page);
        assert_eq!(
            text(&hidden),
            vec![
                "before",
                "",
                "▶ Spoiler ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒",
                "",
                "after"
            ]
        );
        assert_eq!(
            text(&shown),
            vec![
                "before",
                "",
                "▼ Spoiler",
                "┊ The butler did it.",
                "┊",
                "┊ ⬛ one",
                "┊ • two",
                "",
                "after"
            ]
        );
        // The task box is where it is in the file, the lines added for the parser aside.
        assert_eq!(&page[shown.tasks[0].source.clone()], "[ ]");
        // All on one line.
        let (hidden, shown) = hidden_and_shown(
            "<details><summary>One line</summary>The butler did it.</details>\nafter",
        );
        assert_eq!(
            text(&hidden),
            vec!["▶ One line ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒", "", "after"]
        );
        assert_eq!(
            text(&shown),
            vec!["▼ One line", "┊ The butler did it.", "", "after"]
        );
    }

    #[test]
    fn details_without_a_summary_open_ones_and_unclosed_ones() {
        let (hidden, shown) = hidden_and_shown("<details>\n\nno summary\n\n</details>");
        assert_eq!(
            text(&hidden),
            vec!["▶ Details ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒"]
        );
        assert_eq!(text(&shown), vec!["▼ Details", "┊ no summary"]);
        // `open` starts it shown.
        let (open, _) = hidden_and_shown(
            "<details open>\n<summary>Starts open</summary>\n\ntext\n\n</details>",
        );
        assert_eq!(text(&open), vec!["▼ Starts open", "┊ text"]);
        // Left open, it runs to the end of the page.
        let (hidden, shown) = hidden_and_shown("<details>\n<summary>\nLong\n</summary>\n\ntext");
        assert_eq!(
            text(&hidden),
            vec!["▶ Long ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒"]
        );
        assert_eq!(text(&shown), vec!["▼ Long", "┊ text"]);
        // In a fenced block the tags are only text.
        let (code, _) = hidden_and_shown("```\n<details>\n||x||\n```");
        assert_eq!(text(&code), vec!["  <details>", "  ||x||"]);
        assert!(code.spoilers.is_empty());
    }

    #[test]
    fn a_summary_can_hold_an_image() {
        let page = "<details>\n<summary>![thumb](t.png) A picture label</summary>\n\nsecret\n\n</details>\n\nafter";
        let (hidden, shown) = hidden_and_shown(page);
        assert_eq!(
            text(&hidden),
            vec![
                "▶ ╭──────────╮",
                "  │          │",
                "  │          │",
                "  │          │",
                "  ╰──────────╯",
                "  thumb",
                "  A picture label ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒",
                "",
                "after"
            ]
        );
        // The summary's image is on show either way; a click on it is a click on the block.
        assert_eq!(hidden.items, vec![Item::Spoiler(0), Item::Image(0)]);
        assert_eq!((hidden.images[0].line, hidden.images[0].x), (0, 3));
        assert!(hidden.spoilers[0].spans.contains(&(2, 1)));
        assert_eq!(text(&shown)[6..8], ["  A picture label", "┊ secret"]);
        // As an <img> tag, with nothing else: the band gets a line of its own.
        let (hidden, _) = hidden_and_shown(
            "<details>\n<summary><img src=\"t.png\" width=\"50\"></summary>\n\nsecret\n\n</details>",
        );
        assert_eq!(hidden.images.len(), 1);
        assert_eq!(
            text(&hidden)[4..],
            ["  ╰──────────╯", "  ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒"]
        );
    }

    #[test]
    fn details_nest_and_sit_in_lists() {
        let page = "<details>\n<summary>Outer</summary>\n\nouter text\n\n<details>\n<summary>Inner</summary>\n\ninner text\n\n</details>\n\nmore outer\n\n</details>\n\nafter";
        let (hidden, shown) = hidden_and_shown(page);
        assert_eq!(
            text(&hidden),
            vec!["▶ Outer ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒", "", "after"]
        );
        assert_eq!(hidden.spoilers.len(), 1);
        let lines = text(&shown);
        let lines: Vec<&str> = lines.iter().map(|l| l.trim_end()).collect();
        assert_eq!(
            lines,
            vec![
                "▼ Outer",
                "┊ outer text",
                "┊",
                "┊ ▼ Inner",
                "┊ ┊ inner text",
                "┊",
                "┊ more outer",
                "",
                "after"
            ]
        );
        // The outer one shown, the inner one still hidden.
        let outer = render(page, 40, 40, &mut Showing(Some(vec![0])));
        assert_eq!(text(&outer)[3], "┊ ▶ Inner ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒");
        let (hidden, shown) = hidden_and_shown(
            "- item\n\n  <details>\n  <summary>In a list</summary>\n\n  hidden in list\n\n  </details>\n- next",
        );
        assert_eq!(
            text(&hidden)[2..],
            ["  ▶ In a list ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒", "• next"]
        );
        assert_eq!(
            text(&shown)[2..],
            ["  ▼ In a list", "  ┊ hidden in list", "• next"]
        );
    }

    #[test]
    fn doubled_pipes_hide_text_in_a_line() {
        let page = "The killer is ||the **butler** [[a/b]]|| and a || b or c||d|| e.";
        let (hidden, shown) = hidden_and_shown(page);
        // Blocks as wide as the words; a `||` with a space on its inner side is left alone.
        assert_eq!(
            text(&hidden),
            vec!["The killer is ▒▒▒ ▒▒▒▒▒▒ ▒▒▒ and a || b", "or c▒ e."]
        );
        assert_eq!(hidden.items, vec![Item::Spoiler(0), Item::Spoiler(1)]);
        assert!(hidden.links.is_empty());
        assert_eq!(
            text(&shown),
            vec!["The killer is the butler Page B and a ||", "b or cd e."]
        );
        assert_eq!(
            shown.items,
            vec![Item::Spoiler(0), Item::Link(0), Item::Spoiler(1)]
        );
        assert_eq!(hidden.spoilers[0].id, 14);
        // Every span of the hidden text is the spoiler's, on whichever line it wrapped to.
        let page = "Some words to fill the first line and ||hidden words that wrap||";
        let (hidden, _) = hidden_and_shown(page);
        assert_eq!(
            text(&hidden),
            vec![
                "Some words to fill the first line and",
                "▒▒▒▒▒▒ ▒▒▒▒▒ ▒▒▒▒ ▒▒▒▒"
            ]
        );
        let lines: Vec<usize> = hidden.spoilers[0].spans.iter().map(|s| s.0).collect();
        assert!(!lines.is_empty() && lines.iter().all(|&line| line == 1));
        // At the start and the end of a line, which is no table row; code keeps its pipes
        // but can be hidden; a pair must close in its own paragraph.
        let (hidden, _) =
            hidden_and_shown("||all of it||\n\n`||code||` and ||`code`||\n\n||open\n\nend||");
        assert_eq!(
            text(&hidden),
            vec![
                "▒▒▒ ▒▒ ▒▒",
                "",
                "||code|| and ▒▒▒▒",
                "",
                "||open",
                "",
                "end||"
            ]
        );
        // An image hidden with the text it is in.
        let (hidden, shown) = hidden_and_shown("see ||![x](pic.png)||");
        assert_eq!(text(&hidden), vec!["see ▒▒▒▒▒"]);
        assert!(hidden.images.is_empty());
        assert_eq!(shown.images.len(), 1);
    }

    #[test]
    fn hidden_text_in_a_table_cell_escapes_its_pipes() {
        let page = "| a | b |\n|---|---|\n| who | \\|\\|the butler\\|\\| did |";
        let (hidden, shown) = hidden_and_shown(page);
        assert_eq!(text(&hidden)[2], "who │ ▒▒▒ ▒▒▒▒▒▒ did");
        assert_eq!(text(&shown)[2], "who │ the butler did");
        assert_eq!(hidden.items, vec![Item::Spoiler(0)]);
        assert_eq!(hidden.spoilers[0].spans, vec![(2, 2)]);
    }
}
