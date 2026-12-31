# Style guide for the web interface

The living version is the `/style` page of the interface, which shows every
token and building block below in light and dark. This page says what they
are for and the rules that keep the interface consistent.

## Principles

- **Compact.** A run of 96 samples fits on one screen. Text is 13 px,
  rows are tight, and long lists scroll inside their own box, never the
  page.
- **Bench scientists first.** Every page answers "is it done, is it all
  right, where are my results" in plain words. Details, such as logs,
  memory and commands, are one click away, not on top.
- **Colour means status.** Green done, blue running, red failed, amber
  needs attention, grey waiting or not run. Everything else is grey and
  near-black, so that one red square among 96 green ones is seen at once.
  Status colours also differ in lightness, and a state is never shown by
  colour alone: a badge says it in words, a square names it on hover and
  to screen readers.
- **Monospace for what a machine named:** sample names, step names, run
  ids, file locations. Everything else is Inter.
- **Every page works on a phone:** the sidebar becomes a menu, and each row
  of a table becomes a block with its labels, because columns that scroll
  sideways hide a run's status.
- **Pages fit the window.** On a laptop the window never scrolls: the
  sidebar stays put and only the page's content scrolls, under its header,
  which stays in view. A task page, such as the launch wizard, also keeps
  its buttons in view at the bottom. A box holding another kind of
  content, such as a log, a file's text or a step's samples, keeps its own
  scroll. On a phone nothing is pinned.

## Tokens

Defined once in `ui/src/index.css` (`@theme`), for light and dark, and
used through Tailwind's classes (`bg-surface`, `text-muted`,
`border-line`). A page never writes a colour or a size of its own.

| Token | Used for |
|---|---|
| `canvas` | The page behind everything |
| `surface` | Cards, the sidebar, inputs |
| `subtle` | Toolbars, hovered rows, the header of a table |
| `ink` | Text and headings |
| `ink-2` | Secondary text that must still read easily |
| `muted` | Labels, hints, counts; at least 4.5:1 on `surface` |
| `line` | Borders and dividers |
| `line-strong` | Borders of inputs and buttons |
| `accent`, `on-accent` | The one main button on a page, and its text |
| `link` | Links |
| `selected`, `selected-ink` | The current page in the sidebar, a chosen chip |
| `ok`, `run`, `bad`, `warn`, `wait` | A state's fill: a square, a dot, a bar |
| `ok-ink`, `run-ink`, `bad-ink`, `warn-ink` | A state's text |
| `ok-soft`, `run-soft`, `bad-soft`, `warn-soft` | A state's background: a badge, a banner |
| `ok-line`, `run-line`, `bad-line`, `warn-line`, `wait-line` | A state's border |

Type: `text-xs` (12 px) for labels and counts, `text-sm` (13 px) for body
text, `text-md` (14 px) for card titles, `text-xl` (20 px) for a page's
title. Fonts: `font-sans` (Inter) and `font-mono` (JetBrains Mono), both
shipped inside elrio. Corners: `rounded-sm` (3 px) for squares,
`rounded-md` (6 px) for buttons and inputs, `rounded-lg` (8 px) for cards.
Spacing uses Tailwind's 4 px steps.

## Building blocks

Each is one file in `ui/src/components/ui/`, shown on the `/style` page.

| Block | What it is |
|---|---|
| `AppShell` | The sidebar and the page beside it; a menu button on a phone. The menu holds the places where work starts, then Settings. Anything that belongs to a project, a pipeline or a run is a tab on its page (`Tabs`), and gets no entry |
| `PageHeader` | Breadcrumbs, the title with a short description beside it, a status badge, actions or steps on the right, a line of facts or a few lines about the thing, and the page's tabs; it stays in view as the page scrolls, unless it has those lines, and names the browser's tab |
| `AddButton` | The button that opens a form for adding something, `secondary` where the page has another main action, with `useAdding`; the page opens on what is there already |
| `Button` | `primary` (one per page), `secondary`, or a link styled as a button |
| `Menu` | The things less often done on a page, behind one "⋯" button |
| `Badge` | A state in words with its dot, such as "Failed" |
| `Card` | A titled box, with optional actions in its header |
| `Banner` | A message across a page, by tone, such as failures |
| `AskFirst` | A question over the page before something hard to undo: what will happen, a button that does it, and one that changes nothing |
| `Chips` | Filters that choose one of a few, such as "All 96 / Failed 3" |
| `Picker` | A small list to choose one thing from, for a toolbar; what is chosen stands out. Without a first entry that chooses nothing, one is always chosen, such as a version |
| `FilterMenu` | A button that opens a list to tick several things in, such as the statuses a table is narrowed to, each with how many rows it would give. The button says what is chosen. With `any`, one of them is chosen, such as a date; with `plain`, the button keeps its name, as for a table's columns |
| `SearchBox` | Searches a list, once the typing pauses |
| `Tabs` | The parts of one thing's page, each with its own address |
| `Facts` | What is known about one thing, a label and its value to a line |
| `ScrollTable` | Rows under a fixed header, scrolling inside a box of a set height; where there is no room for columns, as on a phone, each row is a block with its labels, and a column's `narrow` says which heads it. |
| `DataTable` | A long list, such as the runs: headings that order it, columns to choose, rows to tick, and pages, with the headings and the pages always in view. Whoever gives it the rows orders and pages them; without `pages` it has no page buttons. On a phone each row is a block with its labels, and the order is a list. Use `ScrollTable` for a list that is short or all there |
| `StepRows` | One row per step with its state, a progress bar, counts and time; a row leads to more about the step |
| `ProgressBar` | A thin bar of done, running and failed parts |
| `Field` | A label, a hint, the input, and its problems |
| `Split` | A main column and a side panel beside it, stacking on a phone |

## Rules

Tests enforce the first three.

1. **No raw colour and no one-off size in a page or component**: no `#hex`,
   `rgb()` or `hsl()`, and no Tailwind arbitrary value such as `w-[13px]`,
   outside `index.css`. Add a token instead, here and in `index.css`.
2. **Every building block appears on the `/style` page**, in each of its
   states, and the page passes the accessibility checks in light and dark.
3. **The `/style` page's screenshots change only on purpose.** CI compares
   them; after a deliberate change, update them with
   `pnpm --filter ui test:screenshots --update-snapshots` on Linux (CI's
   artifact has them).
   The pictures in the README and `docs/` are apart from these, and CI doesn't compare them,
   because they hold dates and times. After a change that a reader would
   notice in one, take them again with `pnpm --filter ui readme:pictures`
   (it needs the database, and takes about a minute). Only then: every set
   stays in the git history for good.
4. **Reuse before adding.** A new block is for something two pages need;
   it gets its file, its place on `/style`, and a row in the table above.
5. **One `primary` button per page,** for the thing the person came to do.
6. **Labels say plainly what a thing is:** "Log", "Runs", "Build". No
   asides such as "Its log, so far"; a state such as "still running" goes in
   its own badge or line.
7. **Ask before what is hard to undo,** such as removing a person or
   cancelling a key, with `AskFirst`. Say what will happen, and name the
   button after it: "Remove the account" and not "OK".
8. **A run goes by its number everywhere,** such as `RNASEQ-14`
   (`runName`), and by the start of its run ID only if it has none.
9. **Say at the top what a person can't do,** before they fill anything in.
