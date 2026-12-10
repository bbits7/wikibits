//! diaBits: small flowchart and tree languages rendered with box-drawing characters.
//!
//! ```text
//! diaType: flowchart
//! start(Start)
//! a[Go to the pet store]
//! b<Cats or dogs?>
//! c[Buy a cat], d[Buy a dog]
//! end(End)
//!
//! start --> a --> b
//! b --> c | Cats
//! b --> d | Dogs
//! c --> end
//! d --> end
//! ```
//!
//! Each line of shapes is a row of the diagram, top to bottom; shapes on one line share the
//! row. `id[label]` is a box, `id(label)` a pill, `id<label>` a diamond. Lines are `-->`,
//! `<--`, `<->` or `---` between ids, chainable, with `| label` at the end. An id in a line
//! can name the side of the shape the line leaves or enters: `a(R) --> b(T)`, with `T`, `B`,
//! `L` or `R` for the top, bottom, left or right. Each side has three anchors, and
//! `a(T:R) --> b(B:L)` picks one: `L`, `M` or `R` along the top and bottom, `T`, `M` or `B`
//! down the left and right. Such a line is drawn after the others, by the shortest clear
//! path between those places.
//!
//! Several lines out of one shape to shapes stacked in another column, with the column under
//! the shape left empty, are drawn as a tree: one trunk down that column, on into the shape
//! under it if a line goes there, and a branch into the side of each shape beside it.
//!
//! ```text
//! diaType: tree
//! root(Live Game State)
//! .vitals[Hero Vitals]
//! ..hp[Hit Points]
//! .party[Party Roster]
//! ```
//!
//! A tree has one shape per line; the leading dots say how deep it sits, one more than its
//! parent, and the lines from a parent down and across to its children are implied. Any
//! number of roots (no dots) can follow each other.
//!
//! `\n` in a label breaks it over two rows of its shape. A diagram that is wider than the
//! page it is drawn for has its labels broken at their spaces as well, as little as makes
//! it fit and never to lines shorter than `WRAP_FLOOR` columns (see `render`).

use std::collections::{BTreeMap, HashMap, HashSet};

use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Box,
    Pill,
    Diamond,
}

#[derive(Debug)]
struct Node {
    label: String,
    shape: Shape,
    row: usize,
    /// Position in the row's comma-separated list, counting empty slots.
    slot: usize,
    /// Left column and top row on the grid, and size.
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Node {
    fn center(&self) -> usize {
        self.x + self.w / 2
    }
    fn middle(&self) -> usize {
        self.y + self.h / 2
    }
    /// Whether grid row `y` is the shape's top or bottom outline row.
    fn is_rim(&self, y: usize) -> bool {
        y == self.y || y + 1 == self.y + self.h
    }
}

/// A label's lines: `\n` in the source breaks a label over several rows of the shape.
fn label_lines(label: &str) -> Vec<&str> {
    label.split("\\n").map(str::trim).collect()
}

/// Rows a shape takes for its label: one per line, plus the outline.
fn shape_height(label: &str) -> usize {
    label_lines(label).len() + 2
}

/// A side of a shape, chosen for a line with `id(T)`, `id(B)`, `id(L)` or `id(R)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

const SIDES: [Side; 4] = [Side::Top, Side::Bottom, Side::Left, Side::Right];

impl Side {
    fn parse(text: &str) -> Option<Side> {
        Some(match text.to_ascii_uppercase().as_str() {
            "T" => Side::Top,
            "B" => Side::Bottom,
            "L" => Side::Left,
            "R" => Side::Right,
            _ => return None,
        })
    }

