//! Application state: which page is open, what each column shows, and how input changes it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Rect, Size};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use ratatui_image::sliced::SlicedProtocol;
use ratatui_image::{FontSize, Resize};

use crate::editor::{Action, Editor, Pos, clipboard_copy, clipboard_copy_png};
use crate::markdown::{self, ImageSlot, Item, Rendered};
use crate::wiki::{self, ImageSize, LinkTarget, SearchHit, TreeNode, Wiki};

/// What the status bar is asking for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prompt {
    None,
    /// `/`: find text in the current page.
    FindPage,
    /// `s`: search every page of the wiki.
    SearchWiki,
    /// `o`: type a page's path or title and go to it.
    GoTo,
    /// A link to a missing page was followed: create it? (`pending_create` holds the id).
    CreatePage,
    /// `N`: type the path of a page to create.
    NewPage,
    /// `D`: delete the current page? (y / n)
    DeletePage,
    /// `R`: type the new path for the current page.
    RenamePage,
}

/// A match of the find-in-page query: line and column range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub line: usize,
    pub start: u16,
    pub end: u16,
}

pub struct Find {
    pub query: String,
    pub matches: Vec<FindMatch>,
    pub current: usize,
}

/// The image picker (Ctrl-P in the editor): images under the wiki root, filtered by typing.
pub struct ImagePick {
    pub query: String,
    /// Image paths relative to the wiki root.
    pub all: Vec<String>,
    pub hits: Vec<String>,
    pub sel: usize,
}

/// Page suggestions for a `[[` being typed in the editor.
pub struct Complete {
    /// Position right after the `[[`.
    pub start: Pos,
    pub hits: Vec<(String, String)>,
    pub sel: usize,
}

/// Text selected on the rendered page, as `(line, column)` ends.
pub struct TextSelect {
    pub anchor: (usize, u16),
    pub cursor: (usize, u16),
    /// Started with `V`: the keys move the cursor until Esc or a copy.
    pub keyboard: bool,
}

/// Where the reader was on a page: what `b` and `f` return to.
#[derive(Clone, Debug, PartialEq)]
struct Visit {
    id: String,
    scroll: usize,
    hscroll: usize,
    sel: Option<usize>,
}

/// The wiki report (`w`): broken links, orphan pages, recent changes.
pub struct Report {
    pub rows: Vec<ReportRow>,
    pub sel: usize,
    pub scroll: usize,
    pub view: Rect,
}

pub enum ReportRow {
    Header(String),
    /// A page to open, with a note shown after it.
    Page {
        id: String,
        note: String,
    },
    None,
}

pub struct Search {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub sel: usize,
    pub scroll: usize,
    /// List area from the last draw, for mouse clicks.
    pub view: Rect,
}

/// `(view size, scroll offset, zoom)` a pop-up image was encoded for.
type PopupKey = ((u16, u16), (u16, u16), u64);

/// Each zoom step multiplies the scale by this, so two steps double it.
const ZOOM_STEP: f64 = std::f64::consts::SQRT_2;
const MAX_ZOOM: f64 = 32.0;
/// Two clicks this close together on the same cell are a double-click.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

/// An image opened over the page: zoomed by a scale factor, scrolled in cells.
pub struct ImagePopup {
    pub name: String,
    path: PathBuf,
    image: image::DynamicImage,
    pub pixels: (u32, u32),
    /// Screen pixels per image pixel: 1 shows the image at its full size.
    pub zoom: f64,
    /// The scaled image in cells at the current font size.
    pub cells: (u16, u16),
    pub off: (u16, u16),
    /// Inner area from the last draw.
    pub view: Rect,
    /// The largest the inner area can be on this screen, from the last draw.
    pub room: (u16, u16),
    /// Mouse position and offset when a drag started.
    drag: Option<((u16, u16), (u16, u16))>,
    /// When and where the last click landed, to spot a double-click.
    last_click: Option<(std::time::Instant, (u16, u16))>,
    /// The whole image scaled down for a zoom below 1, so panning only crops it.
    shrunk: Option<(u64, image::DynamicImage)>,
    /// Encoded for `(view size, offset, zoom)`.
    protocol: Option<(PopupKey, Protocol)>,
}

impl ImagePopup {
    /// The scaled image's size in screen pixels.
    fn scaled(&self) -> (u32, u32) {
        let (w, h) = self.pixels;
        (
            (w as f64 * self.zoom).round().max(1.0) as u32,
            (h as f64 * self.zoom).round().max(1.0) as u32,
        )
    }

    /// The scaled image in cells of `font`.
    fn scaled_cells(&self, font: (f64, f64)) -> (u16, u16) {
        let (w, h) = self.scaled();
        (
            (w as f64 / font.0).ceil().min(u16::MAX as f64) as u16,
            (h as f64 / font.1).ceil().min(u16::MAX as f64) as u16,
        )
    }

    /// The zoom that shows the whole image in the room there is for it.
    fn fit_zoom(&self, font: (f64, f64)) -> f64 {
        if self.room == (0, 0) {
            return 1.0;
        }
        let zw = self.room.0 as f64 * font.0 / self.pixels.0.max(1) as f64;
        let zh = self.room.1 as f64 * font.1 / self.pixels.1.max(1) as f64;
        zw.min(zh).max(1e-3)
    }

