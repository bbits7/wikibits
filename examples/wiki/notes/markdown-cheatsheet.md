# Markdown cheatsheet

A tour of what wikiBits renders.

## Text

Headings: `#` and `##` draw as a full-width band, `###` and deeper are underlined.

Plain, *emphasis*, **strong**, ~~struck~~ and `inline code`. A long paragraph wraps at the
column width, keeping words whole.

A `<br>` or a literal `\n` breaks the line<br>like this,\nor this.

`<mark>` and `</mark>` around text <mark>highlight it in yellow</mark>, in a paragraph, a list
item, a heading or a table cell.

## Lists

- Bullets
- With nesting
  - Like this
  - And this
- Back out (a blank line separates this from the nested items above)

1. Numbered
2. Lists
3. Count up

- [x] A finished task
- [ ] An open task — select it with `n` and press `x` to tick it

## Links to a place on a page

`[[getting-started#Keys]]` opens a page at a heading (its text, or its slug `#keys`), and
`[[#Table]]` jumps within this page. A hidden `{#name}` anchor marks a line without drawing
anything: this paragraph carries one {#anchor-demo}, so `[[notes/markdown-cheatsheet#anchor-demo]]`
lands here even though it has no heading. {#shown-demo|An anchor with text} draws its text
and can be linked to as `#shown-demo`.

## Quote

> Wikis are the original hypertext for people who just want to write.

## Code

```rust
fn main() {
    println!("hello, wiki");
}
```

## Table

| Column | Meaning |
|--------|---------|
| Pages | the folder tree |
| Related | outline, links and backlinks |
| Breaks | `<br>` or `\n` start<br>a new line\nin a cell |

Colons in the row of dashes align a column: `:--` left (as plain `--` is), `:-:` centred,
`--:` right.

| Item | Status | Price |
|:-----|:------:|------:|
| Coffee beans | in stock | 18.50 |
| Filter papers | sold out | 4.25 |
| Grinder | in stock | 129.00 |

Cells can span: a cell holding only `^` joins the cell above it, one holding only `<` joins
the cell to its left, and a cell closed by a doubled pipe (`||`) runs on into the next column.

| Day | Morning | Afternoon |
|-----|---------|-----------|
| Monday | Planning | Writing |
| ^ | Review of the week ||
| Tuesday | Workshop | < |

## Diagrams

A ```diaBits block draws a flowchart or a tree with box-drawing characters — no external tools:

```diaBits
diaType: flowchart
start(Start)
a[Go to the pet store]
b<Cats or dogs?>
c[Buy a cat], d[Buy a dog]
end(End)

start --> a --> b
b --> c | Cats
b --> d | Dogs
c --> end
d --> end
```

Each line of shapes is a row, top to bottom; shapes on one line share the row. The fullest
row sets the number of columns, each column is as wide as its widest shape, and every shape
is centred in its column (a row with fewer shapes spreads them over the columns), so shapes
stacked in a column line up. Empty slots pick a column instead: `,, z(End)` puts `z` in the
third column. `id[label]`
is a box, `id(label)` a rounded pill, `id<label>` a diamond; a label can hold commas
(`a[Hello, world]`) and breaks over lines at `\n` (`a[Go to the\npet store]`), making the
shape taller; a many-line diamond keeps its points on every row. A diagram that would be
wider than the page wraps the labels of its shapes by itself, at their spaces: only as far
as it takes to fit, never to lines shorter than 12 columns and never splitting a word, so a
`\n` is for a break you want wherever the page is wide (labels on lines do not wrap). Lines join ids with `-->`,
`<--`, `<->` or `---`, can be chained, and take a label after `|`. Lines between neighbouring
rows go straight down (fanning out and merging as needed). A line that skips rows runs
straight down too when its column is empty in between, or down its empty column and across
into the side of a shape in another column; otherwise it runs down a channel in a gap
between columns or beside the diagram, which widens to make room. A line never crosses a
shape: it only uses a gap it can reach along its rows, takes the gap where it crosses fewer
other lines, nests inside the longer lines around it, and shares a channel with lines it
shares no rows with. A line along a row that skips a shape loops under the row instead. A
line that leaves a shape on a side where another line arrives leaves from the shape's corner,
so the two never meet at one point. A block that does not parse shows its source with the
problem. A diagram wider than the page scrolls sideways (`h` / `l`, the arrows, or a sideways
wheel).

Several lines out of one shape that run down its empty column share it, like the branches
of a tree: one trunk down the column, on into the shape under it when a line goes there, and
a branch off it into the side of each shape beside it, each label over its own branch. A
line to the very next row joins the trunk as well, so a question whose answers are stacked
in the next column draws as a tree, with no bus and no channels:

```diaBits
q<Which one?>,
,a[The first]
,b[The second]
,c[The third]
z(None of them),

q --> a | One
q --> b | Two
q --> c | Three
q --> z | Otherwise
```

A line that points back up into the shape (`a --> q`) keeps off the trunk and goes round by
a channel; lines that all point back up into it make a tree of their own.

A line can be told where to leave and enter its shapes when the default route is not the one
you want. Put a side after the id, in brackets: `a(R) --> b(T)` leaves the right of `a` and
enters the top of `b`, with `T`, `B`, `L` or `R` for top, bottom, left or right. Each side
has three anchors, and `a(T:R) --> b(B:L)` picks one: `L`, `M` or `R` along the top and
bottom, `T`, `M` or `B` down the left and right; without one the line takes the middle.
Either end can be left plain (`a(R) --> b`) and takes whichever side makes the shorter line.

```diaBits
a(First)
b(Second)
c(Third)
d(Fourth)

a --> b --> c --> d
c(R) --> b(R) | inner right
d(R) --> a(R) | outer right
c(L:T) --> b(L) | inner left
c(L:B) --> a(L:T) | middle left
d(L) --> a(L:T) | outer left
```

These lines are drawn after the others, shortest first, each by the clear path with the
fewest corners, then the shortest: a longer line runs outside the shorter ones it spans, a
line crosses another only when going round would take more corners, and none runs through a
shape or a label. The diagram grows to give them room. Two lines told to use the same anchor
share it: the second runs straight into the stretch of the first that enters the shape, and
they reach it together (`outer left` and `middle left` above, each with two corners). An anchor that an ordinary line already uses gives way to the next
one on that side. Ids, sides and anchors are matched whatever their case: `A(l:t)` is
`a(L:T)`.

`diaType: tree` draws a tree instead: one shape per line, with leading dots saying how deep
it sits (one more than its parent), and the lines from a parent down and across to its
children drawn for you. Any number of roots (no dots) can follow each other:

```diaBits
diaType: tree
root(Live Game State)
.vitals[Hero Vitals]
..hp[Hit Points]
..mp[Mana]
.party[Party Roster]
.map[Map and Viewport]
```

A label can hold `[[links]]`, in either kind of diagram: `a[Go to [[pets/store]]]` shows the
page's title in the box, `b([[pets/store|the store]])` your own text, and a line's label can
link too (`a --> b | see [[pets/store]]`). The link is selectable and opens like any other,
counts as a link to that page (backlinks, the wiki report), and is rewritten when the page
is renamed.

---

Back to [[/]] or on to [[getting-started]].