    /// The direction a line leaves the shape in: 0 up, 1 down, 2 left, 3 right.
    fn out(self) -> usize {
        match self {
            Side::Top => 0,
            Side::Bottom => 1,
            Side::Left => 2,
            Side::Right => 3,
        }
    }
}

#[derive(Debug)]
struct Edge {
    from: usize,
    to: usize,
    arrow_from: bool,
    arrow_to: bool,
    label: Option<String>,
    /// The side of each shape the line was told to use, if any, and the anchor on that side:
    /// 0 for the first (left or top), 1 for the middle, 2 for the last (right or bottom).
    from_side: Option<(Side, Option<usize>)>,
    to_side: Option<(Side, Option<usize>)>,
    /// The line as written (`a(R) --> b`), for messages.
    text: String,
}

impl Edge {
    /// The two ends ordered top row first, with whether each end gets an arrow head.
    fn vertical(&self, nodes: &[Node]) -> (usize, usize, bool, bool) {
        if nodes[self.from].row <= nodes[self.to].row {
            (self.from, self.to, self.arrow_from, self.arrow_to)
        } else {
            (self.to, self.from, self.arrow_to, self.arrow_from)
        }
    }
}

struct Diagram {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    /// Lines told which side of a shape to use. They take no part in the planning of the
    /// others: they are routed last, round whatever is drawn by then.
    pinned: Vec<Edge>,
    rows: Vec<Vec<usize>>,
    /// For each row: `Some(slot count)` when the line used empty slots (`,, z(End)`) to put
    /// shapes in explicit columns; `None` when its shapes spread over the columns.
    explicit: Vec<Option<usize>>,
    // The rest is set by `layout`.
    /// How many columns the grid has.
    columns: usize,
    /// The columns each shape spans: the first and one past the last.
    span: Vec<(usize, usize)>,
    /// Lines that skip rows but run straight down the empty cells of their column.
    through: Vec<bool>,
    /// Lines drawn as an elbow: down the empty column of their upper shape, then along the
    /// lower shape's row into its side.
    elbow: Vec<bool>,
    /// Elbows that share that column with another line from the same shape, an elbow or one
    /// straight down: the branches of a tree, each with its label over its own arm.
    fan: Vec<bool>,
    /// Lines routed down a channel in a gap.
    routes: Vec<Route>,
    /// The gaps a line can run down: gap 0 is left of the first column, gap `columns` right
    /// of the last, and gap `g` between columns `g - 1` and `g`.
    gaps: Vec<Gap>,
    /// Rows of text the diagram takes.
    height: usize,
}

/// A line routed down a channel in a gap between columns or beside the diagram.
#[derive(Clone, Copy, Debug)]
struct Route {
    edge: usize,
    gap: usize,
    /// Which channel of that gap, counting out from the shapes (on the left) or from the
    /// left edge of the gap.
    channel: usize,
    /// An end without an arrow head attaches at the shape's corner (the bottom corner of
    /// the upper shape, the top corner of the lower one) instead of the middle of its side,
    /// because another line's arrow head arrives at that side of the shape.
    upper_corner: bool,
    lower_corner: bool,
    /// The lower end attaches under an elbow instead: the elbow comes down between the lower
    /// shape and the channel into that side, and an arm to the top corner would cross it.
    /// One such line takes the bottom corner, under the elbow in the middle. With more, each
    /// gets a place of its own: the elbow moves up to the top corner, the line in the
    /// nearest channel takes the middle and the rest the bottom corner (see `passing_under`).
    lower_under: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Gap {
    /// Channels in use and the widest label on them.
    channels: usize,
    label: usize,
    /// Where it starts and how wide it is.
    x: usize,
    width: usize,
    /// Columns at its start kept for the label of a line drawn along a row across it, or of
    /// a tree's branch that runs right across it.
    lead: usize,
    /// Columns at its end kept for the label of a tree's branch that runs left across it.
    trail: usize,
}

/// Columns between shapes on the same row.
const ROW_GAP: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Flowchart,
    Tree,
}

/// The `diaType:` line, wherever it is in the block; a block without one is a flowchart.
fn kind(source: &str) -> Result<Kind, String> {
    let mut kind = None;
    for (number, raw) in source.lines().enumerate() {
        let Some(rest) = raw.trim().strip_prefix("diaType:") else {
            continue;
        };
        let at = number + 1;
        if kind.is_some() {
            return Err(format!("line {at}: diaType given twice"));
        }
        kind = Some(match rest.trim() {
            "flowchart" => Kind::Flowchart,
            "tree" => Kind::Tree,
            other => {
                return Err(format!(
                    "line {at}: unknown diaType '{other}' (flowchart or tree)"
                ));
            }
        });
    }
    Ok(kind.unwrap_or(Kind::Flowchart))
}

/// Columns of text a label is never wrapped below, so that a shape stays wide enough to
/// read. A word longer than this is not split either.
const WRAP_FLOOR: usize = 12;

/// Render a diaBits block to text lines, or explain what is wrong with it.
///
/// With `fit`, the columns the page has for it, a diagram that would be wider has the labels
/// of its shapes wrapped at their spaces: as little as makes it fit, and to no less than
/// `WRAP_FLOOR` columns when nothing does. The labels of lines are left alone.
pub fn render(source: &str, fit: Option<usize>) -> Result<Vec<String>, String> {
    match kind(source)? {
        Kind::Flowchart => match fit {
            Some(fit) => fit_flowchart(source, fit),
            None => Ok(flowchart(source, None)?.0),
        },
        Kind::Tree => {
            let mut nodes = parse_tree(source)?;
            if let Some(fit) = fit {
                // A shape's place depends on its depth alone, so each label has what is left
                // of the page to the right of it.
                for n in &mut nodes {
                    let room = fit.saturating_sub(n.depth * TREE_INDENT + outline(n.shape));
                    n.label = wrap(&n.label, room.max(WRAP_FLOOR));
                }
            }
            layout_tree(&mut nodes);
            Ok(draw_tree(&nodes))
        }
    }
}

/// A flowchart laid out and drawn, with each shape's label wrapped at its limit when limits
/// are given. Also returns, for each shape, the columns of text there is room for in the
/// columns it spans: more than it uses when another shape or a line makes them wider.
fn flowchart(source: &str, limits: Option<&[usize]>) -> Result<(Vec<String>, Vec<usize>), String> {
    let mut d = parse(source)?;
    if let Some(limits) = limits {
        for (node, &limit) in d.nodes.iter_mut().zip(limits) {
            node.label = wrap(&node.label, limit);
        }
    }
    layout(&mut d);
    let room = d
        .nodes
        .iter()
        .zip(&d.span)
        .map(|(n, &(c0, c1))| {
            (d.gaps[c1].x - d.gaps[c0].x - d.gaps[c0].width).saturating_sub(outline(n.shape))
        })
        .collect();
    Ok((draw(&d)?, room))
}

/// A flowchart no wider than `fit` columns, when wrapping its labels can make it so.
///
/// Every label is held to one limit, and the loosest limit that fits is found by halving:
/// the widest labels are the first to wrap, and no label wraps more than the page needs.
/// When even `WRAP_FLOOR` leaves the diagram too wide, that is what it gets, being the
/// narrowest it goes. Last, each label is let out again to the room its columns have
/// anyway: a title across every column, or a shape beside one that could not be narrowed.
fn fit_flowchart(source: &str, fit: usize) -> Result<Vec<String>, String> {
    let wide = |lines: &[String]| lines.iter().map(|l| l.width()).max().unwrap_or(0);
    let labels: Vec<String> = parse(source)?.nodes.into_iter().map(|n| n.label).collect();
    let widest = labels
        .iter()
        .flat_map(|l| label_lines(l))
        .map(|l| l.width())
        .max()
        .unwrap_or(0);
    let (plain, _) = flowchart(source, None)?;
    if wide(&plain) <= fit || widest <= WRAP_FLOOR {
        return Ok(plain);
    }
    // A limit that cannot be drawn (a line with a chosen side finds no way) does not fit.
    let attempt = |limits: &[usize]| flowchart(source, Some(limits)).ok();
    let all = |limit: usize| vec![limit; labels.len()];
    let Some(mut best) = attempt(&all(WRAP_FLOOR)).filter(|(lines, _)| wide(lines) < wide(&plain))
    else {
        return Ok(plain);
    };
    let mut limit = WRAP_FLOOR;
    if wide(&best.0) <= fit {
        // `limit` fits and `over` does not.
        let mut over = widest;
        while limit + 1 < over {
            let middle = (limit + over) / 2;
            match attempt(&all(middle)) {
                Some(drawn) if wide(&drawn.0) <= fit => (limit, best) = (middle, drawn),
                _ => over = middle,
            }
        }
    }
    let roomy: Vec<usize> = best.1.iter().map(|&room| room.max(limit)).collect();
    if labels
        .iter()
        .zip(&roomy)
        .any(|(label, &room)| wrap(label, room) != wrap(label, limit))
        && let Some(drawn) = attempt(&roomy)
        && wide(&drawn.0) <= wide(&best.0).max(fit)
    {
        best = drawn;
    }
    Ok(best.0)
}

/// A label with each of its lines that is wider than `limit` columns broken at its spaces
/// into lines that fit. A word is never split: one wider than the limit sets the width
/// instead. The lines are then evened out, as narrow as they go without adding a line, so a
/// label that just misses the limit is not left with one word on its last line.
fn wrap(label: &str, limit: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in label_lines(label) {
        if line.width() <= limit {
            out.push(line.to_string());
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let longest = words.iter().map(|w| w.width()).max().unwrap_or(0);
        let count = fill(&words, limit.max(longest)).len();
        // Their columns, less the spaces the breaks take, shared between the lines.
        let columns = words.iter().map(|w| w.width()).sum::<usize>() + words.len() - count;
        let mut width = longest.max(columns.div_ceil(count));
        while fill(&words, width).len() > count {
            width += 1;
        }
        out.extend(fill(&words, width));
    }
    out.join("\\n")
}

/// Words put on lines of at most `limit` columns, as many to a line as fit.
fn fill(words: &[&str], limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in words {
        match lines.last_mut() {
            Some(last) if last.width() + 1 + word.width() <= limit => {
                last.push(' ');
                last.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

// ----- parsing ------------------------------------------------------------------------

fn parse(source: &str) -> Result<Diagram, String> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut edges = Vec::new();
    let mut pinned = Vec::new();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut explicit: Vec<Option<usize>> = Vec::new();
    let mut ids: HashMap<String, usize> = HashMap::new();
    for (number, raw) in source.lines().enumerate() {
        let line = raw.trim();
        // The diaType line was read by `kind`.
        if line.is_empty() || line.starts_with("diaType:") {
            continue;
        }
        let at = number + 1;
        if line.contains("-->")
            || line.contains("<--")
            || line.contains("<->")
            || line.contains("---")
        {
            let (chain, label) = match line.split_once('|') {
                Some((chain, label)) => (chain, Some(label.trim().to_string())),
                None => (line, None),
            };
            let tokens: Vec<&str> = chain.split_whitespace().collect();
            if tokens.len() < 3 || tokens.len().is_multiple_of(2) {
                return Err(format!("line {at}: expected 'id --> id' (chains allowed)"));
            }
            let count = tokens.len() / 2;
            for i in 0..count {
                let (from, op, to) = (tokens[2 * i], tokens[2 * i + 1], tokens[2 * i + 2]);
                let (arrow_from, arrow_to) = match op {
                    "-->" => (false, true),
                    "<--" => (true, false),
                    "<->" => (true, true),
                    "---" => (false, false),
                    other => {
                        return Err(format!(
                            "line {at}: '{other}' is not one of --> <-- <-> ---"
                        ));
                    }
                };
                // `id`, `id(side)` or `id(side:anchor)`.
                type Place = Option<(Side, Option<usize>)>;
                let lookup = |token: &str| -> Result<(usize, Place), String> {
                    let (id, side) = match token.strip_suffix(')').and_then(|t| t.split_once('(')) {
                        Some((id, place)) => {
                            let (name, anchor) = match place.split_once(':') {
                                Some((name, anchor)) => (name, Some(anchor)),
                                None => (place, None),
                            };
                            let side = Side::parse(name).ok_or_else(|| {
                                format!("line {at}: side '{name}' of '{id}' is not T, B, L or R")
                            })?;
                            let across = matches!(side, Side::Top | Side::Bottom);
                            let anchor = match anchor.map(|a| a.to_ascii_uppercase()).as_deref() {
                                None => None,
                                Some("M") => Some(1),
                                Some("L") if across => Some(0),
                                Some("R") if across => Some(2),
                                Some("T") if !across => Some(0),
                                Some("B") if !across => Some(2),
                                Some(other) => {
                                    return Err(format!(
                                        "line {at}: anchor '{other}' on side {} of '{id}' is not {}",
                                        name.to_ascii_uppercase(),
                                        if across { "L, M or R" } else { "T, M or B" }
                                    ));
                                }
                            };
                            (id, Some((side, anchor)))
                        }
                        None => (token, None),
                    };
                    let node = ids.get(&id.to_lowercase()).copied().ok_or_else(|| {
                        format!("line {at}: no shape named '{id}' (define it first)")
                    })?;
                    Ok((node, side))
                };
                let text = format!("{from} {op} {to}");
                let ((from, from_side), (to, to_side)) = (lookup(from)?, lookup(to)?);
                if from == to {
                    return Err(format!("line {at}: a line from a shape to itself"));
                }
                let edge = Edge {
                    from,
                    to,
                    arrow_from,
                    arrow_to,
                    // A label on a chain goes on its last line.
                    label: if i + 1 == count { label.clone() } else { None },
                    from_side,
                    to_side,
                    text,
                };
                if from_side.is_some() || to_side.is_some() {
                    pinned.push(edge);
                } else {
                    edges.push(edge);
                }
            }
            continue;
        }
        let mut row = Vec::new();
        let mut empty_slots = false;
        let items = split_shapes(line);
        for (slot, item) in items.iter().enumerate() {
            if item.is_empty() {
                empty_slots = true;
                continue;
            }
            let (id, label, shape) = parse_shape(item).ok_or_else(|| {
                format!("line {at}: '{item}' is not id[label], id(label) or id<label>")
            })?;
            // Ids are matched whatever their case: `A` and `a` name the same shape.
            if ids.contains_key(&id.to_lowercase()) {
                return Err(format!("line {at}: '{id}' is defined twice"));
            }
            ids.insert(id.to_lowercase(), nodes.len());
            row.push(nodes.len());
            nodes.push(Node {
                label: label.trim().to_string(),
                shape,
                row: rows.len(),
                slot,
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            });
        }
        if row.is_empty() {
            return Err(format!("line {at}: nothing defined"));
        }
        explicit.push(empty_slots.then_some(items.len()));
        rows.push(row);
    }
    if nodes.is_empty() {
        return Err("no shapes: add lines like id[label]".to_string());
    }
    Ok(Diagram {
        nodes,
        edges,
        pinned,
        rows,
        explicit,
        columns: 0,
        span: Vec::new(),
        through: Vec::new(),
        elbow: Vec::new(),
        fan: Vec::new(),
        routes: Vec::new(),
        gaps: Vec::new(),
        height: 0,
    })
}

/// The shapes on a row, split at the commas between them: a comma inside a shape's
/// brackets belongs to its label (`a[Hello, world], b(Hi)` is two shapes).
fn split_shapes(line: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0;
    // The bracket that would close the shape we are inside, if any.
    let mut close = None;
    for (i, c) in line.char_indices() {
        match (close, c) {
            (Some(end), _) if c == end => close = None,
            (Some(_), _) => {}
            (None, '[') => close = Some(']'),
            (None, '(') => close = Some(')'),
            (None, '<') => close = Some('>'),
            (None, ',') => {
                items.push(line[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(line[start..].trim());
    items
}

fn parse_shape(item: &str) -> Option<(&str, &str, Shape)> {
    let open = item.find(['[', '(', '<'])?;
    let id = &item[..open];
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    let (close, shape) = match &item[open..open + 1] {
        "[" => (']', Shape::Box),
        "(" => (')', Shape::Pill),
        _ => ('>', Shape::Diamond),
    };
    let body = &item[open + 1..];
    let label = body.strip_suffix(close)?;
    label_lines(label)
        .iter()
        .any(|l| !l.is_empty())
        .then_some((id, label, shape))
}

/// Columns a shape's outline and the space inside it add to its label.
fn outline(shape: Shape) -> usize {
    match shape {
        Shape::Box | Shape::Pill => 4,
        Shape::Diamond => 6,
    }
}

/// Columns a shape takes for its label: its widest line plus the outline.
fn shape_width(shape: Shape, label: &str) -> usize {
    let width = label_lines(label)
        .iter()
        .map(|l| l.width())
        .max()
        .unwrap_or(0);
    width + outline(shape)
}

// ----- layout -------------------------------------------------------------------------

/// Whether an edge asks for a channel in a gap rather than a bus between its rows: edges
/// that skip rows (unless they can go straight through or take an elbow), and edges that
/// point back up (or both ways) without lining up, which would be ambiguous on a shared
/// bus. Edges along a row are never routed: neighbours join directly and others loop under
/// the row.
fn wants_channel(d: &Diagram, e: usize) -> bool {
    let (u, l, au, _) = d.edges[e].vertical(&d.nodes);
    let (ru, rl) = (d.nodes[u].row, d.nodes[l].row);
    // A line drawn straight through or as an elbow is drawn that way whichever way it
    // points: it must not get a channel as well.
    if ru == rl || d.through[e] || d.elbow[e] {
        return false;
    }
    rl > ru + 1 || (au && d.nodes[u].center() != d.nodes[l].center())
}

/// The rows of the two ends of an edge, top one first.
fn edge_rows(d: &Diagram, e: usize) -> (usize, usize) {
    let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
    (d.nodes[u].row, d.nodes[l].row)
}

/// The leftmost and rightmost centre column of the two ends of an edge.
fn edge_extent(d: &Diagram, e: usize) -> (usize, usize) {
    let (a, b) = (
        d.nodes[d.edges[e].from].center(),
        d.nodes[d.edges[e].to].center(),
    );
    (a.min(b), a.max(b))
}

/// Whether an edge that skips rows is drawn straight down instead of round a channel: its
/// ends sit in the same columns, no shape on the rows between touches those columns, and
/// no line drawn between those rows crosses or shares the column (that would need a
/// junction). The elbows from its own upper shape are the exception: they branch off the
/// column, which is then the trunk of a tree, when they agree with it on whether an arrow
/// head points up into the shape.
fn goes_through(d: &Diagram, e: usize) -> bool {
    let (u, l, au, _) = d.edges[e].vertical(&d.nodes);
    let (ru, rl) = (d.nodes[u].row, d.nodes[l].row);
    if rl <= ru + 1 || d.span[u] != d.span[l] {
        return false;
    }
    let (c0, c1) = d.span[u];
    let x = d.nodes[u].center();
    let blocked = d
        .nodes
        .iter()
        .zip(&d.span)
        .any(|(n, &(m0, m1))| n.row > ru && n.row < rl && m0 < c1 && c0 < m1);
    if blocked {
        return false;
    }
    !(0..d.edges.len()).any(|f| {
        if f == e {
            return false;
        }
        let (fu, fl, fau, _) = d.edges[f].vertical(&d.nodes);
        let (ra, rb) = (d.nodes[fu].row, d.nodes[fl].row);
        let (lo, hi) = edge_extent(d, f);
        if d.elbow[f] {
            // A branch off this column, or the arm of another shape's elbow across it.
            return if fu == u {
                fau != au
            } else {
                ru < rb && rb < rl && lo <= x && x <= hi
            };
        }
        let between = if rb > ra + 1 {
            // Skipping lines run through their own column or down a channel.
            false
        } else if ra < rb {
            // On the bus between its rows, unless it is sure of a channel instead.
            ru <= ra && rb <= rl && !leaves_the_bus(d, f)
        } else if neighbours(d, fu, fl) {
            ru < ra && ra < rl
        } else {
            // A loop under row `ra` lives in the region below it.
            ru <= ra && ra < rl
        };
        between && lo <= x && x <= hi
    })
}

/// Whether an edge to a lower row can be drawn as an elbow instead of round a channel or on
/// a bus: straight down from the upper shape through its own empty column, then along the
/// lower shape's row into its side. The column holds no shape on the rows between or on the
/// lower row, no shape on the lower row sits between the column and the lower shape, and no
/// other line crosses the column or the arm: a bus or loop between the rows, a line along a
/// row, or a line down another column (through or elbow, which are decided before it).
/// Elbows from the same shape share its column, as the branches of a tree, and so does a
/// line from that shape straight down the column, when they agree on whether an arrow head
/// points up into the shape.
fn takes_elbow(d: &Diagram, e: usize) -> bool {
    let (u, l, au, _) = d.edges[e].vertical(&d.nodes);
    let (ru, rl) = (d.nodes[u].row, d.nodes[l].row);
    let ((c0, c1), (l0, l1)) = (d.span[u], d.span[l]);
    if rl <= ru || (c0 < l1 && l0 < c1) {
        return false;
    }
    let x = d.nodes[u].center();
    // The arm runs right from the column into the lower shape's left side, or left.
    let left = c1 <= l0;
    let blocked = d
        .nodes
        .iter()
        .zip(&d.span)
        .enumerate()
        .any(|(m, (n, &(m0, m1)))| {
            if n.row <= ru || n.row > rl || m == l {
                false
            } else if n.row < rl {
                m0 < c1 && c0 < m1
            } else if left {
                m1 > c0 && m0 < l0
            } else {
                m0 < c1 && m1 > l1
            }
        });
    if blocked {
        return false;
    }
    let arm = if left {
        x..=d.nodes[l].center()
    } else {
        d.nodes[l].center()..=x
    };
    !(0..d.edges.len()).any(|f| {
        if f == e {
            return false;
        }
        let (fu, fl, fau, _) = d.edges[f].vertical(&d.nodes);
        let (ra, rb) = (d.nodes[fu].row, d.nodes[fl].row);
        let (lo, hi) = edge_extent(d, f);
        if d.elbow[f] {
            // From the same shape, down the same column: a branch of the same tree, unless
            // only one of the two points an arrow head up into the shape.
            if fu == u {
                return fau != au;
            }
            // Down a column the arm crosses, or along a row across the column.
            (ra < rl && rl <= rb && arm.contains(&d.nodes[fu].center()))
                || (ru < rb && rb <= rl && lo <= x && x <= hi)
        } else if rb > ra + 1 {
            // Channels run down the gaps.
            if !d.through[f] {
                return false;
            }
            // Straight down the same column: the trunk this elbow branches off, unless only
            // one of the two points an arrow head up into the shape.
            if fu == u {
                return fau != au;
            }
            // Straight down a column the arm crosses.
            ra < rl && rl <= rb && arm.contains(&d.nodes[fu].center())
        } else {
            let between = if ra < rb {
                // On the bus between its rows, unless it is sure of a channel instead.
                ru <= ra && rb <= rl && !leaves_the_bus(d, f)
            } else if neighbours(d, fu, fl) {
                ru < ra && ra <= rl
            } else {
                // A loop under row `ra` lives in the region below it.
                ru <= ra && ra < rl
            };
            between && lo <= x && x <= hi
        }
    })
}

/// Decide which lines run straight down or as an elbow. A line that skips rows runs straight
/// down its column when its shapes line up (see `goes_through`), and otherwise takes an
/// elbow when it can (see `takes_elbow`). Several from one shape share its column like the
/// branches of a tree: a trunk down the column, on into the shape under it if a line goes
/// there, with an elbow off it to each shape beside it. A line to the very next row is drawn
/// on a bus as a rule; it joins a tree when a line from the same shape that skips rows runs
/// down that column, so every branch out of the shape leaves the one trunk. Lines without an
/// arrow head into their upper shape are decided first, then the lines that point back up,
/// each lot in written order: the branches out of a shape come before the lines returning
/// to it.
fn plan_trunks(d: &mut Diagram) {
    let count = d.edges.len();
    d.elbow = vec![false; count];
    d.through = (0..count).map(|e| goes_through(d, e)).collect();
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&e| d.edges[e].vertical(&d.nodes).2);
    for e in order {
        let (u, _, au, _) = d.edges[e].vertical(&d.nodes);
        let (ru, rl) = edge_rows(d, e);
        if rl <= ru + 1 || d.through[e] {
            continue;
        }
        // The lines from the same shape to the next row that would branch off its column.
        let joiners: Vec<usize> = (0..count)
            .filter(|&f| {
                let (fu, _, fau, _) = d.edges[f].vertical(&d.nodes);
                let (ra, rb) = edge_rows(d, f);
                fu == u && fau == au && rb == ra + 1 && !d.elbow[f]
            })
            .collect();
        for &f in &joiners {
            d.elbow[f] = true;
        }
        for &f in &joiners {
            d.elbow[f] = takes_elbow(d, f);
        }
        // One that cannot branch stays on its bus, which crosses the column.
        d.through[e] = goes_through(d, e);
        d.elbow[e] = !d.through[e] && takes_elbow(d, e);
        if !d.through[e] && !d.elbow[e] {
            for &f in &joiners {
                d.elbow[f] = false;
            }
        }
    }
    d.fan = (0..count)
        .map(|e| {
            let u = d.edges[e].vertical(&d.nodes).0;
            d.elbow[e]
                && (0..count).any(|f| {
                    f != e && (d.elbow[f] || d.through[f]) && d.edges[f].vertical(&d.nodes).0 == u
                })
        })
        .collect();
}

fn layout(d: &mut Diagram) {
    for node in &mut d.nodes {
        node.w = shape_width(node.shape, &node.label);
        node.h = shape_height(&node.label);
    }
    // A grid of columns: as many as the fullest row has shapes (or slots). A row with fewer
    // shapes spreads them over the columns (one shape spans them all) unless it used empty
    // slots to pick columns, and every shape is centred in the columns it spans, so shapes
    // stacked in a column line up.
    let columns = d
        .rows
        .iter()
        .zip(&d.explicit)
        .map(|(row, explicit)| explicit.unwrap_or(row.len()))
        .max()
        .unwrap_or(1);
    d.columns = columns;
    d.span = d
        .nodes
        .iter()
        .map(|n| match d.explicit[n.row] {
            Some(_) => (n.slot, n.slot + 1),
            None => {
                let len = d.rows[n.row].len();
                let i = d.rows[n.row]
                    .iter()
                    .position(|&m| d.nodes[m].slot == n.slot)
                    .unwrap_or(0);
                (i * columns / len, (i + 1) * columns / len)
            }
        })
        .collect();
    let mut widths = vec![0usize; columns];
    // The gap between two columns widens to fit the label of a line drawn across it.
    let mut gaps = vec![ROW_GAP; columns.saturating_sub(1)];
    let mut leads = vec![0usize; columns.saturating_sub(1)];
    for e in &d.edges {
        let (a, b) = (&d.nodes[e.from], &d.nodes[e.to]);
        let Some(label) = &e.label else { continue };
        if a.row != b.row || !neighbours(d, e.from, e.to) {
            continue;
        }
        let (left, right) = if d.span[e.from].0 < d.span[e.to].0 {
            (e.from, e.to)
        } else {
            (e.to, e.from)
        };
        let (_, c1) = d.span[left];
        if d.span[right].0 == c1
            && let Some(lead) = leads.get_mut(c1 - 1)
        {
            *lead = (*lead).max(label.width() + 2);
            gaps[c1 - 1] = gaps[c1 - 1].max(*lead);
        }
    }
    let gap_sum = |gaps: &[usize], c0: usize, c1: usize| gaps[c0..c1 - 1].iter().sum::<usize>();
    // Single-column shapes set the column widths; wider spanning shapes stretch their span.
    for (n, &(c0, c1)) in d.span.iter().enumerate() {
        if c1 - c0 == 1 {
            widths[c0] = widths[c0].max(d.nodes[n].w);
        }
    }
    for (n, &(c0, c1)) in d.span.iter().enumerate() {
        let have = widths[c0..c1].iter().sum::<usize>() + gap_sum(&gaps, c0, c1);
        if d.nodes[n].w > have {
            let extra = d.nodes[n].w - have;
            let each = extra.div_ceil(c1 - c0);
            for w in &mut widths[c0..c1] {
                *w += each;
            }
        }
    }
    // A labelled line along a row whose shapes have empty columns between them: its label
    // needs what lies between those columns, and their first gap widens when that is short.
    for e in &d.edges {
        let (a, b) = (&d.nodes[e.from], &d.nodes[e.to]);
        let Some(label) = &e.label else { continue };
        if a.row != b.row || !neighbours(d, e.from, e.to) {
            continue;
        }
        let (c1, c2) = (
            d.span[e.from].1.min(d.span[e.to].1),
            d.span[e.from].0.max(d.span[e.to].0),
        );
        if c1 < c2 {
            let room =
                widths[c1..c2].iter().sum::<usize>() + gaps[c1 - 1..c2].iter().sum::<usize>();
            gaps[c1 - 1] += (label.width() + 2).saturating_sub(room);
        }
    }
    // Place the shapes, `margin` columns in: by centre, not by left edge, so shapes of
    // different widths in one column share the same centre column exactly. Also notes where
    // each gap starts.
    let place = |d: &mut Diagram, widths: &[usize], gaps: &[usize], margin: usize| {
        let mut starts = Vec::with_capacity(columns);
        let mut x = margin;
        for (c, w) in widths.iter().enumerate() {
            starts.push(x);
            x += w + gaps.get(c).copied().unwrap_or(0);
        }
        for (n, &(c0, c1)) in d.span.iter().enumerate() {
            let total = widths[c0..c1].iter().sum::<usize>() + gap_sum(gaps, c0, c1);
            let centre = starts[c0] + total / 2;
            d.nodes[n].x = centre - d.nodes[n].w / 2;
        }
        d.gaps[0].x = 0;
        d.gaps[0].width = margin;
        for g in 1..columns {
            d.gaps[g].x = starts[g - 1] + widths[g - 1];
            d.gaps[g].width = gaps[g - 1];
        }
        d.gaps[columns].x = starts[columns - 1] + widths[columns - 1];
    };
    d.gaps = vec![Gap::default(); columns + 1];
    for g in 1..columns {
        d.gaps[g].lead = leads[g - 1];
    }
    place(d, &widths, &gaps, 0);
    // With the shapes in place, decide how each line runs, then make room for the channels:
    // the gaps they use widen, and the shapes move right of the channels on the left.
    plan_trunks(d);
    // The label of a tree's branch sits over its arm, beside the trunk: the gap it runs into
    // keeps those columns clear of channels, and widens until the label ends short of the
    // shape the branch goes to.
    let mut grow = vec![0usize; columns.saturating_sub(1)];
    for e in 0..d.edges.len() {
        let Some(label) = d.edges[e].label.as_deref().filter(|_| d.fan[e]) else {
            continue;
        };
        let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
        let (x, lower) = (d.nodes[u].center(), &d.nodes[l]);
        if x < lower.center() {
            // The first column past the label and a space after it.
            let end = x + 3 + label.width();
            let g = d.span[u].1;
            d.gaps[g].lead = d.gaps[g].lead.max(end.saturating_sub(d.gaps[g].x));
            grow[g - 1] = grow[g - 1].max(end.saturating_sub(lower.x));
        } else {
            // How far left of the trunk the label and a space before it start.
            let reach = 2 + label.width();
            let g = d.span[u].0;
            let gap_end = d.gaps[g].x + d.gaps[g].width;
            d.gaps[g].trail = d.gaps[g].trail.max((gap_end + reach).saturating_sub(x));
            grow[g - 1] = grow[g - 1].max((lower.x + lower.w + reach).saturating_sub(x));
        }
    }
    for (gap, more) in gaps.iter_mut().zip(&grow) {
        *gap += more;
    }
    channel_plan(d);
    // Lines with a chosen side are routed once everything else is drawn; they get room of
    // their own beside and between the shapes they leave or enter.
    let (extra_columns, extra_rows) = pinned_room(d);
    for g in 1..columns {
        gaps[g - 1] = gaps[g - 1].max(gap_width(d.gaps[g], g, columns)) + extra_columns[g];
    }
    place(
        d,
        &widths,
        &gaps,
        gap_width(d.gaps[0], 0, columns) + extra_columns[0],
    );
    d.gaps[columns].width = gap_width(d.gaps[columns], columns, columns) + extra_columns[columns];
    // Vertical positions: a row is as tall as its tallest shape, the others centred on its
    // middle row so a line along the row meets them all; each gap between rows is as tall
    // as its edges need.
    let mut y = extra_rows[0];
    for r in 0..d.rows.len() {
        let tallest = d.rows[r].iter().map(|&n| d.nodes[n].h).max().unwrap_or(3);
        for &n in &d.rows[r] {
            let h = d.nodes[n].h;
            d.nodes[n].y = y + tallest / 2 - h / 2;
        }
        y += tallest;
        if r + 1 < region_count(d) + 1 {
            y += region_plan(d, r).height;
        }
        y += extra_rows[r + 1];
    }
    d.height = y;
}

/// Room for the lines with a chosen side: columns to add to each gap (gap 0 is left of the
/// first column) and rows to add above each row of shapes (the last entry is under the last
/// row). A line leaving a side needs a column or row there to turn in, and a labelled line
/// room for its label. Round the outside there is room for every such line and label to
/// pass; `draw` trims what they do not use.
fn pinned_room(d: &Diagram) -> (Vec<usize>, Vec<usize>) {
    let mut gap_pins = vec![0usize; d.columns + 1];
    let mut gap_label = vec![0usize; d.columns + 1];
    let mut row_pins = vec![0usize; d.rows.len() + 1];
    for e in &d.pinned {
        let label = e.label.as_deref().map_or(0, UnicodeWidthStr::width);
        for (n, side) in [(e.from, e.from_side), (e.to, e.to_side)] {
            let gap = match side.map(|(side, _)| side) {
                Some(Side::Top) => {
                    row_pins[d.nodes[n].row] += 1;
                    continue;
                }
                Some(Side::Bottom) => {
                    row_pins[d.nodes[n].row + 1] += 1;
                    continue;
                }
                Some(Side::Left) => d.span[n].0,
                Some(Side::Right) => d.span[n].1,
                None => continue,
            };
            gap_pins[gap] += 1;
            gap_label[gap] = gap_label[gap].max(label);
        }
    }
    let around: usize = d
        .pinned
        .iter()
        .map(|e| 3 + e.label.as_deref().map_or(0, |l| l.width() + 2))
        .sum();
    let columns = (0..=d.columns)
        .map(|g| {
            if g == 0 || g == d.columns {
                return around;
            }
            let pins = gap_pins[g];
            if pins == 0 {
                return 0;
            }
            let label = if gap_label[g] > 0 {
                gap_label[g] + 2
            } else {
                0
            };
            if d.gaps[g].channels > 0 {
                2 * pins + label
            } else {
                // The gap between two columns is wide enough for one line as it is.
                2 * (pins - 1) + label
            }
        })
        .collect();
    let last = d.rows.len();
    let rows = (0..=last)
        .map(|r| match row_pins[r] {
            _ if (r == 0 || r == last) && !d.pinned.is_empty() => 2 * d.pinned.len() + 1,
            pins => pins,
        })
        .collect();
    (columns, rows)
}

/// Columns a gap needs for its channels: outside the shapes a channel sits two columns out
/// from them, with its label beyond it (on the left, before it); between columns a channel
/// keeps a column clear on each side, after the room kept for labels along the rows and
/// before the room kept for the labels of branches that run left.
fn gap_width(gap: Gap, g: usize, columns: usize) -> usize {
    if gap.channels == 0 {
        return 0;
    }
    let step = 3 + gap.label;
    let more = (gap.channels - 1) * step;
    if g == 0 {
        3 + more + if gap.label > 0 { gap.label + 2 } else { 0 }
    } else if g == columns {
        3 + more + gap.label
    } else {
        gap.lead + 4 + more + if gap.label > 0 { gap.label + 1 } else { 0 } + gap.trail
    }
}

/// The column a route's channel runs down.
fn channel_x(d: &Diagram, route: &Route) -> usize {
    let gap = d.gaps[route.gap];
    let step = 3 + gap.label;
    if route.gap == 0 {
        gap.x + gap.width - 3 - route.channel * step
    } else {
        gap.x + gap.lead + 2 + route.channel * step
    }
}

/// Whether gap `g` lies left of shape `n`.
fn gap_left_of(d: &Diagram, n: usize, g: usize) -> bool {
    g <= d.span[n].0
}

/// The channel lines that pass under an elbow into the left (or right) side of shape `n`,
/// the one in the channel nearest the shape first.
fn passing_under(d: &Diagram, n: usize, left: bool) -> Vec<&Route> {
    let mut routes: Vec<&Route> = d
        .routes
        .iter()
        .filter(|r| {
            r.lower_under
                && d.edges[r.edge].vertical(&d.nodes).1 == n
                && gap_left_of(d, n, r.gap) == left
        })
        .collect();
    routes.sort_by_key(|r| (channel_x(d, r).abs_diff(d.nodes[n].center()), r.edge));
    routes
}

/// Regions between rows, plus one under the last row when a line loops under it.
fn region_count(d: &Diagram) -> usize {
    let last = d.rows.len() - 1;
    let loops = d.rows[last].iter().any(|&n| {
        d.edges.iter().any(|e| {
            (e.from == n || e.to == n)
                && d.nodes[e.from].row == d.nodes[e.to].row
                && !neighbours(d, e.from, e.to)
        })
    });
    last + usize::from(loops)
}

/// The shapes in the way of edge `e` taking a channel in gap `g`: those it would cross along
/// the rows of its two shapes to reach the gap, and those on the rows between that span the
/// gap. A gap inside the columns of one of its own shapes counts as a hundred.
fn gap_blocks(d: &Diagram, e: usize, g: usize) -> usize {
    // Shapes crossed along its row to reach gap `g` from shape `n`.
    let arm_blocks = |n: usize| -> usize {
        let (c0, c1) = d.span[n];
        if c0 < g && g < c1 {
            return 100;
        }
        d.rows[d.nodes[n].row]
            .iter()
            .filter(|&&m| m != n)
            .filter(|&&m| {
                let (m0, m1) = d.span[m];
                if g <= c0 {
                    m0 < c0 && m1 > g
                } else {
                    m1 > c1 && m0 < g
                }
            })
            .count()
    };
    let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
    let (ru, rl) = edge_rows(d, e);
    // Shapes on the rows between the ends of `e` that span gap `g`.
    let drop_blocks = d
        .nodes
        .iter()
        .zip(&d.span)
        .filter(|&(n, &(m0, m1))| n.row > ru && n.row < rl && m0 < g && g < m1)
        .count();
    arm_blocks(u) + arm_blocks(l) + drop_blocks
}

/// Whether a line between neighbouring rows is sure to leave their bus for a channel: it
/// points back up without lining up (see `wants_channel`) and some gap is clear for it.
fn leaves_the_bus(d: &Diagram, e: usize) -> bool {
    let (u, l, au, _) = d.edges[e].vertical(&d.nodes);
    au && d.nodes[l].row == d.nodes[u].row + 1
        && d.nodes[u].center() != d.nodes[l].center()
        && (0..=d.columns).any(|g| gap_blocks(d, e, g) == 0)
}

/// Plan the lines that run down channels. A line may use a gap it can reach from both its
/// shapes along their rows without crossing another shape, and that no shape on the rows
/// between spans. Among those it takes the gap where it crosses the fewest lines (lines
/// placed before it, lines along the rows it passes, buses between them, the trunks its
/// arms would pass on the way to the gap), the rightmost when it makes no difference; the longest lines pick first so the shorter ones nest
/// around them. In a gap it takes the innermost channel no line sharing any of its rows is
/// using, so lines that share no rows share a channel. When no gap is clear a skipping line
/// takes the least blocked one anyway; a back edge between neighbouring rows stays on a bus.
fn channel_plan(d: &mut Diagram) {
    let gaps = d.columns + 1;
    let crosses = |e: usize, f: usize| {
        let ((a, b), (c, dd)) = (edge_rows(d, e), edge_rows(d, f));
        (a < c && c < b && b < dd) || (c < a && a < dd && dd < b)
    };
    let overlaps = |e: usize, f: usize| {
        let ((a, b), (c, dd)) = (edge_rows(d, e), edge_rows(d, f));
        !(b < c || dd < a)
    };
    // Whether edge `e` has an arrow head at shape `n`.
    let headed = |e: usize, n: usize| {
        let (u, l, au, al) = d.edges[e].vertical(&d.nodes);
        (u == n && au) || (l == n && al)
    };
    let blocks = |e: usize, g: usize| gap_blocks(d, e, g);
    // Lines not routed through channels that a channel in gap `g` between the rows of `e`
    // would cross: a line along a row between them (2), or along one of its own rows,
    // which it joins instead (1); a bus between two rows in its range (2); an elbow's arm.
    let line_crossings = |e: usize, g: usize| -> usize {
        let (ru, rl) = edge_rows(d, e);
        (0..d.edges.len())
            .filter(|&f| f != e)
            .map(|f| {
                let (fu, fl, _, _) = d.edges[f].vertical(&d.nodes);
                let (ra, rb) = (d.nodes[fu].row, d.nodes[fl].row);
                if ra == rb && !neighbours(d, fu, fl) {
                    // A loop under row `ra` runs across the region below it.
                    let (lo, hi) = edge_extent(d, f);
                    let x = d.gaps[g].x;
                    usize::from(ru <= ra && ra < rl && lo < x && x <= hi) * 2
                } else if ra == rb {
                    if ra < ru || ra > rl {
                        return 0;
                    }
                    let (left, right) = if d.span[fu].0 < d.span[fl].0 {
                        (fu, fl)
                    } else {
                        (fl, fu)
                    };
                    if d.span[left].1 <= g && g <= d.span[right].0 {
                        if ra == ru || ra == rl { 1 } else { 2 }
                    } else {
                        0
                    }
                } else if d.elbow[f] {
                    // An elbow's arm runs along row `rb` from its column to its shape.
                    let (lo, hi) = edge_extent(d, f);
                    let x = d.gaps[g].x;
                    if !(ru <= rb && rb <= rl && lo < x && x <= hi) {
                        0
                    } else if rb == ru || rb == rl {
                        1
                    } else {
                        2
                    }
                } else if rb == ra + 1 && ru <= ra && rb <= rl && !wants_channel(d, f) {
                    let (lo, hi) = edge_extent(d, f);
                    let x = d.gaps[g].x;
                    usize::from(lo < x && x <= hi) * 2
                } else {
                    0
                }
            })
            .sum()
    };
    // The trunks: the columns of a shape, its row, and the lowest row reached by the lines
    // that run straight down or as elbows from it.
    let trunks: Vec<((usize, usize), usize, usize)> = (0..d.nodes.len())
        .filter_map(|n| {
            let bottom = (0..d.edges.len())
                .filter(|&f| (d.through[f] || d.elbow[f]) && d.edges[f].vertical(&d.nodes).0 == n)
                .map(|f| edge_rows(d, f).1)
                .max()?;
            Some((d.span[n], d.nodes[n].row, bottom))
        })
        .collect();
    // Trunks the arms of `e` would cross on the way from its shapes to gap `g` (2 each).
    let trunk_crossings = |e: usize, g: usize| -> usize {
        let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
        let crossed = |n: usize| {
            let ((c0, c1), row) = (d.span[n], d.nodes[n].row);
            trunks
                .iter()
                .filter(|&&((t0, t1), top, bottom)| {
                    top < row && row < bottom && ((g <= t0 && t1 <= c0) || (c1 <= t0 && t1 <= g))
                })
                .count()
        };
        2 * (crossed(u) + crossed(l))
    };
    let mut side: Vec<usize> = (0..d.edges.len())
        .filter(|&e| wants_channel(d, e))
        .collect();
    // Longest lines pick their gap first: the shorter ones then nest around them. Meeting
    // another line at a shape counts for less than crossing one.
    side.sort_by_key(|&e| {
        let (a, b) = edge_rows(d, e);
        std::cmp::Reverse(b - a)
    });
    let mut gap_of: Vec<Option<usize>> = vec![None; d.edges.len()];
    for &e in &side {
        let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
        let (ru, rl) = edge_rows(d, e);
        let cost = |g: usize| {
            let placed: usize = gap_of
                .iter()
                .enumerate()
                .filter_map(|(f, gf)| gf.map(|gf| (f, gf)))
                .map(|(f, gf)| {
                    let (fu, fl, _, _) = d.edges[f].vertical(&d.nodes);
                    // Shapes where one line arrives with an arrow head and the other just
                    // leaves, both from the same side: they would meet at one point.
                    let meets = [u, l]
                        .iter()
                        .filter(|&&n| {
                            (n == fu || n == fl)
                                && gap_left_of(d, n, g) == gap_left_of(d, n, gf)
                                && headed(e, n) != headed(f, n)
                        })
                        .count();
                    2 * usize::from(gf == g && crosses(e, f)) + meets
                })
                .sum();
            100 * blocks(e, g) + placed + line_crossings(e, g) + trunk_crossings(e, g)
        };
        let best = (0..gaps)
            .map(|g| (cost(g), g))
            .min_by_key(|&(c, g)| (c, std::cmp::Reverse(g)));
        let Some((cost, g)) = best else { continue };
        // A back edge between neighbouring rows is clearer on a bus than through a shape.
        if cost >= 100 && rl == ru + 1 {
            continue;
        }
        gap_of[e] = Some(g);
    }
    side.retain(|&e| gap_of[e].is_some());
    side.sort_by_key(|&e| {
        let (a, b) = edge_rows(d, e);
        b - a
    });
    let mut routes: Vec<Route> = Vec::new();
    for &e in &side {
        let gap = gap_of[e].unwrap_or(0);
        let mut channel = 0;
        while routes
            .iter()
            .any(|r| r.gap == gap && r.channel == channel && overlaps(e, r.edge))
        {
            channel += 1;
        }
        routes.push(Route {
            edge: e,
            gap,
            channel,
            upper_corner: false,
            lower_corner: false,
            lower_under: false,
        });
    }
    // Whether some other line arrives at that side of shape `n` with an arrow head.
    let headed_at = |routes: &[Route], i: usize, n: usize| {
        routes.iter().enumerate().any(|(j, r)| {
            j != i
                && gap_left_of(d, n, r.gap) == gap_left_of(d, n, routes[i].gap)
                && headed(r.edge, n)
        })
    };
    // Whether a line along the row joins shape `n` on the side of gap `g`.
    let row_line_at = |n: usize, g: usize| {
        d.edges.iter().any(|f| {
            let m = if f.from == n {
                f.to
            } else if f.to == n {
                f.from
            } else {
                return false;
            };
            d.nodes[m].row == d.nodes[n].row
                && neighbours(d, n, m)
                && (d.span[m].0 < d.span[n].0) == gap_left_of(d, n, g)
        })
    };
    // Whether an elbow arrives at shape `n` on the side of gap `g`.
    let elbow_at = |n: usize, g: usize| {
        (0..d.edges.len()).any(|f| {
            let (fu, fl, _, _) = d.edges[f].vertical(&d.nodes);
            d.elbow[f]
                && fl == n
                && (d.nodes[fu].center() < d.nodes[n].center()) == gap_left_of(d, n, g)
        })
    };
    // Whether such an elbow comes down a column between shape `n` and gap `g`.
    let elbow_inside = |n: usize, g: usize| {
        (0..d.edges.len()).any(|f| {
            let (fu, fl, _, _) = d.edges[f].vertical(&d.nodes);
            let left = gap_left_of(d, n, g);
            d.elbow[f]
                && fl == n
                && (d.nodes[fu].center() < d.nodes[n].center()) == left
                && if left {
                    g <= d.span[fu].0
                } else {
                    d.span[fu].1 <= g
                }
        })
    };
    for i in 0..routes.len() {
        let (u, l, au, al) = d.edges[routes[i].edge].vertical(&d.nodes);
        let g = routes[i].gap;
        routes[i].lower_under = elbow_inside(l, g);
        routes[i].upper_corner =
            row_line_at(u, g) || elbow_at(u, g) || (!au && headed_at(&routes, i, u));
        routes[i].lower_corner =
            row_line_at(l, g) || elbow_at(l, g) || (!al && headed_at(&routes, i, l));
    }
    routes.sort_by_key(|r| r.edge);
    for g in 0..gaps {
        let mine = routes.iter().filter(|r| r.gap == g);
        d.gaps[g].channels = mine.clone().map(|r| r.channel + 1).max().unwrap_or(0);
        d.gaps[g].label = mine
            .filter_map(|r| d.edges[r.edge].label.as_deref().map(UnicodeWidthStr::width))
            .max()
            .unwrap_or(0);
    }
    d.routes = routes;
}

/// A bus: a horizontal line between two rows joining a set of upper nodes to lower nodes.
/// A line along a row that skips a shape is a bus too: down from both shapes and across.
struct Bus {
    uppers: Vec<usize>,
    lowers: Vec<usize>,
    edges: Vec<usize>,
    /// Which bus row of the region it is drawn on.
    level: usize,
}

struct RegionPlan {
    /// Edges drawn straight down (single edge, ends lined up).
    direct: Vec<usize>,
    buses: Vec<Bus>,
    levels: usize,
    height: usize,
}

fn same_row(d: &Diagram, e: usize) -> bool {
    d.nodes[d.edges[e].from].row == d.nodes[d.edges[e].to].row
}

/// Plan the edges between row `r` and row `r + 1`: the edges joining the rows that are not
/// routed down a channel or drawn as a branch of a tree, and the loops under row `r`.
fn region_plan(d: &Diagram, r: usize) -> RegionPlan {
    let routed = |e: usize| d.routes.iter().any(|route| route.edge == e);
    let edges: Vec<usize> = (0..d.edges.len())
        .filter(|&e| {
            let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
            let (ru, rl) = (d.nodes[u].row, d.nodes[l].row);
            if ru == rl {
                ru == r && !neighbours(d, u, l)
            } else {
                ru == r && rl == r + 1 && !routed(e) && !d.elbow[e]
            }
        })
        .collect();
    // Union-find over the nodes the edges touch, so fan-outs and merges share a bus.
    let mut parent: BTreeMap<usize, usize> = BTreeMap::new();
    fn find(parent: &mut BTreeMap<usize, usize>, n: usize) -> usize {
        let p = *parent.entry(n).or_insert(n);
        if p == n {
            n
        } else {
            let root = find(parent, p);
            parent.insert(n, root);
            root
        }
    }
    for &e in &edges {
        let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
        let (ru, rl) = (find(&mut parent, u), find(&mut parent, l));
        if ru != rl {
            parent.insert(ru, rl);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &e in &edges {
        let (u, _, _, _) = d.edges[e].vertical(&d.nodes);
        let root = find(&mut parent, u);
        groups.entry(root).or_default().push(e);
    }
    let mut direct = Vec::new();
    let mut buses: Vec<Bus> = Vec::new();
    for group in groups.into_values() {
        if group.len() == 1 && !same_row(d, group[0]) {
            let (u, l, _, _) = d.edges[group[0]].vertical(&d.nodes);
            if d.nodes[u].center() == d.nodes[l].center() {
                direct.push(group[0]);
                continue;
            }
        }
        let mut uppers: Vec<usize> = Vec::new();
        let mut lowers: Vec<usize> = Vec::new();
        for &e in &group {
            let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
            if !uppers.contains(&u) {
                uppers.push(u);
            }
            let ends = if same_row(d, e) {
                &mut uppers
            } else {
                &mut lowers
            };
            if !ends.contains(&l) {
                ends.push(l);
            }
        }
        buses.push(Bus {
            uppers,
            lowers,
            edges: group,
            level: 0,
        });
    }
    // Buses whose spans overlap go on separate rows.
    let span = |b: &Bus| {
        let xs = b
            .uppers
            .iter()
            .chain(&b.lowers)
            .map(|&n| d.nodes[n].center());
        (xs.clone().min().unwrap_or(0), xs.max().unwrap_or(0))
    };
    let mut levels = 0;
    let mut placed: Vec<(usize, usize, usize)> = Vec::new();
    buses.sort_by_key(|b| span(b).0);
    for bus in &mut buses {
        let (lo, hi) = span(bus);
        let mut level = 0;
        while placed
            .iter()
            .any(|&(l, plo, phi)| l == level && lo <= phi + 1 && plo <= hi + 1)
        {
            level += 1;
        }
        bus.level = level;
        levels = levels.max(level + 1);
        placed.push((level, lo, hi));
    }
    // Lines passing straight through from further up end or start here too; an elbow
    // starts here and carries its label beside it, unless it is a branch of a tree, whose
    // label sits over its arm.
    let ends_here = |e: usize| {
        let (ru, rl) = edge_rows(d, e);
        rl == r + 1 && !d.elbow[e] && (ru == r || d.through[e])
    };
    let starts_here = |e: usize| {
        let (ru, rl) = edge_rows(d, e);
        ru == r && (rl == r + 1 || d.through[e] || d.elbow[e])
    };
    let elbow_here = |e: usize| d.elbow[e] && !d.fan[e] && edge_rows(d, e).0 == r;
    let labelled = (0..d.edges.len()).any(|e| {
        (edges.contains(&e) || ends_here(e) || elbow_here(e)) && d.edges[e].label.is_some()
    });
    // An arrow head pointing up into a shape of row `r`.
    let two_way = (0..d.edges.len()).any(|e| {
        let (_, _, au, al) = d.edges[e].vertical(&d.nodes);
        (edges.contains(&e) && (au || (same_row(d, e) && al))) || (starts_here(e) && au)
    });
    // Rows: exit (│ or ▲), bus rows, entry (│ label), arrow (▼ or │). Direct unlabelled
    // edges only need the exit and arrow rows; an upward arrow head needs its own row.
    let mut height = 2;
    if levels > 0 || labelled {
        height = levels + 3;
    }
    if two_way {
        height = height.max(3);
    }
    // Under the last row only loops are drawn: the exit row and the bus rows.
    if r + 1 == d.rows.len() {
        height = levels + 1;
    }
    RegionPlan {
        direct,
        buses,
        levels,
        height,
    }
}

// ----- drawing ------------------------------------------------------------------------

struct Grid {
    cells: Vec<Vec<char>>,
}

/// The arms of a line character: up 1, down 2, left 4, right 8.
fn arms(c: char) -> Option<u8> {
    Some(match c {
        '│' => 3,
        '─' => 12,
        '┌' => 10,
        '┐' => 6,
        '└' => 9,
        '┘' => 5,
        '├' => 11,
        '┤' => 7,
        '┬' => 14,
        '┴' => 13,
        '┼' => 15,
        _ => return None,
    })
}

fn line_char(arms: u8) -> char {
    match arms {
        1..=3 => '│',
        4 | 8 | 12 => '─',
        10 => '┌',
        6 => '┐',
        9 => '└',
        5 => '┘',
        11 => '├',
        7 => '┤',
        14 => '┬',
        13 => '┴',
        15 => '┼',
        _ => ' ',
    }
}

impl Grid {
    fn new(w: usize, h: usize) -> Grid {
        Grid {
            cells: vec![vec![' '; w.max(1)]; h.max(1)],
        }
    }

    fn reach(&mut self, x: usize, y: usize) -> bool {
        if y >= self.cells.len() {
            return false;
        }
        if x >= self.cells[y].len() {
            let extra = x + 1 - self.cells[y].len();
            for row in &mut self.cells {
                row.extend(std::iter::repeat_n(' ', extra));
            }
        }
        true
    }

    /// Place a character. Two lines meeting in a cell join: a crossing of `─` and `│` is
    /// `┼`, a line running on through a corner makes a junction. Text, arrow heads and
    /// shapes overwrite; a line never draws over them.
    fn put(&mut self, x: usize, y: usize, c: char) {
        if !self.reach(x, y) {
            return;
        }
        let cell = &mut self.cells[y][x];
        *cell = match (arms(*cell), arms(c)) {
            (Some(old), Some(new)) => line_char(old | new),
            _ if *cell == ' ' => c,
            (_, None) => c,
            _ => *cell,
        };
    }

    /// Place a character whatever is there.
    fn set(&mut self, x: usize, y: usize, c: char) {
        if self.reach(x, y) {
            self.cells[y][x] = c;
        }
    }

    fn text(&mut self, x: usize, y: usize, text: &str) {
        let mut col = x;
        for c in text.chars() {
            self.put(col, y, c);
            col += UnicodeWidthStr::width(c.to_string().as_str()).max(1);
        }
    }

    fn lines(&self) -> Vec<String> {
        self.cells
            .iter()
            .map(|row| row.iter().collect::<String>().trim_end().to_string())
            .collect()
    }
}

fn draw(d: &Diagram) -> Result<Vec<String>, String> {
    let right = d.gaps[d.columns];
    let mut g = Grid::new(right.x + right.width, d.height);

    for n in &d.nodes {
        draw_shape(&mut g, n.x, n.y, n.w, n.shape, &n.label);
    }
    for r in 0..region_count(d) {
        draw_region(&mut g, d, r);
    }
    for route in &d.routes {
        draw_side(&mut g, d, route, channel_x(d, route));
    }
    // Lines along the rows go last: their labels move out of the way of a channel's arm.
    for e in 0..d.edges.len() {
        let (u, l, au, al) = d.edges[e].vertical(&d.nodes);
        if d.nodes[u].row == d.nodes[l].row && neighbours(d, u, l) {
            draw_same_row(&mut g, d, u, l, au, al, d.edges[e].label.as_deref());
        } else if d.through[e] {
            draw_through(&mut g, d, e);
        } else if d.elbow[e] {
            draw_elbow(&mut g, d, e);
        }
    }
    // The labels of the channels, once every line they could land on is drawn.
    for route in &d.routes {
        draw_side_label(&mut g, d, route, channel_x(d, route));
    }
    // Lines with a chosen side find their way round everything drawn so far, in written
    // order.
    // The shortest first, so a longer line runs outside the shorter ones it spans instead
    // of crossing them.
    let mut order: Vec<usize> = (0..d.pinned.len()).collect();
    order.sort_by_key(|&i| {
        let e = &d.pinned[i];
        (
            d.nodes[e.from].row.abs_diff(d.nodes[e.to].row),
            d.span[e.from].0.abs_diff(d.span[e.to].0),
            i,
        )
    });
    let mut drawn = Pinned::default();
    for i in order {
        draw_pinned(&mut g, d, &d.pinned[i], &mut drawn)?;
    }
    let mut lines = g.lines();
    if !d.pinned.is_empty() {
        // The room kept round the drawing for these lines: drop what they left empty.
        let blank = |l: &String| l.is_empty();
        let first = lines.iter().position(|l| !blank(l)).unwrap_or(0);
        let last = lines.iter().rposition(|l| !blank(l)).map_or(0, |i| i + 1);
        lines = lines[first..last.max(first)].to_vec();
        let indent = lines
            .iter()
            .filter(|l| !blank(l))
            .map(|l| l.chars().take_while(|&c| c == ' ').count())
            .min()
            .unwrap_or(0);
        for line in &mut lines {
            *line = line.chars().skip(indent).collect();
        }
    }
    Ok(lines)
}

fn neighbours(d: &Diagram, a: usize, b: usize) -> bool {
    let row = &d.rows[d.nodes[a].row];
    let (ia, ib) = (
        row.iter().position(|&n| n == a),
        row.iter().position(|&n| n == b),
    );
    matches!((ia, ib), (Some(ia), Some(ib)) if ia.abs_diff(ib) == 1)
}

/// A shape's outline with its label lines inside, one per row. A diamond with several
/// lines keeps its pointed sides on every label row, so it comes out hexagon-like.
fn draw_shape(g: &mut Grid, x: usize, y: usize, w: usize, shape: Shape, label: &str) {
    let inner = w - 2;
    let pad = |s: &str, width: usize| {
        let extra = width.saturating_sub(s.width());
        let left = extra / 2;
        format!("{}{}{}", " ".repeat(left), s, " ".repeat(extra - left))
    };
    let lines = label_lines(label);
    let bottom = y + lines.len() + 1;
    match shape {
        Shape::Box | Shape::Pill => {
            let (tl, tr, bl, br) = if shape == Shape::Box {
                ('┌', '┐', '└', '┘')
            } else {
                ('╭', '╮', '╰', '╯')
            };
            g.text(x, y, &format!("{tl}{}{tr}", "─".repeat(inner)));
            for (i, line) in lines.iter().enumerate() {
                g.text(x, y + 1 + i, &format!("│{}│", pad(line, inner)));
            }
            g.text(x, bottom, &format!("{bl}{}{br}", "─".repeat(inner)));
        }
        Shape::Diamond => {
            let inner = w - 4;
            g.text(x, y, &format!(" ╱{}╲", "‾".repeat(inner)));
            for (i, line) in lines.iter().enumerate() {
                g.text(x, y + 1 + i, &format!("⟨{}⟩", pad(line, w - 2)));
            }
            g.text(x, bottom, &format!(" ╲{}╱", "_".repeat(inner)));
        }
    }
}

fn draw_region(g: &mut Grid, d: &Diagram, r: usize) {
    let plan = region_plan(d, r);
    let top = d.rows[r]
        .iter()
        .map(|&n| d.nodes[n].y + d.nodes[n].h)
        .max()
        .unwrap_or(0);
    let bottom = top + plan.height; // first row of the lower shapes
    let entry_row = if plan.levels > 0 || plan.height > 2 {
        bottom - 2
    } else {
        top
    };

    for &e in &plan.direct {
        let (u, l, au, al) = d.edges[e].vertical(&d.nodes);
        let (upper, lower) = (&d.nodes[u], &d.nodes[l]);
        let x = upper.center();
        // Shapes shorter than their row are centred in it: the line runs from the upper
        // shape's own bottom to the lower shape's own top.
        let (exit, entry) = (upper.y + upper.h, lower.y);
        for y in exit..entry {
            g.put(x, y, '│');
        }
        if au {
            g.put(x, exit, '▲');
        }
        g.put(x, entry - 1, if al { '▼' } else { '│' });
        if let Some(label) = &d.edges[e].label {
            g.text(x + 2, entry_row, label);
        }
    }

    for bus in &plan.buses {
        let bus_row = top + 1 + bus.level;
        let xs: Vec<usize> = bus
            .uppers
            .iter()
            .chain(&bus.lowers)
            .map(|&n| d.nodes[n].center())
            .collect();
        let (lo, hi) = (
            xs.iter().copied().min().unwrap_or(0),
            xs.iter().copied().max().unwrap_or(0),
        );
        // Whether one of the bus's edges points an arrow head up into shape `n`.
        let arrow_up = |n: usize| {
            bus.edges.iter().any(|&e| {
                let (u, l, au, al) = d.edges[e].vertical(&d.nodes);
                (u == n && au) || (l == n && al && same_row(d, e))
            })
        };
        for &u in &bus.uppers {
            let x = d.nodes[u].center();
            let exit = d.nodes[u].y + d.nodes[u].h;
            for y in exit..bus_row {
                g.put(x, y, '│');
            }
            if arrow_up(u) {
                g.put(x, exit, '▲');
            }
        }
        for &l in &bus.lowers {
            let x = d.nodes[l].center();
            let entry = d.nodes[l].y;
            for y in bus_row + 1..entry {
                g.put(x, y, '│');
            }
            let arrow_down = bus
                .edges
                .iter()
                .any(|&e| d.edges[e].vertical(&d.nodes).1 == l && d.edges[e].vertical(&d.nodes).3);
            g.put(x, entry - 1, if arrow_down { '▼' } else { '│' });
        }
        // The bus itself, with junctions where lines leave it.
        for x in lo..=hi {
            let up = bus.uppers.iter().any(|&u| d.nodes[u].center() == x);
            let down = bus.lowers.iter().any(|&l| d.nodes[l].center() == x);
            let arms = u8::from(up)
                | (u8::from(down) << 1)
                | (u8::from(x > lo) << 2)
                | (u8::from(x < hi) << 3);
            g.put(x, bus_row, line_char(arms));
        }
        // Labels sit on the segment that belongs to one edge only; a loop's label beside
        // where it leaves its shape.
        for &e in &bus.edges {
            let Some(label) = &d.edges[e].label else {
                continue;
            };
            let (u, l, _, _) = d.edges[e].vertical(&d.nodes);
            let into_l = bus
                .edges
                .iter()
                .filter(|&&o| !same_row(d, o) && d.edges[o].vertical(&d.nodes).1 == l)
                .count();
            if !same_row(d, e) && into_l == 1 {
                g.text(d.nodes[l].center() + 2, entry_row, label);
            } else {
                g.text(d.nodes[u].center() + 2, top, label);
            }
        }
    }
}

fn draw_same_row(
    g: &mut Grid,
    d: &Diagram,
    a: usize,
    b: usize,
    aa: bool,
    ab: bool,
    label: Option<&str>,
) {
    let (left, right, arrow_left, arrow_right) = if d.nodes[a].x < d.nodes[b].x {
        (&d.nodes[a], &d.nodes[b], aa, ab)
    } else {
        (&d.nodes[b], &d.nodes[a], ab, aa)
    };
    let y = left.middle();
    for x in left.x + left.w..right.x {
        g.put(x, y, '─');
    }
    if arrow_left {
        g.put(left.x + left.w, y, '◀');
    }
    if arrow_right {
        g.put(right.x - 1, y, '▶');
    }
    if let Some(label) = label {
        // Centred over the line, which is what the gap was widened for; before the channels
        // when the gap holds some.
        let (li, ri) = if d.nodes[a].x < d.nodes[b].x {
            (a, b)
        } else {
            (b, a)
        };
        let g1 = d.span[li].1;
        let mut room = right.x.saturating_sub(left.x + left.w);
        if d.span[ri].0 == g1 && d.gaps[g1].channels > 0 {
            room = d.gaps[g1].lead;
        }
        let at = left.x + left.w + room.saturating_sub(label.width()) / 2;
        // Above the line, unless a channel's arm runs there: then below it.
        let taken =
            (at..at + label.width()).any(|x| g.cells[y - 1].get(x).is_some_and(|&c| c != ' '));
        g.text(at, if taken { y + 1 } else { y - 1 }, label);
    }
}

/// An edge that skips rows drawn straight down its empty column; its label sits where a
/// direct edge's would, on the entry row above the lower shape.
fn draw_through(g: &mut Grid, d: &Diagram, e: usize) {
    let (u, l, au, al) = d.edges[e].vertical(&d.nodes);
    let (upper, lower) = (&d.nodes[u], &d.nodes[l]);
    let x = upper.center();
    let top = upper.y + upper.h;
    for y in top..lower.y {
        g.put(x, y, '│');
    }
    if au {
        g.put(x, top, '▲');
    }
    if al {
        g.put(x, lower.y - 1, '▼');
    }
    if let Some(label) = &d.edges[e].label {
        g.text(x + 2, lower.y - 2, label);
    }
}

/// An edge drawn as an elbow: straight down the upper shape's empty column, then along the
/// lower shape's row into its side: the middle, or the top corner when two or more channel
/// lines pass under it into that side. Elbows from one shape run down the same column and
/// join where they meet, so the column is a trunk with a branch to each shape. Its label
/// sits beside the line on the entry row of the region below the upper shape, where a direct
/// edge's would; the label of a branch sits over its own arm, beside the trunk.
fn draw_elbow(g: &mut Grid, d: &Diagram, e: usize) {
    let (u, l, au, al) = d.edges[e].vertical(&d.nodes);
    let (upper, lower) = (&d.nodes[u], &d.nodes[l]);
    let x = upper.center();
    let top = upper.y + upper.h;
    let left = x < lower.center();
    let y = if passing_under(d, l, left).len() > 1 {
        lower.y
    } else {
        lower.middle()
    };
    for row in top..y {
        g.put(x, row, '│');
    }
    if au {
        g.put(x, top, '▲');
    }
    // A diamond's top row is a cell narrower on each side than its label rows.
    let inset = usize::from(lower.shape == Shape::Diamond && lower.is_rim(y));
    let edge = if left {
        lower.x + inset
    } else {
        lower.x + lower.w - 1 - inset
    };
    let xs = if left { x + 1..edge } else { edge + 1..x };
    for col in xs {
        g.put(col, y, '─');
    }
    g.put(x, y, if left { '└' } else { '┘' });
    if al {
        g.put(
            if left { edge - 1 } else { edge + 1 },
            y,
            if left { '▶' } else { '◀' },
        );
    } else if y != lower.middle() && lower.shape != Shape::Diamond {
        g.set(edge, y, '┬');
    }
    let Some(label) = &d.edges[e].label else {
        return;
    };
    if d.fan[e] {
        let at = if left {
            x + 2
        } else {
            x.saturating_sub(1 + label.width())
        };
        g.text(at, y - 1, label);
    } else {
        let plan = region_plan(d, upper.row);
        let row = if plan.levels > 0 || plan.height > 2 {
            top + plan.height - 2
        } else {
            top
        };
        g.text(x + 2, row, label);
    }
}

/// The rows a channel line leaves its upper shape and enters its lower shape on.
fn side_rows(d: &Diagram, route: &Route) -> (usize, usize) {
    let (u, l, _, _) = d.edges[route.edge].vertical(&d.nodes);
    let (upper, lower) = (&d.nodes[u], &d.nodes[l]);
    let uy = if route.upper_corner {
        upper.y + upper.h - 1
    } else {
        upper.middle()
    };
    let under = passing_under(d, l, gap_left_of(d, l, route.gap));
    let ly = if route.lower_under && under.len() > 1 && under[0].edge == route.edge {
        lower.middle()
    } else if route.lower_under {
        lower.y + lower.h - 1
    } else if route.lower_corner {
        lower.y
    } else {
        lower.middle()
    };
    (uy, ly)
}

/// An edge routed down (or up) a channel in a gap.
fn draw_side(g: &mut Grid, d: &Diagram, route: &Route, col: usize) {
    let (u, l, au, al) = d.edges[route.edge].vertical(&d.nodes);
    let (upper, lower) = (&d.nodes[u], &d.nodes[l]);
    // Whether the channel lies left of each shape: the arms may leave to different sides
    // when the channel runs between their columns.
    let (upper_left, lower_left) = (gap_left_of(d, u, route.gap), gap_left_of(d, l, route.gap));
    let (uy, ly) = side_rows(d, route);
    // The cell of the shape's outline the arm meets on row `y`: a diamond's top and bottom
    // rows are a cell narrower on each side than its label rows.
    let boundary = |n: &Node, left: bool, y: usize| match (n.shape, left, n.is_rim(y)) {
        (Shape::Diamond, true, true) => n.x + 1,
        (Shape::Diamond, false, true) => n.x + n.w - 2,
        (_, true, _) => n.x,
        (_, false, _) => n.x + n.w - 1,
    };
    // The arm from the shape to the channel, ending in an arrow head or, when it leaves a
    // box's corner, joined to it.
    let arm = |g: &mut Grid, n: &Node, left: bool, y: usize, headed: bool, junction: char| {
        let edge = boundary(n, left, y);
        let xs = if left { col + 1..edge } else { edge + 1..col };
        for x in xs {
            g.put(x, y, '─');
        }
        if headed {
            g.put(
                if left { edge - 1 } else { edge + 1 },
                y,
                if left { '▶' } else { '◀' },
            );
        } else if y != n.middle() && n.shape != Shape::Diamond {
            g.set(edge, y, junction);
        }
    };
    arm(g, upper, upper_left, uy, au, '┴');
    arm(
        g,
        lower,
        lower_left,
        ly,
        al,
        if ly == lower.y { '┬' } else { '┴' },
    );
    for y in uy + 1..ly {
        g.put(col, y, '│');
    }
    g.put(col, uy, if upper_left { '┌' } else { '┐' });
    g.put(col, ly, if lower_left { '└' } else { '┘' });
}

/// The label of a channel line: beside the channel, half way down it, or on the nearest row
/// where no line that crosses the channel runs under it.
fn draw_side_label(g: &mut Grid, d: &Diagram, route: &Route, col: usize) {
    let Some(label) = &d.edges[route.edge].label else {
        return;
    };
    let (uy, ly) = side_rows(d, route);
    let at = if route.gap == 0 {
        col - 1 - label.width()
    } else {
        col + 2
    };
    let clear =
        |y: usize| (at..at + label.width()).all(|x| g.cells[y].get(x).is_none_or(|&c| c == ' '));
    let middle = uy.midpoint(ly);
    let mut rows: Vec<usize> = (uy + 1..ly).collect();
    rows.sort_by_key(|&y| y.abs_diff(middle));
    let y = rows.into_iter().find(|&y| clear(y)).unwrap_or(middle);
    g.text(at, y, label);
}

// ----- lines with a chosen side ---------------------------------------------------------

/// One cell in each direction: up, down, left, right.
const STEPS: [(isize, isize); 4] = [(0, -1), (0, 1), (-1, 0), (1, 0)];
/// Arrow heads pointing up, down, left, right.
const HEADS: [char; 4] = ['▲', '▼', '◀', '▶'];
/// What a path pays, besides one per cell, to turn a corner, to cross another line, to run
/// right beside a shape, and to run down beside another line.
const TURN_COST: u32 = 8;
const CROSS_COST: u32 = 10;
const NEAR_COST: u32 = 2;
const BESIDE_COST: u32 = 2;
/// What it pays to run up or down through the room kept beside a line for its label.
const BAND_COST: u32 = 6;

/// The cells just outside side `side` of shape `n` where a line can join it, best first.
/// Each side has three anchors: left, middle and right along the top and bottom (the outer
/// two a quarter of the way in), and top, middle and bottom down the left and right (the
/// outer two on the outline rows; on a diamond those are the empty cells at its corners).
/// The anchor asked for comes first, else the middle; then the middle and the anchor
/// nearer shape `other`, for when that place is taken.
fn attach_points(n: &Node, side: Side, other: &Node, anchor: Option<usize>) -> Vec<(isize, isize)> {
    let (x, y, w, h) = (n.x as isize, n.y as isize, n.w as isize, n.h as isize);
    let (places, toward) = match side {
        Side::Top | Side::Bottom => {
            let row = if side == Side::Top { y - 1 } else { y + h };
            let inset = (w / 4).max(if n.shape == Shape::Diamond { 2 } else { 1 });
            let places = [x + inset, n.center() as isize, x + w - 1 - inset].map(|col| (col, row));
            (places, if other.center() < n.center() { 0 } else { 2 })
        }
        Side::Left | Side::Right => {
            let col = |row: isize| {
                let corner = n.shape == Shape::Diamond && n.is_rim(row as usize);
                match side {
                    Side::Left => x - 1 + isize::from(corner),
                    _ => x + w - isize::from(corner),
                }
            };
            let places = [y, n.middle() as isize, y + h - 1].map(|row| (col(row), row));
            (places, if other.middle() < n.middle() { 0 } else { 2 })
        }
    };
    let mut points: Vec<(isize, isize)> = Vec::new();
    for i in [anchor.unwrap_or(1), 1, toward, 2 - toward] {
        if !points.contains(&places[i]) {
            points.push(places[i]);
        }
    }
    points
}

/// The cells of a `w` by `h` drawing that shapes take up, and the cells right beside a
/// shape.
fn shape_cells(d: &Diagram, w: usize, h: usize) -> (Vec<bool>, Vec<bool>) {
    let mut solid = vec![false; w * h];
    let mut near = vec![false; w * h];
    for n in &d.nodes {
        for y in n.y.saturating_sub(1)..(n.y + n.h + 1).min(h) {
            for x in n.x.saturating_sub(1)..(n.x + n.w + 1).min(w) {
                let inside = (n.y..n.y + n.h).contains(&y) && (n.x..n.x + n.w).contains(&x);
                // The cells at a diamond's corners are empty: a line can end in one.
                let corner =
                    n.shape == Shape::Diamond && n.is_rim(y) && (x == n.x || x + 1 == n.x + n.w);
                if inside && !corner {
                    solid[y * w + x] = true;
                } else {
                    near[y * w + x] = true;
                }
            }
        }
    }
    (solid, near)
}

/// What the lines with a chosen side have drawn so far.
#[derive(Default)]
struct Pinned {
    /// The cells of each line, from one shape to the other (or to the line it joins).
    paths: Vec<Vec<(usize, usize)>>,
    /// Where those lines meet a shape: the cell, the shape, whether an arrow head is there,
    /// and which path it is.
    ends: Vec<((usize, usize), usize, bool, usize)>,
    /// Cells holding a label, spaces included: no line passes.
    text: HashSet<(usize, usize)>,
    /// Cells beside a line, above and below its label: a later line does not run up or down
    /// them if it can help it, so it runs outside the label instead of stepping round it.
    band: HashSet<(usize, usize)>,
}

/// Draw a line that was told which side of a shape to leave or enter, and its label. It
/// takes the cheapest path over the empty cells of the drawing from the one place to the
/// other: short, with few corners, crossing other lines only straight on and only when
/// going round costs more, never through a shape or a label. An end without a chosen side
/// takes whichever side makes the path cheapest; a chosen place that is taken gives way to
/// the next anchor on that side. A side chosen without an anchor, whose middle is taken,
/// takes the outer anchor whose path crosses the fewest lines, so the line goes round
/// outside the one that holds the middle. The line leaves and enters a shape straight on.
///
/// Two lines told to use the same anchor of a shape share it: the later one runs into the
/// last straight stretch of the earlier one, the part that enters the shape, and they reach
/// the shape together.
fn draw_pinned(g: &mut Grid, d: &Diagram, edge: &Edge, drawn: &mut Pinned) -> Result<(), String> {
    let (w, h) = (g.cells[0].len(), g.cells.len());
    let (solid, near) = shape_cells(d, w, h);
    let empty = |g: &Grid, text: &HashSet<(usize, usize)>, x: isize, y: isize| {
        x >= 0
            && y >= 0
            && (x as usize) < w
            && (y as usize) < h
            && g.cells[y as usize][x as usize] == ' '
            && !solid[y as usize * w + x as usize]
            && !text.contains(&(x as usize, y as usize))
    };
    // The earlier line that already holds the anchor this end asks for, if any.
    let shared = |n: usize, other: usize, side: Option<(Side, Option<usize>)>, headed: bool| {
        let (side, anchor) = side?;
        anchor?;
        let (x, y) = attach_points(&d.nodes[n], side, &d.nodes[other], anchor)[0];
        drawn
            .ends
            .iter()
            .find(|&&(cell, node, head, _)| {
                node == n && head == headed && cell == (x as usize, y as usize)
            })
            .map(|&(cell, _, _, path)| (path, drawn.paths[path][0] == cell))
    };
    // The line runs from `a` to `b`; when it joins an earlier line, that is at `b`.
    let mut ends = [
        (edge.from, edge.from_side, edge.arrow_from),
        (edge.to, edge.to_side, edge.arrow_to),
    ];
    let mut join = shared(edge.to, edge.from, edge.to_side, edge.arrow_to);
    if join.is_none() {
        join = shared(edge.from, edge.to, edge.from_side, edge.arrow_from);
        if join.is_some() {
            ends.swap(0, 1);
        }
    }
    let [(ai, a_side, a_head), (bi, b_side, b_head)] = ends;
    let (a, b) = (&d.nodes[ai], &d.nodes[bi]);
    // Where the line may join a shape, as a list of choices; each choice is a set of places
    // (a cell and the direction out of the shape) the path may use any one of. Without a
    // chosen side: the middle of every side that is free. With a side and an anchor: the
    // first free anchor on that side. With a side alone: its middle, or when that is taken
    // each free outer anchor as a choice of its own, the one nearer the other shape first.
    let joins = |g: &Grid,
                 n: &Node,
                 other: &Node,
                 side: Option<(Side, Option<usize>)>|
     -> Vec<Vec<(usize, usize)>> {
        let free = |s: Side, anchor: Option<usize>| -> Vec<(usize, usize)> {
            attach_points(n, s, other, anchor)
                .into_iter()
                .filter(|&(x, y)| empty(g, &drawn.text, x, y))
                .map(|(x, y)| (y as usize * w + x as usize, s.out()))
                .collect()
        };
        match side {
            None => {
                let middles = SIDES.iter().filter_map(|&s| {
                    let (x, y) = attach_points(n, s, other, None)[0];
                    empty(g, &drawn.text, x, y).then(|| (y as usize * w + x as usize, s.out()))
                });
                vec![middles.collect()]
            }
            Some((s, None)) => {
                let (x, y) = attach_points(n, s, other, None)[0];
                let places = free(s, None);
                if empty(g, &drawn.text, x, y) {
                    vec![places[..1].to_vec()]
                } else {
                    places.into_iter().map(|place| vec![place]).collect()
                }
            }
            Some((s, anchor)) => vec![free(s, anchor).into_iter().take(1).collect()],
        }
    };
    let start_choices = joins(g, a, b, a_side);
    // The line arrives at its last cell travelling into the shape, or anywhere on the line
    // it joins.
    let mut joining = vec![false; w * h];
    let mut goal_choices = vec![Vec::new()];
    match join {
        Some((path, at_start)) => {
            // The straight stretch of that line next to the shape, up to its first corner.
            let mut cells = drawn.paths[path].clone();
            if !at_start {
                cells.reverse();
            }
            let level = cells.iter().all(|c| c.1 == cells[0].1)
                || cells.get(1).is_some_and(|c| c.1 == cells[0].1);
            let stretch = cells.iter().take_while(|c| {
                if level {
                    c.1 == cells[0].1
                } else {
                    c.0 == cells[0].0
                }
            });
            for &(x, y) in stretch {
                if arms(g.cells[y][x]).is_some_and(|a| a != 15) {
                    joining[y * w + x] = true;
                }
            }
        }
        None => goal_choices = joins(g, b, a, b_side),
    }
    let no_room = || {
        format!(
            "no room to draw the line {}: try another side, or a row or column further apart",
            edge.text
        )
    };
    let upright = |c: char| arms(c).is_some_and(|a| a & 3 != 0);
    // Dijkstra over (cell, direction of travel) from any of `starts` to any of `goals` (or
    // to the line it joins): what the path costs and the states along it.
    let search =
        |starts: &[(usize, usize)], goals: &[(usize, usize)]| -> Option<(u32, Vec<usize>)> {
            let g = &*g;
            let mut goal = vec![false; w * h * 4];
            for &(cell, out) in goals {
                goal[cell * 4 + (out ^ 1)] = true;
            }
            let mut is_start = vec![false; w * h];
            let mut dist = vec![u32::MAX; w * h * 4];
            let mut prev = vec![usize::MAX; w * h * 4];
            let mut heap = std::collections::BinaryHeap::new();
            for &(cell, out) in starts {
                is_start[cell] = true;
                dist[cell * 4 + out] = 0;
                heap.push(std::cmp::Reverse((0u32, cell * 4 + out)));
            }
            let mut found = None;
            while let Some(std::cmp::Reverse((cost, state))) = heap.pop() {
                if cost > dist[state] {
                    continue;
                }
                let (cell, dir) = (state / 4, state % 4);
                if goal[state] || joining[cell] {
                    found = Some(state);
                    break;
                }
                let (x, y) = (cell % w, cell / w);
                let crossing = g.cells[y][x] != ' ';
                for (next, step) in STEPS.iter().enumerate() {
                    // No turning back, no corner on another line, and straight out of a shape.
                    if next == dir ^ 1 || (next != dir && (crossing || is_start[cell])) {
                        continue;
                    }
                    let (nx, ny) = (x as isize + step.0, y as isize + step.1);
                    if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
                        continue;
                    }
                    let (nx, ny) = (nx as usize, ny as usize);
                    let to = ny * w + nx;
                    if solid[to] || drawn.text.contains(&(nx, ny)) {
                        continue;
                    }
                    let there = g.cells[ny][nx];
                    let mut step = match there {
                        _ if joining[to] => 1,
                        ' ' => 1,
                        '│' if next >= 2 => 1 + CROSS_COST,
                        '─' if next < 2 => 1 + CROSS_COST,
                        _ => continue,
                    };
                    if near[to] {
                        step += NEAR_COST;
                    }
                    if next < 2 && drawn.band.contains(&(nx, ny)) {
                        step += BAND_COST;
                    }
                    if next < 2
                        && !joining[to]
                        && ((nx > 0 && upright(g.cells[ny][nx - 1]))
                            || (nx + 1 < w && upright(g.cells[ny][nx + 1])))
                    {
                        step += BESIDE_COST;
                    }
                    if next != dir {
                        step += TURN_COST;
                    }
                    let state = to * 4 + next;
                    if cost + step < dist[state] {
                        dist[state] = cost + step;
                        prev[state] = cell * 4 + dir;
                        heap.push(std::cmp::Reverse((cost + step, state)));
                    }
                }
            }
            let last = found?;
            let mut states = vec![last];
            while prev[states[states.len() - 1]] != usize::MAX {
                states.push(prev[states[states.len() - 1]]);
            }
            states.reverse();
            Some((dist[last], states))
        };
    // Of the choices of anchor, the path that crosses the fewest lines, then the cheapest:
    // a line that would cross the one holding the middle goes round outside it instead.
    let mut best: Option<(usize, u32, Vec<usize>)> = None;
    for starts in &start_choices {
        for goals in &goal_choices {
            let Some((cost, states)) = search(starts, goals) else {
                continue;
            };
            let crossings = states
                .iter()
                .filter(|&&s| !joining[s / 4] && g.cells[s / 4 / w][s / 4 % w] != ' ')
                .count();
            if best.as_ref().is_none_or(|b| (crossings, cost) < (b.0, b.1)) {
                best = Some((crossings, cost, states));
            }
        }
    }
    let Some((_, _, states)) = best else {
        return Err(no_room());
    };
    let last = states[states.len() - 1];
    let path: Vec<(usize, usize)> = states.iter().map(|s| (s / 4 % w, s / 4 / w)).collect();
    // The direction out of each shape at its end of the path.
    let (out_a, out_b) = (states[0] % 4, (last % 4) ^ 1);

    let toward = |from: (usize, usize), to: (usize, usize)| -> u8 {
        if to.1 < from.1 {
            1
        } else if to.1 > from.1 {
            2
        } else if to.0 < from.0 {
            4
        } else {
            8
        }
    };
    for (i, &(x, y)) in path.iter().enumerate() {
        let back = match i {
            0 => 1 << (out_a ^ 1),
            _ => toward((x, y), path[i - 1]),
        };
        match path.get(i + 1) {
            Some(&next) => g.put(x, y, line_char(back | toward((x, y), next))),
            // Run into the line it joins: one more arm on that cell.
            None if join.is_some() => {
                let there = arms(g.cells[y][x]).unwrap_or(0);
                g.set(x, y, line_char(there | back));
            }
            None => g.put(x, y, line_char(back | (1 << (out_b ^ 1)))),
        }
    }
    // Arrow heads point into the shapes; a line that leaves the top or bottom outline row
    // of a box without one is joined to its corner.
    let finish = |g: &mut Grid, n: &Node, (x, y): (usize, usize), out: usize, headed: bool| {
        if headed {
            g.set(x, y, HEADS[out ^ 1]);
        } else if out >= 2 && n.is_rim(y) && n.shape != Shape::Diamond {
            let edge = if out == 2 { n.x } else { n.x + n.w - 1 };
            g.set(edge, y, if y == n.y { '┬' } else { '┴' });
        }
    };
    let index = drawn.paths.len();
    finish(g, a, path[0], out_a, a_head);
    drawn.ends.push((path[0], ai, a_head, index));
    if join.is_none() {
        finish(g, b, path[path.len() - 1], out_b, b_head);
        drawn.ends.push((path[path.len() - 1], bi, b_head, index));
    }

    if let Some(label) = &edge.label {
        // The label goes beside the line, as near its middle as there is room: beside a part
        // running up and down, above or under a part running across.
        let width = label.width() as isize;
        let clear = |g: &Grid, x0: isize, x1: isize, y: isize| {
            x0 >= 0
                && y >= 0
                && (y as usize) < h
                && (x0..=x1).all(|x| x as usize >= w || empty(g, &drawn.text, x, y))
        };
        let middle = path.len() / 2;
        let mut order: Vec<usize> = (0..path.len()).collect();
        order.sort_by_key(|&i| i.abs_diff(middle));
        let mut place = None;
        for i in order {
            let (x, y) = (path[i].0 as isize, path[i].1 as isize);
            let upright = [i.wrapping_sub(1), i + 1]
                .iter()
                .any(|&j| path.get(j).is_some_and(|p| p.0 as isize == x));
            // Beside an upright part the label goes on the side away from the shapes when
            // the line runs left of them both, so it reads as that line's and not its
            // neighbour's.
            let outside = (x as usize) < a.center().min(b.center());
            let spots = if upright && outside {
                [(x - 1 - width, y), (x + 2, y)]
            } else if upright {
                [(x + 2, y), (x - 1 - width, y)]
            } else {
                [(x - width / 2, y - 1), (x - width / 2, y + 1)]
            };
            if let Some(&spot) = spots
                .iter()
                .find(|&&(at, row)| clear(g, at - 1, at + width, row))
            {
                place = Some((spot, upright.then_some(i)));
                break;
            }
        }
        // Nowhere beside the line: out to the right of the drawing, level with its middle.
        let ((at, row), beside) =
            place.unwrap_or(((w as isize + 1, path[middle].1 as isize), None));
        let (at, row) = (at as usize, row as usize);
        g.text(at, row, label);
        let columns = at.saturating_sub(1)..=at + width as usize;
        drawn.text.extend(columns.clone().map(|x| (x, row)));
        // Beside an upright part: keep later lines out of the label's columns all the way
        // along that part.
        if let Some(i) = beside {
            let x = path[i].0;
            let run = |range: &mut dyn Iterator<Item = usize>| {
                range
                    .take_while(|&j| path[j].0 == x)
                    .last()
                    .map_or(row, |j| path[j].1)
            };
            let (y0, y1) = (run(&mut (0..i).rev()), run(&mut (i + 1..path.len())));
            for y in y0.min(y1)..=y0.max(y1) {
                drawn.band.extend(columns.clone().map(|x| (x, y)));
            }
        }
    }
    drawn.paths.push(path);
    Ok(())
}

// ----- trees --------------------------------------------------------------------------

#[derive(Debug)]
struct TreeNode {
    label: String,
    shape: Shape,
    /// How many leading dots: 0 for a root, one more than the parent for a child.
    depth: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Columns a child sits to the right of its parent.
const TREE_INDENT: usize = 5;
/// Column of the trunk down from a parent, from the parent's left edge.
const TREE_TRUNK: usize = 2;

fn parse_tree(source: &str) -> Result<Vec<TreeNode>, String> {
    let mut nodes: Vec<TreeNode> = Vec::new();
    let mut ids: HashMap<String, usize> = HashMap::new();
    for (number, raw) in source.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("diaType:") {
            continue;
        }
        let at = number + 1;
        let depth = line.chars().take_while(|&c| c == '.').count();
        let item = line[depth..].trim_start();
        if item.contains("-->")
            || item.contains("<--")
            || item.contains("<->")
            || item.contains("---")
        {
            return Err(format!(
                "line {at}: a tree has no lines: a child follows its parent with one more leading dot"
            ));
        }
        if nodes.is_empty() && depth > 0 {
            return Err(format!(
                "line {at}: the first shape is a root: no leading dots"
            ));
        }
        let above = nodes.last().map_or(0, |n| n.depth);
        if depth > above + 1 {
            return Err(format!(
                "line {at}: {depth} dots, but the shape above has {above}: one more dot per level"
            ));
        }
        let (id, label, shape) = parse_shape(item).ok_or_else(|| {
            format!("line {at}: '{item}' is not id[label], id(label) or id<label>")
        })?;
        if ids.contains_key(&id.to_lowercase()) {
            return Err(format!("line {at}: '{id}' is defined twice"));
        }
        ids.insert(id.to_lowercase(), nodes.len());
        nodes.push(TreeNode {
            label: label.trim().to_string(),
            shape,
            depth,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        });
    }
    if nodes.is_empty() {
        return Err("no shapes: add lines like id[label] and .child[label]".to_string());
    }
    Ok(nodes)
}

/// Shapes in order, each as tall as its label needs, children indented under their parent;
/// a blank row separates one root's tree from the next.
fn layout_tree(nodes: &mut [TreeNode]) {
    let mut y = 0;
    // Left edge of the current shape at each depth.
    let mut lefts: Vec<usize> = Vec::new();
    for (i, n) in nodes.iter_mut().enumerate() {
        n.w = shape_width(n.shape, &n.label);
        n.h = shape_height(&n.label);
        if i > 0 && n.depth == 0 {
            y += 1;
        }
        n.x = if n.depth == 0 {
            0
        } else {
            lefts[n.depth - 1] + TREE_INDENT
        };
        lefts.truncate(n.depth);
        lefts.push(n.x);
        n.y = y;
        y += n.h;
    }
}

fn draw_tree(nodes: &[TreeNode]) -> Vec<String> {
    let width = nodes.iter().map(|n| n.x + n.w).max().unwrap_or(0);
    let height = nodes.iter().map(|n| n.y + n.h).max().unwrap_or(0);
    let mut g = Grid::new(width, height);
    for n in nodes {
        draw_shape(&mut g, n.x, n.y, n.w, n.shape, &n.label);
    }
    for (i, n) in nodes.iter().enumerate() {
        // A trunk down from the parent, with an arm across to each child.
        let children: Vec<&TreeNode> = nodes[i + 1..]
            .iter()
            .take_while(|m| m.depth > n.depth)
            .filter(|m| m.depth == n.depth + 1)
            .collect();
        let Some(last) = children.last() else {
            continue;
        };
        let trunk = n.x + TREE_TRUNK;
        if n.shape != Shape::Diamond {
            g.put(trunk, n.y + n.h - 1, '┬');
        }
        for y in n.y + n.h..last.y + last.h / 2 {
            g.put(trunk, y, '│');
        }
        for child in &children {
            let y = child.y + child.h / 2;
            g.put(
                trunk,
                y,
                if std::ptr::eq(*child, *last) {
                    '└'
                } else {
                    '├'
                },
            );
            for x in trunk + 1..child.x {
                g.put(x, y, '─');
            }
        }
    }
    g.lines()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A diagram drawn as wide as it comes: no page to fit.
    fn render(source: &str) -> Result<Vec<String>, String> {
        super::render(source, None)
    }

    fn joined(lines: &[String]) -> String {
        lines.join("\n")
    }

    #[test]
    fn an_elbow_pointing_back_up_is_drawn_once() {
        // `c --> a` points up and skips a row: an elbow, and not a channel as well.
        let out = render("a[A],\n, b[B]\n, c[C]\nc --> a").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert_eq!(text.matches('▲').count(), 1, "one arrow head into A");
        assert!(!text.contains('◀'), "no second line into its side");
        assert!(out.iter().all(|l| l.width() <= 14), "no channel beside it");
    }

    #[test]
    fn a_side_whose_middle_is_taken_gives_the_anchor_that_crosses_nothing() {
        // `b(L) --> c` is shorter, drawn first, and takes the middle of the top of C. The
        // line from A names the top only: it takes the left anchor and runs outside, where
        // the right one, nearer A, would cross the line from B.
        let out = render(",a[A]\n,b[B]\nc[A wide box here],\nb(L) --> c\na(L) --> c(T)").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(!text.contains('┼'), "no line crosses another");
        assert!(
            text.contains("    ▼    ▼\n┌─────────────────┐"),
            "left and middle anchors"
        );
        // Told to use the right anchor, it does, crossing or not.
        let out = render(",a[A]\n,b[B]\nc[A wide box here],\nb(L) --> c\na(L) --> c(T:R)").unwrap();
        assert!(joined(&out).contains('┼'));
    }

    #[test]
    fn a_channel_passes_under_an_elbow_into_the_same_side() {
        // `c --> e` is an elbow into the middle of E's right side; `b --> e` comes down a
        // channel further out and enters at E's bottom corner, under the elbow's corner.
        let out = render("a[A], b[B]\n, c[C]\nd[D],\ne[E],\nb --> e\nc --> e").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(!text.contains('┼'), "no line crosses another");
        assert!(text.contains("│ E │◀─────┘    │\n└───┘◀──────────┘"));
    }

    #[test]
    fn three_lines_into_one_side_each_get_a_place() {
        // An elbow from F and channel lines from D and B, all into the right side of H: the
        // elbow takes the top corner, the nearer channel the middle, the outer the bottom.
        let source = "a[A], b[B]\nc[C], d[D]\ne[E], f[F]\ng[G],\nh[H],\nb --> h\nd --> h\nf --> h";
        let text = joined(&render(source).unwrap());
        println!("{text}");
        assert!(!text.contains('┼'), "no line crosses another");
        assert!(text.contains("┌───┐◀─────┘    │  │\n│ H │◀──────────┘  │\n└───┘◀─────────────┘"));
    }

    #[test]
    fn lines_with_sides_nest_and_share_an_anchor() {
        // Written longest first, drawn shortest first: none crosses another. Ids, sides and
        // anchors match whatever their case. Two lines into the same anchor join on the
        // stretch that enters the shape, so the outer one turns only twice.
        let src = "a(First)\nb(Second)\nc(Third)\nd(Forth)\n\na --> b\nb --> c\nc --> d\nc(R) --> b(R) | inner right\nd(R) --> a(R) | outer right\nd(L:M) --> a(L:T) | outer left\nc(l:b) --> A(L:t) | middle left\nc(L:T) --> B(L) | inner left";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        let want = [
            "           ┌─────────────┬──────────────▶╭───────╮",
            "           │             │               │ First │◀──────────────┐",
            "           │             │               ╰───────╯               │",
            "           │             │                   │                   │",
            "           │             │                   ▼                   │",
            "           │             │              ╭────────╮               │",
            "           │ middle left │            ┌▶│ Second │◀┐             │",
            "           │             │            │ ╰────────╯ │             │",
            "           │             │ inner left │      │     │ inner right │ outer right",
            "           │             │            │      ▼     │             │",
            "           │             │            └──┬───────╮ │             │",
            "           │             │               │ Third │─┘             │",
            "           │             └───────────────┴───────╯               │",
            "           │                                 │                   │",
            "           │                                 ▼                   │",
            "outer left │                             ╭───────╮               │",
            "           └─────────────────────────────│ Forth │───────────────┘",
            "                                         ╰───────╯",
        ];
        assert_eq!(text, want.join("\n"));
        assert!(!text.contains('┼'), "no line crosses another");
        assert!(
            render("a[A]\nA[Again]")
                .unwrap_err()
                .contains("defined twice")
        );
    }

    #[test]
    fn a_line_takes_the_side_it_is_told() {
        // Up the right-hand side instead of the default channel.
        let out =
            render("a[Alpha]\nb[Beta]\nc[Gamma]\na --> b --> c\nc(R) --> a(r) | again").unwrap();
        assert_eq!(
            joined(&out),
            "┌───────┐\n│ Alpha │◀┐\n└───────┘ │\n    │     │\n    ▼     │\n┌──────┐  │\n│ Beta │  │ again\n└──────┘  │\n    │     │\n    ▼     │\n┌───────┐ │\n│ Gamma │─┘\n└───────┘"
        );
        // Over and under a row, with room made above and below it.
        let out = render(
            "a[Alpha], b[Beta], c[Gamma]\na --> b --> c\na(T) --> c(T) | over\nc(B) --> a(B)",
        )
        .unwrap();
        assert_eq!(
            joined(&out),
            "               over\n    ┌────────────────────────┐\n    │                        ▼\n┌───────┐    ┌──────┐    ┌───────┐\n│ Alpha │───▶│ Beta │───▶│ Gamma │\n└───────┘    └──────┘    └───────┘\n    ▲                        │\n    └────────────────────────┘"
        );
        // Only one end told: the other takes the side that makes the shorter path.
        let out = render("a[A], b[B]\nc[C]\na(R) --> b").unwrap();
        assert_eq!(out[1], "│ A │───▶│ B │");
    }

    #[test]
    fn a_side_has_three_anchors() {
        let src = "a[One thing\\nand another\\nand more], b[Two]\nc[Three]\na(R:T) --> b(L)\na(B:L) --> c(T:L)\na(B:R) --> c(T:R)";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        // The top anchor of the right side is the outline row, joined to the corner.
        assert!(out[0].starts_with("┌─────────────┬──"), "{}", out[0]);
        // Left and right anchors of the bottom: a quarter of the way in from each end.
        let below = &out[5];
        let cols: Vec<usize> = below
            .chars()
            .enumerate()
            .filter(|&(_, c)| c == '│')
            .map(|(i, _)| i)
            .collect();
        assert_eq!(cols, [3, 11], "{below}");
        assert_eq!(text.matches('▼').count(), 2);
        assert_eq!(text.matches('▶').count(), 1);
        // A taken anchor gives way to the next: the default line already has the middle.
        let out = render("a[A]\nb[B]\nc[C]\na --> b\na(B:M) --> c(T) | skip").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(text.contains("skip") && text.matches('▼').count() == 2);
        // A line never runs through a shape, whatever side it was given.
        assert!(!text.contains("│ B ┼") && text.contains("│ B │"));
    }

    #[test]
    fn sides_and_anchors_are_checked() {
        let err = |src: &str| render(src).unwrap_err();
        assert_eq!(
            err("a[A]\nb[B]\na(X) --> b"),
            "line 3: side 'X' of 'a' is not T, B, L or R"
        );
        assert_eq!(
            err("a[A]\nb[B]\na(T:T) --> b"),
            "line 3: anchor 'T' on side T of 'a' is not L, M or R"
        );
        assert_eq!(
            err("a[A]\nb[B]\na --> b(l:r)"),
            "line 3: anchor 'R' on side L of 'b' is not T, M or B"
        );
        assert!(err("a[A]\nb[B]\na --> z(T)").contains("no shape named 'z'"));
    }

    #[test]
    fn two_boxes_in_a_column() {
        let out = render("one[One]\ntwo[Two]\none --> two").unwrap();
        assert_eq!(
            joined(&out),
            "┌─────┐\n│ One │\n└─────┘\n   │\n   ▼\n┌─────┐\n│ Two │\n└─────┘"
        );
    }

    #[test]
    fn the_pet_store() {
        let src = "diaType: flowchart\nstart(Start)\na[Go to the pet store]\nb<Cats or dogs?>\nc[Buy a cat], d[Buy a dog]\nend(End)\n\nstart --> a --> b\nb --> c | Cats\nb --> d | Dogs\nc --> end\nd --> end\n";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(text.contains("╭───────╮"), "pill");
        assert!(text.contains("⟨"), "diamond");
        assert!(
            text.contains("┬") && text.contains("┴"),
            "fan out and merge buses"
        );
        assert!(
            text.contains("│ Cats") || text.contains("│  Cats"),
            "label on the branch"
        );
        assert_eq!(text.matches('▼').count(), 5, "one arrow head per line");
        assert!(out.iter().all(|l| l.width() <= 60));
    }

    #[test]
    fn arrows_lines_and_side_channels() {
        let src = "a[A]\nb[B]\nc[C]\na <-> b\nb --- c\na --> c | later";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(text.contains('▲') && text.contains('▼'), "two-way arrow");
        assert!(
            text.contains("┐") && text.contains("◀"),
            "side channel with an arrow head"
        );
        assert!(text.contains("later"));
        let side_rows: Vec<&str> = out
            .iter()
            .map(|s| s.as_str())
            .filter(|l| l.ends_with('┐') || l.contains("┘"))
            .collect();
        assert!(!side_rows.is_empty());
    }

    #[test]
    fn a_comma_inside_a_shape_belongs_to_its_label() {
        let out = render("a[Hello, world], b(Yes, no), c<Go, stop?>\n,, d[Done]").unwrap();
        let text = joined(&out);
        assert!(text.contains("Hello, world"));
        assert!(text.contains("Yes, no"));
        assert!(text.contains("Go, stop?"));
        assert_eq!(
            split_shapes("a[Hello, world], b(Yes, no),, c<Go, stop?>"),
            ["a[Hello, world]", "b(Yes, no)", "", "c<Go, stop?>"]
        );
        // An unclosed bracket still reads as one item and is reported.
        assert!(
            render("a[Hello, world")
                .unwrap_err()
                .contains("is not id[label]")
        );
    }

    #[test]
    fn a_label_breaks_over_lines_at_backslash_n() {
        let out = render("a[Go to the\\npet store]\nb<Cats or\\ndogs?>, s[Side]\na --> b\nb --- s")
            .unwrap();
        let text = joined(&out);
        // Each line of the label on its own row, the shape as wide as the widest line.
        assert!(text.contains("│ Go to the │\n"));
        assert!(text.contains("│ pet store │\n"));
        // A diamond keeps its pointed sides on every label row.
        assert!(text.contains("⟨  Cats or  ⟩"));
        assert!(text.contains("⟨   dogs?   ⟩────│ Side │"));
        let tree =
            render("diaType: tree\nroot(Live\\nGame State)\n.a[Hit\\nPoints]\n.b[Mana]").unwrap();
        let text = joined(&tree);
        assert!(text.contains("│    Live    │\n"));
        assert!(text.contains("│ Game State │\n"));
        assert!(text.contains("├──│ Points │"));
        assert!(text.contains("└──│ Mana │"));
        // A label of only breaks is still empty.
        assert!(render("a[\\n]").unwrap_err().contains("is not id[label]"));
    }

    #[test]
    fn errors_are_explained() {
        assert!(
            render("a[A]\na --> zz")
                .unwrap_err()
                .contains("no shape named 'zz'")
        );
        assert!(
            render("diaType: pie\na[A]")
                .unwrap_err()
                .contains("unknown diaType")
        );
        assert!(
            render("a[A]\nb[B]\na --> b ==> a")
                .unwrap_err()
                .contains("not one of")
        );
        assert!(render("hello").unwrap_err().contains("is not id[label]"));
        assert!(render("a[A], b[B]\na -- b").is_err());
        assert!(
            render("diaType: tree\n.a[A]")
                .unwrap_err()
                .contains("the first shape is a root")
        );
        assert!(
            render("diaType: tree\na[A]\n...b[B]")
                .unwrap_err()
                .contains("one more dot per level")
        );
        assert!(
            render("diaType: tree\na[A]\nb[B]\na --> b")
                .unwrap_err()
                .contains("a tree has no lines")
        );
    }

    #[test]
    fn side_lines_take_both_sides_and_nest() {
        // A decision ladder: the long line goes right, the one it would cross goes left, the
        // short one nests inside; nothing crosses and no two lines share a point.
        let src = "a(Start)\nb<Gates?>\nc[Step]\nd<Scan?>\ne[Divert]\nf[Chores]\ng(Advance)\na --> b\nb --> c | ok\nb --> d | blocked\nd --> e | found\nd --> f | none\nc --> g";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(!text.contains('┼'), "no crossings");
        assert!(
            text.contains("┌──") && text.contains("▶⟨"),
            "a line down the left"
        );
        assert!(text.contains("blocked") && text.contains("none"));
        let chores = out.iter().position(|l| l.contains("Chores")).unwrap();
        let advance = out.iter().position(|l| l.contains("Advance")).unwrap();
        assert!(
            out[chores].contains("│◀──┘") && out[advance].contains("│◀────────┘"),
            "both arrive from the right, the inner line nested"
        );

        // Fan-outs from one shape share a bus of junctions; a line leaving a shape where
        // another arrives takes the other side.
        let out = render("a[A]\nb[B]\nc[C]\nd[D]\ne[E]\na --> b --> c --> d --> e\na --> c | ac\na --> d | ad\na --> e\nc --> e | ce").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(text.contains("│ A │──┬────┬────┐"));
        assert!(text.contains("┌──│ C │◀─┘") && text.contains("└─▶│ E │"));
        assert!(!text.contains('┼'));

        // Opposite lines between the same two shapes: the leaving end moves to the corner.
        let out = render("a[A]\nb[B]\nc[C]\na --> b --> c\na --> c\nc --> a | back").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(text.contains("┌─▶│ A │──┐") && text.contains("└──│ C │◀─┘"));
    }

    #[test]
    fn a_tree_hangs_children_under_their_parent() {
        let src = "diaType: tree\nr1(Root 1)\n.g1[Parent]\n..c1[Kid 1]\n..c2<Kid 2?>\n.g2[Aunt]\nr2(Root 2)\n.x[Only]";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        assert_eq!(
            out,
            vec![
                "╭────────╮",
                "│ Root 1 │",
                "╰─┬──────╯",
                "  │  ┌────────┐",
                "  ├──│ Parent │",
                "  │  └─┬──────┘",
                "  │    │  ┌───────┐",
                "  │    ├──│ Kid 1 │",
                "  │    │  └───────┘",
                "  │    │   ╱‾‾‾‾‾‾‾‾╲",
                "  │    └──⟨  Kid 2?  ⟩",
                "  │        ╲________╱",
                "  │  ┌──────┐",
                "  └──│ Aunt │",
                "     └──────┘",
                "",
                "╭────────╮",
                "│ Root 2 │",
                "╰─┬──────╯",
                "  │  ┌──────┐",
                "  └──│ Only │",
                "     └──────┘",
            ]
        );
    }

    #[test]
    fn shapes_in_a_column_line_up() {
        let out = render("a[A], b[A much longer label]\nc[C], d[D]\na --> c\nb --> d").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(
            !text.contains('┬') && !text.contains('┴'),
            "straight lines, no buses"
        );
        assert_eq!(text.matches('▼').count(), 2);
        // The lone shape of a one-shape row is centred over both columns.
        let out = render("a[A], b[B]\nc[Centre]\na --> c\nb --> c").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(
            text.contains("└") && text.contains("┘") && text.contains("┬"),
            "merge bus"
        );
    }

    #[test]
    fn single_shapes_share_one_centre_and_back_edges_go_sideways() {
        let out = render("a[X], b[Y]\nc[Some odd]\nd[Even ln]\nz(End)\nc --> d --> z").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(
            !text.contains('┬') && !text.contains('┴'),
            "no bus between centred shapes"
        );
        let arrow_columns: Vec<usize> = out
            .iter()
            .filter_map(|l| l.chars().position(|c| c == '▼'))
            .collect();
        assert_eq!(
            arrow_columns,
            vec![arrow_columns[0]; 2],
            "arrows share one column"
        );

        let out = render("a[A], b[B]\nc<Choice?>\na --> c\nc --> b | back").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(text.contains("◀"), "the back edge enters B from the side");
        assert!(text.contains("│ back") || text.contains("back"));
        assert_eq!(
            text.matches('▲').count(),
            0,
            "no upward head on a shared bus"
        );
    }

    #[test]
    fn empty_slots_pick_the_column() {
        let out = render("a[A], b[B], c[C]\n,, z(End)\n, y[Y]\nc --> z\nz --> y").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert_eq!(out[0].matches('┌').count(), 3, "three columns");
        let arrow_col = out[4].chars().position(|c| c == '▼').unwrap();
        let c_col = out[1].chars().position(|c| c == 'C').unwrap();
        assert_eq!(arrow_col, c_col, "End sits straight under C");
        assert!(text.contains("┘"), "z --> y crosses columns through a bus");
    }

    #[test]
    fn same_row_neighbours_join_horizontally() {
        let out = render("a[A], b[B]\na --> b").unwrap();
        assert_eq!(out[1], "│ A │───▶│ B │");
        // A label widens the gap so it fits above the line, and the columns below follow.
        let out =
            render("a[A], b[B]\nc[C], d[D]\na --> b | a long label\na --> c\nb --> d").unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(
            out[0].contains("┌───┐ a long label ┌───┐"),
            "label centred in the widened gap"
        );
        assert!(out[1].contains("│ A │─────────────▶│ B │"));
        assert!(!text.contains('┬'), "the columns still line up");
    }

    #[test]
    fn a_skipping_line_runs_straight_through_an_empty_column() {
        // The "No" line from the diamond skips the row holding only the pill, whose empty
        // slot leaves the column free: it goes straight down instead of round the side.
        let src = "a<Need affinity?>, b<Gift given?>, c[Give a gift]\n, d(Grind)\ne<Wear an item?>, f<In the bag?>, g[Equip]\na --> b | Yes\nb --> c | No\nb --> d | Yes\na --> e | No\ne --> f | Yes\nf --> g | Yes";
        let out = render(src).unwrap();
        let text = joined(&out);
        println!("{text}");
        assert_eq!(
            &out[3..12],
            &[
                "          │                      │",
                "          │                      │ Yes",
                "          │                      ▼",
                "          │                  ╭───────╮",
                "          │                  │ Grind │",
                "          │                  ╰───────╯",
                "          │",
                "          │ No",
                "          ▼",
            ]
        );
        // Nothing left of the shapes or beyond the widest row: no line goes round.
        assert!(
            out.iter()
                .all(|l| l.is_empty() || l.starts_with(' ') || l.starts_with('⟨'))
        );
        assert!(out.iter().all(|l| l.width() <= out[0].width()), "{text}");
        // Grind spread over the whole row blocks the column: the line goes down the left
        // margin, touching no shape.
        let out = render(&src.replace(", d(Grind)", "d(Grind)")).unwrap();
        let text = joined(&out);
        println!("{text}");
        assert!(
            out[1].starts_with("    ┌──⟨  Need affinity?  ⟩"),
            "{}",
            out[1]
        );
        assert!(text.contains("\n No │"), "label beside the channel");
        let wear = out
            .iter()
            .position(|l| l.contains("Wear an item?"))
            .unwrap();
        assert!(
            out[wear].starts_with("    └──▶⟨  Wear an item?  ⟩"),
            "{}",
            out[wear]
        );
    }

    #[test]
    fn lines_never_cross_a_shape() {
        // From the right column to the left column two rows down: the only gap reachable
        // from both ends without crossing a shape is the one between the columns, which
        // widens to hold the channel and its label. The arm leaves Act 1's bottom corner
        // because "yes" arrives at the side it would otherwise use.
        let src = "a<Q1?>, b[Act 1]\nc<Q2?>, d[Act 2]\ne<Q3?>, f[Act 3]\na --> b | yes\na --> c | no\nb --> e | wide\nc --> d\nc --> e\ne --> f";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            out,
            vec![
                " ╱‾‾‾‾‾╲  yes          ┌───────┐",
                "⟨  Q1?  ⟩─────────────▶│ Act 1 │",
                " ╲_____╱        ┌──────┴───────┘",
                "    │           │",
                "    │ no        │",
                "    ▼           │",
                " ╱‾‾‾‾‾╲        │ wide ┌───────┐",
                "⟨  Q2?  ⟩───────┼─────▶│ Act 2 │",
                " ╲_____╱        │      └───────┘",
                "    │           │",
                "    ▼           │",
                " ╱‾‾‾‾‾╲◀───────┘      ┌───────┐",
                "⟨  Q3?  ⟩─────────────▶│ Act 3 │",
                " ╲_____╱               └───────┘",
            ]
        );
    }

    #[test]
    fn a_line_along_a_row_that_skips_a_shape_loops_under_it() {
        let out = render("a[A], b[B], c[C]\na --> c | over").unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            out,
            vec![
                "┌───┐    ┌───┐    ┌───┐",
                "│ A │    │ B │    │ C │",
                "└───┘    └───┘    └───┘",
                "  │ over            ▲",
                "  └─────────────────┘",
            ]
        );
        // With a row below, the loop shares a bus with the lines going down.
        let out = render("a[A], b[B], c[C]\nd[D]\na --> c\na --> d\nc --> d").unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[3..7],
            &[
                "  │                 ▲",
                "  └────────┬────────┘",
                "           │",
                "           ▼",
            ]
        );
    }

    #[test]
    fn a_skipping_line_takes_an_elbow_into_a_shape_in_another_column() {
        // "No" skips two rows whose first column is empty: it drops straight down that
        // column and turns into the side of the diamond in the next column, its label where
        // the "Yes" beside it sits.
        let src = "a<Shop nearby?>, b<Known?>\n, c<Short?>\n, d<Monster?>\na --> b | Yes\nb --> c | Yes\nc --> d | No\na --> d | No";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            out,
            vec![
                " ╱‾‾‾‾‾‾‾‾‾‾‾‾‾‾╲  Yes   ╱‾‾‾‾‾‾‾‾╲",
                "⟨  Shop nearby?  ⟩─────▶⟨  Known?  ⟩",
                " ╲______________╱        ╲________╱",
                "         │                    │",
                "         │ No                 │ Yes",
                "         │                    ▼",
                "         │               ╱‾‾‾‾‾‾‾‾╲",
                "         │              ⟨  Short?  ⟩",
                "         │               ╲________╱",
                "         │                    │",
                "         │                    │ No",
                "         │                    ▼",
                "         │              ╱‾‾‾‾‾‾‾‾‾‾╲",
                "         └────────────▶⟨  Monster?  ⟩",
                "                        ╲__________╱",
            ]
        );
        // The mirror image turns left into the shape's right side.
        let out =
            render("a<A?>, b<B?>\nc<C?>,\nd<D?>,\nb --> a | Yes\na --> c\nc --> d\nb --> d | No")
                .unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[9..13],
            &[
                "    │            │",
                "    ▼            │",
                " ╱‾‾‾‾╲          │",
                "⟨  D?  ⟩◀────────┘"
            ]
        );
        // A shape in the column on the lower row leaves no room for the arm: the line takes
        // a channel between the columns instead.
        let out =
            render("a<A?>, b<B?>\n, c<C?>\ne[E], d<D?>\na --> b\nb --> c\nc --> d\na --> d | No")
                .unwrap();
        println!("{}", joined(&out));
        assert_eq!(out[2], " ╲____╱───┐     ╲____╱");
        assert_eq!(out[11], "  │ E │   └───▶⟨  D?  ⟩");
        // Two skipping lines from one shape share its column: a trunk with a branch to each,
        // and each label over its own branch.
        let out = render("a<A?>, b<B?>\n, c<C?>\n, d<D?>\n, f<F?>\na --> b\nb --> c\nc --> d\nd --> f\na --> d | one\na --> f | two")
            .unwrap();
        println!("{}", joined(&out));
        assert_eq!(out[1], "⟨  A?  ⟩───▶⟨  B?  ⟩");
        assert_eq!(
            &out[9..17],
            &[
                "    │           ▼",
                "    │ one    ╱‾‾‾‾╲",
                "    ├──────▶⟨  D?  ⟩",
                "    │        ╲____╱",
                "    │           │",
                "    │           ▼",
                "    │ two    ╱‾‾‾‾╲",
                "    └──────▶⟨  F?  ⟩",
            ]
        );
    }

    #[test]
    fn several_lines_out_of_one_shape_branch_off_a_trunk() {
        // A case statement: the shapes it leads to are stacked in the next column, and the
        // column under the question is empty. One trunk runs down it with a branch into the
        // side of each shape, the one on the very next row included, and each label sits
        // over its own branch.
        let src = "q<Which?>, o[Other]\n,a[One]\n,b[Two]\n,c[Three]\nq --> o | zero\nq --> a | one\nq --> b | two\nq --> c";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            out,
            vec![
                " ╱‾‾‾‾‾‾‾‾╲  zero ┌───────┐",
                "⟨  Which?  ⟩─────▶│ Other │",
                " ╲________╱       └───────┘",
                "      │",
                "      │",
                "      │ one        ┌─────┐",
                "      ├───────────▶│ One │",
                "      │            └─────┘",
                "      │",
                "      │",
                "      │ two        ┌─────┐",
                "      ├───────────▶│ Two │",
                "      │            └─────┘",
                "      │",
                "      │",
                "      │           ┌───────┐",
                "      └──────────▶│ Three │",
                "                  └───────┘",
            ]
        );
        // Branches leave the trunk to both sides; the labels of those running left end at
        // the trunk.
        let src = ",q<Which?>,\na[Left one],,b[Right one]\nc[Left two],,\n,,d[Right two]\nq --> a | la\nq --> b | rb\nq --> c | lc\nq --> d";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[3..],
            &[
                "                      │",
                "                      │",
                "┌──────────┐       la │ rb      ┌───────────┐",
                "│ Left one │◀─────────┼────────▶│ Right one │",
                "└──────────┘          │         └───────────┘",
                "                      │",
                "                      │",
                "┌──────────┐       lc │",
                "│ Left two │◀─────────┤",
                "└──────────┘          │",
                "                      │",
                "                      │",
                "                      │         ┌───────────┐",
                "                      └────────▶│ Right two │",
                "                                └───────────┘",
            ]
        );
        // A fork to the very next row alone is no tree: it stays on its bus.
        let out = render(",q<Which?>,\na[Left],,b[Right]\nq --> a | l\nq --> b | r").unwrap();
        println!("{}", joined(&out));
        assert_eq!(out[4], "    ┌─────────────┴─────────────┐");
        assert_eq!(out[6], "    ▼                           ▼");
    }

    #[test]
    fn a_trunk_runs_on_into_the_shape_under_it() {
        // The last case sits straight under the question: the trunk carries on into it, and
        // its label sits beside the trunk above the arrow head.
        let src =
            "q<Which?>,\n,a[One]\n,b[Two]\nz(Otherwise),\nq --> a | 1\nq --> b | 2\nq --> z | else";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            out,
            vec![
                " ╱‾‾‾‾‾‾‾‾╲",
                "⟨  Which?  ⟩",
                " ╲________╱",
                "      │",
                "      │",
                "      │ 1        ┌─────┐",
                "      ├─────────▶│ One │",
                "      │          └─────┘",
                "      │",
                "      │",
                "      │ 2        ┌─────┐",
                "      ├─────────▶│ Two │",
                "      │          └─────┘",
                "      │",
                "      │ else",
                "      ▼",
                "╭───────────╮",
                "│ Otherwise │",
                "╰───────────╯",
            ]
        );
        // One line to the next row and one straight down are tree enough: no bus, and no
        // channel round the outside for the line down.
        let out =
            render("q<Met?>,\n,a<Lift?>\n,b[Ex]\nz<Seen?>,\nq --> a | No\nq --> z | Yes\na --> b")
                .unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[3..8],
            &[
                "     │",
                "     │",
                "     │ No       ╱‾‾‾‾‾‾‾╲",
                "     ├────────▶⟨  Lift?  ⟩",
                "     │          ╲_______╱",
            ]
        );
        assert_eq!(&out[13..16], &["     │", "     │ Yes", "     ▼"]);
    }

    #[test]
    fn a_line_back_to_the_root_leaves_the_tree_standing() {
        // "retry" returns from the first case to the question on the row above it. It goes
        // round by a channel, so it is no bus across the trunk.
        let src = "q<Which?>,\n,a[One]\n,b[Two]\nq --> a | 1\nq --> b | 2\na --> q | retry";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            out,
            vec![
                " ╱‾‾‾‾‾‾‾‾╲",
                "⟨  Which?  ⟩◀────────────┐",
                " ╲________╱              │",
                "      │                  │",
                "      │                  │ retry",
                "      │                  │",
                "      │ 1       ┌─────┐  │",
                "      ├────────▶│ One │──┘",
                "      │         └─────┘",
                "      │",
                "      │",
                "      │ 2       ┌─────┐",
                "      └────────▶│ Two │",
                "                └─────┘",
            ]
        );
    }