    /// Zooming out stops at the whole image, and never shrinks one that already fits.
    fn min_zoom(&self, font: (f64, f64)) -> f64 {
        self.fit_zoom(font).min(1.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Tree,
    Content,
    Related,
}

pub struct TreeRow {
    pub depth: usize,
    pub label: String,
    pub kind: TreeKind,
}

pub enum TreeKind {
    Folder {
        path: String,
        expanded: bool,
        /// The folder's `index` page, opened by activating the folder.
        index: Option<String>,
    },
    Page {
        id: String,
    },
}

pub enum RelatedRow {
    Header(&'static str),
    Page(String),
    Missing(String),
    External(String),
    /// An image file a link on the page names.
    Image(PathBuf),
    /// A heading of the current page (index into `rendered.headings`).
    Heading {
        index: usize,
        depth: usize,
        foldable: bool,
        expanded: bool,
    },
    None,
    Blank,
}

impl RelatedRow {
    pub fn selectable(&self) -> bool {
        !matches!(
            self,
            RelatedRow::Header(_) | RelatedRow::None | RelatedRow::Blank
        )
    }
}

/// Screen areas from the last draw, for mouse handling.
#[derive(Default, Clone, Copy)]
pub struct Rects {
    pub tree: Rect,
    pub crumbs: Rect,
    pub content: Rect,
    pub related: Rect,
    /// The « / » buttons that put the pages and the related column away or bring them back.
    pub tree_toggle: Rect,
    pub related_toggle: Rect,
    /// The page's path at the right end of the status bar.
    pub page_id: Rect,
    /// The scroll bar on the right edge of each column; empty when everything fits.
    pub tree_bar: Bar,
    pub content_bar: Bar,
    pub related_bar: Bar,
}

/// A scroll bar down the right edge of a box: where it is and what it stands for.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bar {
    /// The cells of the edge the thumb moves in; empty when there is nothing to scroll.
    pub track: Rect,
    /// Rows of content in all.
    pub total: usize,
    /// Rows on show at once.
    pub visible: usize,
}

impl Bar {
    /// The bar for `total` rows seen `visible` at a time, or an empty one when they all fit.
    pub fn new(track: Rect, total: usize, visible: usize) -> Self {
        if total <= visible || track.height == 0 {
            return Self::default();
        }
        Self {
            track,
            total,
            visible,
        }
    }

    fn max(&self) -> usize {
        self.total.saturating_sub(self.visible)
    }

    fn thumb_len(&self) -> usize {
        let track = self.track.height as usize;
        (track * self.visible / self.total.max(1)).clamp(1, track.max(1))
    }

    /// The thumb's first row within the track and its length, at `scroll`. It touches an
    /// end of the track only when the content is scrolled all the way there.
    pub fn thumb(&self, scroll: usize) -> (u16, u16) {
        let (track, max) = (self.track.height as usize, self.max());
        if track == 0 || max == 0 {
            return (0, 0);
        }
        let len = self.thumb_len();
        let free = track - len;
        let scroll = scroll.min(max);
        let mut top = (scroll * free + max / 2) / max;
        if free >= 2 && scroll > 0 && scroll < max {
            top = top.clamp(1, free - 1);
        }
        (top as u16, len as u16)
    }

    /// The scroll position that puts the middle of the thumb on screen row `row`.
    pub fn scroll_at(&self, row: u16) -> usize {
        let (track, max) = (self.track.height as usize, self.max());
        let len = self.thumb_len();
        if track <= len || max == 0 {
            return 0;
        }
        let free = track - len;
        let top = (row.saturating_sub(self.track.y) as usize)
            .saturating_sub(len / 2)
            .min(free);
        (top * max + free / 2) / free
    }
}

pub struct Crumb {
    pub label: String,
    /// Folder path, or `None` for the current page.
    pub folder: Option<String>,
}

pub struct App {
    pub wiki: Wiki,
    pub tree: Vec<TreeRow>,
    pub expanded: HashSet<String>,
    pub tree_sel: usize,
    pub tree_scroll: usize,
    /// The selection the last draw showed: the list only follows the selection when it moves,
    /// so the wheel can scroll the list without the selection pulling it back.
    pub tree_drawn_sel: Option<usize>,

    pub current: Option<String>,
    history: Vec<Visit>,
    future: Vec<Visit>,

    pub rendered: Option<Rendered>,
    render_width: u16,
    render_height: u16,
    pub scroll: usize,
    /// Columns scrolled sideways when a line (a diagram, a code block) is wider than the page.
    pub hscroll: usize,
    /// Selected entry of `rendered.items`.
    pub sel: Option<usize>,
    /// The hidden parts of the page (`<details>`, `||text||`) that were clicked: each is
    /// shown if the page starts it hidden, hidden if it starts it shown. By where they start
    /// in the source.
    spoilers_flipped: std::collections::HashSet<usize>,
    /// `z` was pressed: every hidden part is on show.
    spoilers_shown: bool,
    /// The page those two are about, and the length of its source: another page, or the
    /// same one changed, starts with everything hidden again.
    spoilers_of: Option<(String, usize)>,
    pub content_height: usize,
    pub popup: Option<ImagePopup>,

    pub related: Vec<RelatedRow>,
    pub related_sel: usize,
    pub related_scroll: usize,
    pub related_drawn_sel: Option<usize>,
    /// Headings whose sub-headings are shown in "On this page".
    toc_expanded: HashSet<usize>,
    /// Reset `toc_expanded` to the defaults on the next rebuild (a new page was opened).
    toc_fresh: bool,

    pub focus: Focus,
    /// The pages column (`[`) and the related column (`]`) are put away, leaving their room
    /// to the page.
    pub hide_tree: bool,
    pub hide_related: bool,
    picker: Option<Picker>,
    images: HashMap<(PathBuf, ImageSize, u16, u16), Option<Rc<SlicedProtocol>>>,

    pub status: String,
    pub show_help: bool,
    /// Show the page's Markdown source instead of rendering it.
    pub raw: bool,
    pub should_quit: bool,
    pub rects: Rects,
    /// Breadcrumbs of the current page, with their column ranges from the last draw.
    pub crumbs: Vec<Crumb>,
    pub crumb_columns: Vec<(u16, u16)>,
    pub prompt: Prompt,
    pub find: Option<Find>,
    pub search: Option<Search>,
    pub editor: Option<Editor>,
    pub complete: Option<Complete>,
    pub image_pick: Option<ImagePick>,
    pub report: Option<Report>,
    pub select: Option<TextSelect>,
    /// Where the left button went down on the page, until it comes up.
    drag_press: Option<(usize, u16)>,
    /// The column whose scroll bar is being dragged.
    bar_drag: Option<Focus>,
    /// When and where the last click on the page landed, to spot a double-click.
    last_click: Option<(std::time::Instant, (u16, u16))>,
    /// `[[` context the user dismissed with Esc; do not reopen until it changes.
    complete_dismissed: Option<Pos>,
    /// Page id waiting for the create-page confirmation.
    pub pending_create: Option<String>,
    /// Path typed at the new-page or rename prompt.
    pub new_page: String,
    /// Where the cursor sits in `new_page`, counted in characters. Anything past the end
    /// means the end, which is where a prompt opens.
    new_page_cursor: usize,
    /// Clear the terminal before the next draw (an image may be left on screen).
    pub repaint: bool,
    /// Pages were reordered with Shift+J/K since the last commit; the run of moves is
    /// committed together at the next other key.
    reordered: bool,
}

impl App {
    pub fn new(wiki: Wiki, picker: Option<Picker>, start: Option<String>) -> App {
        let mut app = App {
            wiki,
            tree: Vec::new(),
            expanded: HashSet::new(),
            tree_sel: 0,
            tree_scroll: 0,
            tree_drawn_sel: None,
            current: None,
            history: Vec::new(),
            future: Vec::new(),
            rendered: None,
            spoilers_flipped: Default::default(),
            spoilers_shown: false,
            spoilers_of: None,
            render_width: 0,
            render_height: 0,
            scroll: 0,
            hscroll: 0,
            sel: None,
            content_height: 0,
            popup: None,
            related: Vec::new(),
            related_sel: 0,
            related_scroll: 0,
            related_drawn_sel: None,
            toc_expanded: HashSet::new(),
            toc_fresh: true,
            focus: Focus::Content,
            hide_tree: false,
            hide_related: false,
            picker,
            images: HashMap::new(),
            status: String::new(),
            show_help: false,
            raw: false,
            should_quit: false,
            rects: Rects::default(),
            crumbs: Vec::new(),
            crumb_columns: Vec::new(),
            prompt: Prompt::None,
            find: None,
            search: None,
            editor: None,
            complete: None,
            image_pick: None,
            report: None,
            select: None,
            drag_press: None,
            bar_drag: None,
            last_click: None,
            complete_dismissed: None,
            pending_create: None,
            new_page: String::new(),
            new_page_cursor: usize::MAX,
            repaint: false,
            reordered: false,
        };
        // Only the root is open at first: top-level folders show collapsed, and opening a
        // page expands the folders above it (see `reveal_in_tree`).
        app.expanded.insert(String::new());
        app.rebuild_tree();
        let asked = start.as_deref().and_then(|p| app.typed_page(p));
        match asked.clone().or_else(|| app.wiki.landing_page()) {
            Some(id) => app.open(&id, false),
            None => app.status = format!("No .md files in {}", app.wiki.root.display()),
        }
        if let (Some(p), None) = (start, asked) {
            app.status = format!("No page named '{p}'");
        }
        app
    }

    /// Switch the page between rendered Markdown and its source, keeping the scroll position.
    pub fn toggle_raw(&mut self) {
        self.raw = !self.raw;
        let scroll = self.scroll;
        self.render_current();
        self.scroll = scroll.min(self.max_scroll());
        self.sel = None;
        self.rebuild_related();
        self.status = if self.raw {
            "Showing the Markdown source (v to render)".into()
        } else {
            "Showing the rendered page (v for source)".into()
        };
    }

    // ----- pages -------------------------------------------------------------------------

    pub fn open(&mut self, id: &str, record: bool) {
        if record {
            if let Some(prev) = self.here()
                && prev.id != id
            {
                self.history.push(prev);
            }
            self.future.clear();
        }
        self.current = Some(id.to_string());
        self.scroll = 0;
        self.hscroll = 0;
        self.sel = None;
        // A selection belongs to the page it was made on.
        self.select = None;
        self.drag_press = None;
        self.related_sel = 0;
        self.related_scroll = 0;
        self.toc_fresh = true;
        if self.prompt == Prompt::FindPage {
            self.prompt = Prompt::None;
        }
        self.find = None;
        self.status.clear();
        self.render_current();
        self.rebuild_related();
        self.rebuild_crumbs();
        self.reveal_in_tree(id);
    }

    /// The current page and the place on it, to come back to.
    fn here(&self) -> Option<Visit> {
        self.current.clone().map(|id| Visit {
            id,
            scroll: self.scroll,
            hscroll: self.hscroll,
            sel: self.sel,
        })
    }

    /// Open a page at a remembered place on it.
    fn revisit(&mut self, visit: &Visit) {
        self.open(&visit.id, false);
        self.scroll = visit.scroll.min(self.max_scroll());
        self.hscroll = visit.hscroll.min(self.max_hscroll());
        let items = self.rendered.as_ref().map(|r| r.items.len()).unwrap_or(0);
        self.sel = visit.sel.filter(|&i| i < items);
    }

    pub fn back(&mut self) {
        if let Some(prev) = self.history.pop() {
            if let Some(cur) = self.here() {
                self.future.push(cur);
            }
            self.revisit(&prev);
        } else {
            self.status = "Nothing to go back to".into();
        }
    }

    pub fn forward(&mut self) {
        if let Some(next) = self.future.pop() {
            if let Some(cur) = self.here() {
                self.history.push(cur);
            }
            self.revisit(&next);
        } else {
            self.status = "Nothing to go forward to".into();
        }
    }

    pub fn follow(&mut self, target: &LinkTarget) {
        match target {
            LinkTarget::Page(id) => {
                let id = id.clone();
                self.open(&id, true);
            }
            LinkTarget::Missing(raw)
                if wiki::has_image_extension(raw.split('#').next().unwrap_or(raw).trim()) =>
            {
                self.status = format!("No image '{raw}' in this wiki");
            }
            LinkTarget::Missing(raw) => match self.new_page_id(raw) {
                Some(id) if wiki::is_index_id(&id) => {
                    let folder = wiki::link_target_for(&id);
                    self.status =
                        format!("Index pages are the folder pages: link to [[{folder}]] instead");
                }
                Some(id) => {
                    self.pending_create = Some(id);
                    self.prompt = Prompt::CreatePage;
                }
                None => self.status = format!("No page '{raw}', and that is not a page path"),
            },
            LinkTarget::Image(path) => self.open_image_file(path.clone()),
            LinkTarget::External(url) => {
                let ok = Command::new("xdg-open")
                    .arg(url)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok();
                self.status = if ok {
                    format!("Opened {url}")
                } else {
                    format!("Could not open {url}")
                };
            }
        }
    }

    /// Reread the wiki folder after files changed on disk.
    pub fn reload(&mut self) {
        if let Err(err) = self.wiki.reload() {
            self.status = format!("Reload failed: {err}");
            return;
        }
        self.images.clear();
        // The row the cursor was on, to stay there when it still exists (a page the user
        // just moved from the pages column, say) rather than jump to the open page.
        let was_on = self.tree.get(self.tree_sel).map(|row| match &row.kind {
            TreeKind::Page { id } => id.clone(),
            TreeKind::Folder { path, .. } => path.clone(),
        });
        self.rebuild_tree();
        match self.current.clone() {
            Some(id) if self.wiki.pages.contains_key(&id) => {
                let scroll = self.scroll;
                self.render_current();
                self.scroll = scroll.min(self.max_scroll());
                self.sel = None;
                self.rebuild_related();
                self.rebuild_crumbs();
                let still_there = was_on.and_then(|key| {
                    self.tree.iter().position(|r| match &r.kind {
                        TreeKind::Page { id } => *id == key,
                        TreeKind::Folder { path, .. } => *path == key,
                    })
                });
                match still_there {
                    Some(i) => self.tree_sel = i,
                    None => self.reveal_in_tree(&id),
                }
            }
            _ => match self.wiki.landing_page() {
                Some(id) => self.open(&id, false),
                None => {
                    self.current = None;
                    self.rendered = None;
                    self.related.clear();
                    self.crumbs.clear();
                }
            },
        }
    }

    /// Re-render for a new page area. Called from the draw code.
    pub fn set_size(&mut self, width: u16, height: u16) {
        if (width, height) != (self.render_width, self.render_height) {
            self.render_width = width;
            self.render_height = height;
            // The lines rewrap, so the same line number is another part of the page: stay
            // on what was at the top.
            let (scroll, place) = (self.scroll, self.place());
            self.render_current();
            let scroll = place.and_then(|p| self.line_at(p)).unwrap_or(scroll);
            self.scroll = scroll.min(self.max_scroll());
            self.sel = None;
            // The lines rewrap, so the selected columns no longer mean anything.
            self.select = None;
            self.rebuild_related();
        }
    }

    /// Where the top of the view is in the page's source: the place its line comes from, and
    /// which of the lines from that place it is, out of how many.
    fn place(&self) -> Option<(usize, usize, usize)> {
        let sources = &self.rendered.as_ref()?.sources;
        let at = *sources.get(self.scroll)?;
        let first = sources.partition_point(|&s| s < at);
        let count = sources[first..].iter().take_while(|&&s| s == at).count();
        Some((at, self.scroll - first, count))
    }

    /// The line that is at such a place now, the page having been drawn again: as far through
    /// the lines from that place as it was (a paragraph has more of them on a narrower page).
    fn line_at(&self, (at, index, count): (usize, usize, usize)) -> Option<usize> {
        let sources = &self.rendered.as_ref()?.sources;
        let first = sources.partition_point(|&s| s < at);
        let now = sources[first..].iter().take_while(|&&s| s == at).count();
        Some(first + (index * now).checked_div(count).unwrap_or(0))
    }

    fn render_current(&mut self) {
        let Some(id) = self.current.clone() else {
            self.rendered = None;
            return;
        };
        if self.render_width == 0 {
            return;
        }
        let Some(page) = self.wiki.pages.get(&id) else {
            return;
        };
        let text = fs::read_to_string(&page.path).unwrap_or_default();
        let page_dir = page
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let of = Some((id.clone(), text.len()));
        if self.spoilers_of != of {
            self.spoilers_of = of;
            self.spoilers_flipped.clear();
            self.spoilers_shown = false;
        }
        let mut ctx = RenderCtx {
            wiki: &self.wiki,
            page: &id,
            page_dir,
            picker: self.picker.as_ref(),
            images: &mut self.images,
            spoilers_flipped: &self.spoilers_flipped,
            spoilers_shown: self.spoilers_shown,
        };
        self.rendered = Some(if self.raw {
            markdown::render_raw(&text, self.render_width)
        } else {
            markdown::render(&text, self.render_width, self.render_height, &mut ctx)
        });
    }

    /// Pick up a changed cell size (the window was resized or moved to a monitor with another
    /// scale) so images are rebuilt for the real pixel grid.
    pub fn refresh_font_size(&mut self) {
        let Some(font_size) = font_size_from_window() else {
            return;
        };
        let Some(picker) = &self.picker else { return };
        let current = picker.font_size();
        if (current.width, current.height) == (font_size.width, font_size.height) {
            return;
        }
        self.picker = Some(picker_with_font_size(picker, font_size));
        self.images.clear();
        let scroll = self.scroll;
        self.render_current();
        self.scroll = scroll.min(self.max_scroll());
        self.rebuild_related();
    }

    pub fn image(&self, slot: &ImageSlot) -> Option<Rc<SlicedProtocol>> {
        self.images
            .get(&(
                slot.path.clone(),
                slot.size,
                slot.max_width,
                slot.max_height,
            ))
            .cloned()
            .flatten()
    }

    // ----- image pop-up ----------------------------------------------------------------

    fn open_image(&mut self, index: usize) {
        let Some(slot) = self.rendered.as_ref().and_then(|r| r.images.get(index)) else {
            return;
        };
        self.open_image_file(slot.path.clone());
    }

    /// Show an image file full size in the pop-up: an image on the page, or one a link names.
    fn open_image_file(&mut self, path: PathBuf) {
        let decoded = image::ImageReader::open(&path)
            .ok()
            .and_then(|r| r.with_guessed_format().ok())
            .and_then(|r| r.decode().ok());
        let (Some(image), Some(font)) = (decoded, self.popup_font()) else {
            self.status = format!("Cannot open {}", path.display());
            return;
        };
        let mut popup = ImagePopup {
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path,
            pixels: (image.width(), image.height()),
            image,
            zoom: 1.0,
            cells: (0, 0),
            off: (0, 0),
            view: Rect::default(),
            room: (0, 0),
            drag: None,
            last_click: None,
            shrunk: None,
            protocol: None,
        };
        popup.cells = popup.scaled_cells(font);
        self.popup = Some(popup);
    }

    /// The terminal's cell size in pixels, as floats for the zoom arithmetic.
    fn popup_font(&self) -> Option<(f64, f64)> {
        let font = self.picker.as_ref()?.font_size();
        Some((font.width.max(1) as f64, font.height.max(1) as f64))
    }

    /// The visible part of the pop-up image, scaled and encoded for `view`. Re-encodes only
    /// when the view size, the scroll offset or the zoom changed.
    pub fn popup_protocol(&mut self, view: Rect) -> Option<&Protocol> {
        let picker = self.picker.as_ref()?;
        let font = picker.font_size();
        let (fw, fh) = (font.width.max(1) as u32, font.height.max(1) as u32);
        let popup = self.popup.as_mut()?;
        popup.view = view;
        // The font size may have changed since the image was opened.
        popup.cells = popup.scaled_cells((fw as f64, fh as f64));
        // The view may have shrunk since the offset was set.
        popup.off.0 = popup.off.0.min(popup.cells.0.saturating_sub(view.width));
        popup.off.1 = popup.off.1.min(popup.cells.1.saturating_sub(view.height));
        let key = ((view.width, view.height), popup.off, popup.zoom.to_bits());
        if popup.protocol.as_ref().is_none_or(|(k, _)| *k != key) {
            let z = popup.zoom;
            let (iw, ih) = popup.pixels;
            let (sw, sh) = popup.scaled();
            // The part of the scaled image the view shows, in scaled pixels.
            let dx0 = (popup.off.0 as u32 * fw).min(sw.saturating_sub(1));
            let dy0 = (popup.off.1 as u32 * fh).min(sh.saturating_sub(1));
            let dw = (view.width as u32 * fw).min(sw - dx0);
            let dh = (view.height as u32 * fh).min(sh - dy0);
            if dw == 0 || dh == 0 {
                return None;
            }
            let shown = if z == 1.0 {
                popup.image.crop_imm(dx0, dy0, dw, dh)
            } else if z < 1.0 {
                // Zoomed out, most of the image is on show: shrink it once, then crop.
                if popup.shrunk.as_ref().is_none_or(|(k, _)| *k != z.to_bits()) {
                    let filter = image::imageops::FilterType::Triangle;
                    let small = popup.image.resize_exact(sw, sh, filter);
                    popup.shrunk = Some((z.to_bits(), small));
                }
                popup.shrunk.as_ref().unwrap().1.crop_imm(dx0, dy0, dw, dh)
            } else {
                // Zoomed in: scale only the source pixels under the view, then cut out the
                // view's part.
                let sx0 = ((dx0 as f64 / z).floor() as u32).min(iw.saturating_sub(1));
                let sy0 = ((dy0 as f64 / z).floor() as u32).min(ih.saturating_sub(1));
                let sx1 = (((dx0 + dw) as f64 / z).ceil() as u32).clamp(sx0 + 1, iw);
                let sy1 = (((dy0 + dh) as f64 / z).ceil() as u32).clamp(sy0 + 1, ih);
                let at = |s: u32| (s as f64 * z).round() as u32;
                let (zx0, zy0) = (at(sx0).min(dx0), at(sy0).min(dy0));
                let zw = (at(sx1).max(dx0 + dw) - zx0).max(1);
                let zh = (at(sy1).max(dy0 + dh) - zy0).max(1);
                // Blocky pixels when zoomed well in, smooth otherwise.
                let filter = if z >= 2.0 {
                    image::imageops::FilterType::Nearest
                } else {
                    image::imageops::FilterType::Triangle
                };
                popup
                    .image
                    .crop_imm(sx0, sy0, sx1 - sx0, sy1 - sy0)
                    .resize_exact(zw, zh, filter)
                    .crop_imm(dx0 - zx0, dy0 - zy0, dw, dh)
            };
            let cells = Size::new(dw.div_ceil(fw) as u16, dh.div_ceil(fh) as u16);
            // Crop, never scale: the image is already at the size the zoom asks for.
            let proto = picker.new_protocol(shown, cells, Resize::Crop(None)).ok()?;
            popup.protocol = Some((key, proto));
        }
        popup.protocol.as_ref().map(|(_, p)| p)
    }

    fn popup_scroll(&mut self, dx: i32, dy: i32) {
        let Some(popup) = &mut self.popup else { return };
        // After a zoom the view grows or shrinks to the image on the next draw.
        let (vw, vh) = if popup.room == (0, 0) {
            (popup.view.width, popup.view.height)
        } else {
            (
                popup.cells.0.min(popup.room.0),
                popup.cells.1.min(popup.room.1),
            )
        };
        let max_x = popup.cells.0.saturating_sub(vw);
        let max_y = popup.cells.1.saturating_sub(vh);
        popup.off.0 = (popup.off.0 as i32 + dx).clamp(0, max_x as i32) as u16;
        popup.off.1 = (popup.off.1 as i32 + dy).clamp(0, max_y as i32) as u16;
    }

    /// Set the zoom, keeping the image point under `anchor` (a cell of the view, from its
    /// top-left corner) where it is as far as the edges allow.
    fn popup_zoom_to(&mut self, zoom: f64, anchor: (u16, u16)) {
        let Some(font) = self.popup_font() else {
            return;
        };
        let Some(popup) = &mut self.popup else { return };
        let zoom = zoom.clamp(popup.min_zoom(font), MAX_ZOOM);
        if zoom == popup.zoom {
            return;
        }
        let (ax, ay) = (anchor.0 as f64, anchor.1 as f64);
        // The image pixel under the anchor, which should stay there.
        let ix = (popup.off.0 as f64 + ax) * font.0 / popup.zoom;
        let iy = (popup.off.1 as f64 + ay) * font.1 / popup.zoom;
        popup.zoom = zoom;
        popup.cells = popup.scaled_cells(font);
        popup.off = (0, 0);
        let nx = (ix * zoom / font.0 - ax).round() as i32;
        let ny = (iy * zoom / font.1 - ay).round() as i32;
        self.popup_scroll(nx, ny);
    }

    /// Zoom in (`steps` > 0) or out around `anchor`, or around the middle of the view.
    fn popup_zoom(&mut self, steps: i32, anchor: Option<(u16, u16)>) {
        let Some(popup) = &self.popup else { return };
        let anchor = anchor.unwrap_or((popup.view.width / 2, popup.view.height / 2));
        let zoom = popup.zoom * ZOOM_STEP.powi(steps);
        // Land exactly on 1:1 when a step comes close to it.
        let zoom = if (zoom - 1.0).abs() < 0.02 { 1.0 } else { zoom };
        self.popup_zoom_to(zoom, anchor);
    }

    /// Put an image file on the clipboard at its full size, whatever size it is shown at.
    fn copy_image_file(&mut self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.status = match png_bytes(path) {
            Err(err) => format!("Could not copy {name}: {err:#}"),
            Ok(png) if clipboard_copy_png(&png) => format!("Copied image {name}"),
            Ok(_) => "Could not reach the clipboard (wl-copy)".into(),
        };
    }

    fn copy_popup_image(&mut self) {
        if let Some(path) = self.popup.as_ref().map(|p| p.path.clone()) {
            self.copy_image_file(&path);
        }
    }

    fn popup_key(&mut self, key: KeyEvent) {
        let Some(popup) = &self.popup else { return };
        let page = popup.view.height.max(1) as i32;
        let far = i32::MAX / 4;
        let centre = (popup.view.width / 2, popup.view.height / 2);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => self.popup = None,
            KeyCode::Char('y') => self.copy_popup_image(),
            KeyCode::Char('h') | KeyCode::Left => self.popup_scroll(-4, 0),
            KeyCode::Char('l') | KeyCode::Right => self.popup_scroll(4, 0),
            KeyCode::Char('j') | KeyCode::Down => self.popup_scroll(0, 2),
            KeyCode::Char('k') | KeyCode::Up => self.popup_scroll(0, -2),
            KeyCode::PageDown | KeyCode::Char(' ') => self.popup_scroll(0, page),
            KeyCode::PageUp => self.popup_scroll(0, -page),
            KeyCode::Char('g') | KeyCode::Home => self.popup_scroll(-far, -far),
            KeyCode::Char('G') | KeyCode::End => self.popup_scroll(0, far),
            KeyCode::Char('+' | '=') => self.popup_zoom(1, None),
            KeyCode::Char('-' | '_') => self.popup_zoom(-1, None),
            KeyCode::Char('0' | '1') => self.popup_zoom_to(1.0, centre),
            KeyCode::Char('f') => {
                let Some(font) = self.popup_font() else {
                    return;
                };
                let fit = popup.fit_zoom(font);
                self.popup_zoom_to(fit, centre);
            }
            _ => {}
        }
    }

    fn popup_mouse(&mut self, mouse: MouseEvent) {
        let Some(popup) = &self.popup else { return };
        let outer = Rect {
            x: popup.view.x.saturating_sub(1),
            y: popup.view.y.saturating_sub(1),
            width: popup.view.width + 2,
            height: popup.view.height + 2,
        };
        let at = (mouse.column, mouse.row);
        // The pointer as a cell of the view, for zooming around it.
        let anchor = Some((
            mouse
                .column
                .saturating_sub(popup.view.x)
                .min(popup.view.width),
            mouse
                .row
                .saturating_sub(popup.view.y)
                .min(popup.view.height),
        ));
        // Ctrl+wheel zooms; Alt+wheel too, for terminals that keep Ctrl+wheel for themselves.
        let zooming = mouse
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match mouse.kind {
            MouseEventKind::Down(_) if !outer.contains(at.into()) => self.popup = None,
            MouseEventKind::Down(MouseButton::Right) => self.copy_popup_image(),
            MouseEventKind::Down(MouseButton::Left) => {
                let now = std::time::Instant::now();
                let double = popup
                    .last_click
                    .is_some_and(|(when, where_)| where_ == at && now - when < DOUBLE_CLICK);
                let off = popup.off;
                let popup = self.popup.as_mut().unwrap();
                popup.drag = Some((at, off));
                popup.last_click = if double { None } else { Some((now, at)) };
                if double {
                    popup.drag = None;
                    self.popup_zoom(2, anchor);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                // Dragging moves the image with the pointer, so the offset goes the other way.
                if let Some(((sx, sy), (ox, oy))) = popup.drag {
                    let dx = sx as i32 - at.0 as i32;
                    let dy = sy as i32 - at.1 as i32;
                    let (nx, ny) = (ox as i32 + dx, oy as i32 + dy);
                    let current = popup.off;
                    self.popup_scroll(nx - current.0 as i32, ny - current.1 as i32);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => self.popup.as_mut().unwrap().drag = None,
            MouseEventKind::ScrollUp if zooming => self.popup_zoom(1, anchor),
            MouseEventKind::ScrollDown if zooming => self.popup_zoom(-1, anchor),
            MouseEventKind::ScrollDown => self.popup_scroll(0, 2),
            MouseEventKind::ScrollUp => self.popup_scroll(0, -2),
            MouseEventKind::ScrollRight => self.popup_scroll(4, 0),
            MouseEventKind::ScrollLeft => self.popup_scroll(-4, 0),
            _ => {}
        }
    }

    // ----- scrolling and links --------------------------------------------------------

    pub fn max_scroll(&self) -> usize {
        let lines = self.rendered.as_ref().map(|r| r.lines.len()).unwrap_or(0);
        lines.saturating_sub(self.content_height)
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.max_scroll() as isize;
        self.scroll = (self.scroll as isize + delta).clamp(0, max) as usize;
    }

    /// How far the page can scroll sideways: its widest line less the page width.
    pub fn max_hscroll(&self) -> usize {
        let widest = self
            .rendered
            .as_ref()
            .map(|r| r.lines.iter().map(|l| l.width()).max().unwrap_or(0))
            .unwrap_or(0);
        widest.saturating_sub(self.rects.content.width as usize)
    }

    pub fn hscroll_by(&mut self, delta: isize) {
        let max = self.max_hscroll() as isize;
        self.hscroll = (self.hscroll as isize + delta).clamp(0, max) as usize;
    }

    /// Column an item starts at (a link's first span, an image's frame, a task's box).
    fn item_column(&self, index: usize) -> Option<usize> {
        let rendered = self.rendered.as_ref()?;
        let span_column = |line: usize, span: usize| {
            rendered.lines[line]
                .spans
                .iter()
                .take(span)
                .map(|s| s.width())
                .sum::<usize>()
        };
        match *rendered.items.get(index)? {
            Item::Link(l) => rendered.links[l]
                .spans
                .first()
                .map(|&(line, span)| span_column(line, span)),
            Item::Image(i) => Some(rendered.images[i].x as usize),
            Item::Task(t) => Some(span_column(rendered.tasks[t].line, rendered.tasks[t].span)),
            Item::Spoiler(s) => rendered.spoilers[s]
                .spans
                .first()
                .map(|&(line, span)| span_column(line, span)),
        }
    }

    /// First line of an item (link or image).
    fn item_line(&self, index: usize) -> Option<usize> {
        let rendered = self.rendered.as_ref()?;
        match *rendered.items.get(index)? {
            Item::Link(l) => rendered.links[l].spans.first().map(|(line, _)| *line),
            Item::Image(i) => Some(rendered.images[i].line),
            Item::Task(t) => Some(rendered.tasks[t].line),
            Item::Spoiler(s) => rendered.spoilers[s].spans.first().map(|(line, _)| *line),
        }
    }

    /// Show a hidden part of the page (a `<details>` block, `||text||`), or hide it again.
    fn toggle_spoiler(&mut self, index: usize) {
        let Some(spoiler) = self.rendered.as_ref().and_then(|r| r.spoilers.get(index)) else {
            return;
        };
        let (id, shown) = (spoiler.id, spoiler.shown);
        if !self.spoilers_flipped.remove(&id) {
            self.spoilers_flipped.insert(id);
        }
        // What comes before it on the page is as it was, so the view and the selection stay.
        self.rerender_in_place();
        self.status = if shown { "Hidden again" } else { "Shown" }.into();
    }

    /// `z`: show everything the page hides, or hide it all again.
    pub fn toggle_all_spoilers(&mut self) {
        if self.raw {
            self.status = "The source shows everything (v for the page)".into();
            return;
        }
        if self.rendered.as_ref().is_none_or(|r| r.spoilers.is_empty()) && !self.spoilers_shown {
            self.status = "Nothing is hidden on this page".into();
            return;
        }
        self.spoilers_shown = !self.spoilers_shown;
        self.spoilers_flipped.clear();
        let place = self.place();
        self.render_current();
        let scroll = place.and_then(|p| self.line_at(p)).unwrap_or(self.scroll);
        self.scroll = scroll.min(self.max_scroll());
        self.sel = None;
        self.select = None;
        self.rebuild_related();
        self.status = if self.spoilers_shown {
            "Showing everything hidden on this page (z hides it again)"
        } else {
            "Hidden again"
        }
        .into();
    }

    fn rerender_in_place(&mut self) {
        let scroll = self.scroll;
        self.render_current();
        self.scroll = scroll.min(self.max_scroll());
        self.select = None;
        self.rebuild_related();
    }

    /// Flip a task-list checkbox in the page file.
    fn toggle_task(&mut self, index: usize) {
        let Some((page, task)) = self
            .current
            .as_ref()
            .and_then(|id| self.wiki.pages.get(id))
            .zip(self.rendered.as_ref().and_then(|r| r.tasks.get(index)))
        else {
            return;
        };
        let (path, id, range) = (page.path.clone(), page.id.clone(), task.source.clone());
        let Ok(mut text) = fs::read_to_string(&path) else {
            return;
        };
        let replacement = match text.get(range.clone()) {
            Some("[ ]") => "[x]",
            Some("[x]" | "[X]") => "[ ]",
            _ => {
                self.status = "The file changed; reload and try again".into();
                return;
            }
        };
        text.replace_range(range, replacement);
        if let Err(err) = fs::write(&path, text) {
            self.status = format!("Could not write {}: {err}", path.display());
            return;
        }
        let (scroll, sel) = (self.scroll, self.sel);
        self.reload();
        self.scroll = scroll.min(self.max_scroll());
        self.sel = sel;
        self.status = if replacement == "[x]" {
            "Ticked".into()
        } else {
            "Unticked".into()
        };
        self.commit(&format!("Tick task in {id}"));
    }

    fn visible_items(&self) -> Vec<usize> {
        let range = self.scroll..self.scroll + self.content_height;
        let count = self.rendered.as_ref().map_or(0, |r| r.items.len());
        (0..count)
            .filter(|&i| self.item_line(i).is_some_and(|line| range.contains(&line)))
            .collect()
    }

    pub fn next_item(&mut self) {
        let count = self.rendered.as_ref().map_or(0, |r| r.items.len());
        if count == 0 {
            self.status = "Nothing to select on this page".into();
            return;
        }
        let next = match self.sel {
            Some(i) => (i + 1) % count,
            None => self.visible_items().first().copied().unwrap_or(0),
        };
        self.select_item(next);
    }

    pub fn prev_item(&mut self) {
        let count = self.rendered.as_ref().map_or(0, |r| r.items.len());
        if count == 0 {
            self.status = "Nothing to select on this page".into();
            return;
        }
        let prev = match self.sel {
            Some(0) => count - 1,
            Some(i) => i - 1,
            None => self.visible_items().last().copied().unwrap_or(count - 1),
        };
        self.select_item(prev);
    }

    fn select_item(&mut self, index: usize) {
        self.sel = Some(index);
        if let Some(line) = self.item_line(index)
            && (line < self.scroll || line >= self.scroll + self.content_height)
        {
            let target = line.saturating_sub(self.content_height / 3);
            self.scroll = target.min(self.max_scroll());
        }
        // Bring it into view sideways too (a link in a wide diagram).
        let width = self.rects.content.width as usize;
        if let Some(col) = self.item_column(index)
            && (col < self.hscroll || col >= self.hscroll + width.max(1))
        {
            let target = col.saturating_sub(width / 3);
            self.hscroll = target.min(self.max_hscroll());
        }
    }

    /// Follow the selected link, or open the selected image.
    pub fn activate_selected(&mut self) {
        let item = self
            .sel
            .and_then(|i| self.rendered.as_ref()?.items.get(i).copied());
        match item {
            Some(Item::Link(l)) => {
                let link = &self.rendered.as_ref().unwrap().links[l];
                let (target, anchor) = (link.target.clone(), link.anchor.clone());
                let from = self.here();
                self.follow(&target);
                if let (LinkTarget::Page(id), Some(anchor)) = (&target, anchor) {
                    // A jump within the page is a step too: `b` returns to the link.
                    if let Some(from) = from.filter(|v| v.id == *id) {
                        self.history.push(from);
                        self.future.clear();
                    }
                    self.jump_to_anchor(&anchor);
                }
            }
            Some(Item::Image(i)) => self.open_image(i),
            Some(Item::Task(t)) => self.toggle_task(t),
            Some(Item::Spoiler(s)) => self.toggle_spoiler(s),
            None => self.status = "Select a link, image or task first (n / p)".into(),
        }
    }

    /// The link or image under a content cell, if any.
    fn item_at(&self, line: usize, col: u16) -> Option<usize> {
        let rendered = self.rendered.as_ref()?;
        let span_at = |line: usize| {
            let mut acc = 0u16;
            rendered.lines.get(line)?.spans.iter().position(|s| {
                let w = s.width() as u16;
                let hit = col >= acc && col < acc + w;
                acc += w;
                hit
            })
        };
        // A click on a `<details>` summary shows or hides the block, on a picture in it too;
        // a link there, or in text that was hidden, is still a link.
        if let Some(span) = span_at(line)
            && !rendered
                .links
                .iter()
                .any(|l| l.spans.contains(&(line, span)))
            && let Some(s) = rendered
                .spoilers
                .iter()
                .position(|s| s.spans.contains(&(line, span)))
        {
            return rendered.items.iter().position(|it| *it == Item::Spoiler(s));
        }
        if let Some(i) = image_index_at(rendered, line, col) {
            return rendered.items.iter().position(|it| *it == Item::Image(i));
        }
        let text_line = rendered.lines.get(line)?;
        let mut acc = 0u16;
        let span_index = text_line.spans.iter().position(|s| {
            let w = s.width() as u16;
            let hit = col >= acc && col < acc + w;
            acc += w;
            hit
        })?;
        if let Some(t) = rendered
            .tasks
            .iter()
            .position(|t| t.line == line && t.span == span_index)
        {
            return rendered.items.iter().position(|it| *it == Item::Task(t));
        }
        let link = rendered
            .links
            .iter()
            .position(|l| l.spans.contains(&(line, span_index)))?;
        rendered.items.iter().position(|it| *it == Item::Link(link))
    }

    // ----- tree ------------------------------------------------------------------------

    fn rebuild_tree(&mut self) {
        fn walk(
            nodes: &[TreeNode],
            depth: usize,
            expanded: &HashSet<String>,
            out: &mut Vec<TreeRow>,
        ) {
            for node in nodes {
                match node {
                    TreeNode::Folder {
                        name,
                        path,
                        index,
                        children,
                    } => {
                        let open = expanded.contains(path);
                        out.push(TreeRow {
                            depth,
                            label: name.clone(),
                            kind: TreeKind::Folder {
                                path: path.clone(),
                                expanded: open,
                                index: index.clone(),
                            },
                        });
                        if open {
                            walk(children, depth + 1, expanded, out);
                        }
                    }
                    TreeNode::Page { id, title } => out.push(TreeRow {
                        depth,
                        label: title.clone(),
                        kind: TreeKind::Page { id: id.clone() },
                    }),
                }
            }
        }
        // The root index page is the root of the tree; everything else hangs under it.
        let mut nodes = self.wiki.tree();
        let mut rows = Vec::new();
        let mut depth = 0;
        if let Some(home) = self.wiki.folder_index("") {
            nodes.retain(|n| !matches!(n, TreeNode::Page { id, .. } if *id == home));
            let open = self.expanded.contains("");
            rows.push(TreeRow {
                depth: 0,
                label: self.wiki.title(&home),
                kind: TreeKind::Folder {
                    path: String::new(),
                    expanded: open,
                    index: Some(home),
                },
            });
            if !open {
                nodes.clear();
            }
            depth = 1;
        }
        walk(&nodes, depth, &self.expanded, &mut rows);
        self.tree = rows;
        self.tree_sel = self.tree_sel.min(self.tree.len().saturating_sub(1));
    }

    /// Expand the folders above `id` and put the tree cursor on it.
    fn reveal_in_tree(&mut self, id: &str) {
        self.expanded.insert(String::new());
        let mut folder = String::new();
        for part in id.split('/').take(id.matches('/').count()) {
            if !folder.is_empty() {
                folder.push('/');
            }
            folder.push_str(part);
            self.expanded.insert(folder.clone());
        }
        self.rebuild_tree();
        if let Some(i) = self.tree.iter().position(|r| match &r.kind {
            TreeKind::Page { id: p } => p == id,
            TreeKind::Folder { index, .. } => index.as_deref() == Some(id),
        }) {
            self.tree_sel = i;
        }
    }

    pub fn reveal_folder(&mut self, path: &str) {
        self.expanded.insert(String::new());
        let mut folder = String::new();
        for part in path.split('/') {
            if !folder.is_empty() {
                folder.push('/');
            }
            folder.push_str(part);
            self.expanded.insert(folder.clone());
        }
        self.rebuild_tree();
        if let Some(i) = self
            .tree
            .iter()
            .position(|r| matches!(&r.kind, TreeKind::Folder { path: p, .. } if p == path))
        {
            self.tree_sel = i;
        }
        self.focus_on(Focus::Tree);
    }

    /// The folder and name of what Shift+J/K moves: the selected row in the pages column,
    /// else the current page (a folder's index page stands for its folder).
    fn reorder_target(&self) -> Option<(String, String)> {
        let item = match self.tree.get(self.tree_sel) {
            Some(row) if self.focus == Focus::Tree => match &row.kind {
                TreeKind::Page { id } => id.clone(),
                TreeKind::Folder { path, .. } => path.clone(),
            },
            _ => self.wiki.link_target(self.current.as_deref()?),
        };
        if item.is_empty() || item == "/" {
            return None;
        }
        let (folder, name) = item.rsplit_once('/').unwrap_or(("", &item));
        Some((folder.to_string(), name.to_string()))
    }

    /// Move the selected row (or the current page) up or down among its siblings.
    fn reorder(&mut self, delta: isize) {
        let Some((folder, name)) = self.reorder_target() else {
            return;
        };
        match self.wiki.move_in_order(&folder, &name, delta) {
            Ok(true) => {
                let item = if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                };
                self.rebuild_tree();
                if let Some(i) = self.tree.iter().position(|r| match &r.kind {
                    TreeKind::Page { id } => *id == item,
                    TreeKind::Folder { path, .. } => *path == item,
                }) {
                    self.tree_sel = i;
                }
                self.reordered = true;
            }
            Ok(false) => {
                let end = if delta < 0 { "first" } else { "last" };
                self.status = format!("Already {end} in its folder");
            }
            Err(err) => self.status = format!("{err:#}"),
        }
    }

    fn tree_move(&mut self, delta: isize) {
        if self.tree.is_empty() {
            return;
        }
        let max = self.tree.len() as isize - 1;
        self.tree_sel = (self.tree_sel as isize + delta).clamp(0, max) as usize;
    }

    fn tree_toggle(&mut self) {
        if let Some(TreeRow {
            kind: TreeKind::Folder { path, .. },
            ..
        }) = self.tree.get(self.tree_sel)
        {
            let path = path.clone();
            if !self.expanded.remove(&path) {
                self.expanded.insert(path);
            }
            self.rebuild_tree();
        }
    }

    /// Open the page under the cursor. A folder unfolds and shows its page; one that is
    /// already unfolded with its page on show folds again, as does one without a page.
    fn tree_activate(&mut self) {
        match self.tree.get(self.tree_sel).map(|r| &r.kind) {
            Some(TreeKind::Page { id }) => {
                let id = id.clone();
                self.open(&id, true);
            }
            Some(TreeKind::Folder {
                index: Some(id),
                expanded: true,
                ..
            }) if self.current.as_deref() == Some(id.as_str()) => self.tree_toggle(),
            Some(TreeKind::Folder {
                index: Some(id),
                path,
                ..
            }) => {
                let (id, path) = (id.clone(), path.clone());
                self.expanded.insert(path);
                self.open(&id, true);
            }
            Some(TreeKind::Folder { .. }) => self.tree_toggle(),
            None => {}
        }
    }

    fn tree_expand(&mut self) {
        match self.tree.get(self.tree_sel).map(|r| &r.kind) {
            Some(TreeKind::Folder {
                path,
                expanded: false,
                ..
            }) => {
                self.expanded.insert(path.clone());
                self.rebuild_tree();
            }
            Some(TreeKind::Folder { .. }) => self.tree_move(1),
            Some(TreeKind::Page { .. }) => self.tree_activate(),
            None => {}
        }
    }

    /// Collapse the folder under the cursor, or jump to the parent folder.
    fn tree_collapse(&mut self) {
        let Some(row) = self.tree.get(self.tree_sel) else {
            return;
        };
        if let TreeKind::Folder {
            path,
            expanded: true,
            ..
        } = &row.kind
        {
            self.expanded.remove(path);
            self.rebuild_tree();
            return;
        }
        let depth = row.depth;
        if depth == 0 {
            return;
        }
        if let Some(parent) = (0..self.tree_sel)
            .rev()
            .find(|&i| self.tree[i].depth < depth)
        {
            self.tree_sel = parent;
        }
    }

    // ----- related column and breadcrumbs ---------------------------------------------

    /// The "On this page" rows: headings as a tree, level-1 headings expanded and deeper ones
    /// collapsed by default.
    fn toc_rows(&mut self) -> Vec<RelatedRow> {
        let Some(rendered) = &self.rendered else {
            return Vec::new();
        };
        let headings = &rendered.headings;
        if self.toc_fresh {
            self.toc_fresh = false;
            self.toc_expanded = headings
                .iter()
                .enumerate()
                .filter(|(_, h)| h.level <= 1)
                .map(|(i, _)| i)
                .collect();
        }
        let mut rows = Vec::new();
        let mut ancestors: Vec<usize> = Vec::new();
        for (i, h) in headings.iter().enumerate() {
            while ancestors
                .last()
                .is_some_and(|&a| headings[a].level >= h.level)
            {
                ancestors.pop();
            }
            if ancestors.iter().all(|a| self.toc_expanded.contains(a)) {
                rows.push(RelatedRow::Heading {
                    index: i,
                    depth: ancestors.len(),
                    foldable: headings.get(i + 1).is_some_and(|n| n.level > h.level),
                    expanded: self.toc_expanded.contains(&i),
                });
            }
            ancestors.push(i);
        }
        rows
    }

    fn rebuild_related(&mut self) {
        let mut rows = vec![RelatedRow::Header("On this page")];
        let Some(id) = self.current.clone() else {
            self.related = rows;
            return;
        };
        let toc = self.toc_rows();
        if toc.is_empty() {
            rows.push(RelatedRow::None);
        }
        rows.extend(toc);

        rows.push(RelatedRow::Blank);
        rows.push(RelatedRow::Header("Links on this page"));
        let id = id.as_str();
        let mut section = Vec::new();
        let mut seen: Vec<LinkTarget> = Vec::new();
        // While part of the page is hidden, only the links on show are listed: where a
        // hidden one goes would give it away.
        let on_show = self
            .rendered
            .as_ref()
            .filter(|r| !self.raw && r.spoilers.iter().any(|s| !s.shown));
        if let Some(page) = self.wiki.pages.get(id) {
            for raw in &page.links {
                let target = self.wiki.resolve(id, raw);
                if seen.contains(&target) || matches!(&target, LinkTarget::Page(p) if p == id) {
                    continue;
                }
                if on_show.is_some_and(|r| !r.links.iter().any(|l| l.target == target)) {
                    continue;
                }
                section.push(match &target {
                    LinkTarget::Page(p) => RelatedRow::Page(p.clone()),
                    LinkTarget::Missing(r) => RelatedRow::Missing(r.clone()),
                    LinkTarget::External(u) => RelatedRow::External(u.clone()),
                    LinkTarget::Image(path) => RelatedRow::Image(path.clone()),
                });
                seen.push(target);
            }
        }
        if seen.is_empty() {
            rows.push(RelatedRow::None);
        }
        self.sort_related(&mut section);
        rows.extend(section);

        rows.push(RelatedRow::Blank);
        rows.push(RelatedRow::Header("Backlinks"));
        let backlinks = self.wiki.backlinks_of(id);
        if backlinks.is_empty() {
            rows.push(RelatedRow::None);
        }
        let mut section: Vec<RelatedRow> = backlinks
            .iter()
            .map(|b| RelatedRow::Page(b.clone()))
            .collect();
        self.sort_related(&mut section);
        rows.extend(section);
        self.related = rows;
        self.related_sel = self
            .related
            .iter()
            .position(RelatedRow::selectable)
            .unwrap_or(0);
    }

    /// Alphabetical by what the column shows, ignoring case.
    fn sort_related(&self, rows: &mut [RelatedRow]) {
        rows.sort_by_cached_key(|row| {
            match row {
                RelatedRow::Page(id) => self.wiki.title(id),
                RelatedRow::Missing(raw) => raw.clone(),
                RelatedRow::External(url) => url.clone(),
                RelatedRow::Image(path) => self.wiki.shown_path(path),
                _ => String::new(),
            }
            .to_lowercase()
        });
    }

    fn related_move(&mut self, delta: isize) {
        let mut i = self.related_sel as isize;
        loop {
            i += delta;
            if i < 0 || i >= self.related.len() as isize {
                return;
            }
            if self.related[i as usize].selectable() {
                self.related_sel = i as usize;
                return;
            }
        }
    }

    /// Move the selection `n` selectable rows down (or up when negative), stopping at the ends.
    fn related_move_by(&mut self, n: isize) {
        let step = n.signum();
        for _ in 0..n.abs() {
            let before = self.related_sel;
            self.related_move(step);
            if self.related_sel == before {
                break;
            }
        }
    }

    fn related_activate(&mut self) {
        let target = match self.related.get(self.related_sel) {
            Some(RelatedRow::Page(id)) => LinkTarget::Page(id.clone()),
            Some(RelatedRow::Missing(raw)) => LinkTarget::Missing(raw.clone()),
            Some(RelatedRow::External(url)) => LinkTarget::External(url.clone()),
            Some(RelatedRow::Image(path)) => LinkTarget::Image(path.clone()),
            Some(RelatedRow::Heading { index, .. }) => {
                // Jump so the heading is the first visible line.
                if let Some(line) = self
                    .rendered
                    .as_ref()
                    .and_then(|r| r.headings.get(*index))
                    .map(|h| h.line)
                {
                    self.scroll = line.min(self.max_scroll());
                    self.sel = None;
                }
                return;
            }
            _ => return,
        };
        self.follow(&target);
    }

    /// Fold or unfold the selected heading: `Some(true)` expands, `Some(false)` collapses,
    /// `None` toggles.
    fn toc_fold(&mut self, expand: Option<bool>) {
        let Some(RelatedRow::Heading {
            index,
            foldable,
            expanded,
            depth,
            ..
        }) = self.related.get(self.related_sel)
        else {
            return;
        };
        let (index, depth) = (*index, *depth);
        if !foldable || expand == Some(*expanded) {
            // `h` on a heading that cannot collapse further goes to its parent.
            if expand == Some(false) && depth > 0
                && let Some(parent) = (0..self.related_sel).rev().find(|&i| {
                    matches!(&self.related[i], RelatedRow::Heading { depth: d, .. } if *d < depth)
                }) {
                    self.related_sel = parent;
                }
            return;
        }
        if !self.toc_expanded.remove(&index) {
            self.toc_expanded.insert(index);
        }
        self.rebuild_related();
        if let Some(i) = self
            .related
            .iter()
            .position(|r| matches!(r, RelatedRow::Heading { index: h, .. } if *h == index))
        {
            self.related_sel = i;
        }
    }

    /// One crumb per folder above the current page, each named after the folder's page (its
    /// `index`, or the page named like it) when it has one. A folder's page is its folder's
    /// crumb, not an extra one.
    fn rebuild_crumbs(&mut self) {
        let root_name = self
            .wiki
            .root
            .file_name()
            .map(|n| crate::wiki::prettify(&n.to_string_lossy()))
            .unwrap_or_else(|| "Wiki".into());
        let folder_label = |folder: &str, fallback: String| match self.wiki.folder_index(folder) {
            Some(index) => self.wiki.title(&index),
            None => fallback,
        };
        let mut crumbs = vec![Crumb {
            label: folder_label("", root_name),
            folder: Some(String::new()),
        }];
        if let Some(id) = &self.current {
            let parts: Vec<&str> = id.split('/').collect();
            let (folders, page) = parts.split_at(parts.len() - 1);
            let mut folder = String::new();
            for part in folders {
                if !folder.is_empty() {
                    folder.push('/');
                }
                folder.push_str(part);
                crumbs.push(Crumb {
                    label: folder_label(&folder, crate::wiki::prettify(part)),
                    folder: Some(folder.clone()),
                });
            }
            // A folder's page inside the folder is the folder's crumb already; a page beside
            // its folder still gets its own.
            if !page.is_empty() && self.wiki.folder_of_page(id).is_none_or(|f| f == id) {
                crumbs.push(Crumb {
                    label: self.wiki.title(id),
                    folder: None,
                });
            }
        }
        self.crumbs = crumbs;
    }

    fn crumb_activate(&mut self, index: usize) {
        let Some(folder) = self.crumbs.get(index).and_then(|c| c.folder.clone()) else {
            return;
        };
        match self.wiki.folder_index(&folder) {
            Some(page) => self.open(&page, true),
            None if folder.is_empty() => {
                if let Some(home) = self.wiki.landing_page() {
                    self.open(&home, true);
                }
            }
            None => self.reveal_folder(&folder),
        }
    }

    // ----- input -----------------------------------------------------------------------

    // ----- editing and creating pages --------------------------------------------------

    /// Open the current page's source in the editor.
    pub fn start_edit(&mut self) {
        let Some(page) = self.current.as_ref().and_then(|id| self.wiki.pages.get(id)) else {
            return;
        };
        let text = fs::read_to_string(&page.path).unwrap_or_default();
        self.editor = Some(Editor::new(&text));
        self.prompt = Prompt::None;
        self.find = None;
        self.search = None;
        self.popup = None;
        self.focus = Focus::Content;
        self.repaint = true;
    }

    fn save_edit(&mut self) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        let Some(page) = self.current.as_ref().and_then(|id| self.wiki.pages.get(id)) else {
            return;
        };
        let (path, id) = (page.path.clone(), page.id.clone());
        match fs::write(&path, editor.text()) {
            Ok(()) => {
                self.reload();
                self.status = format!("Saved {id}");
                self.clean_images();
                self.commit(&format!("Edit {id}"));
            }
            Err(err) => {
                // Keep the text so nothing is lost.
                self.status = format!("Could not save {}: {err}", path.display());
                self.editor = Some(editor);
                return;
            }
        }
        self.repaint = true;
    }

    fn close_edit(&mut self) {
        self.editor = None;
        self.complete = None;
        self.image_pick = None;
        self.repaint = true;
    }

    // ----- images in the editor --------------------------------------------------------

    /// Ctrl-V in the editor: an image on the clipboard is saved into the wiki and linked;
    /// text is inserted as it is.
    fn paste_into_editor(&mut self) {
        let types = Command::new("wl-paste")
            .arg("--list-types")
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let image_type = types
            .lines()
            .find(|t| t.starts_with("image/png") || t.starts_with("image/jpeg"))
            .map(str::to_string);
        if let Some(mime) = image_type {
            let bytes = Command::new("wl-paste")
                .args(["--type", &mime])
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success() && !o.stdout.is_empty())
                .map(|o| o.stdout);
            if let Some(bytes) = bytes {
                let ext = if mime.starts_with("image/jpeg") {
                    "jpg"
                } else {
                    "png"
                };
                match self.save_pasted_image(&bytes, ext) {
                    Ok(rel) => {
                        self.insert_image_link(&rel);
                        self.status = format!("Saved the pasted image as {rel}");
                    }
                    Err(err) => self.status = format!("Could not save the image: {err:#}"),
                }
                return;
            }
        }
        let text = Command::new("wl-paste")
            .arg("--no-newline")
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if let Some(editor) = &mut self.editor {
            if text.is_empty() {
                editor.paste_internal();
            } else {
                editor.paste(&text);
            }
        }
        self.update_complete();
    }

    /// Write clipboard image bytes to `assets/<page>-<n>.<ext>` under the wiki root and
    /// return that path relative to the root.
    fn save_pasted_image(&self, bytes: &[u8], ext: &str) -> anyhow::Result<String> {
        let page = self
            .current
            .as_deref()
            .and_then(|id| id.rsplit('/').next())
            .unwrap_or("image");
        let dir = self.wiki.root.join("assets");
        fs::create_dir_all(&dir)?;
        let name = (1..)
            .map(|n| format!("{page}-{n}.{ext}"))
            .find(|name| !dir.join(name).exists())
            .unwrap();
        fs::write(dir.join(&name), bytes)?;
        Ok(format!("assets/{name}"))
    }

    /// Insert `![name](path)` for an image given relative to the wiki root, with the path
    /// written relative to the current page's folder.
    fn insert_image_link(&mut self, image: &str) {
        let page_dir = self
            .current
            .as_deref()
            .and_then(|id| id.rsplit_once('/'))
            .map(|(dir, _)| dir)
            .unwrap_or("");
        let path = wiki::relative_path(page_dir, image);
        let name = image
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.'))
            .map(|(stem, _)| stem)
            .unwrap_or("image");
        if let Some(editor) = &mut self.editor {
            editor.paste(&format!("![{name}]({path})"));
        }
    }

    fn open_image_pick(&mut self) {
        let root = self.wiki.root.clone();
        let mut all: Vec<String> = walkdir::WalkDir::new(&root)
            .into_iter()
            .filter_entry(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| wiki::IMAGE_EXTENSIONS.contains(&x.to_lowercase().as_str()))
            })
            .filter_map(|e| {
                e.path()
                    .strip_prefix(&root)
                    .ok()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
            })
            .collect();
        all.sort_by_key(|p| p.to_lowercase());
        self.complete = None;
        self.image_pick = Some(ImagePick {
            query: String::new(),
            hits: all.clone(),
            all,
            sel: 0,
        });
    }

    fn refilter_images(&mut self) {
        let Some(pick) = &mut self.image_pick else {
            return;
        };
        let needle = wiki::lower_chars(&pick.query);
        pick.hits = pick
            .all
            .iter()
            .filter(|p| {
                wiki::contains(&wiki::lower_chars(p), &needle).is_some() || needle.is_empty()
            })
            .cloned()
            .collect();
        pick.sel = pick.sel.min(pick.hits.len().saturating_sub(1));
    }

    /// Keys the image picker takes; true if consumed.
    fn image_pick_key(&mut self, key: KeyEvent) -> bool {
        let Some(pick) = &mut self.image_pick else {
            return false;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = pick.hits.len().max(1);
        match key.code {
            KeyCode::Esc => self.image_pick = None,
            KeyCode::Down => pick.sel = (pick.sel + 1) % count,
            KeyCode::Up => pick.sel = (pick.sel + count - 1) % count,
            KeyCode::Char('n') if ctrl => pick.sel = (pick.sel + 1) % count,
            KeyCode::Char('p') if ctrl => pick.sel = (pick.sel + count - 1) % count,
            KeyCode::Enter | KeyCode::Tab => {
                if let Some(image) = pick.hits.get(pick.sel).cloned() {
                    self.image_pick = None;
                    self.insert_image_link(&image);
                }
            }
            KeyCode::Backspace => {
                pick.query.pop();
                self.refilter_images();
            }
            KeyCode::Char(c) if !ctrl => {
                pick.query.push(c);
                self.refilter_images();
            }
            _ => {}
        }
        true
    }

    /// Update the `[[` suggestions after the editor changed.
    fn update_complete(&mut self) {
        let context = self.editor.as_ref().and_then(Editor::link_context);
        let Some((start, typed)) = context else {
            self.complete = None;
            self.complete_dismissed = None;
            return;
        };
        if self.complete_dismissed == Some(start) {
            return;
        }
        let sel = match &self.complete {
            Some(c) if c.start == start => c.sel,
            _ => 0,
        };
        // `[[#` offers the places on this page as it is being written: its headings, set in
        // as an outline, and its hidden `{#anchors}`. `[[page#` offers that page's, taking
        // the best match for a page that is only part typed (`[[gett#` is getting-started).
        if let Some((page, typed)) = typed.split_once('#') {
            let current = self.current.clone().unwrap_or_default();
            let (prefix, id) = if page.trim().is_empty() {
                (String::new(), Some(current.clone()))
            } else if let LinkTarget::Page(id) = self.wiki.resolve(&current, page.trim()) {
                (page.to_string(), Some(id))
            } else {
                match self.page_hits(page).into_iter().next() {
                    Some((target, _)) => match self.wiki.resolve(&current, &target) {
                        LinkTarget::Page(id) => (target, Some(id)),
                        _ => (target, None),
                    },
                    None => (page.to_string(), None),
                }
            };
            let text = match id {
                Some(id) if id == current => Some(self.editor.as_ref().unwrap().text()),
                Some(id) => self.wiki.pages.get(&id).map(|p| p.text.clone()),
                None => None,
            };
            let needle = wiki::lower_chars(typed.trim());
            let slug = wiki::heading_slug(typed);
            let sections = text.map(|t| markdown::sections(&t)).unwrap_or_default();
            let top = sections
                .iter()
                .filter_map(|(level, _)| (*level > 0).then_some(*level))
                .min()
                .unwrap_or(1);
            let hits: Vec<(String, String)> = sections
                .into_iter()
                .filter(|(_, name)| {
                    needle.is_empty()
                        || wiki::contains(&wiki::lower_chars(name), &needle).is_some()
                        || (!slug.is_empty() && wiki::heading_slug(name).contains(&slug))
                })
                .map(|(level, name)| {
                    let shown = match level {
                        0 => format!("{{#{name}}}"),
                        _ => format!("{}{name}", "  ".repeat((level - top) as usize)),
                    };
                    (format!("{prefix}#{name}"), shown)
                })
                .collect();
            let sel = sel.min(hits.len().saturating_sub(1));
            self.complete = Some(Complete { start, hits, sel });
            return;
        }
        let hits = self.page_hits(&typed);
        let sel = sel.min(hits.len().saturating_sub(1));
        self.complete = Some(Complete { start, hits, sel });
    }

    /// The pages a part-typed link could mean, as `(link target, title)`, best first.
    fn page_hits(&self, typed: &str) -> Vec<(String, String)> {
        let needle = wiki::lower_chars(typed);
        let mut hits: Vec<(usize, String, String)> = self
            .wiki
            .pages
            .values()
            .filter_map(|p| {
                let id = wiki::lower_chars(&p.id);
                let title = wiki::lower_chars(&p.title);
                let rank = if title.starts_with(&needle[..]) || id.starts_with(&needle[..]) {
                    0
                } else if wiki::contains(&title, &needle).is_some()
                    || wiki::contains(&id, &needle).is_some()
                {
                    1
                } else {
                    return None;
                };
                // Index pages are offered as their folder, which is how they are linked.
                Some((rank, p.title.clone(), self.wiki.link_target(&p.id)))
            })
            .collect();
        hits.sort_by_cached_key(|(rank, title, id)| (*rank, title.to_lowercase(), id.clone()));
        hits.truncate(8);
        hits.into_iter().map(|(_, t, i)| (i, t)).collect()
    }

    /// Keys the suggestion list takes before the editor sees them; true if consumed.
    fn complete_key(&mut self, key: KeyEvent) -> bool {
        let Some(complete) = &mut self.complete else {
            return false;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.complete_dismissed = Some(complete.start);
                self.complete = None;
            }
            KeyCode::Down => complete.sel = (complete.sel + 1) % complete.hits.len().max(1),
            KeyCode::Up => {
                complete.sel =
                    (complete.sel + complete.hits.len().max(1) - 1) % complete.hits.len().max(1)
            }
            KeyCode::Char('n') if ctrl => {
                complete.sel = (complete.sel + 1) % complete.hits.len().max(1)
            }
            KeyCode::Char('p') if ctrl => {
                complete.sel =
                    (complete.sel + complete.hits.len().max(1) - 1) % complete.hits.len().max(1)
            }
            KeyCode::Enter | KeyCode::Tab => {
                let start = complete.start;
                let Some((id, _)) = complete.hits.get(complete.sel).cloned() else {
                    return false;
                };
                if let Some(editor) = &mut self.editor {
                    editor.complete_link(start, &id);
                }
                self.complete = None;
            }
            _ => return false,
        }
        true
    }

    /// A page id for a link target that does not exist yet, or `None` if it cannot be a page.
    fn new_page_id(&self, raw: &str) -> Option<String> {
        let target = raw.split('#').next().unwrap_or("").trim();
        let target = target.strip_suffix(".md").unwrap_or(target);
        let id: String = target
            .split('/')
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != ".")
            .collect::<Vec<_>>()
            .join("/");
        let ok = !id.is_empty()
            && !id.contains("..")
            && !id.contains("://")
            && id
                .chars()
                .all(|c| c.is_alphanumeric() || "-_./ ".contains(c));
        ok.then_some(id)
    }

    /// Create `id.md` with a title heading, open it, and start editing.
    fn create_page(&mut self, id: &str) {
        if wiki::is_index_id(id) {
            self.status =
                "Index pages come with their folder: create folder/name, or the folder itself"
                    .into();
            return;
        }
        // Creating the page for an existing folder means the folder's page: the one it has,
        // else a new page beside the folder, named after it.
        let id = &self
            .wiki
            .folder_index(id)
            .filter(|_| self.wiki.root.join(id).is_dir())
            .unwrap_or_else(|| id.to_string());
        let path = self.wiki.root.join(format!("{id}.md"));
        if path.exists() {
            self.open(id, true);
            self.start_edit();
            return;
        }
        let title = wiki::prettify(id);
        // A parent that is a plain page stays as it is, beside the folder made here: it is
        // that folder's page.
        let result = path
            .parent()
            .map(fs::create_dir_all)
            .unwrap_or(Ok(()))
            // Title, a blank line, and an empty line for the cursor to start on.
            .and_then(|_| fs::write(&path, format!("# {title}\n\n\n")));
        if let Err(err) = result {
            self.status = format!("Could not create {}: {err}", path.display());
            return;
        }
        if let Err(err) = self.wiki.reload() {
            self.status = format!("Reload failed: {err}");
            return;
        }
        self.rebuild_tree();
        self.open(id, true);
        self.start_edit();
        if let Some(editor) = &mut self.editor {
            editor.cursor_to_end();
        }
        self.status = format!("Created {id}");
        self.commit(&format!("Create {id}"));
    }

    /// Commit a run of Shift+J/K moves, if there was one.
    pub fn commit_reorder(&mut self) {
        if std::mem::take(&mut self.reordered) {
            self.wiki.git_commit("Reorder pages");
        }
    }

    /// Record the wiki's state in git when the wiki folder is a repository.
    fn commit(&mut self, message: &str) {
        match self.wiki.git_commit(message) {
            Some(true) => self.status.push_str("  (committed)"),
            Some(false) => self.status.push_str("  (git commit failed)"),
            None => {}
        }
    }

    /// Turn folders that only hold an index back into plain pages, keeping the view on the
    /// same page.
    fn demote_folders(&mut self) {
        match self.wiki.demote_lonely_folders() {
            Ok(moved) if moved.is_empty() => {}
            Ok(moved) => {
                self.note_moved_pages(&moved);
                self.rebuild_tree();
                if let Some(id) = self.current.clone() {
                    let (scroll, status) = (self.scroll, std::mem::take(&mut self.status));
                    self.open(&id, false);
                    self.scroll = scroll.min(self.max_scroll());
                    self.status = status;
                }
                for (old, new) in &moved {
                    self.status
                        .push_str(&format!("; {old} is a plain page again ({new})"));
                }
            }
            Err(err) => self.status = format!("{}; folder cleanup failed: {err:#}", self.status),
        }
    }

    /// Keep history pointing at folder index pages that became plain pages.
    fn note_moved_pages(&mut self, moved: &[(String, String)]) {
        for (old, new) in moved {
            for h in self.history.iter_mut().chain(self.future.iter_mut()) {
                if h.id == *old {
                    h.id = new.clone();
                }
            }
            if self.current.as_deref() == Some(old.as_str()) {
                self.current = Some(new.clone());
            }
        }
    }

    // ----- selecting text on the page --------------------------------------------------

    /// The page cell under a screen position, if it is inside the page area.
    fn content_pos(&self, x: u16, y: u16) -> Option<(usize, u16)> {
        let body = self.rects.content;
        if !body.contains((x, y).into()) {
            return None;
        }
        let last = self.rendered.as_ref()?.lines.len().checked_sub(1)?;
        let line = ((y - body.y) as usize + self.scroll).min(last);
        Some((line, x - body.x + self.hscroll as u16))
    }

    /// The file of the image drawn at screen cell `(x, y)` of the page, its frame included.
    fn image_under(&self, x: u16, y: u16) -> Option<PathBuf> {
        let rendered = self.rendered.as_ref()?;
        let (line, col) = self.content_pos(x, y)?;
        // `content_pos` answers with the last line for the empty space below the page.
        if (y - self.rects.content.y) as usize + self.scroll != line {
            return None;
        }
        image_index_at(rendered, line, col).map(|i| rendered.images[i].path.clone())
    }

    /// Select the word on the page under screen cell `(x, y)` and copy it.
    fn select_word_at(&mut self, x: u16, y: u16) {
        let Some((line, col)) = self.content_pos(x, y) else {
            return;
        };
        let Some(text) = self.rendered.as_ref().map(|r| r.lines[line].to_string()) else {
            return;
        };
        let Some((from, to)) = word_columns(&text, col) else {
            self.status = "Nothing selected".into();
            return;
        };
        self.select = Some(TextSelect {
            anchor: (line, from),
            cursor: (line, to),
            keyboard: false,
        });
        self.copy_selection();
    }

    fn selected_text(&self) -> Option<String> {
        let sel = self.select.as_ref()?;
        let rendered = self.rendered.as_ref()?;
        let (start, end) = (sel.anchor.min(sel.cursor), sel.anchor.max(sel.cursor));
        if start == end {
            return None;
        }
        let mut out = Vec::new();
        for line in start.0..=end.0 {
            let text = rendered.lines.get(line)?.to_string();
            let from = if line == start.0 { start.1 } else { 0 };
            let to = if line == end.0 { end.1 } else { u16::MAX };
            out.push(slice_columns(&text, from, to).trim_end().to_string());
        }
        Some(out.join("\n"))
    }

    fn copy_selection(&mut self) {
        match self.selected_text() {
            Some(text) if !text.trim().is_empty() => {
                let n = text.chars().count();
                self.status = if clipboard_copy(&text) {
                    format!("Copied {n} characters")
                } else {
                    "Could not reach the clipboard (wl-copy)".into()
                };
            }
            _ => self.status = "Nothing selected".into(),
        }
    }

    /// `V`: select with the keyboard, starting at the top of the view.
    fn start_keyboard_select(&mut self) {
        if self.rendered.is_none() {
            return;
        }
        let at = (self.scroll, 0);
        self.select = Some(TextSelect {
            anchor: at,
            cursor: at,
            keyboard: true,
        });
        self.focus = Focus::Content;
        self.status.clear();
    }

    /// Keys while selecting with the keyboard.
    fn select_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT)
            || matches!(key.code, KeyCode::Char(c) if c.is_ascii_uppercase());
        let page = self.content_height.max(1) as isize;
        let (dl, dc): (isize, isize) = match key.code {
            KeyCode::Esc => {
                self.select = None;
                return;
            }
            KeyCode::Char('y') | KeyCode::Enter => {
                self.copy_selection();
                self.select = None;
                return;
            }
            KeyCode::Char('c') if ctrl => {
                self.copy_selection();
                self.select = None;
                return;
            }
            KeyCode::Left | KeyCode::Char('h' | 'H') => (0, -1),
            KeyCode::Right | KeyCode::Char('l' | 'L') => (0, 1),
            KeyCode::Up | KeyCode::Char('k' | 'K') => (-1, 0),
            KeyCode::Down | KeyCode::Char('j' | 'J') => (1, 0),
            KeyCode::PageUp => (-page, 0),
            KeyCode::PageDown => (page, 0),
            KeyCode::Home => (0, isize::MIN / 2),
            KeyCode::End => (0, isize::MAX / 2),
            _ => return,
        };
        let Some(rendered) = &self.rendered else {
            return;
        };
        let last_line = rendered.lines.len().saturating_sub(1);
        let Some(sel) = &mut self.select else { return };
        let line = (sel.cursor.0 as isize + dl).clamp(0, last_line as isize) as usize;
        let width = rendered.lines[line].width() as isize;
        let col = (sel.cursor.1 as isize + dc).clamp(0, width) as u16;
        sel.cursor = (line, col);
        if !shift {
            sel.anchor = sel.cursor;
        }
        if line < self.scroll {
            self.scroll = line;
        } else if line >= self.scroll + self.content_height.max(1) {
            self.scroll = line + 1 - self.content_height.max(1);
        }
    }

    // ----- wiki report and copying links ----------------------------------------------

    fn open_report(&mut self) {
        let mut rows = vec![ReportRow::Header("Broken links".into())];
        let broken = self.wiki.broken_links();
        if broken.is_empty() {
            rows.push(ReportRow::None);
        }
        for (id, raw) in broken {
            rows.push(ReportRow::Page {
                id,
                note: format!("→ [[{raw}]]"),
            });
        }
        rows.push(ReportRow::Header(
            "Orphan pages (nothing links to them)".into(),
        ));
        let orphans = self.wiki.orphan_pages();
        if orphans.is_empty() {
            rows.push(ReportRow::None);
        }
        for id in orphans {
            rows.push(ReportRow::Page {
                id,
                note: String::new(),
            });
        }
        rows.push(ReportRow::Header("Recently changed".into()));
        for (id, ago) in self.wiki.recently_changed(10) {
            rows.push(ReportRow::Page { id, note: ago });
        }
        let sel = rows
            .iter()
            .position(|r| matches!(r, ReportRow::Page { .. }))
            .unwrap_or(0);
        self.report = Some(Report {
            rows,
            sel,
            scroll: 0,
            view: Rect::default(),
        });
    }

    fn report_move(&mut self, delta: isize) {
        let Some(report) = &mut self.report else {
            return;
        };
        let mut i = report.sel as isize;
        loop {
            i += delta;
            if i < 0 || i >= report.rows.len() as isize {
                return;
            }
            if matches!(report.rows[i as usize], ReportRow::Page { .. }) {
                report.sel = i as usize;
                return;
            }
        }
    }

    fn report_open(&mut self) {
        let Some(report) = &self.report else { return };
        if let Some(ReportRow::Page { id, .. }) = report.rows.get(report.sel) {
            let id = id.clone();
            self.report = None;
            self.open(&id, true);
        }
    }

    fn report_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'w') => self.report = None,
            KeyCode::Char('j') | KeyCode::Down => self.report_move(1),
            KeyCode::Char('k') | KeyCode::Up => self.report_move(-1),
            KeyCode::Enter => self.report_open(),
            _ => {}
        }
    }

    /// Put `[[page]]` for the current page on the clipboard.
    fn copy_link(&mut self) {
        let Some(id) = &self.current else { return };
        let link = format!("[[{}]]", self.wiki.link_target(id));
        let ok = Command::new("wl-copy")
            .arg(&link)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        self.status = if ok {
            format!("Copied {link}")
        } else {
            "Could not reach the clipboard (wl-copy)".into()
        };
    }

    /// Scroll to the heading (by text or slug) or hidden `{#anchor}` a link names.
    fn jump_to_anchor(&mut self, name: &str) {
        let Some(rendered) = &self.rendered else {
            return;
        };
        let slug = wiki::heading_slug(name);
        let matches =
            |text: &str| text.eq_ignore_ascii_case(name) || wiki::heading_slug(text) == slug;
        let line = rendered
            .headings
            .iter()
            .find(|h| matches(&h.text))
            .map(|h| h.line)
            .or_else(|| {
                rendered
                    .anchors
                    .iter()
                    .find(|(n, _)| matches(n))
                    .map(|(_, line)| *line)
            });
        match line {
            Some(line) => self.scroll = line.min(self.max_scroll()),
            None => self.status = format!("No heading or anchor '{name}' on this page"),
        }
    }

    /// Put the current page's path (as shown at the bottom right) on the clipboard.
    fn copy_page_id(&mut self) {
        let Some(id) = self.current.clone() else {
            return;
        };
        self.status = if clipboard_copy(&id) {
            format!("Copied {id}")
        } else {
            "Could not reach the clipboard (wl-copy)".into()
        };
    }

    fn delete_current(&mut self) {
        let Some(id) = self.current.clone() else {
            return;
        };
        // Land on the folder's index, or the home page, after the page is gone.
        let folder = id.rsplit_once('/').map(|(f, _)| f).unwrap_or("");
        match self.wiki.delete_page(&id) {
            Ok(()) => {
                self.history.retain(|h| h.id != id);
                self.future.retain(|h| h.id != id);
                self.current = None;
                self.rebuild_tree();
                let next = self
                    .wiki
                    .folder_index(folder)
                    .filter(|i| *i != id)
                    .or_else(|| self.wiki.landing_page());
                match next {
                    Some(next) => self.open(&next, false),
                    None => self.reload(),
                }
                self.status = format!("Moved {id} to .trash");
                self.clean_images();
                self.demote_folders();
                self.commit(&format!("Delete {id}"));
            }
            Err(err) => self.status = format!("{err:#}"),
        }
    }

    /// Move images no page mentions any more into `.trash/`, and say so.
    fn clean_images(&mut self) {
        match self.wiki.trash_unreferenced_images() {
            Ok(moved) if moved.is_empty() => {}
            Ok(moved) => {
                let list = moved.join(", ");
                self.status = format!("{}; moved unused images to .trash: {list}", self.status);
            }
            Err(err) => self.status = format!("{}; image cleanup failed: {err:#}", self.status),
        }
    }

    fn rename_current(&mut self, typed: &str) {
        let Some(old) = self.current.clone() else {
            return;
        };
        let Some(new) = self.new_page_id(typed) else {
            self.status = "That is not a page path (folder/name)".into();
            return;
        };
        if new == old {
            return;
        }
        if wiki::is_index_id(&new) {
            self.status =
                "Index pages belong to their folder: rename to the folder path instead".into();
            return;
        }
        match self.wiki.rename_page(&old, &new) {
            Ok(moved) => self.page_moved(&old, moved, "Renamed"),
            Err(err) => self.status = format!("{err:#}"),
        }
    }

    /// The page `Ctrl+Up` / `Ctrl+Down` move: the selected row in the pages column, the
    /// current page elsewhere. A folder stays put: its pages move one at a time.
    fn move_target(&mut self) -> Option<String> {
        let id = match self.tree.get(self.tree_sel) {
            Some(row) if self.focus == Focus::Tree => match &row.kind {
                TreeKind::Page { id } => id.clone(),
                TreeKind::Folder { index, .. } => index.clone().unwrap_or_default(),
            },
            _ => self.current.clone()?,
        };
        if id.is_empty() || self.wiki.is_folder_page(&id) {
            self.status = "A folder stays put: move its pages one at a time".into();
            return None;
        }
        Some(id)
    }

    /// `Ctrl+Up` moves the page under the sibling listed above it (a plain page above
    /// stays, beside the new folder); `Ctrl+Down` moves it out of its folder, to just after the folder.
    fn move_page(&mut self, into: bool) {
        let Some(id) = self.move_target() else {
            return;
        };
        let result = if into {
            self.wiki.move_into_previous(&id)
        } else {
            self.wiki.move_out(&id)
        };
        match result {
            Ok(Some(moved)) => self.page_moved(&id, moved, "Moved"),
            Ok(None) if into => self.status = "Nothing above it to move under".into(),
            Ok(None) => self.status = "Already at the top level".into(),
            Err(err) => self.status = format!("{err:#}"),
        }
    }

    /// Bring the view in line with a page that moved from `old`: history, the tree, the
    /// open page and the status line; then fold lonely folders and commit.
    fn page_moved(&mut self, old: &str, moved: wiki::Moved, verb: &str) {
        let new = moved.id.clone();
        for h in self.history.iter_mut().chain(self.future.iter_mut()) {
            if h.id == old {
                h.id = new.clone();
            }
        }
        if self.current.as_deref() == Some(old) {
            self.open(&new, false);
        } else if let Some(id) = self.current.clone() {
            // Another page is open: its links may have been rewritten, so draw it again.
            let scroll = self.scroll;
            self.open(&id, false);
            self.scroll = scroll.min(self.max_scroll());
        }
        self.status = match moved.updated {
            0 => format!("{verb} to {new}"),
            1 => format!("{verb} to {new}; updated the link in 1 page"),
            n => format!("{verb} to {new}; updated links in {n} pages"),
        };
        self.demote_folders();
        // Last: redrawing the open page puts the tree cursor back on it.
        self.reveal_in_tree(&new);
        let action = verb.strip_suffix('d').unwrap_or(verb);
        self.commit(&format!("{action} {old} to {new}"));
    }

    pub fn handle_paste(&mut self, text: &str) {
        if let Some(editor) = &mut self.editor {
            editor.paste(text);
            self.update_complete();
        } else if let Some(search) = &mut self.search {
            search.query.push_str(text.trim());
            self.research();
        } else if let Some(find) = &mut self.find {
            find.query.push_str(text.trim());
            self.refind(true);
        }
    }

    // ----- find in page and wiki search ------------------------------------------------

    /// Recompute the matches for the find query; `keep` tries to stay on the current match.
    fn refind(&mut self, keep: bool) {
        let Some(find) = &mut self.find else { return };
        let needle = wiki::lower_chars(&find.query);
        let mut matches = Vec::new();
        if !needle.is_empty()
            && let Some(rendered) = &self.rendered
        {
            for (line_no, line) in rendered.lines.iter().enumerate() {
                let text = line.to_string();
                let chars: Vec<char> = text.chars().collect();
                let lower = wiki::lower_chars(&text);
                let mut from = 0;
                while let Some(at) = wiki::contains(&lower[from..], &needle) {
                    let at = from + at;
                    let start = width_of(&chars[..at]);
                    let end = start + width_of(&chars[at..at + needle.len()]);
                    matches.push(FindMatch {
                        line: line_no,
                        start,
                        end,
                    });
                    from = at + needle.len().max(1);
                }
            }
        }
        let previous = find.matches.get(find.current).copied();
        find.matches = matches;
        find.current = match previous.filter(|_| keep) {
            Some(p) => find.matches.iter().position(|m| *m == p).unwrap_or(0),
            None => find
                .matches
                .iter()
                .position(|m| m.line >= self.scroll)
                .unwrap_or(0),
        };
        self.show_current_match();
    }

    fn show_current_match(&mut self) {
        let Some(find) = &self.find else { return };
        let Some(m) = find.matches.get(find.current) else {
            return;
        };
        let line = m.line;
        if line < self.scroll || line >= self.scroll + self.content_height {
            let target = line.saturating_sub(self.content_height / 3);
            self.scroll = target.min(self.max_scroll());
        }
    }

    fn find_step(&mut self, delta: isize) {
        let Some(find) = &mut self.find else { return };
        let count = find.matches.len();
        if count == 0 {
            return;
        }
        find.current = (find.current as isize + delta).rem_euclid(count as isize) as usize;
        self.show_current_match();
    }

    /// Start finding `query` in the current page (empty: just open the prompt).
    pub fn start_find(&mut self, query: &str) {
        self.prompt = Prompt::FindPage;
        self.search = None;
        self.find = Some(Find {
            query: query.to_string(),
            matches: Vec::new(),
            current: 0,
        });
        self.refind(false);
    }

    fn research(&mut self) {
        let Some(search) = &mut self.search else {
            return;
        };
        let query = search.query.clone();
        let hits = if self.prompt == Prompt::GoTo {
            self.goto_hits(&query)
        } else {
            self.wiki.search(&query)
        };
        if let Some(search) = &mut self.search {
            search.hits = hits;
            search.sel = 0;
            search.scroll = 0;
        }
    }

    /// The page a typed path names exactly: an id as `Y` copies it, or anything a link could
    /// say (a folder, any case, a file name that is unique in the wiki).
    fn typed_page(&self, typed: &str) -> Option<String> {
        let typed = typed.trim();
        if self.wiki.pages.contains_key(typed) {
            return Some(typed.to_string());
        }
        match self
            .wiki
            .resolve(self.current.as_deref().unwrap_or(""), typed)
        {
            LinkTarget::Page(id) => Some(id),
            _ => None,
        }
    }

    /// The pages a go-to query could mean: the one it names exactly first, then those with
    /// every typed word in the title or path, titles and paths starting with it first.
    fn goto_hits(&self, query: &str) -> Vec<SearchHit> {
        let (page, anchor) = goto_parts(query);
        if page.is_empty() {
            // `#heading` alone is a place on this page.
            let here = self.current.as_ref().filter(|_| anchor.is_some());
            return here.map(|id| self.goto_hit(id)).into_iter().collect();
        }
        let exact = self.typed_page(page);
        let needle = wiki::lower_chars(page);
        let words: Vec<Vec<char>> = page.split_whitespace().map(wiki::lower_chars).collect();
        let mut ids: Vec<(bool, String, &String)> = self
            .wiki
            .pages
            .values()
            .filter(|p| Some(&p.id) != exact.as_ref())
            .filter_map(|p| {
                let id = wiki::lower_chars(&p.id);
                let title = wiki::lower_chars(&p.title);
                let found = words.iter().all(|w| {
                    wiki::contains(&title, w).is_some() || wiki::contains(&id, w).is_some()
                });
                let starts = title.starts_with(&needle) || id.starts_with(&needle);
                found.then(|| (!starts, p.title.to_lowercase(), &p.id))
            })
            .collect();
        ids.sort();
        exact
            .iter()
            .chain(ids.into_iter().map(|(_, _, id)| id))
            .map(|id| self.goto_hit(id))
            .collect()
    }

    fn goto_hit(&self, id: &str) -> SearchHit {
        SearchHit {
            id: id.to_string(),
            title: self.wiki.title(id),
            in_title: true,
            snippet: String::new(),
        }
    }

    /// Go to the selected page of the go-to list, and to the `#heading` typed after it. With
    /// no page to go to, offer to create what was typed.
    fn goto_open(&mut self) {
        let Some(search) = &self.search else { return };
        let (page, anchor) = goto_parts(&search.query);
        let (page, anchor) = (page.to_string(), anchor.map(str::to_string));
        let hit = search.hits.get(search.sel).map(|hit| hit.id.clone());
        if hit.is_none() && page.is_empty() {
            return;
        }
        self.search = None;
        self.prompt = Prompt::None;
        match hit {
            Some(id) => self.go_to(&id, anchor.as_deref()),
            None => self.follow(&LinkTarget::Missing(page)),
        }
    }

    /// Open a page, scrolled to a heading or anchor on it if one is given.
    fn go_to(&mut self, id: &str, anchor: Option<&str>) {
        let from = self.here();
        self.open(id, true);
        if let Some(anchor) = anchor {
            // A jump within the page is a step too: `b` returns to where it started.
            if let Some(from) = from.filter(|v| v.id == id) {
                self.history.push(from);
            }
            self.jump_to_anchor(anchor);
        }
    }

    /// Put the selected page's path in the go-to prompt, to go on typing after it.
    fn goto_complete(&mut self) {
        if let Some(search) = &mut self.search
            && let Some(hit) = search.hits.get(search.sel)
        {
            search.query = hit.id.clone();
            self.research();
        }
    }

    /// Open the prompt of the wiki search or of go-to, with its list of pages.
    fn start_search(&mut self, prompt: Prompt) {
        self.prompt = prompt;
        self.find = None;
        self.search = Some(Search {
            query: String::new(),
            hits: Vec::new(),
            sel: 0,
            scroll: 0,
            view: Rect::default(),
        });
    }

    fn search_move(&mut self, delta: isize) {
        if let Some(search) = &mut self.search
            && !search.hits.is_empty()
        {
            let max = search.hits.len() as isize - 1;
            search.sel = (search.sel as isize + delta).clamp(0, max) as usize;
        }
    }

    /// Open the selected search result and find the query in it.
    fn search_open(&mut self) {
        if self.prompt == Prompt::GoTo {
            return self.goto_open();
        }
        let Some(search) = &self.search else { return };
        let Some(hit) = search.hits.get(search.sel) else {
            return;
        };
        let (id, query) = (hit.id.clone(), search.query.clone());
        self.search = None;
        self.prompt = Prompt::None;
        self.open(&id, true);
        self.start_find(&query);
    }

    /// The cursor's place in the new-page / rename prompt, in characters from the start.
    pub fn path_cursor(&self) -> usize {
        self.new_page_cursor.min(self.new_page.chars().count())
    }

    /// Byte offset in `new_page` of the character at `at` (its length when past the end).
    fn path_byte(&self, at: usize) -> usize {
        self.new_page
            .char_indices()
            .nth(at)
            .map_or(self.new_page.len(), |(byte, _)| byte)
    }

    fn path_remove(&mut self, at: usize) {
        let byte = self.path_byte(at);
        if byte < self.new_page.len() {
            self.new_page.remove(byte);
        }
    }

    /// Start of the path part (between `/`) before the cursor.
    fn path_word_left(&self) -> usize {
        let chars: Vec<char> = self.new_page.chars().collect();
        let mut at = self.path_cursor();
        while at > 0 && chars[at - 1] == '/' {
            at -= 1;
        }
        while at > 0 && chars[at - 1] != '/' {
            at -= 1;
        }
        at
    }

    /// End of the path part (between `/`) after the cursor.
    fn path_word_right(&self) -> usize {
        let chars: Vec<char> = self.new_page.chars().collect();
        let mut at = self.path_cursor();
        while at < chars.len() && chars[at] == '/' {
            at += 1;
        }
        while at < chars.len() && chars[at] != '/' {
            at += 1;
        }
        at
    }

    fn prompt_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match (self.prompt, key.code) {
            (_, KeyCode::Esc) => {
                self.prompt = Prompt::None;
                self.find = None;
                self.search = None;
                self.pending_create = None;
            }
            // Only an explicit "y" creates: Enter (the key that got here) declines.
            (Prompt::CreatePage, KeyCode::Char('y' | 'Y')) => {
                self.prompt = Prompt::None;
                if let Some(id) = self.pending_create.take() {
                    self.create_page(&id);
                }
            }
            (Prompt::CreatePage, _) => {
                self.prompt = Prompt::None;
                self.pending_create = None;
            }
            (Prompt::NewPage, KeyCode::Enter) => {
                self.prompt = Prompt::None;
                let typed = std::mem::take(&mut self.new_page);
                match self.new_page_id(&typed) {
                    Some(id) => self.create_page(&id),
                    None => self.status = "That is not a page path (folder/name)".into(),
                }
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Left) if ctrl => {
                self.new_page_cursor = self.path_word_left();
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Right) if ctrl => {
                self.new_page_cursor = self.path_word_right();
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Left) => {
                self.new_page_cursor = self.path_cursor().saturating_sub(1);
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Right) => {
                self.new_page_cursor = self.path_cursor() + 1;
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Home) => self.new_page_cursor = 0,
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::End) => {
                self.new_page_cursor = usize::MAX;
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Backspace) => {
                let at = self.path_cursor();
                if at > 0 {
                    self.path_remove(at - 1);
                    self.new_page_cursor = at - 1;
                }
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Delete) => {
                let at = self.path_cursor();
                self.path_remove(at);
                self.new_page_cursor = at;
            }
            (Prompt::NewPage | Prompt::RenamePage, KeyCode::Char(c)) if !ctrl => {
                let at = self.path_cursor();
                let byte = self.path_byte(at);
                self.new_page.insert(byte, c);
                self.new_page_cursor = at + 1;
            }
            (Prompt::RenamePage, KeyCode::Enter) => {
                self.prompt = Prompt::None;
                let typed = std::mem::take(&mut self.new_page);
                self.rename_current(&typed);
            }
            (Prompt::DeletePage, KeyCode::Char('y' | 'Y')) => {
                self.prompt = Prompt::None;
                self.delete_current();
            }
            (Prompt::DeletePage, _) => self.prompt = Prompt::None,
            (Prompt::FindPage, KeyCode::Enter | KeyCode::Down) => self.find_step(1),
            (Prompt::FindPage, KeyCode::Up) => self.find_step(-1),
            (Prompt::FindPage, KeyCode::Char('n')) if ctrl => self.find_step(1),
            (Prompt::FindPage, KeyCode::Char('p')) if ctrl => self.find_step(-1),
            (Prompt::FindPage, KeyCode::Backspace) => {
                if let Some(find) = &mut self.find {
                    find.query.pop();
                }
                self.refind(true);
            }
            (Prompt::FindPage, KeyCode::Char(c)) if !ctrl => {
                if let Some(find) = &mut self.find {
                    find.query.push(c);
                }
                self.refind(true);
            }
            (Prompt::GoTo, KeyCode::Tab) => self.goto_complete(),
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Enter) => self.search_open(),
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Down) => self.search_move(1),
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Up) => self.search_move(-1),
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Char('j' | 'n')) if ctrl => {
                self.search_move(1)
            }
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Char('k' | 'p')) if ctrl => {
                self.search_move(-1)
            }
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::PageDown) => self.search_move(10),
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::PageUp) => self.search_move(-10),
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Backspace) => {
                if let Some(search) = &mut self.search {
                    search.query.pop();
                }
                self.research();
            }
            (Prompt::SearchWiki | Prompt::GoTo, KeyCode::Char(c)) if !ctrl => {
                if let Some(search) = &mut self.search {
                    search.query.push(c);
                }
                self.research();
            }
            _ => {}
        }
    }

    // ----- input -----------------------------------------------------------------------

    pub fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.code, KeyCode::Char('J' | 'K')) {
            self.commit_reorder();
        }
        if self.show_help {
            self.show_help = false;
            return;
        }
        if self.popup.is_some() {
            self.popup_key(key);
            return;
        }
        if self.editor.is_some() {
            if self.image_pick_key(key) || self.complete_key(key) {
                return;
            }
            let action = self.editor.as_mut().unwrap().handle_key(key);
            match action {
                Action::Save => self.save_edit(),
                Action::Discard => self.close_edit(),
                Action::Paste => self.paste_into_editor(),
                Action::PickImage => self.open_image_pick(),
                Action::None => self.update_complete(),
            }
            return;
        }
        if self.report.is_some() {
            self.report_key(key);
            return;
        }
        if self.select.as_ref().is_some_and(|s| s.keyboard) {
            self.select_key(key);
            return;
        }
        if self.prompt != Prompt::None {
            self.prompt_key(key);
            return;
        }
        self.status.clear();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('e') => self.start_edit(),
            KeyCode::Char('N') => {
                self.prompt = Prompt::NewPage;
                self.new_page_cursor = usize::MAX;
                // Start in the current page's folder; the user can delete it.
                self.new_page = self
                    .current
                    .as_deref()
                    .and_then(|id| id.rsplit_once('/'))
                    .map(|(folder, _)| format!("{folder}/"))
                    .unwrap_or_default();
            }
            KeyCode::Char('C') if self.current.is_some() => {
                // A child of the current page: its folder path is the page itself (or the
                // folder, for a folder's index page).
                self.prompt = Prompt::NewPage;
                self.new_page_cursor = usize::MAX;
                let parent = self.wiki.link_target(self.current.as_deref().unwrap_or(""));
                self.new_page = if parent == "/" {
                    String::new()
                } else {
                    format!("{parent}/")
                };
            }
            KeyCode::Char('R') if self.current.is_some() => {
                self.prompt = Prompt::RenamePage;
                self.new_page_cursor = usize::MAX;
                self.new_page = self.current.clone().unwrap_or_default();
            }
            KeyCode::Char('D') if self.current.is_some() => self.prompt = Prompt::DeletePage,
            KeyCode::Char('J') => self.reorder(1),
            KeyCode::Char('K') => self.reorder(-1),
            KeyCode::Up if ctrl => self.move_page(true),
            KeyCode::Down if ctrl => self.move_page(false),
            KeyCode::Char('/') => self.start_find(""),
            KeyCode::Char('w') => self.open_report(),
            KeyCode::Char('y') if self.select.is_some() => {
                self.copy_selection();
                self.select = None;
            }
            KeyCode::Char('y') => self.copy_link(),
            KeyCode::Char('Y') => self.copy_page_id(),
            KeyCode::Char('V') => self.start_keyboard_select(),
            KeyCode::Esc if self.select.is_some() => self.select = None,
            KeyCode::Char('s') => self.start_search(Prompt::SearchWiki),
            KeyCode::Char('o') => self.start_search(Prompt::GoTo),
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('c') if ctrl && self.select.is_some() => {
                self.copy_selection();
                self.select = None;
            }
            KeyCode::Char('c') if ctrl => self.should_quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Tab => self.cycle_focus(1),
            KeyCode::BackTab => self.cycle_focus(-1),
            KeyCode::Char('1') => self.focus_on(Focus::Tree),
            KeyCode::Char('2') => self.focus_on(Focus::Content),
            KeyCode::Char('3') => self.focus_on(Focus::Related),
            KeyCode::Char('[') => self.toggle_column(Focus::Tree),
            KeyCode::Char(']') => self.toggle_column(Focus::Related),
            KeyCode::Char('b') | KeyCode::Backspace => self.back(),
            KeyCode::Char('f') => self.forward(),
            KeyCode::Char('v') => self.toggle_raw(),
            KeyCode::Char('z') => self.toggle_all_spoilers(),
            KeyCode::Char('r') => {
                self.reload();
                self.status = "Reloaded".into();
            }
            KeyCode::Char('H') => {
                if let Some(home) = self.wiki.landing_page() {
                    self.open(&home, true);
                }
            }
            _ => match self.focus {
                Focus::Tree => self.tree_key(key, ctrl),
                Focus::Content => self.content_key(key, ctrl),
                Focus::Related => self.related_key(key, ctrl),
            },
        }
    }

    /// Whether a column is put away. The page never is.
    fn hidden(&self, column: Focus) -> bool {
        match column {
            Focus::Tree => self.hide_tree,
            Focus::Content => false,
            Focus::Related => self.hide_related,
        }
    }

    /// Step to the next (or previous) column on show.
    fn cycle_focus(&mut self, delta: isize) {
        const ORDER: [Focus; 3] = [Focus::Tree, Focus::Content, Focus::Related];
        let mut i = ORDER.iter().position(|f| *f == self.focus).unwrap_or(1) as isize;
        loop {
            i = (i + delta).rem_euclid(3);
            if !self.hidden(ORDER[i as usize]) {
                break;
            }
        }
        self.focus = ORDER[i as usize];
    }

    /// Move to a column, bringing it back first if it was put away.
    fn focus_on(&mut self, column: Focus) {
        match column {
            Focus::Tree => self.hide_tree = false,
            Focus::Content => {}
            Focus::Related => self.hide_related = false,
        }
        self.focus = column;
    }

    /// Put the pages or the related column away, or bring it back. The page takes the room,
    /// and the focus when it was in the column that went.
    fn toggle_column(&mut self, column: Focus) {
        let hide = !self.hidden(column);
        match column {
            Focus::Tree => self.hide_tree = hide,
            Focus::Content => return,
            Focus::Related => self.hide_related = hide,
        }
        if hide && self.focus == column {
            self.focus = Focus::Content;
        }
    }

    fn tree_key(&mut self, key: KeyEvent, ctrl: bool) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.tree_move(1),
            KeyCode::Char('k') | KeyCode::Up => self.tree_move(-1),
            KeyCode::Char('g') | KeyCode::Home => self.tree_sel = 0,
            KeyCode::Char('G') | KeyCode::End => self.tree_sel = self.tree.len().saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char('d') if key.code != KeyCode::Char('d') || ctrl => {
                self.tree_move(self.rects.tree.height.max(1) as isize)
            }
            KeyCode::PageUp | KeyCode::Char('u') if key.code != KeyCode::Char('u') || ctrl => {
                self.tree_move(-(self.rects.tree.height.max(1) as isize))
            }
            KeyCode::Enter => self.tree_activate(),
            KeyCode::Char(' ') => self.tree_toggle(),
            KeyCode::Char('l') | KeyCode::Right => self.tree_expand(),
            KeyCode::Char('h') | KeyCode::Left => self.tree_collapse(),
            _ => {}
        }
    }

    fn content_key(&mut self, key: KeyEvent, ctrl: bool) {
        let page = self.content_height.max(1) as isize;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.scroll_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-1),
            KeyCode::Char('d') if ctrl => self.scroll_by(page / 2),
            KeyCode::Char('u') if ctrl => self.scroll_by(-page / 2),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page - 1),
            KeyCode::PageUp => self.scroll_by(-(page - 1)),
            KeyCode::Char('g') | KeyCode::Home => self.scroll = 0,
            KeyCode::Char('G') | KeyCode::End => self.scroll = self.max_scroll(),
            KeyCode::Char('h') | KeyCode::Left => self.hscroll_by(-4),
            KeyCode::Char('l') | KeyCode::Right => self.hscroll_by(4),
            KeyCode::Char('n') => self.next_item(),
            KeyCode::Char('p') => self.prev_item(),
            KeyCode::Enter => self.activate_selected(),
            KeyCode::Char('x') => {
                if let Some(Item::Task(t)) = self
                    .sel
                    .and_then(|i| self.rendered.as_ref()?.items.get(i).copied())
                {
                    self.toggle_task(t);
                } else {
                    self.status = "Select a task first (n / p)".into();
                }
            }
            KeyCode::Esc => self.sel = None,
            _ => {}
        }
    }

    fn related_key(&mut self, key: KeyEvent, ctrl: bool) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.related_move(1),
            KeyCode::Char('k') | KeyCode::Up => self.related_move(-1),
            KeyCode::PageDown | KeyCode::Char('d') if key.code != KeyCode::Char('d') || ctrl => {
                self.related_move_by(self.rects.related.height.max(1) as isize)
            }
            KeyCode::PageUp | KeyCode::Char('u') if key.code != KeyCode::Char('u') || ctrl => {
                self.related_move_by(-(self.rects.related.height.max(1) as isize))
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.related_move_by(-(self.related.len() as isize))
            }
            KeyCode::Char('G') | KeyCode::End => self.related_move_by(self.related.len() as isize),
            KeyCode::Enter => self.related_activate(),
            KeyCode::Char('l') | KeyCode::Right => self.toc_fold(Some(true)),
            KeyCode::Char('h') | KeyCode::Left => self.toc_fold(Some(false)),
            KeyCode::Char(' ') => self.toc_fold(None),
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.show_help {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.show_help = false;
            }
            return;
        }
        if self.popup.is_some() {
            self.popup_mouse(mouse);
            return;
        }
        if self.report.is_none()
            && self.search.is_none()
            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
        {
            let at = (mouse.column, mouse.row).into();
            if self.rects.tree_toggle.contains(at) {
                return self.toggle_column(Focus::Tree);
            }
            if self.rects.related_toggle.contains(at) {
                return self.toggle_column(Focus::Related);
            }
        }
        if self.editor.is_some() && self.bar_mouse(mouse) {
            return;
        }
        if let Some(editor) = &mut self.editor {
            editor.handle_mouse(mouse);
            self.update_complete();
            return;
        }
        if let Some(report) = &self.report {
            let view = report.view;
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                    if view.contains((mouse.column, mouse.row).into()) =>
                {
                    let row = (mouse.row - view.y) as usize + report.scroll;
                    if matches!(report.rows.get(row), Some(ReportRow::Page { .. })) {
                        self.report.as_mut().unwrap().sel = row;
                        self.report_open();
                    }
                }
                MouseEventKind::Down(_) => self.report = None,
                MouseEventKind::ScrollDown => self.report_move(1),
                MouseEventKind::ScrollUp => self.report_move(-1),
                _ => {}
            }
            return;
        }
        if let Some(search) = &self.search {
            let view = search.view;
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                    if view.contains((mouse.column, mouse.row).into()) =>
                {
                    let row = (mouse.row - view.y) as usize / 2 + search.scroll;
                    if row < search.hits.len() {
                        self.search.as_mut().unwrap().sel = row;
                        self.search_open();
                    }
                }
                MouseEventKind::Down(_) => {
                    self.search = None;
                    self.prompt = Prompt::None;
                }
                MouseEventKind::ScrollDown => self.search_move(1),
                MouseEventKind::ScrollUp => self.search_move(-1),
                _ => {}
            }
            return;
        }
        if self.bar_mouse(mouse) {
            return;
        }
        let (x, y) = (mouse.column, mouse.row);
        let rects = self.rects;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if rects.tree.contains((x, y).into()) {
                    self.focus = Focus::Tree;
                    let row = (y - rects.tree.y) as usize + self.tree_scroll;
                    if row < self.tree.len() {
                        self.tree_sel = row;
                        self.tree_activate();
                    }
                } else if rects.crumbs.contains((x, y).into()) {
                    let col = x - rects.crumbs.x;
                    if let Some(i) = self
                        .crumb_columns
                        .iter()
                        .position(|(s, e)| col >= *s && col < *e)
                    {
                        self.crumb_activate(i);
                    }
                } else if rects.page_id.contains((x, y).into()) {
                    self.copy_page_id();
                } else if rects.content.contains((x, y).into()) {
                    self.focus = Focus::Content;
                    self.select = None;
                    let now = std::time::Instant::now();
                    let double = self
                        .last_click
                        .is_some_and(|(t, at)| at == (x, y) && now - t < DOUBLE_CLICK);
                    self.last_click = if double { None } else { Some((now, (x, y))) };
                    if double {
                        // A double-click selects and copies the word under the pointer.
                        self.drag_press = None;
                        self.select_word_at(x, y);
                    } else {
                        // Decided on release: a drag selects text, a plain click activates.
                        self.drag_press = self.content_pos(x, y);
                    }
                } else if rects.related.contains((x, y).into()) {
                    self.focus = Focus::Related;
                    let row = (y - rects.related.y) as usize + self.related_scroll;
                    if self.related.get(row).is_some_and(RelatedRow::selectable) {
                        self.related_sel = row;
                        self.related_activate();
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let (Some(press), Some(pos)) = (self.drag_press, self.content_pos(x, y)) {
                    self.select = Some(TextSelect {
                        anchor: press,
                        cursor: pos,
                        keyboard: false,
                    });
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(press) = self.drag_press.take() {
                    if self.select.is_some() {
                        self.copy_selection();
                    } else if let Some(i) = self.item_at(press.0, press.1) {
                        self.sel = Some(i);
                        self.activate_selected();
                    }
                }
            }
            // On an image a right-click copies it; anywhere else it goes back.
            MouseEventKind::Down(MouseButton::Right) => match self.image_under(x, y) {
                Some(path) => self.copy_image_file(&path),
                None => self.back(),
            },
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let delta = if mouse.kind == MouseEventKind::ScrollDown {
                    1
                } else {
                    -1
                };
                // Over a list the wheel scrolls the list, leaving the selection where it is.
                if rects.tree.contains((x, y).into()) {
                    let max = self.tree.len().saturating_sub(rects.tree.height as usize);
                    self.tree_scroll = scrolled(self.tree_scroll, delta * 3, max);
                } else if rects.related.contains((x, y).into()) {
                    let max = self
                        .related
                        .len()
                        .saturating_sub(rects.related.height as usize);
                    self.related_scroll = scrolled(self.related_scroll, delta * 3, max);
                } else {
                    self.scroll_by(delta * 3);
                }
            }
            // A sideways wheel (or a trackpad) scrolls a wide page sideways.
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight
                if rects.content.contains((x, y).into()) =>
            {
                let delta = if mouse.kind == MouseEventKind::ScrollRight {
                    4
                } else {
                    -4
                };
                self.hscroll_by(delta);
            }
            _ => {}
        }
    }
}

