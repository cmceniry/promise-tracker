# The resolved view

**Status**: Implemented, in issues #6 to #10 and #22
**Date**: 2026-11-28

## Goal

Resolution gets a module of its own, `src/resolve/`, which owns the descent,
its memo and the loops it meets, and hands out one resolved view of a
contract. The graph, the trail, the queries and the marks all read that view.
`Tracker` keeps loading and assembling.

This records the shape chosen in issue #5, so that the parts that follow do
not reopen it.

## The module

`src/resolve.rs` becomes the directory `src/resolve/`. `mod.rs` keeps the
result types (`Resolution`, `Offer`) and the text printers, at the paths they
have today. The descent, the readings and the candidate search move out of
`src/lib.rs` into private submodules beside it (`descent.rs`, `readings.rs`,
`search.rs`).

Being private submodules is the point: once the engine's parts
(`resolve_goal`, `as_reached_by`, the memo, the working agents as the descent
reads them) are private to `resolve`, no other module can name them, and the
compiler holds the interface.

The other half is `Tracker` itself. It lives in `src/tracker.rs` (#10), and
its fields are private to that module. The rest of the crate reads the
working agents through two crate-only methods: `each_working_agent()`, every
working agent's name with its declarations, in name order, and
`working_agent(name)`, one agent's declarations. `resolve` reaches its memo
through a third, `memo()`, and what the memo holds stays private to
`resolve`. The working agents are kept in name order, so the descent walks
them without sorting. Private fields and `resolve`'s private submodules
together are what stop a module like `marks` from reaching in: it reads the
working agents as written and the view, and nothing else.

## The interface

`tracker.resolved()` hands out the view. Four questions are public:

| Question | Answer |
|---|---|
| `goal(name)` | one concrete goal, resolved |
| `want(agent, want)` | a want as its agent wrote it: the same offers, with what the agent's `{{!self}}` or Instance binding filled in |
| `wants()` | every want of every working agent, each resolved once, in one stated order |
| `loops()` | every circular dependency, each once |

`wants()` has one entry per working agent and distinct want text, by agent
name, then by want text. An entry holds the agent, the want's text, its
resolution exactly as `goal` gives it, and every way the agent wrote the want
(its variants can write the same text with different parts substituted). From
those it gives the want as written, what `want(agent, want)` gives, and the
same for each writing, which marks reads. Those are made on asking: the list
is kept in the memo, but nothing that depends on how a want was written goes
into the settled answers. Asked again, it is the same list, shared.

The crate also has the same list unresolved: every agent's wants as written,
in the same order, read straight off the working agents with no lock. A
reader that needs only who wants what (the inventory's consumers) reads that,
so asking about one behavior does not resolve every want.

Three more are for the crate only (`pub(crate)`), because nothing outside
`src/` asks them: `conditions(promise)`, a promise's conditions resolved
together, and the candidate search's proposals, `propose_pattern(goal)`
(with `propose(goal)`, the same for a name given as text, which only the
tests use and only test builds have).

### The methods on `Tracker` went, last

`Tracker::resolve`, `resolve_want`, `dependency_cycles`, `resolve_conditions`,
`propose` and `propose_pattern` stayed as delegating methods through #6 to
#10, and were removed in #22, when every caller moved to the view. They are
gone: the view's `goal`, `want`, `loops`, `conditions`, `propose` and
`propose_pattern` are the only way to ask, and hold the bodies the
`Tracker` methods had.

They went because a deep module has one interface, and six methods on
`Tracker` that only delegate would be a second one. They went last because
the tests that called them (about 150 in `src/lib.rs`) are the evidence that
merging the twin descents and sharing the memo changed no answer, and that
evidence is only good while those tests are unedited. In #22 they changed in
how they ask and in nothing else.

## The memo

### Where it lives and how long

Inside `Tracker`, behind a shared pointer, and filled lazily: empty until the
first question, then kept for as long as the working agents stay the same.

- **Dropped in one place.** `Tracker::rebuild` is the only place the working
  agents are assigned, and every `add_*` and `set_fold_collectives` goes
  through it. `rebuild` gives the tracker a fresh, empty memo. Nothing stale
  can be read, because nothing old is kept.
- **A clone is cheap and shares.** Cloning a `Tracker` clones the pointer, not
  what was resolved. The frontend keeps a `Tracker` per simulation in a signal
  and its views clone it, so the graph, the trace and the inventory all fill
  and read one memo. A clone that is then changed rebuilds, takes a fresh memo
  of its own, and leaves the other's alone.
- **`Send + Sync`.** Leptos signals require it of what they hold, so the
  pointer is an `Arc` and the state sits behind a `Mutex`. The lock is taken
  once per question, at the entry point; the descent works on the state it
  was handed and never takes the lock again.

Considered and dropped:

- *A view the caller borrows and holds.* `Tracker` would stay plain data and
  the borrow checker would rule out staleness, but each frontend component
  would start cold, and so would each single question.
- *Built eagerly in `rebuild`.* Every `add_item` would resolve the whole
  contract, and every clone would copy it.

### What it holds

- Settled goals, by the goal's text; gathered rows by pattern text and spans,
  kept apart from concrete goals, as today.
- The candidate search's answers, by canonical text and spans. The search
  stays its own walk: it is two-sided, asks about patterns, not ground goals,
  and returns proposals, not offers. It shares the memo's home, lifetime and
  rules, and the depth cap; it does not share the descent.
- The loops, once asked for: the finished answer, not a running list. A loop
  met while answering some other question is not kept (see Loops).
- Every want resolved, once asked for (#9).

### What is never stored

- **An answer cut short** by the cycle guard or the depth cap. It depends on
  the path it was reached by.
- **What depends on how a goal was reached**: the spans a substitution filled
  in. They are put on afterwards (`as_reached_by`), as today.

Both rules are about the settled answers, the ones other descents reuse. The
list `wants()` hands out is not one of those: it is the finished answer to one
question, each want asked from an empty stack, so even a want on a loop gets
what a cold `resolve` gives. How each want was written is kept beside its
answer and put on only when asked for.

### An answer does not depend on what was resolved first

`self-and-open-variables.md` requires this of the search, and a memo that
outlives one call has to keep it for everything.

The cycle guard is no risk: a goal on a loop, or above one, is cut short and
never stored, so a stored answer never met the stack and is the same under
any stack.

The depth cap is a risk. A stored answer is complete, but met deep in another
descent it stands in for a subtree that a cold descent from there would have
cut at the cap. Within one call the order is fixed and this cannot be seen.
With a memo that lasts, a chain deeper than the cap would resolve one way or
another depending on what was asked first.

So each stored answer keeps its **height**: how far below itself its descent
went. It is reused only where a cold descent from the same place would not
have reached the cap. Where it would have, the stored answer is passed over
and the goal is descended as if cold (and, being cut short, that answer is
not stored). The search's memo follows the same rule.

An answer is then exactly what a cold `resolve` of the same goal gives,
whatever was resolved before it. For a chain deeper than the cap that shares
sub-goals this can differ from what one call gave before this change: it is
now the cold answer. #8 adds the test: the same contract's wants resolved in
two orders give equal answers.

Considered and dropped: stating the depth cap as the one exception and fixing
the resolving order. Repeatable, but an answer would still depend on which
question came first.

## Loops

The descent records each loop as it meets it (#7); there is no second walk.
Nothing on a loop is ever stored, so a loop is met again by every descent
that reaches it, and reusing a stored answer can never hide one. `loops()`
resolves every root (each working behavior, in sort order) and reports what was recorded: each loop once,
rotated to its first name in sort order.

The loops met are kept per question, not across questions. A goal that is
not one of those roots can sit on a loop the roots never reach, and resolving
it first must not add that loop to the report: the answer would depend on
what was asked before. Only the finished report is stored.

## The order of the parts

| Issue | What |
|---|---|
| #6 | the move into `src/resolve/`, nothing else |
| #7 | one descent for offers and loops |
| #8 | the memo as described here |
| #9 | `wants()`, read by every reader |
| #10 | marks reads the view; the engine's parts become private |
| #22 | callers move to the view; `Tracker`'s six methods go |
