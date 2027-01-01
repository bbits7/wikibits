//! Draws the three columns, the status line and the help popup.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui_image::Image;
use ratatui_image::sliced::SlicedImage;

use crate::app::{App, Bar, Focus, Prompt, RelatedRow, ReportRow, TreeKind};
use crate::markdown::{EXTERNAL_LINK, FRAME, Item, MISSING_LINK, PAGE_LINK};

const ACCENT: Color = Color::Cyan;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let [main, status] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);
    // A column that is put away (`[`, `]`) gives its room to the page.
    let side = (area.width / 5).clamp(22, 40);
    let room = |hidden: bool| if hidden { 0 } else { side };
    let [tree, content, related] = Layout::horizontal([
        Constraint::Length(room(app.hide_tree)),
        Constraint::Min(20),
        Constraint::Length(room(app.hide_related)),
    ])
    .areas(main);

    app.rects.tree_toggle = Rect::default();
    app.rects.related_toggle = Rect::default();
    if app.hide_tree {
        app.rects.tree = Rect::default();
        app.rects.tree_bar = Bar::default();
    } else {
        draw_tree(f, app, tree);
    }
    draw_content(f, app, content);
    if app.hide_related {
        app.rects.related = Rect::default();
        app.rects.related_bar = Bar::default();
    } else {
        draw_related(f, app, related);
    }
    draw_status(f, app, status);
    if app.search.is_some() {
        draw_search(f, app, main);
    }
    if app.report.is_some() {
        draw_report(f, app, main);
    }
    if app.complete.is_some() {
        draw_complete(f, app, area);
    }
    if app.image_pick.is_some() {
        draw_image_pick(f, app, area);
    }
    if app.popup.is_some() {
        draw_popup(f, app, area);
    }
    if app.show_help {
        draw_help(f, area);
    }
}

/// The selected image, zoomed and scrolled with the keys or the mouse.
fn draw_popup(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(popup) = &mut app.popup else { return };
    // The frame takes a cell on each side; the pop-up keeps clear of the screen's edges.
    popup.room = (area.width.saturating_sub(6), area.height.saturating_sub(4));
    let width = (popup.cells.0 + 2).min(area.width.saturating_sub(4)).max(4);
    let height = (popup.cells.1 + 2)
        .min(area.height.saturating_sub(2))
        .max(3);
    let rect = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let position = if popup.off == (0, 0) {
        String::new()
    } else {
        format!("  ·  at {},{}", popup.off.0, popup.off.1)
    };
    // The keys are listed in the status line.
    let title = format!(
        " {}  {}x{} px  ·  {:.0}%{position} ",
        popup.name,
        popup.pixels.0,
        popup.pixels.1,
        popup.zoom * 100.0
    );
    let block = pane(&title, true);
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    if let Some(proto) = app.popup_protocol(inner) {
        f.render_widget(Image::new(proto), inner);
    }
}

fn pane(title: &str, focused: bool) -> Block<'static> {
    let border = if focused {
        Style::new().fg(ACCENT)
    } else {
        Style::new().add_modifier(Modifier::DIM)
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border);
    if title.is_empty() {
        block
    } else {
        block.title(Span::styled(format!(" {title} "), title_style(focused)))
    }
}

fn title_style(focused: bool) -> Style {
    if focused {
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    }
}

/// A column is a title line above a bordered box; returns `(title, box)`.
fn column(area: Rect) -> (Rect, Rect) {
    let [title, boxed] = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(area);
    // Indent the title to line up with the box's contents.
    let title = Rect {
        x: title.x + 1,
        width: title.width.saturating_sub(1),
        ..title
    };
    (title, boxed)
}

/// Which end of a title line a column's button sits at.
#[derive(Clone, Copy, PartialEq)]
enum End {
    Left,
    Right,
}

/// Draw the button that puts a side column away or brings it back (the mouse's `[` and `]`)
/// at one end of the title line `title`. Returns the cells a click on it lands in (empty when
/// there is no room) and what is left of the line for the title itself.
fn toggle_button(f: &mut Frame, title: Rect, end: End, glyph: &'static str) -> (Rect, Rect) {
    if title.width < 12 {
        return (Rect::default(), title);
    }
    let (x, rest) = match end {
        End::Left => (
            title.x,
            Rect {
                x: title.x + 2,
                width: title.width - 2,
                ..title
            },
        ),
        End::Right => (
            title.right() - 2,
            Rect {
                width: title.width - 3,
                ..title
            },
        ),
    };
    let cell = Rect {
        x,
        width: 1,
        ..title
    };
    f.render_widget(Paragraph::new(glyph).style(Style::new().fg(ACCENT)), cell);
    // A cell of slack either side makes it easier to hit.
    let click = Rect {
        x: x.saturating_sub(1),
        width: 3,
        ..title
    };
    (click, rest)
}