impl App {
    /// A press or drag on a column's scroll bar moves that column to match; true when the
    /// event was the bar's to take.
    fn bar_mouse(&mut self, mouse: MouseEvent) -> bool {
        let bar_of = |rects: &Rects, pane: Focus| match pane {
            Focus::Tree => rects.tree_bar,
            Focus::Content => rects.content_bar,
            Focus::Related => rects.related_bar,
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let at = (mouse.column, mouse.row).into();
                self.bar_drag = [Focus::Tree, Focus::Content, Focus::Related]
                    .into_iter()
                    .find(|pane| bar_of(&self.rects, *pane).track.contains(at));
            }
            MouseEventKind::Drag(MouseButton::Left) => {}
            MouseEventKind::Up(MouseButton::Left) => return self.bar_drag.take().is_some(),
            _ => return false,
        }
        let Some(pane) = self.bar_drag else {
            return false;
        };
        let scroll = bar_of(&self.rects, pane).scroll_at(mouse.row);
        match pane {
            Focus::Tree => self.tree_scroll = scroll,
            Focus::Related => self.related_scroll = scroll,
            Focus::Content => match &mut self.editor {
                Some(editor) => editor.scroll_to(scroll),
                None => self.scroll = scroll,
            },
        }
        true
    }
}

/// A go-to query as the page and the heading after `#`. A pasted `[[page#heading|label]]` is
/// taken for what it links to.
fn goto_parts(query: &str) -> (&str, Option<&str>) {
    let query = query.trim();
    let query = match query.strip_prefix("[[") {
        Some(link) => link.split(['|', ']']).next().unwrap_or(link),
        None => query,
    };
    let (page, anchor) = match query.split_once('#') {
        Some((page, anchor)) => (page, Some(anchor.trim())),
        None => (query, None),
    };
    (page.trim(), anchor.filter(|a| !a.is_empty()))
}

