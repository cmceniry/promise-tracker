# A simulation as displayed

**Status**: Implemented, in issues #43 to #49
**Date**: 2026-12-24

## Goal

One module takes the resolved view (`resolved-view.md`) and the display
options, owns the order the options apply in, and hands each view and each
CLI command finished data. A view maps nothing and orders nothing.

This records what issue #43 decided, so that the parts that follow do not
reopen it. Names of functions may change; what they take, what they give and
their order do not.

## Where it lives

In the core, `src/display.rs`. The CLI and the frontend both read it, and its
tests run on the host. It asks the resolved view its questions and adds none.

It cannot hold a Leptos memo, so what a view memoizes apart is a function of
its own (Stages, below).

Dropped: *the frontend*. It could own the memos, but the CLI would go on
applying the options by itself.

## One options type

`ViewOptions` is in the core, with `describe` and `want_label`, and is what
every entry point takes. It replaced three structs, one each for the queries,
the diagram and the Overview's fold, and the bare `bool`s the graph and the
trail took.

| Switch | Field | Says |
|---|---|---|
| SuperAgents | `collectives` | members stand folded into their SuperAgent. Read by whoever builds the tracker, and by the Overview to label what was folded |
| Bundle | `bundle` | parallel promises are shown as one |
| Self promises | `fold_self` | promises an agent makes to itself are folded away |
| Unneeded alternatives | `fold_alternatives` | `fold-alternatives.md` |
| Bound values | `mark_bound` | `self-and-open-variables.md`, Display |

- **On always means folded, or marked.** `show_self_promises`, `show_self`
  and `own_inside` are gone.
- **No `Default`.** Bundle starts on in the UI and off in the CLI, so one
  default would be wrong for one of them. `ViewOptions::PLAIN` (`collectives`
  on, the rest off) is what the CLI and the core's tests start from. The UI's
  starting value (`PLAIN` with `bundle` on) is a constant in
  `display_options.rs`, beside the switches.
- **The reader's groups do not ride along.** They are a drawing kept in the
  browser, not an option. The Overview's fold takes `&[GroupSpec]` as an
  argument of its own, and still folds the groups before the other rules.
- **Older options still read.** `ViewOptions` is serialized as the queries' own
  options were, and a field that is absent takes its value from `PLAIN`.
  Nothing but a test reads one today, and nothing stored the Overview's.

Dropped: *a `Default` equal to `PLAIN`*, which the UI would have to remember
not to use; and *keeping the three structs behind one mapping*, which leaves
one switch with several names inside the core.

## Two rules for a self promise, one switch

| Rule | Asks | Read by |
|---|---|---|
| a self offer | does the offer come from the agent that needs it? | Overview, Sequence, Text, Trace, the CLI's trees |
| `kept_only_for_itself` | is the agent that promises the behavior its only user? | Inventory; CLI `provides` and `providers` |

They answer different questions. A chain view looks at one need and one offer
for it. The Inventory lists promises, and a promise that anyone else uses
belongs in the list (`inventory-tab.md`, Self). Both are switched by
`fold_self`; the Inventory's predicate has the name above. On the Overview,
"itself" is the node drawn, so a promise between two members of a folded group
is a self promise there.

## The order

1. **Unneeded alternatives**, on the resolution
   (`Resolution::without_unneeded_alternatives`).
2. The view's own **walk** of what is left: steps, rows, cards or edges.
3. **Self promises**.
4. **Bundle**.
5. **Marks**, and with them the text that is shown.

The module states this once, in the functions a view goes through. Each stage
takes what the stage before it returns, so a view cannot apply them in another
order. The Sequence, the Text view and the Trace say how each step is done
(`ChainView`: walk, without self promises, bundled, shown) and never when.

The Overview draws every want at once and takes the reader's groups, so it is
not a `ChainView`. The module has the same three stages for it as functions of
their own (`graph_walked`, `graph_folded`, `graph_labelled`), which wrap
`promise_graph_with`, `fold` and `mark`. Within the second, `fold` takes the
reader's groups first, then self promises, then bundle.

### Marking is last

Until the last stage a name is plain text with the spans that were
substituted in it beside it. Bundling compares plain names, and where it
merges two occurrences it merges their spans. The labels are written from
that.

The Trace and the Overview always worked this way. The Sequence and Text views
marked while they built, before they bundled, and that was wrong in one case.
`web` needs `z is up` twice, once written out and once found through a
declared variable by a self promise that is folded away. With Self, Bundle
and Mark on:

| View | Showed | Shows |
|---|---|---|
| Text | `z is up, <z> is up, <z> is ok ×3` | `<z> is up, <z> is ok ×2` |
| Sequence | `z is up, <z> is ok ×2` | `<z> is up, <z> is ok ×2` |

Text compared marked text, so turning the marks on changed the count. The
Sequence kept the first label and lost the other's mark. Both went against
`self-and-open-variables.md`: marked text is never a key, and a row that
stands for several occurrences shows the union of theirs. #47 fixed both. In
the Text view that holds for what grouped needs rest on too: two rows that
differ only by their marks, however deep, are one. A gathered need that is
kept by another behavior each time (`{{v}} is up` by `a is up` and by
`b is up`) is two promises, in the Text view as in the Sequence.

### The Inventory's lists

The queries stay in `src/query.rs`, and their order stays: self, then
alternatives, then bundle. A list of promises is not a resolution tree, so
the alternatives rule stays the Inventory's own reading of it
(`fold-alternatives.md`, Decisions), and the module's docs are where the two
are set side by side. Marks are looked up when a row is written, as today, in
what the module's `marks_for` gives: the tracker's `Marks` while Bound values
is on, and nothing while it is off. The Inventory, `provides`, `providers`,
`unused` and `check-unsatisfied` all take them from there, and so does the
Overview.

## Stages

The Overview and the three chain views have the same three stages, each a
function that the view puts in a memo of its own:

| Stage | Reads | Overview | Sequence | Text | Trace |
|---|---|---|---|---|---|
| walk | `fold_alternatives` | the promise graph | steps | rows | the trail |
| fold | `fold_self`, `bundle`; on the Overview also `collectives` and the groups | the folded graph | steps | rows | the trail |
| label | `mark_bound` | the marked graph | the Mermaid text | rows as shown | card labels |

- A switch re-runs its own stage and the ones after it, never one before. All
  four views have these three memos. A stage that comes out as it was re-runs
  nothing after it.
- **The Overview's marks have a memo of their own**, beside the three. A line
  of the graph stands for many places in many resolutions and carries no
  spans, so its labels come from `Marks`, which is read from the whole
  tracker and not from the graph. Read in the label stage, it would be read
  again each time Bundle or Self promises flips. The Inventory keeps its marks
  apart for the same reason.
- **The canvas is told of the nodes and lines alone**, in one more memo after
  the label stage. The label stage also marks the strip of unsatisfied wants,
  and a label that changes only there must not draw the canvas again.
- **A view does not name the switches a stage reads.** `ViewOptions` gives,
  for each stage, itself with every switch that stage does not read set as in
  `PLAIN`: `for_walk`, `for_fold` and `for_labels`, and `for_lists` for the
  Inventory's queries. The view memoizes that value and hands it on, so a new
  fold is added in the module and in no view.
- **What a stage returns compares its spans.** The memos gate on equality.
  `Resolution` leaves its spans out of `==`, so a memo must not hold one: the
  same want written another way would read as unchanged and keep the old
  marks. Steps, rows and the trail each compare their spans.
- The Text view's export reads the memo the view is drawn from, so it has
  nothing to give while a message stands in for the rows.