/// Turn the right edge of the box `boxed` into a scroll bar when its `total` rows do not fit
/// in the `visible` ones: a solid thumb on the border line, sized and placed to match.
/// Returns the bar for the mouse, empty when everything fits.
fn scroll_bar(
    f: &mut Frame,
    boxed: Rect,
    total: usize,
    visible: usize,
    scroll: usize,
    focused: bool,
) -> Bar {
    // The corners stay; the bar runs down the edge between them.
    let track = Rect {
        x: boxed.x + boxed.width.saturating_sub(1),
        y: boxed.y + 1,
        width: 1,
        height: boxed.height.saturating_sub(2),
    };
    let bar = Bar::new(track, total, visible);
    let (top, len) = bar.thumb(scroll);
    if len > 0 {
        let style = if focused {
            Style::new().fg(ACCENT)
        } else {
            Style::new().add_modifier(Modifier::DIM)
        };
        let thumb = Rect {
            y: track.y + top,
            height: len,
            ..track
        };
        let cells: Vec<Line> = (0..len).map(|_| Line::styled("█", style)).collect();
        f.render_widget(Paragraph::new(cells), thumb);
    }
    bar
}

fn selection_style(focused: bool) -> Style {
    if focused {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    }
}

/// Keep `sel` inside the window of `height` rows starting at `scroll`.
fn keep_visible(scroll: &mut usize, sel: usize, height: usize) {
    if height == 0 {
        return;
    }
    if sel < *scroll {
        *scroll = sel;
    } else if sel >= *scroll + height {
        *scroll = sel + 1 - height;
    }
}

fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Tree;
    let (title, area) = column(area);
    let (click, title) = toggle_button(f, title, End::Right, "«");
    app.rects.tree_toggle = click;
    f.render_widget(Paragraph::new("Pages").style(title_style(focused)), title);
    let block = pane("", focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.rects.tree = inner;

    let height = inner.height as usize;
    if app.tree_drawn_sel != Some(app.tree_sel) {
        keep_visible(&mut app.tree_scroll, app.tree_sel, height);
        app.tree_drawn_sel = Some(app.tree_sel);
    }
    app.tree_scroll = app.tree_scroll.min(app.tree.len().saturating_sub(height));
    app.rects.tree_bar = scroll_bar(f, area, app.tree.len(), height, app.tree_scroll, focused);
    let width = inner.width as usize;
    let lines: Vec<Line> = app
        .tree
        .iter()
        .enumerate()
        .skip(app.tree_scroll)
        .take(inner.height as usize)
        .map(|(i, row)| {
            let indent = "  ".repeat(row.depth);
            let current = |id: &str| app.current.as_deref() == Some(id);
            let (marker, label_style) = match &row.kind {
                TreeKind::Folder {
                    expanded, index, ..
                } => {
                    let marker = if *expanded { "▾ " } else { "▸ " };
                    let style = if index.as_deref().is_some_and(current) {
                        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().add_modifier(Modifier::BOLD)
                    };
                    (marker, style)
                }
                TreeKind::Page { id } if current(id) => {
                    ("  ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
                }
                TreeKind::Page { .. } => ("  ", Style::new()),
            };
            let mut text = format!("{indent}{marker}{}", row.label);
            let pad = width.saturating_sub(unicode_width::UnicodeWidthStr::width(text.as_str()));
            text.push_str(&" ".repeat(pad));
            let style = if i == app.tree_sel {
                label_style.patch(selection_style(focused))
            } else {
                label_style
            };
            Line::styled(text, style)
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_content(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Content;
    let (mut title, area) = column(area);
    // A column that is put away leaves its button at the end of this line it went from.
    if app.hide_tree {
        (app.rects.tree_toggle, title) = toggle_button(f, title, End::Left, "»");
    }
    if app.hide_related {
        (app.rects.related_toggle, title) = toggle_button(f, title, End::Right, "«");
    }
    f.render_widget(Paragraph::new(crumbs_title(app, title, focused)), title);
    let block = pane("", focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.rects.content_bar = Bar::default();
    if inner.height < 1 {
        return;
    }
    let body = Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    };
    app.rects.content = body;
    app.content_height = body.height as usize;
    app.set_size(body.width, body.height);

    if let Some(editor) = &mut app.editor {
        editor.render(f, body);
        let (total, scroll) = editor.scroll_state();
        app.rects.content_bar = scroll_bar(f, area, total, body.height as usize, scroll, focused);
        return;
    }

    let Some(rendered) = &app.rendered else {
        let msg = Paragraph::new(app.status.clone()).dim();
        f.render_widget(msg, body);
        return;
    };
    let scroll = app.scroll.min(app.max_scroll());
    app.scroll = scroll;
    let hscroll = app.hscroll.min(app.max_hscroll());
    app.hscroll = hscroll;
    app.rects.content_bar = scroll_bar(
        f,
        area,
        rendered.lines.len(),
        body.height as usize,
        scroll,
        focused,
    );
    let mut lines: Vec<Line> = rendered
        .lines
        .iter()
        .skip(scroll)
        .take(body.height as usize)
        .cloned()
        .collect();
    match app.sel.and_then(|i| rendered.items.get(i)) {
        Some(Item::Link(l)) => {
            for &(line, span) in &rendered.links[*l].spans {
                if line >= scroll
                    && let Some(s) = lines
                        .get_mut(line - scroll)
                        .and_then(|l| l.spans.get_mut(span))
                {
                    s.style = s.style.add_modifier(Modifier::REVERSED);
                }
            }
        }
        Some(Item::Spoiler(sp)) => {
            for &(line, span) in &rendered.spoilers[*sp].spans {
                if line >= scroll
                    && let Some(s) = lines
                        .get_mut(line - scroll)
                        .and_then(|l| l.spans.get_mut(span))
                    && s.style != FRAME
                {
                    s.style = s.style.add_modifier(Modifier::REVERSED);
                }
            }
        }
        Some(Item::Task(t)) => {
            let slot = &rendered.tasks[*t];
            if slot.line >= scroll
                && let Some(s) = lines
                    .get_mut(slot.line - scroll)
                    .and_then(|l| l.spans.get_mut(slot.span))
            {
                s.style = s.style.add_modifier(Modifier::REVERSED);
            }
        }
        Some(Item::Image(i)) => {
            let slot = &rendered.images[*i];
            // The frame is the span starting one column left of the image — the last span on
            // the line for an image of its own, and somewhere in the middle for one in a table.
            let frame_x = slot.x.saturating_sub(1) as usize;
            for line in slot.line..=slot.line + slot.height as usize + 1 {
                if line >= scroll
                    && let Some(l) = lines.get_mut(line - scroll)
                {
                    let mut x = 0;
                    for s in &mut l.spans {
                        if x == frame_x && s.style == FRAME {
                            s.style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
                            break;
                        }
                        x += s.width();
                    }
                }
            }
        }
        None => {}
    }
    if let Some(find) = &app.find {
        for (i, m) in find.matches.iter().enumerate() {
            if m.line >= scroll
                && let Some(line) = lines.get_mut(m.line - scroll)
            {
                let style = if i == find.current {
                    Style::new().fg(Color::Black).bg(Color::Yellow)
                } else {
                    Style::new().fg(Color::Black).bg(Color::DarkGray)
                };
                highlight_columns(line, m.start, m.end, style);
            }
        }
    }
    if let Some(sel) = &app.select {
        let (start, end) = (sel.anchor.min(sel.cursor), sel.anchor.max(sel.cursor));
        for line_no in start.0..=end.0 {
            if line_no < scroll {
                continue;
            }
            let Some(line) = lines.get_mut(line_no - scroll) else {
                break;
            };
            let from = if line_no == start.0 { start.1 } else { 0 };
            let to = if line_no == end.0 { end.1 } else { u16::MAX };
            if from < to {
                highlight_columns(
                    line,
                    from,
                    to,
                    Style::new().add_modifier(Modifier::REVERSED),
                );
            }
        }
        if sel.keyboard
            && sel.cursor.0 >= scroll
            && sel.cursor.0 < scroll + body.height as usize
            && sel.cursor.1 as usize >= hscroll
        {
            let col = sel.cursor.1 - hscroll as u16;
            f.set_cursor_position(ratatui::layout::Position {
                x: body.x + col.min(body.width.saturating_sub(1)),
                y: body.y + (sel.cursor.0 - scroll) as u16,
            });
        }
    }
    f.render_widget(
        Paragraph::new(Text::from(lines)).scroll((0, hscroll as u16)),
        body,
    );

    for slot in &rendered.images {
        // The image sits one row below the frame's top line.
        let y = slot.line as i32 + 1 - scroll as i32;
        if y + slot.height as i32 <= 0 || y >= body.height as i32 || (slot.x as usize) < hscroll {
            continue;
        }
        let x = slot.x as usize - hscroll;
        if let Some(proto) = app.image(slot) {
            let image = SlicedImage::new(&proto, (x as i16, y as i16).into());
            f.render_widget(image, body);
        }
    }
}

/// The breadcrumbs for the line above the page box, remembering where each crumb lands so a
/// click on it can be told apart.
fn crumbs_title(app: &mut App, area: Rect, focused: bool) -> Line<'static> {
    let mut spans = Vec::new();
    let mut columns = Vec::new();
    let mut col = 0u16;
    let last = app.crumbs.len().saturating_sub(1);
    for (i, crumb) in app.crumbs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(
                " › ",
                Style::new().add_modifier(Modifier::DIM),
            ));
            col += 3;
        }
        let width = unicode_width::UnicodeWidthStr::width(crumb.label.as_str()) as u16;
        let style = if i == last {
            let mut s = Style::new().add_modifier(Modifier::BOLD);
            if focused {
                s = s.fg(ACCENT);
            }
            s
        } else {
            Style::new().fg(ACCENT)
        };
        spans.push(Span::styled(crumb.label.clone(), style));
        columns.push((col, col + width));
        col += width;
    }
    if let Some(editor) = &app.editor {
        let mark = if editor.modified() {
            " (editing •)"
        } else {
            " (editing)"
        };
        spans.push(Span::styled(mark, Style::new().fg(Color::Yellow)));
    } else if app.raw {
        spans.push(Span::styled(
            " (source)",
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    app.crumb_columns = columns;
    app.rects.crumbs = area;
    Line::from(spans)
}

fn draw_related(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Related;
    let (title, area) = column(area);
    let (click, title) = toggle_button(f, title, End::Right, "»");
    app.rects.related_toggle = click;
    f.render_widget(Paragraph::new("Related").style(title_style(focused)), title);
    let block = pane("", focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.rects.related = inner;

    let height = inner.height as usize;
    if app.related_drawn_sel != Some(app.related_sel) {
        keep_visible(&mut app.related_scroll, app.related_sel, height);
        app.related_drawn_sel = Some(app.related_sel);
    }
    app.related_scroll = app
        .related_scroll
        .min(app.related.len().saturating_sub(height));
    app.rects.related_bar = scroll_bar(
        f,
        area,
        app.related.len(),
        height,
        app.related_scroll,
        focused,
    );
    let width = inner.width as usize;
    let lines: Vec<Line> = app
        .related
        .iter()
        .enumerate()
        .skip(app.related_scroll)
        .take(inner.height as usize)
        .map(|(i, row)| {
            let (text, style) = match row {
                RelatedRow::Header(h) => (
                    h.to_string(),
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                ),
                RelatedRow::Page(id) => (
                    format!("  {}", app.wiki.title(id)),
                    PAGE_LINK.remove_modifier(Modifier::UNDERLINED),
                ),
                RelatedRow::Missing(raw) => (
                    format!("  {raw} ?"),
                    MISSING_LINK.remove_modifier(Modifier::UNDERLINED),
                ),
                RelatedRow::Image(path) => (
                    format!("  {}", app.wiki.shown_path(path)),
                    PAGE_LINK.remove_modifier(Modifier::UNDERLINED),
                ),
                RelatedRow::External(url) => (
                    format!("  {url}"),
                    EXTERNAL_LINK.remove_modifier(Modifier::UNDERLINED),
                ),
                RelatedRow::Heading {
                    index,
                    depth,
                    foldable,
                    expanded,
                } => {
                    let marker = match (foldable, expanded) {
                        (false, _) => "  ",
                        (true, true) => "▾ ",
                        (true, false) => "▸ ",
                    };
                    let text = app
                        .rendered
                        .as_ref()
                        .and_then(|r| r.headings.get(*index))
                        .map(|h| h.text.as_str())
                        .unwrap_or("");
                    let style = if *foldable {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    };
                    (format!("{}{marker}{text}", "  ".repeat(*depth)), style)
                }
                RelatedRow::None => (
                    "  (none)".to_string(),
                    Style::new().add_modifier(Modifier::DIM),
                ),
                RelatedRow::Blank => (String::new(), Style::new()),
            };
            let mut text = text;
            let pad = width.saturating_sub(unicode_width::UnicodeWidthStr::width(text.as_str()));
            text.push_str(&" ".repeat(pad));
            let style = if i == app.related_sel && row.selectable() {
                style.patch(selection_style(focused))
            } else {
                style
            };
            Line::styled(text, style)
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// Restyle the cells of `line` in columns `start..end`, splitting spans as needed.
fn highlight_columns(line: &mut Line<'static>, start: u16, end: u16, style: Style) {
    use unicode_width::UnicodeWidthChar;
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut col = 0u16;
    for span in line.spans.drain(..) {
        let mut run = String::new();
        let mut run_hit = false;
        for c in span.content.chars() {
            let hit = col >= start && col < end;
            if hit != run_hit && !run.is_empty() {
                let s = if run_hit {
                    span.style.patch(style)
                } else {
                    span.style
                };
                out.push(Span::styled(std::mem::take(&mut run), s));
            }
            run_hit = hit;
            run.push(c);
            col += c.width().unwrap_or(0) as u16;
        }
        if !run.is_empty() {
            let s = if run_hit {
                span.style.patch(style)
            } else {
                span.style
            };
            out.push(Span::styled(run, s));
        }
    }
    line.spans = out;
}

/// The image picker: images under the wiki root, filtered by what is typed.
fn draw_image_pick(f: &mut Frame, app: &App, area: Rect) {
    let (Some(pick), Some(editor)) = (&app.image_pick, &app.editor) else {
        return;
    };
    let width = pick
        .all
        .iter()
        .map(|p| unicode_width::UnicodeWidthStr::width(p.as_str()) as u16 + 4)
        .max()
        .unwrap_or(30)
        .clamp(34, 70);
    let shown = pick.hits.len().clamp(1, 10) as u16;
    let height = shown + 3;
    let at = editor.cursor_screen;
    let x = at.x.min(area.x + area.width.saturating_sub(width));
    let y = if at.y + 1 + height <= area.y + area.height {
        at.y + 1
    } else {
        at.y.saturating_sub(height)
    };
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    let block = pane("Insert image", true);
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    let mut lines = vec![Line::from(vec![
        Span::styled(" Filter: ", Style::new().fg(Color::Yellow)),
        Span::raw(pick.query.clone()),
        Span::styled("▏", Style::new().fg(ACCENT)),
    ])];
    if pick.hits.is_empty() {
        let msg = if pick.all.is_empty() {
            " no images in the wiki folder"
        } else {
            " no image matches"
        };
        lines.push(Line::styled(msg, Style::new().add_modifier(Modifier::DIM)));
    }
    let first = pick.sel.saturating_sub(shown as usize - 1);
    for (i, path) in pick
        .hits
        .iter()
        .enumerate()
        .skip(first)
        .take(shown as usize)
    {
        let style = if i == pick.sel {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        let mut text = format!(" {path}");
        let pad = (inner.width as usize)
            .saturating_sub(unicode_width::UnicodeWidthStr::width(text.as_str()));
        text.push_str(&" ".repeat(pad));
        lines.push(Line::styled(text, style));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// Page suggestions for a `[[` link (the page's own sections for `[[#`), anchored under (or above) the editor's cursor.
fn draw_complete(f: &mut Frame, app: &App, area: Rect) {
    let (Some(complete), Some(editor)) = (&app.complete, &app.editor) else {
        return;
    };
    // A long list (a page's sections) shows the stretch of it the selection is in.
    const MOST: usize = 10;
    let first = complete.sel.saturating_sub(MOST - 1);
    // A section's id is its own text again (`#Heading`), so only a page's path is shown.
    let path = |id: &str| if id.contains('#') { "" } else { id }.to_string();
    let rows: Vec<(usize, String, String)> = complete
        .hits
        .iter()
        .enumerate()
        .skip(first)
        .take(MOST)
        .map(|(i, (id, title))| (i, format!(" {title}  "), path(id)))
        .collect();
    let width = rows
        .iter()
        .map(|(_, title, id)| {
            unicode_width::UnicodeWidthStr::width(format!("{title}{id} ").as_str()) as u16
        })
        .max()
        .unwrap_or(20)
        .clamp(20, 60)
        + 2;
    let height = rows.len().max(1) as u16 + 2;
    let at = editor.cursor_screen;
    let x = at.x.min(area.x + area.width.saturating_sub(width));
    let y = if at.y + 1 + height <= area.y + area.height {
        at.y + 1
    } else {
        at.y.saturating_sub(height)
    };
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    let block = pane("", true);
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    let lines: Vec<Line> = if rows.is_empty() {
        let none = if editor
            .link_context()
            .is_some_and(|(_, typed)| typed.contains('#'))
        {
            " no matching section"
        } else {
            " no matching page"
        };
        vec![Line::styled(none, Style::new().add_modifier(Modifier::DIM))]
    } else {
        rows.into_iter()
            .map(|(i, mut text, id)| {
                let style = if i == complete.sel {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                };
                let pad = (inner.width as usize).saturating_sub(
                    unicode_width::UnicodeWidthStr::width(text.as_str())
                        + unicode_width::UnicodeWidthStr::width(id.as_str())
                        + 1,
                );
                text.push_str(&" ".repeat(pad));
                Line::from(vec![
                    Span::styled(text, style.add_modifier(Modifier::BOLD)),
                    Span::styled(format!("{id} "), style.add_modifier(Modifier::DIM)),
                ])
            })
            .collect()
    };
    f.render_widget(Paragraph::new(lines), inner);
}

/// The wiki search results, two lines per page, under the prompt in the status bar.
/// Broken links, orphan pages and recent changes, one line per row.
fn draw_report(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(report) = &mut app.report else {
        return;
    };
    let width = (area.width * 2 / 3).clamp(40, 100).min(area.width);
    let height = (report.rows.len() as u16 + 2).min(area.height.saturating_sub(2));
    let rect = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + 1,
        width,
        height,
    };
    let block = pane("Wiki report  ·  Enter opens  Esc closes", true);
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    report.view = inner;
    let visible = inner.height as usize;
    if report.sel < report.scroll {
        report.scroll = report.sel;
    } else if visible > 0 && report.sel >= report.scroll + visible {
        report.scroll = report.sel + 1 - visible;
    }
    let lines: Vec<Line> = report
        .rows
        .iter()
        .enumerate()
        .skip(report.scroll)
        .take(visible)
        .map(|(i, row)| match row {
            ReportRow::Header(h) => Line::styled(
                format!(" {h}"),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ),
            ReportRow::None => Line::styled("   (none)", Style::new().add_modifier(Modifier::DIM)),
            ReportRow::Page { id, note } => {
                let title = app.wiki.title(id);
                let style = if i == report.sel {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                };
                Line::from(vec![
                    Span::styled(format!("   {title}"), style.fg(ACCENT)),
                    Span::styled(format!("  {id}"), style.add_modifier(Modifier::DIM)),
                    Span::styled(format!("  {note}"), style),
                ])
            }
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_search(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(search) = &mut app.search else {
        return;
    };
    let width = (area.width * 2 / 3).clamp(30, 100).min(area.width);
    let rows = search.hits.len().clamp(1, 12) as u16 * 2;
    let rect = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + 2,
        width,
        height: (rows + 2).min(area.height),
    };
    let goto = app.prompt == Prompt::GoTo;
    let title = if search.query.trim().is_empty() {
        let title = if goto {
            " Go to a page "
        } else {
            " Search the wiki "
        };
        title.to_string()
    } else {
        format!(
            " {} page{} for \"{}\" ",
            search.hits.len(),
            if search.hits.len() == 1 { "" } else { "s" },
            search.query
        )
    };
    let block = pane(&title, true);
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    search.view = inner;
    let visible = (inner.height / 2) as usize;
    if search.sel < search.scroll {
        search.scroll = search.sel;
    } else if visible > 0 && search.sel >= search.scroll + visible {
        search.scroll = search.sel + 1 - visible;
    }
    let mut lines: Vec<Line> = Vec::new();
    if search.hits.is_empty() {
        let msg = if search.query.trim().is_empty() {
            if goto {
                "Type a page's path or title."
            } else {
                "Type to search page titles and text."
            }
        } else if goto {
            "No page matches. Enter offers to create it."
        } else {
            "No page matches."
        };
        lines.push(Line::styled(msg, Style::new().add_modifier(Modifier::DIM)));
    }
    for (i, hit) in search
        .hits
        .iter()
        .enumerate()
        .skip(search.scroll)
        .take(visible)
    {
        let selected = i == search.sel;
        let title_style = if selected {
            Style::new()
                .fg(ACCENT)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        };
        let mut head = format!(" {}", hit.title);
        let pad = (inner.width as usize)
            .saturating_sub(unicode_width::UnicodeWidthStr::width(head.as_str()));
        head.push_str(&" ".repeat(pad));
        lines.push(Line::from(vec![Span::styled(head, title_style)]));
        lines.push(Line::from(vec![
            Span::styled(
                format!("   {}", hit.id),
                Style::new().add_modifier(Modifier::DIM),
            ),
            Span::styled(
                if hit.snippet.is_empty() {
                    String::new()
                } else {
                    format!("  {}", hit.snippet)
                },
                Style::new(),
            ),
        ]));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_status(f: &mut Frame, app: &mut App, area: Rect) {
    if let Some(editor) = &app.editor {
        let line = if let Some(find) = &editor.find {
            match &find.replace {
                None => Line::from(vec![
                    Span::styled("Find: ", Style::new().fg(Color::Yellow)),
                    Span::raw(find.query.clone()),
                    Span::styled("▏", Style::new().fg(ACCENT)),
                    Span::styled(
                        "   Enter next  Up previous  Ctrl-R replace  Esc close",
                        Style::new().add_modifier(Modifier::DIM),
                    ),
                ]),
                Some(replacement) => Line::from(vec![
                    Span::styled(
                        format!("Replace '{}' with: ", find.query),
                        Style::new().fg(Color::Yellow),
                    ),
                    Span::raw(replacement.clone()),
                    Span::styled("▏", Style::new().fg(ACCENT)),
                    Span::styled(
                        "   Enter replace & next  Ctrl-A replace all  Esc close",
                        Style::new().add_modifier(Modifier::DIM),
                    ),
                ]),
            }
        } else if editor.confirm {
            Line::from(vec![
                Span::styled("Save changes? ", Style::new().fg(Color::Yellow)),
                Span::raw("y = save   n = discard   Esc = keep editing"),
            ])
        } else {
            Line::styled(
                "Ctrl-S save  Esc back  Shift+arrows select  Ctrl-C/X/V copy/cut/paste  Ctrl-Z/Y undo/redo  Ctrl-P image",
                Style::new().add_modifier(Modifier::DIM),
            )
        };
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if app.prompt == Prompt::CreatePage {
        let id = app.pending_create.clone().unwrap_or_default();
        let line = Line::from(vec![
            Span::styled(
                format!("Create page '{id}'? "),
                Style::new().fg(Color::Yellow),
            ),
            Span::raw("y = create and edit   Enter or n = no"),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if app.prompt == Prompt::DeletePage {
        let id = app.current.clone().unwrap_or_default();
        let linkers = app.wiki.backlinks_of(&id).len();
        let warning = match linkers {
            0 => String::new(),
            1 => " (1 page links to it)".to_string(),
            n => format!(" ({n} pages link to it)"),
        };
        let line = Line::from(vec![
            Span::styled(
                format!("Delete page '{id}'{warning}? "),
                Style::new().fg(Color::Red),
            ),
            Span::raw("y = delete   n = keep"),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if app.prompt == Prompt::NewPage || app.prompt == Prompt::RenamePage {
        let label = if app.prompt == Prompt::NewPage {
            "New page (folder/name): "
        } else {
            "Rename page to (folder/name): "
        };
        let hint = if app.prompt == Prompt::NewPage {
            "   ←/→ move  Enter create  Esc cancel"
        } else {
            "   ←/→ move  Enter rename (links to it are updated)  Esc cancel"
        };
        // The bar cursor sits between characters, wherever the arrow keys have put it.
        let split = app
            .new_page
            .char_indices()
            .nth(app.path_cursor())
            .map_or(app.new_page.len(), |(byte, _)| byte);
        let (before, after) = app.new_page.split_at(split);
        let line = Line::from(vec![
            Span::styled(label, Style::new().fg(Color::Yellow)),
            Span::raw(before.to_string()),
            Span::styled("▏", Style::new().fg(ACCENT)),
            Span::raw(after.to_string()),
            Span::styled(hint, Style::new().add_modifier(Modifier::DIM)),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    if app.prompt != Prompt::None {
        let (label, query, extra) = match app.prompt {
            Prompt::FindPage => {
                let find = app.find.as_ref();
                let query = find.map(|f| f.query.as_str()).unwrap_or("");
                let extra = match find {
                    Some(f) if !f.query.is_empty() && f.matches.is_empty() => {
                        "  no match".to_string()
                    }
                    Some(f) if !f.matches.is_empty() => {
                        format!("  {}/{}", f.current + 1, f.matches.len())
                    }
                    _ => String::new(),
                };
                ("Find in page: ", query.to_string(), extra)
            }
            _ => (
                if app.prompt == Prompt::GoTo {
                    "Go to page: "
                } else {
                    "Search wiki: "
                },
                app.search
                    .as_ref()
                    .map(|s| s.query.clone())
                    .unwrap_or_default(),
                String::new(),
            ),
        };
        let line = Line::from(vec![
            Span::styled(label, Style::new().fg(Color::Yellow)),
            Span::raw(query),
            Span::styled("▏", Style::new().fg(ACCENT)),
            Span::styled(extra, Style::new().add_modifier(Modifier::DIM)),
            Span::styled(
                if app.prompt == Prompt::GoTo {
                    "   Enter open  ↑/↓ choose  Tab complete  #heading  Esc close"
                } else {
                    "   Enter next  Up previous  Esc close"
                },
                Style::new().add_modifier(Modifier::DIM),
            ),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    let hints = match app.focus {
        _ if app.popup.is_some() => {
            "+/- zoom  f fit  0 full size  h/j/k/l scroll  PgUp/PgDn  g/G  y copy  Esc close"
        }
        _ if app.select.as_ref().is_some_and(|s| s.keyboard) => {
            "Select: arrows move  Shift+arrows extend  y copy  Esc done"
        }
        _ if app.select.is_some() => "Selected: y copy  Esc clear",
        // The newest hint is last: it is the first the page's path covers on a narrow window.
        Focus::Tree => {
            "j/k move  Enter open  h/l fold  Tab pane  b back  ? help  q quit  [ ] columns"
        }
        Focus::Content => {
            "j/k h/l scroll  n/p link  Enter follow  x tick  v source  Tab pane  b back  ? help  q quit  [ ] columns"
        }
        Focus::Related => {
            "j/k move  Enter open  h/l fold  Tab pane  b back  ? help  q quit  [ ] columns"
        }
    };
    let left = if app.status.is_empty() {
        Span::styled(hints, Style::new().add_modifier(Modifier::DIM))
    } else {
        Span::styled(app.status.clone(), Style::new().fg(Color::Yellow))
    };
    let right = app.current.clone().unwrap_or_default();
    let right_width = unicode_width::UnicodeWidthStr::width(right.as_str()) as u16;
    f.render_widget(Paragraph::new(Line::from(left)), area);
    // The page's path; a click on it copies it.
    app.rects.page_id = Rect::default();
    if right_width + 2 < area.width {
        let right_area = Rect {
            x: area.x + area.width - right_width - 1,
            width: right_width,
            ..area
        };
        app.rects.page_id = right_area;
        f.render_widget(Paragraph::new(right).dim(), right_area);
    }
}

fn draw_help(f: &mut Frame, area: Rect) {
    let text = [
        ("Everywhere", ""),
        ("Tab / Shift-Tab", "next / previous column"),
        ("1 2 3", "focus pages / page / related"),
        (
            "[  ]",
            "put away / bring back the pages / related column (so does clicking « or »)",
        ),
        ("b  Backspace", "back"),
        ("f", "forward"),
        ("H", "home page"),
        (
            "o",
            "go to a page: type its path or title (Enter opens, Tab completes, #heading works)",
        ),
        ("r", "reload the wiki folder"),
        ("?", "this help"),
        ("q", "quit"),
        ("", ""),
        ("Pages column", ""),
        ("j / k", "move"),
        ("PgUp / PgDn  g / G", "a page up / down, top / bottom"),
        ("Enter", "open page / fold folder"),
        ("h / l", "collapse / expand"),
        (
            "J / K",
            "move the selected page or folder down / up (the current page elsewhere)",
        ),
        (
            "Ctrl+↑ / Ctrl+↓",
            "move the page under the one above it (making it a folder) / out of its folder",
        ),
        ("", ""),
        ("Related column", ""),
        (
            "j / k  PgUp / PgDn  g / G",
            "move, a page at a time, top / bottom",
        ),
        ("Enter", "jump to the heading / open the page"),
        ("h / l  Space", "fold / unfold a heading"),
        ("", ""),
        ("Page", ""),
        ("j / k  PgUp / PgDn", "scroll"),
        (
            "h / l  ← / →",
            "scroll sideways when a line is wider than the page",
        ),
        ("g / G", "top / bottom"),
        ("n / p", "next / previous link, image, task or hidden part"),
        (
            "z",
            "show everything the page hides / hide it again (Enter or a click for one)",
        ),
        ("x", "tick / untick the selected task (Enter does too)"),
        ("v", "toggle Markdown source / rendered page"),
        ("/", "find in this page (Enter / Up step, Esc closes)"),
        ("s", "search the wiki (Enter opens the page at the match)"),
        (
            "w",
            "wiki report: broken links, orphan pages, recent changes",
        ),
        (
            "y",
            "copy [[link]] to this page (or the selected text) to the clipboard",
        ),
        (
            "Y",
            "copy this page's path (clicking it at the bottom right does too)",
        ),
        (
            "V",
            "select text with the keyboard: arrows move, Shift+arrows extend, y copies",
        ),
        (
            "mouse drag",
            "selects text on the page and copies it (a double-click: one word)",
        ),
        ("e", "edit this page"),
        (
            "N",
            "new page (type folder/name; starts in this page's folder)",
        ),
        (
            "C",
            "new child page of this page (starts with this page's path)",
        ),
        ("R", "rename / move this page (links to it are updated)"),
        ("D", "delete this page (asks first)"),
        ("Enter on a red link", "offers to create that page"),
        ("", ""),
        ("Editor", ""),
        ("Ctrl-S  Esc", "save and return / return (asks if changed)"),
        ("Shift+arrows  Ctrl-A", "select / select all"),
        (
            "Ctrl-C  Ctrl-X  Ctrl-V",
            "copy / cut / paste (system clipboard)",
        ),
        ("Ctrl-Z  Ctrl-Y", "undo / redo"),
        (
            "Ctrl-F",
            "find (Enter next); Ctrl-R then adds a replacement, Ctrl-A replaces all",
        ),
        (
            "Enter on a list item",
            "continues the list (numbers count up); Enter on an empty item ends it",
        ),
        (
            "Ctrl+Left/Right",
            "word left / right;  Tab inserts two spaces",
        ),
        (
            "[[",
            "suggests pages as you type ([[# or [[page# sections); Enter / Tab inserts the link",
        ),
        (
            "Ctrl-P",
            "insert an image from the wiki folder (type to filter)",
        ),
        (
            "Ctrl-V with an image",
            "saves it to assets/ and inserts the link",
        ),
        (
            "Enter",
            "follow the selected link / open the image full size",
        ),
        ("", ""),
        ("Image pop-up", ""),
        (
            "h / j / k / l, arrows",
            "scroll (PgUp / PgDn a screen, g / G top / bottom)",
        ),
        (
            "+ / -",
            "zoom in / out around the middle (0 full size, f fit)",
        ),
        (
            "mouse",
            "drag the image, wheel scrolls, Ctrl+wheel or double-click zooms at the pointer",
        ),
        ("y  right-click", "copy the image to the clipboard"),
        ("Esc  q  Enter", "close"),
        ("", ""),
        (
            "Mouse",
            "click to open, wheel to scroll, drag a scroll bar, right-click to go back (on an image: copy it)",
        ),
    ];
    let lines: Vec<Line> = text
        .iter()
        .map(|(key, desc)| {
            if desc.is_empty() {
                Line::styled(
                    key.to_string(),
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )
            } else {
                Line::from(vec![
                    Span::styled(format!("{key:<20}"), Style::new().fg(ACCENT)),
                    Span::raw(desc.to_string()),
                ])
            }
        })
        .collect();
    let height = (lines.len() as u16 + 2).min(area.height);
    let width = 70.min(area.width);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    f.render_widget(Clear, popup);
    f.render_widget(Paragraph::new(lines).block(pane("Keys", true)), popup);
}