    #[test]
    fn a_branch_label_has_room_beside_the_trunk() {
        // The gap widens until the longest label ends a space short of its shape.
        let out =
            render("q<Q?>,\n,a[One]\n,b[Two]\nq --> a | A rather long label\nq --> b | Short")
                .unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[5..],
            &[
                "    │ A rather long label ┌─────┐",
                "    ├────────────────────▶│ One │",
                "    │                     └─────┘",
                "    │",
                "    │",
                "    │ Short               ┌─────┐",
                "    └────────────────────▶│ Two │",
                "                          └─────┘",
            ]
        );
        // The mirror image.
        let out =
            render(",q<Q?>\na[One],\nb[Two],\nq --> a | A rather long label\nq --> b | Short")
                .unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[5..],
            &[
                "┌─────┐ A rather long label │",
                "│ One │◀────────────────────┤",
                "└─────┘                     │",
                "                            │",
                "                            │",
                "┌─────┐               Short │",
                "│ Two │◀────────────────────┘",
                "└─────┘",
            ]
        );
    }

    #[test]
    fn lines_back_up_keep_off_the_trunk_of_lines_down() {
        // Lines that all point back up into the shape make a tree of their own.
        let out = render("q<Loop?>,\n,a[One]\n,b[Two]\na --> q\nb --> q | again").unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[3..],
            &[
                "     ▲",
                "     │",
                "     │",
                "     │         ┌─────┐",
                "     ├─────────│ One │",
                "     │         └─────┘",
                "     │",
                "     │",
                "     │ again   ┌─────┐",
                "     └─────────│ Two │",
                "               └─────┘",
            ]
        );
        // An arrow head up into the shape would say every branch returns: the line back
        // goes round by a channel, wherever it is written.
        let out = render(
            "q<Loop?>,\n,a[One]\n,b[Two]\n,c[Three]\nc --> q | back\nq --> a | go\nq --> b | on",
        )
        .unwrap();
        println!("{}", joined(&out));
        assert_eq!(out[1], "⟨  Loop?  ⟩◀──────────────┐");
        assert_eq!(out[6], "     ├─────────▶│ One │   │");
        assert_eq!(out[11], "     └─────────▶│ Two │   │");
        assert_eq!(out[16], "               │ Three │──┘");
    }

    #[test]
    fn a_channel_across_a_tree_keeps_clear_of_its_labels() {
        // "Jump" has no way from Top to Zed but across the branches. Its channel runs past
        // the labels of the branches, and its own label moves off the branch it would land
        // on.
        let src = "j[J],t[Top],k[K]\nq<Which?>,,\n,,a[One]\n,,b[Two]\nm[M],z[Zed],n[N]\nj --> q\nt --> k\nq --> a | Alpha branch label\nq --> b | Beta\nt --> z | Jump";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[9..17],
            &[
                "      │                      │",
                "      │ Alpha branch label   │ Jump            ┌─────┐",
                "      ├──────────────────────┼────────────────▶│ One │",
                "      │                      │                 └─────┘",
                "      │                      │",
                "      │                      │",
                "      │ Beta                 │                 ┌─────┐",
                "      └──────────────────────┼────────────────▶│ Two │",
            ]
        );
        // The mirror image: the labels end at the trunk, right of the channel.
        let src = "k[K],t[Top],j[J]\n,,q<Which?>\na[One],,\nb[Two],,\nn[N],z[Zed],m[M]\nj --> q\nk --> t\nq --> a | Alpha branch label\nq --> b | Beta\nt --> z | Jump";
        let out = render(src).unwrap();
        println!("{}", joined(&out));
        assert_eq!(
            &out[9..17],
            &[
                "                    │                          │",
                "┌─────┐             │ Jump  Alpha branch label │",
                "│ One │◀────────────┼──────────────────────────┤",
                "└─────┘             │                          │",
                "                    │                          │",
                "                    │                          │",
                "┌─────┐             │                     Beta │",
                "│ Two │◀────────────┼──────────────────────────┘",
            ]
        );
    }

    /// A diagram drawn for a page `fit` columns wide.
    fn fitted(source: &str, fit: usize) -> String {
        joined(&super::render(source, Some(fit)).unwrap())
    }

    #[test]
    fn a_diagram_wider_than_the_page_wraps_its_labels() {
        let src = "\
a[Take the long road round the lake], b[Wait at the gate until the bell has rung]
a --> b";
        let plain = joined(&render(src).unwrap());
        assert_eq!(
            plain,
            "\
┌───────────────────────────────────┐    ┌──────────────────────────────────────────┐
│ Take the long road round the lake │───▶│ Wait at the gate until the bell has rung │
└───────────────────────────────────┘    └──────────────────────────────────────────┘"
        );
        // A page it fits leaves it alone.
        assert_eq!(fitted(src, 85), plain);
        assert_eq!(fitted(src, 200), plain);
        // One column short, and the widest label breaks: into two lines of about one length.
        assert_eq!(
            fitted(src, 84),
            "                                         ┌────────────────────────┐
┌───────────────────────────────────┐    │ Wait at the gate until │
│ Take the long road round the lake │───▶│   the bell has rung    │
└───────────────────────────────────┘    └────────────────────────┘"
        );
        // A narrower page takes the other label too,
        assert_eq!(
            fitted(src, 60),
            "\
┌────────────────────┐    ┌────────────────────────┐
│ Take the long road │    │ Wait at the gate until │
│   round the lake   │───▶│   the bell has rung    │
└────────────────────┘    └────────────────────────┘"
        );
        // and one narrower still breaks them again: never more than the page needs.
        assert_eq!(
            fitted(src, 40),
            "\
┌───────────────┐    ┌────────────────┐
│ Take the long │    │  Wait at the   │
│  road round   │───▶│ gate until the │
│   the lake    │    │ bell has rung  │
└───────────────┘    └────────────────┘"
        );
    }

    #[test]
    fn a_label_is_never_wrapped_below_the_floor() {
        // Nothing fits ten columns: the labels stop at twelve, the narrowest they go.
        let src = "\
a[Take the long road round the lake], b[Wait at the gate until the bell has rung]
a --> b";
        let narrowest = "\
┌───────────┐    ┌─────────────┐
│ Take the  │    │ Wait at the │
│ long road │    │ gate until  │
│ round the │───▶│  the bell   │
│   lake    │    │  has rung   │
└───────────┘    └─────────────┘";
        assert_eq!(fitted(src, 10), narrowest);
        assert_eq!(fitted(src, 0), narrowest);
        // A word is never split: one longer than the floor sets the width of its shape.
        assert_eq!(
            fitted(
                "a[An extraordinarily long word is never split], b[Go]\na --> b",
                10
            ),
            "\
┌─────────────────┐
│       An        │
│ extraordinarily │    ┌────┐
│  long word is   │───▶│ Go │
│   never split   │    └────┘
└─────────────────┘"
        );
        // Labels that are short already are not touched, however narrow the page.
        let short = "a[One two], b[Three four]\na --> b";
        assert_eq!(fitted(short, 5), joined(&render(short).unwrap()));
    }

    #[test]
    fn a_written_break_stays_when_the_rest_wraps() {
        let src = "\
a[Stop\\nand read every one of these words slowly], b[Then go on to the next]
a --> b";
        assert_eq!(
            fitted(src, 60),
            "\
┌───────────────────────┐
│         Stop          │    ┌────────────────────────┐
│ and read every one of │───▶│ Then go on to the next │
│  these words slowly   │    └────────────────────────┘
└───────────────────────┘"
        );
    }

    #[test]
    fn wrapped_lines_are_evened_out() {
        assert_eq!(wrap("one two three four", 14), "one two\\nthree four");
        assert_eq!(wrap("one two three four", 18), "one two three four");
        assert_eq!(wrap("aaa bbb ccc ddd eee", 12), "aaa bbb ccc\\nddd eee");
        // Each written line is wrapped by itself, and one that fits is left as written.
        assert_eq!(
            wrap("a  b\\none two three four", 14),
            "a  b\\none two\\nthree four"
        );
        // A word wider than the limit is the width the others are filled to.
        assert_eq!(wrap("a bb ccccccccc dd e", 4), "a bb\\nccccccccc\\ndd e");
    }

    #[test]
    fn a_shape_across_several_columns_keeps_the_room_they_give_it() {
        let src = "\
t(A title that runs across both of the columns under it and is not held to their limit)
a[Take the long road round the lake], b[Wait at the gate until the bell has rung]
t --> a
t --> b";
        // The boxes wrap as they do alone; the title over them has both their columns.
        assert_eq!(
            fitted(src, 60),
            "  ╭──────────────────────────────────────────────╮
  │ A title that runs across both of the columns │
  │   under it and is not held to their limit    │
  ╰──────────────────────────────────────────────╯
                          │
           ┌──────────────┴────────────┐
           │                           │
           ▼                           ▼
┌────────────────────┐    ┌────────────────────────┐
│ Take the long road │    │ Wait at the gate until │
│   round the lake   │    │   the bell has rung    │
└────────────────────┘    └────────────────────────┘"
        );
    }

    #[test]
    fn a_tree_wraps_each_label_to_the_room_right_of_it() {
        let src = "\
diaType: tree
root[The root]
.kid[A child whose label is long enough to need wrapping on a narrow page]
..grand[A grandchild that sits further in and so has less room than its parent]";
        assert_eq!(
            fitted(src, 40),
            "\
┌──────────┐
│ The root │
└─┬────────┘
  │  ┌───────────────────────────┐
  │  │  A child whose label is   │
  └──│    long enough to need    │
     │ wrapping on a narrow page │
     └─┬─────────────────────────┘
       │  ┌───────────────────────────┐
       │  │  A grandchild that sits   │
       └──│   further in and so has   │
          │ less room than its parent │
          └───────────────────────────┘"
        );
        assert_eq!(fitted(src, 200), joined(&render(src).unwrap()));
    }

    #[test]
    fn a_label_along_a_row_has_room_across_an_empty_column() {
        // `a` and `b` are neighbours on their row with a column between them that only the
        // row under them uses: it and its gaps widen until the label fits between the two.
        let src = "\
a[One],,b[Two]
c[Three],d[4],e[Five]
a --> b | a label that is long";
        assert_eq!(
            joined(&render(src).unwrap()),
            " ┌─────┐  a label that is long  ┌─────┐
 │ One │───────────────────────▶│ Two │
 └─────┘                        └─────┘


┌───────┐             ┌───┐    ┌──────┐
│ Three │             │ 4 │    │ Five │
└───────┘             └───┘    └──────┘"
        );
    }
}
