# Getting started

## Pages

A page is a `.md` file. Its **title** is the `# Heading` on the first line of the file, and the
file name is a slug: this page is `getting-started.md` but shows as "Getting started".

Folders group pages. The tree on the left mirrors the folder structure, and the breadcrumbs
above the page show where it lives. Give a folder an `index.md` and it stands for the folder:
opening the folder shows it, and a link to the folder opens it too: [[/notes]]. A file named
after its folder, inside it (`notes/notes.md`) or beside it (`notes.md` next to `notes/`), does
the same job when the folder has no `index.md`. That last layout is the one wikiBits makes:
give the page `notes.md` a child and it creates `notes/` beside it, leaving `notes.md` alone.

## Links

Link to another page with double brackets and its path from the wiki root, without the
`.md` extension:

```markdown
[[notes/markdown-cheatsheet]]
[[notes/markdown-cheatsheet|the cheatsheet]]
```

The first form shows the page's title: [[notes/markdown-cheatsheet]]. The second shows your
own text: [[notes/markdown-cheatsheet|the cheatsheet]]. A link to a page that does not exist
yet looks like this: [[notes/not-written-yet]] — press `Enter` on it and wikiBits offers to
create the page.

Ordinary Markdown links work too, both to pages ([the home page](index.md)) and to the web
([ratatui](https://ratatui.rs)). The **Related** column on the right lists this page's
headings, the pages it links to, and the pages that link here.

## Images

Images render inline, scaled down to fit the page. Select one with `n`/`p` (or click it) and
press `Enter` to see it full size:

![A calculator app, as an example image](assets/calcbits.png)

An image is shown at its own size. Ask for another after its path: `=50%` of its own size,
`=300x` pixels wide, `=x200` pixels tall, or `=300x200` to stretch it to that shape:

![The same picture at a quarter of its size](assets/calcbits.png =25%)

`![caption|25%](picture.png)` and `<img src="picture.png" width="25%">` do the same.

A link to an image file opens it the same way, without drawing it on the page:
[[assets/calcbits.png|the same picture, as a link]].

## Hidden content

A page can hide part of itself until it is asked for. Click the line below, or select it with
`n`/`p` and press `Enter`:

<details>
<summary>What the calculator looks like</summary>

![A calculator app](assets/calcbits.png =25%)

Anything can go in here: text, lists, tables, pictures.

</details>

Words in a line hide between doubled pipes: the answer is ||forty-two||. `z` shows everything
hidden on the page, and hides it again.

## Editing

`e` opens the page's Markdown in a plain editor: type, `Shift`+arrows to select, `Ctrl-C/X/V`,
`Ctrl-Z/Y`, `[[` suggests pages (`[[#` the sections of this page, `[[page#` those of another), `Ctrl-P` inserts an image, `Ctrl-S` saves. `N` creates a page,
`C` a child of the current page, `R` renames, `D` deletes (to `.trash/`).

## Keys

| Key | Action |
|-----|--------|
| `Tab` | move between the three columns |
| `[` / `]` | put away or bring back the left / right column, for a wide table or diagram |
| `j` / `k` | move or scroll |
| `n` / `p` | select the next / previous link, image, task or hidden part |
| `Enter` | open the selected page, link or image; tick a task; show a hidden part |
| `z` | show everything the page hides / hide it again |
| `b` / `f` | back / forward |
| `/` | find in this page |
| `o` | go to a page by its path or title |
| `s` | search the whole wiki |
| `e` | edit this page |
| `?` | all keys |