- For a caller with nothing to memoize, the module gives the three in one
  call (`shown`, `shown_want`). The calls each chain view had of its own are
  gone (#49).

The self fold is the second stage in the Sequence and Text views too, where it
was part of the walk. Steps and rows therefore keep who needs and who offers,
and what was true before the fold: whether a need was held, and whether it
ever had an offer.

Considered and dropped: *leaving the Sequence and Text views whole*. The
resolution is memoized, so the stages save them little work. What they buy is
one shape for all four views, and labels that cannot be written early.

## The Text view's rows

- A row carries what it is: a need or an offer, held, not held or an error,
  with its behavior, its agent and its spans. The component chooses the CSS
  class, and `OPTION:` and the like are written in the last stage.
- Text and Sequence share the test for a self offer. They do not share a
  fold: one lifts rows, the other removes arrows from steps that already
  hang where they should.

### A folded self promise hands its needs to whoever needed it

When a self offer is folded away, what it rests on moves to the list its need
is in, always. If the need has no other offer, those rows take its place. If
it has, the need stays with its other offers, and the rows come right after
it. A need stays held or not held as it was, whichever of its offers are
still shown.

The Text view did the first and not the second, until #47. `web` keeps
`templates` for its own page, resting on `file disk`, and `mirror` offers
`templates` too:

```
OPTION: web                              OPTION: web
    templates                                templates
        file disk                                POSSIBLE: mirror
            OPTION: db                               tape UNSATISFIED
        POSSIBLE: mirror                     file disk
            tape UNSATISFIED                     OPTION: db
```

On the left, as it was, `file disk` reads as another way to get `templates`. It
is something `web` needs, and the other three views said so: with Bundle on
they count it with `web`'s other needs from `db` (×3, where Text had ×2).

At the top there is no list to move to. The heading is the question being
asked, so it stays, and what a self offer for it rested on stays under it.

## The CLI

The five commands that show a simulation, `simulate`, `check-unsatisfied`,
`provides`, `providers` and `unused`, take one shared set of flags, declared
once and turned into `ViewOptions` in one function:

`--unfold`, `--fold-self`, `--bundle`, `--fold-alternatives`, `--mark-bound`

It is `DisplayFlags` in `cli/src/lib.rs`. What a command prints with the flags
it had before did not change. What the flags do (**new** where the command did
not have the flag):

| | `--unfold` | `--fold-self` | `--bundle` | `--fold-alternatives` | `--mark-bound` |
|---|---|---|---|---|---|
| `simulate` | **new** | **new**, nothing | **new**, nothing | yes | **new**, nothing |
| `check-unsatisfied`, the trees | yes | **new** | gives the summary | yes | **new** |
| `check-unsatisfied --summary` | yes | **new**, nothing | yes | nothing | **new** |
| `provides` | yes | yes | **new**, nothing | yes | yes |
| `providers` | yes | yes | yes | yes | yes |
| `unused` | yes | **new**, nothing | yes | **new**, nothing | yes |

- A flag with nothing to do is accepted, and the command's help says so.
- `simulate` prints a behavior's resolution as a value, for no one agent. It
  has no rows to bundle or to mark, and nobody at the top to fold for.
- `--mark-bound` with `--summary` marks what the Inventory's Unsatisfied tab
  marks.
- **The trees.** With `--fold-self` a tree is folded by the rule above, and
  with `--mark-bound` each name is marked as the Text view marks it. One tree
  stands for every agent with that want, so nothing at the top is a self
  offer, and the name at the top is marked as one that belongs to no one
  agent (`Marks::any`). The trees are written from the Text view's rows
  before their labels (`text::Tree`), in the notation they always had, so the
  fold is not written a second time. An offer is its agent alone there, under
  a gathered need too.

Dropped: *no new flags*, each command setting the flags it has on top of
`PLAIN`. A new option would then be a new flag in each command.

## What is folded, in words

`ViewOptions::describe` is the one wording, in the switches' own names:

> SuperAgents folded, parallel promises bundled, self promises folded,
> unneeded alternatives folded, bound values marked

Each is said only when on, and "nothing folded" when no fold is. Every frame
subtitle and export uses it. Until #49 a self promise was "self-fulfilling" in
the Detailed and Trace views, and the Overview had words of its own.

A sentence that says why something is empty, and not how the view is folded,
stays a sentence of its own and names the switches the same way: the
Inventory's "provides nothing once self promises and unneeded alternatives are
folded" and "is only a self promise, folded away", and the Text view's "self
promises are folded" where no row is left.

## Staying as they are

`src/test_contracts/display_options.yaml` and the tests of #44 pinned these
too:

- In the Sequence's text, what stood under a folded self promise keeps its
  deeper indent. Mermaid does not read indentation.
- A behavior's consumers in the Inventory still name a promise that is folded
  away ("needed for templates by web").

The Sequence's note when nothing is left stays as well, "… is self-provided and
hidden": it is part of the diagram's text and keeps its words.

## What each part takes from this

| Issue | Takes |
|---|---|
| #45 | the Text view's rows, self fold and bundle move to the core, unchanged |
| #46 | `ViewOptions` in the core, with `PLAIN`; `kept_only_for_itself`; the shared flags, on `provides`, `providers` and `unused` |
| #47 | the order and the stages for Sequence, Text and Trace; marks last; the row's kind; the needs of a folded self promise; the shared flags on `simulate` and `check-unsatisfied` |
| #48 | the Overview and the Inventory through the module |
| #49 | the one wording; what nothing calls; the docs and AGENTS.md |

The tests of #44 pass with only how they build their options edited, but for
two changes of output decided here. #47 edits the Text view's expected rows
where `file disk` moves (`SELF_AND_BUNDLE`), and #49 edits the tests of
`describe`. #47 adds a test for the marks, since #44's contract does not reach
that case.