/// The image on the page covering column `col` of line `line`, its frame included.
fn image_index_at(rendered: &Rendered, line: usize, col: u16) -> Option<usize> {
    rendered.images.iter().position(|s| {
        line >= s.line
            && line <= s.line + s.height as usize + 1
            && col + 1 >= s.x
            && col <= s.x + s.width
    })
}

/// An image file as PNG, the format every program can paste: a PNG as it is on disk, any
/// other kind converted (the first frame of an animation).
fn png_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    if image::guess_format(&bytes)? == image::ImageFormat::Png {
        return Ok(bytes);
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::load_from_memory(&bytes)?.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

/// `scroll` moved by `delta` rows, kept within `0..=max`.
fn scrolled(scroll: usize, delta: isize, max: usize) -> usize {
    (scroll as isize + delta).clamp(0, max as isize) as usize
}

/// The display columns `(from, to)` of the word covering column `col` of `text`: letters,
/// digits and underscores, so a double-click picks one word out of prose or code.
fn word_columns(text: &str, col: u16) -> Option<(u16, u16)> {
    use unicode_width::UnicodeWidthChar;
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    // Each character's start column and whether it is part of a word.
    let mut cells = Vec::new();
    let mut at = 0u16;
    for c in text.chars() {
        let w = c.width().unwrap_or(0) as u16;
        cells.push((at, at.saturating_add(w), is_word(c)));
        at = at.saturating_add(w);
    }
    let hit = cells
        .iter()
        .position(|&(s, e, word)| word && col >= s && col < e)?;
    let start = cells[..hit]
        .iter()
        .rposition(|&(_, _, word)| !word)
        .map_or(0, |i| i + 1);
    let end = cells[hit..]
        .iter()
        .position(|&(_, _, word)| !word)
        .map_or(cells.len(), |i| hit + i);
    Some((cells[start].0, cells[end - 1].1))
}

/// The characters of `text` between display columns `from` and `to`.
fn slice_columns(text: &str, from: u16, to: u16) -> String {
    use unicode_width::UnicodeWidthChar;
    let mut col = 0u16;
    let mut out = String::new();
    for c in text.chars() {
        let w = c.width().unwrap_or(0) as u16;
        if col >= from && col < to {
            out.push(c);
        }
        col = col.saturating_add(w);
        if col >= to {
            break;
        }
    }
    out
}

/// Display width of a run of characters.
fn width_of(chars: &[char]) -> u16 {
    use unicode_width::UnicodeWidthChar;
    chars.iter().map(|c| c.width().unwrap_or(0) as u16).sum()
}

/// A picker like `picker` but sized for `font_size` cells.
#[allow(deprecated)] // from_fontsize is the only way to set a size the terminal did not report
pub fn picker_with_font_size(picker: &Picker, font_size: FontSize) -> Picker {
    let mut sized = Picker::from_fontsize(font_size);
    sized.set_protocol_type(picker.protocol_type());
    sized
}

/// The terminal's cell size in pixels, from the window size it reports; `None` until the window
/// is mapped and reports real pixel dimensions.
pub fn font_size_from_window() -> Option<FontSize> {
    let w = ratatui::crossterm::terminal::window_size().ok()?;
    if w.columns == 0 || w.rows == 0 || w.width == 0 || w.height == 0 {
        return None;
    }
    Some(FontSize::new(w.width / w.columns, w.height / w.rows))
}

/// What the Markdown renderer needs while rendering one page.
struct RenderCtx<'a> {
    wiki: &'a Wiki,
    page: &'a str,
    page_dir: PathBuf,
    picker: Option<&'a Picker>,
    images: &'a mut HashMap<(PathBuf, ImageSize, u16, u16), Option<Rc<SlicedProtocol>>>,
    spoilers_flipped: &'a std::collections::HashSet<usize>,
    spoilers_shown: bool,
}

impl markdown::Context for RenderCtx<'_> {
    fn resolve(&self, raw: &str) -> LinkTarget {
        self.wiki.resolve(self.page, raw)
    }

    fn title(&self, id: &str) -> String {
        self.wiki.title(id)
    }

    fn spoiler_shown(&self, id: usize, open: bool) -> bool {
        (open || self.spoilers_shown) != self.spoilers_flipped.contains(&id)
    }

    fn image_path(&self, raw: &str) -> Option<PathBuf> {
        if raw.contains("://") {
            return None;
        }
        let raw = raw.split('#').next().unwrap_or(raw).trim();
        let raw = raw.trim_start_matches('/');
        [self.page_dir.join(raw), self.wiki.root.join(raw)]
            .into_iter()
            .find(|p| p.is_file())
    }

    fn image_size(
        &mut self,
        path: &Path,
        size: ImageSize,
        max_width: u16,
        max_height: u16,
    ) -> Option<(u16, u16)> {
        let key = (path.to_path_buf(), size, max_width, max_height);
        if !self.images.contains_key(&key) {
            let proto = self.picker.and_then(|picker| {
                let img = image::ImageReader::open(path)
                    .ok()?
                    .with_guessed_format()
                    .ok()?
                    .decode()
                    .ok()?;
                let bound = Size::new(max_width, max_height);
                // A size the page asks for is made here, in pixels, shrunk in that shape when it
                // is bigger than the room there is; `Fit` then has nothing left to scale.
                let img = match size.of(img.width(), img.height()) {
                    Some((w, h)) => {
                        let font = picker.font_size();
                        let room_w = (max_width as u32 * font.width as u32).max(1) as f64;
                        let room_h = (max_height as u32 * font.height as u32).max(1) as f64;
                        let fit = (room_w / w as f64).min(room_h / h as f64).min(1.0);
                        let w = ((w as f64 * fit).floor() as u32).max(1);
                        let h = ((h as f64 * fit).floor() as u32).max(1);
                        let filter = if w > img.width() * 2 {
                            image::imageops::FilterType::Nearest
                        } else {
                            image::imageops::FilterType::Triangle
                        };
                        img.resize_exact(w, h, filter)
                    }
                    None => img,
                };
                SlicedProtocol::new_with_resize(picker, img, bound, Resize::Fit(None))
                    .ok()
                    .map(Rc::new)
            });
            self.images.insert(key.clone(), proto);
        }
        let proto = self.images.get(&key)?.as_ref()?;
        let size = proto.size();
        Some((size.width, size.height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiki::relative_path;

    #[test]
    fn images_are_found_under_the_pointer_and_copied_as_png() {
        let dir = std::env::temp_dir().join(format!("wikibits-copy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("index.md"), "# Home\n\nText\n\n![a](a.png)\n").unwrap();
        let img = image::DynamicImage::new_rgb8(60, 60);
        img.save(dir.join("a.png")).unwrap();
        img.save(dir.join("b.jpg")).unwrap();

        // A PNG goes as it is, another format is converted, and a broken file is an error.
        assert_eq!(
            png_bytes(&dir.join("a.png")).unwrap(),
            fs::read(dir.join("a.png")).unwrap()
        );
        let png = png_bytes(&dir.join("b.jpg")).unwrap();
        assert_eq!(image::guess_format(&png).unwrap(), image::ImageFormat::Png);
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 60);
        fs::write(dir.join("c.png"), "no image").unwrap();
        assert!(png_bytes(&dir.join("c.png")).is_err());

        let mut app = App::new(Wiki::load(&dir).unwrap(), Some(Picker::halfblocks()), None);
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        for _ in 0..2 {
            terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        }
        let slot = &app.rendered.as_ref().unwrap().images[0];
        let body = app.rects.content;
        let (x, y) = (body.x + slot.x, body.y + slot.line as u16 + 1);
        let below = body.y + app.rendered.as_ref().unwrap().lines.len() as u16;
        assert!(app.image_under(x, y).unwrap().ends_with("a.png"));
        assert!(app.image_under(x, body.y).is_none());
        assert!(app.image_under(x, below).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rename_prompt_is_edited_at_the_cursor() {
        let dir = std::env::temp_dir().join(format!("wikibits-prompt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("notes")).unwrap();
        fs::write(dir.join("index.md"), "# Home\n").unwrap();
        fs::write(dir.join("notes/old-name.md"), "# Old\n").unwrap();
        let mut app = App::new(
            Wiki::load(&dir).unwrap(),
            None,
            Some("notes/old-name".into()),
        );
        let mut press = |app: &mut App, code: KeyCode, mods: KeyModifiers| {
            app.handle_key(KeyEvent::new(code, mods));
        };
        let none = KeyModifiers::NONE;
        press(&mut app, KeyCode::Char('R'), KeyModifiers::SHIFT);
        assert_eq!(app.new_page, "notes/old-name");
        assert_eq!(app.path_cursor(), 14);

        // Back over "-name", then swap "old" for "new".
        for _ in 0..5 {
            press(&mut app, KeyCode::Left, none);
        }
        for _ in 0..3 {
            press(&mut app, KeyCode::Backspace, none);
        }
        for c in "new".chars() {
            press(&mut app, KeyCode::Char(c), none);
        }
        assert_eq!(app.new_page, "notes/new-name");
        assert_eq!(app.path_cursor(), 9);

        // Ctrl+arrows step over a path part; Home, End and Delete do what they say.
        press(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(app.path_cursor(), 6);
        press(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(app.path_cursor(), 0);
        press(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(app.path_cursor(), 5);
        press(&mut app, KeyCode::Home, none);
        press(&mut app, KeyCode::Left, none);
        press(&mut app, KeyCode::Delete, none);
        assert_eq!(app.new_page, "otes/new-name");
        press(&mut app, KeyCode::Char('é'), none);
        press(&mut app, KeyCode::End, none);
        press(&mut app, KeyCode::Right, none);
        press(&mut app, KeyCode::Delete, none);
        press(&mut app, KeyCode::Char('s'), none);
        assert_eq!(app.new_page, "éotes/new-names");

        press(&mut app, KeyCode::Enter, none);
        assert!(dir.join("éotes/new-names.md").is_file());
        assert!(!dir.join("notes/old-name.md").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scroll_bar_is_empty_when_everything_fits() {
        let track = Rect::new(10, 2, 1, 10);
        assert_eq!(Bar::new(track, 10, 10), Bar::default());
        assert_eq!(Bar::new(track, 0, 10), Bar::default());
        assert_eq!(Bar::new(Rect::new(10, 2, 1, 0), 50, 10), Bar::default());
        assert_eq!(Bar::default().thumb(3), (0, 0));
        assert_eq!(Bar::default().scroll_at(3), 0);
    }

    #[test]
    fn the_thumb_shows_how_much_is_on_show_and_where() {
        let bar = Bar::new(Rect::new(10, 2, 1, 10), 40, 10);
        // A quarter of the rows are on show: a thumb of 2 in a track of 10.
        assert_eq!(bar.thumb(0), (0, 2));
        assert_eq!(bar.thumb(30), (8, 2));
        assert_eq!(bar.thumb(999), (8, 2));
        // It leaves an end only once scrolled, and reaches the other only at the end.
        assert_eq!(bar.thumb(1), (1, 2));
        assert_eq!(bar.thumb(29), (7, 2));
        assert_eq!(bar.thumb(15), (4, 2));
        // However long the content, there is a thumb to take hold of.
        assert_eq!(Bar::new(Rect::new(0, 0, 1, 5), 10_000, 5).thumb(0), (0, 1));
    }

    #[test]
    fn a_press_on_the_track_scrolls_to_that_place() {
        let bar = Bar::new(Rect::new(10, 2, 1, 10), 40, 10);
        assert_eq!(bar.scroll_at(0), 0); // above the track
        assert_eq!(bar.scroll_at(2), 0);
        assert_eq!(bar.scroll_at(11), 30);
        assert_eq!(bar.scroll_at(99), 30); // below it
        // Where the press lands, the thumb is drawn.
        for row in 3..=11 {
            let (top, len) = bar.thumb(bar.scroll_at(row));
            assert!((top..top + len).contains(&(row - 2)), "row {row}");
        }
    }

    #[test]
    fn dragging_a_scroll_bar_scrolls_its_column_and_nothing_else() {
        let text = (0..100)
            .map(|i| format!("line {i}\n\n"))
            .collect::<String>();
        let mut app = app_with(&[("index", &format!("# Home\n\n{text}"))], "bar");
        let rendered = app.rendered.as_ref().unwrap().lines.len();
        app.content_height = 10;
        app.rects.content = Rect::new(30, 2, 40, 10);
        app.rects.content_bar = Bar::new(Rect::new(71, 2, 1, 10), rendered, 10);
        let mouse = |kind, row| MouseEvent {
            kind,
            column: 71,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 11));
        assert_eq!(app.scroll, app.max_scroll());
        // The drag carries on outside the track, and selects no text.
        app.handle_mouse(MouseEvent {
            column: 40,
            ..mouse(MouseEventKind::Drag(MouseButton::Left), 2)
        });
        assert_eq!(app.scroll, 0);
        assert!(app.select.is_none());
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2));
        // Once let go, a drag is a text selection again.
        app.handle_mouse(MouseEvent {
            column: 40,
            ..mouse(MouseEventKind::Drag(MouseButton::Left), 8)
        });
        assert_eq!(app.scroll, 0);
    }

    fn app_with(pages: &[(&str, &str)], name: &str) -> App {
        let dir = std::env::temp_dir().join(format!("wikibits-app-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (id, text) in pages {
            fs::write(dir.join(format!("{id}.md")), text).unwrap();
        }
        let mut app = App::new(Wiki::load(&dir).unwrap(), None, Some("index".into()));
        app.rects.content = Rect::new(0, 0, 40, 10);
        app.content_height = 10;
        app.set_size(40, 10);
        app
    }

    #[test]
    fn a_word_is_picked_by_its_columns() {
        assert_eq!(word_columns("Hello, wide_world!", 0), Some((0, 5)));
        assert_eq!(word_columns("Hello, wide_world!", 4), Some((0, 5)));
        assert_eq!(word_columns("Hello, wide_world!", 5), None);
        assert_eq!(word_columns("Hello, wide_world!", 9), Some((7, 17)));
        // A wide character takes two columns; a click on either picks it.
        assert_eq!(word_columns("日本 go", 1), Some((0, 4)));
        assert_eq!(word_columns("日本 go", 5), Some((5, 7)));
        assert_eq!(word_columns("short", 40), None);
    }

    #[test]
    fn the_top_of_the_view_stays_put_when_the_page_changes_width() {
        let words =
            "Plain words that take more lines the narrower the page they are on. ".repeat(6);
        let page = format!(
            "# Home\n\n{words}\n\n{words}\n\n```diaBits\na[One]\nb[Two]\na --> b\n```\n\n{words}\n\n{words}\n"
        );
        let mut app = app_with(&[("index", &page)], "place");
        let top = |app: &App| app.rendered.as_ref().unwrap().lines[app.scroll].to_string();
        let lines = |app: &App| app.rendered.as_ref().unwrap().lines.len();
        // The diagram's first line at the top of the view, on a page 40 columns wide.
        app.scroll = (0..lines(&app))
            .find(|&i| {
                app.rendered.as_ref().unwrap().lines[i]
                    .to_string()
                    .contains('┌')
            })
            .unwrap();
        let narrow = (app.scroll, lines(&app));
        // Wider (a column put away), the paragraphs above take fewer lines: it is still there.
        app.set_size(100, 10);
        assert!(top(&app).contains("┌─────┐"), "{}", top(&app));
        assert!(app.scroll < narrow.0 && lines(&app) < narrow.1);
        // And back again.
        app.set_size(40, 10);
        assert!(top(&app).contains("┌─────┐"), "{}", top(&app));
        assert_eq!((app.scroll, lines(&app)), narrow);
        // Part of the way through a paragraph stays that part of the way through it.
        app.scroll = 6;
        let sentence = top(&app);
        app.set_size(41, 10);
        assert_eq!(top(&app)[..20], sentence[..20]);
    }

    #[test]
    fn clicking_a_columns_button_puts_it_away_and_brings_it_back() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut app = app_with(&[("index", "# Home")], "column-buttons");
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
        // Draw, then click the cell where `glyph` is on the title line.
        let mut click = |app: &mut App, glyph: &str, nth: usize| {
            terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
            let buffer = terminal.backend().buffer();
            let x = (0..120)
                .filter(|&x| buffer[(x, 0)].symbol() == glyph)
                .nth(nth)
                .unwrap_or_else(|| panic!("no {glyph} on the title line"));
            app.handle_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: 0,
                modifiers: KeyModifiers::NONE,
            });
        };
        // « at the end of the pages title puts the pages away; » at the end of Related, that.
        click(&mut app, "«", 0);
        assert!(app.hide_tree && !app.hide_related);
        click(&mut app, "»", 1);
        assert!(app.hide_tree && app.hide_related);
        // Both are now at the ends of the page's own title line, and bring the columns back.
        click(&mut app, "»", 0);
        assert!(!app.hide_tree && app.hide_related);
        click(&mut app, "«", 1);
        assert!(!app.hide_tree && !app.hide_related);
    }

    #[test]
    fn going_to_a_page_by_its_path_or_title() {
        let mut app = app_with(
            &[
                ("index", "# Home"),
                ("apples", "# Green apples"),
                ("apples-pie", "# Pie\n\none\n\n## Crust\n\ntwo"),
                ("zebra", "# Apples in stripes"),
            ],
            "goto",
        );
        fn go(app: &mut App, typed: &str, last: KeyCode) {
            app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
            for c in typed.chars() {
                app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            app.handle_key(KeyEvent::new(last, KeyModifiers::NONE));
        }
        let current = |app: &App| app.current.clone().unwrap();

        // The page named exactly comes before those that only start with what was typed.
        go(&mut app, "APPLES", KeyCode::Down);
        let ids: Vec<&str> = app
            .search
            .as_ref()
            .unwrap()
            .hits
            .iter()
            .map(|h| h.id.as_str())
            .collect();
        assert_eq!(ids, ["apples", "zebra", "apples-pie"]);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(current(&app), "zebra");
        assert!(app.prompt == Prompt::None && app.find.is_none());
        app.back();
        assert_eq!(current(&app), "index");

        // Words of the title, and an index page by the path `Y` copies.
        go(&mut app, "apples green", KeyCode::Enter);
        assert_eq!(current(&app), "apples");
        go(&mut app, "index", KeyCode::Enter);
        assert_eq!(current(&app), "index");

        // A pasted link, with its heading.
        go(&mut app, "", KeyCode::Enter);
        assert!(app.prompt == Prompt::GoTo, "nothing typed, nowhere to go");
        app.handle_paste("[[apples-pie#nowhere|the crust]]");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(current(&app), "apples-pie");
        assert!(app.status.contains("nowhere"), "{}", app.status);
        go(&mut app, "#crust", KeyCode::Enter);
        assert_eq!(current(&app), "apples-pie");
        assert!(app.status.is_empty(), "{}", app.status);

        // Tab completes the path; a page that is not there can be created.
        go(&mut app, "stripes", KeyCode::Tab);
        assert_eq!(app.search.as_ref().unwrap().query, "zebra");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        go(&mut app, "pears", KeyCode::Enter);
        assert!(app.prompt == Prompt::CreatePage);
        assert_eq!(app.pending_create.as_deref(), Some("pears"));
    }

    #[test]
    fn a_link_starting_with_a_hash_completes_the_pages_own_sections() {
        let page = "\n# Home\n\n## First part\n\ntext {#spot}\n\n```\n## not one\n```\n\n### Deeper\n\n## Second part\n";
        let mut app = app_with(
            &[("index", page), ("other", "# Other\n\n## Far side")],
            "sections",
        );
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut app, KeyCode::Char('e'));
        for c in "[[#".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let shown = |app: &App| -> Vec<String> {
            let hits = &app.complete.as_ref().unwrap().hits;
            hits.iter()
                .map(|(id, shown)| format!("{id}|{shown}"))
                .collect()
        };
        // The outline as written, the hidden anchor where it sits; no pages.
        assert_eq!(
            shown(&app),
            [
                "#Home|Home",
                "#First part|  First part",
                "#spot|{#spot}",
                "#Deeper|    Deeper",
                "#Second part|  Second part"
            ]
        );
        // Typing narrows it, by the heading's words or its slug.
        for c in "second-p".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(shown(&app), ["#Second part|  Second part"]);
        press(&mut app, KeyCode::Enter);
        assert!(
            app.editor
                .as_ref()
                .unwrap()
                .text()
                .starts_with("[[#Second part]]")
        );
        assert!(app.complete.is_none());
        // `[[page#` lists that page's sections, and a part-typed page is filled in.
        for c in " [[oth#".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(
            shown(&app),
            ["other#Other|Other", "other#Far side|  Far side"]
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let text = app.editor.as_ref().unwrap().text();
        assert!(
            text.starts_with("[[#Second part]] [[other#Far side]]"),
            "{text}"
        );
    }

    #[test]
    fn a_column_put_away_gives_up_the_focus_and_comes_back_when_asked_for() {
        let mut app = app_with(&[("index", "# Home")], "columns");
        let press = |app: &mut App, code| app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut app, KeyCode::Char('1'));
        assert!(app.focus == Focus::Tree);
        // `[` puts the pages column away: the page takes the focus it held.
        press(&mut app, KeyCode::Char('['));
        assert!(app.hide_tree && app.focus == Focus::Content);
        // Tab steps over a column that is away.
        press(&mut app, KeyCode::Tab);
        assert!(app.focus == Focus::Related);
        press(&mut app, KeyCode::Tab);
        assert!(app.focus == Focus::Content);
        press(&mut app, KeyCode::BackTab);
        assert!(app.focus == Focus::Related);
        // `]` puts the related column away as well; only the page is left to Tab to.
        press(&mut app, KeyCode::Char(']'));
        assert!(app.hide_related && app.focus == Focus::Content);
        press(&mut app, KeyCode::Tab);
        assert!(app.focus == Focus::Content);
        // Asking for a column by number brings it back, and so does its key.
        press(&mut app, KeyCode::Char('1'));
        assert!(!app.hide_tree && app.focus == Focus::Tree);
        press(&mut app, KeyCode::Char(']'));
        assert!(!app.hide_related && app.focus == Focus::Tree);
    }

    #[test]
    fn opening_another_page_drops_the_selection() {
        let mut app = app_with(
            &[
                ("index", "# Home\n\nSome words here [[other]]"),
                ("other", "# Other\n\nMore"),
            ],
            "select",
        );
        app.select = Some(TextSelect {
            anchor: (0, 0),
            cursor: (0, 4),
            keyboard: false,
        });
        assert_eq!(app.selected_text().as_deref(), Some("Some"));
        app.open("other", true);
        assert!(app.select.is_none());
    }

    #[test]
    fn back_returns_to_the_link_that_was_followed() {
        let far = "# Far\n\n".to_string() + &"filler\n\n".repeat(20) + "{#deep}\nhere";
        let mut app = app_with(
            &[
                (
                    "index",
                    &("# Home\n\n".to_string() + &"text\n\n".repeat(20) + "[[far#deep]]"),
                ),
                ("far", &far),
            ],
            "back",
        );
        // Select the link at the end of the page and follow it.
        app.next_item();
        let (scroll, sel) = (app.scroll, app.sel);
        assert!(scroll > 0 && sel.is_some());
        app.activate_selected();
        assert_eq!(app.current.as_deref(), Some("far"));
        assert!(app.scroll > 0, "the link jumped to the anchor");

        app.back();
        assert_eq!(app.current.as_deref(), Some("index"));
        assert_eq!((app.scroll, app.sel), (scroll, sel));

        // Forward returns to the anchor, not the top of the page.
        app.forward();
        assert_eq!(app.current.as_deref(), Some("far"));
        assert!(app.scroll > 0);
    }

    #[test]
    fn a_jump_within_the_page_can_be_undone_with_back() {
        let page = "# Home\n\n[[#deep]]\n\n".to_string() + &"text\n\n".repeat(20) + "{#deep}\nhere";
        let mut app = app_with(&[("index", &page)], "within");
        app.next_item();
        app.activate_selected();
        assert!(app.scroll > 0, "jumped down the page");
        app.back();
        assert_eq!(app.current.as_deref(), Some("index"));
        assert_eq!(app.scroll, 0);
        assert_eq!(app.sel, Some(0));
    }

    #[test]
    fn column_slices_respect_wide_characters() {
        use super::slice_columns;
        assert_eq!(slice_columns("hello world", 6, 11), "world");
        assert_eq!(slice_columns("✅ done", 3, u16::MAX), "done");
        assert_eq!(slice_columns("abc", 1, 2), "b");
    }

    #[test]
    fn image_paths_are_relative_to_the_page_folder() {
        assert_eq!(relative_path("", "assets/a.png"), "assets/a.png");
        assert_eq!(relative_path("projects", "assets/a.png"), "../assets/a.png");
        assert_eq!(
            relative_path("projects/dotfiles", "projects/shot.png"),
            "../shot.png"
        );
        assert_eq!(relative_path("notes", "notes/pics/b.jpg"), "pics/b.jpg");
    }

    #[test]
    fn hidden_parts_show_on_a_click_or_enter_and_all_at_once_with_z() {
        let page = "# Home\n\nIt was ||the butler|| all along.\n\n<details>\n<summary>The ending</summary>\n\nEveryone goes home. [[other]]\n\n</details>\n\nThe end.\n";
        let mut app = app_with(&[("index", page), ("other", "# Other")], "spoilers");
        let lines = |app: &App| -> Vec<String> {
            let rendered = app.rendered.as_ref().unwrap();
            rendered.lines.iter().map(|l| l.to_string()).collect()
        };
        let key = |app: &mut App, code: KeyCode| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let click = |app: &mut App, column: u16, row: u16| {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                app.handle_mouse(MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                });
            }
        };
        let hidden = vec![
            "It was ▒▒▒ ▒▒▒▒▒▒ all along.",
            "",
            "▶ The ending ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒",
            "",
            "The end.",
        ];
        assert_eq!(lines(&app), hidden);
        // A link in a hidden part is not listed beside the page until that part is shown.
        let listed = |app: &App| {
            app.related
                .iter()
                .any(|row| matches!(row, RelatedRow::Page(id) if id == "other"))
        };
        assert!(!listed(&app));
        // A click on the blocks shows the words; a click on the words hides them again.
        click(&mut app, 8, 0);
        assert_eq!(lines(&app)[0], "It was the butler all along.");
        click(&mut app, 12, 0);
        assert_eq!(lines(&app), hidden);
        // n reaches the block after the text; Enter opens it and it stays selected.
        app.focus = Focus::Content;
        app.sel = None;
        key(&mut app, KeyCode::Char('n'));
        key(&mut app, KeyCode::Char('n'));
        key(&mut app, KeyCode::Enter);
        assert_eq!(
            lines(&app)[2..5],
            ["▼ The ending", "┊ Everyone goes home. Other", ""]
        );
        assert_eq!(lines(&app)[0], hidden[0]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(lines(&app), hidden);
        // z shows it all, and a click still hides one part; z again hides everything.
        key(&mut app, KeyCode::Char('z'));
        assert_eq!(lines(&app)[0], "It was the butler all along.");
        assert_eq!(lines(&app)[3], "┊ Everyone goes home. Other");
        assert!(listed(&app));
        click(&mut app, 3, 2);
        assert_eq!(lines(&app)[0], "It was the butler all along.");
        assert!(lines(&app)[2].starts_with("▶ The ending ▒"));
        key(&mut app, KeyCode::Char('z'));
        assert_eq!(lines(&app), hidden);
        // Shown, then away to another page and back: hidden again.
        click(&mut app, 6, 2);
        assert_eq!(lines(&app)[3], "┊ Everyone goes home. Other");
        app.open("other", true);
        app.back();
        assert_eq!(lines(&app), hidden);
    }
}
