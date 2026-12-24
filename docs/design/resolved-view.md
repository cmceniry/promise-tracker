# The resolved view

**Status**: Implemented, in issues #6 to #10, #22, #23 and #28 to #30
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

`tracker.resolved()` hands out the view. Six questions are public:

| Question | Answer |
|---|---|
| `goal(name)` | one concrete goal, resolved |
| `want(agent, want)` | a want as its agent wrote it: the same offers, with what the agent's `{{!self}}` or Instance binding filled in |
| `wants()` | every want of every working agent, each resolved once, in one stated order |
| `loops()` | the circular dependencies resolution meets, each once (all of them unless a root ran out of work; see The work limit) |
| `over_work_limit()` | every goal that was not resolved in full (see The work limit), sorted, each once |
| `kept_not_in_full()` | every goal that is kept, though a limit stopped something under it (see The work limit), sorted, each once |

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
`src/` asks them: `goal_and_ran_out(name)`, the answer of `goal(name)` and
whether its question ran out of work, which the answer does not carry;
`conditions(promise)`, a promise's conditions resolved together; and
`unnamable(declarations)`, which of the declared variables of the promises
given (each under the agent that declared it) can be anything, the candidate
search run on each condition using one, all under one lock.
`Tracker::unnamable_variables` gathers the declarations, which needs its
private fields, and asks this. A fourth, `propose(goal)`, the candidate
search's proposals for a name given as text, only the tests use and only
test builds have. Nothing outside `src/resolve/` calls the search.

### The methods on `Tracker` went, last

`Tracker::resolve`, `resolve_want`, `dependency_cycles`, `resolve_conditions`,
`propose` and `propose_pattern` stayed as delegating methods through #6 to
#10, and were removed in #22, when every caller moved to the view. They are
gone: the view's questions are the only way to ask, and hold the bodies the
`Tracker` methods had. The view's own `propose_pattern` went later, when its
last caller outside `resolve`, `Tracker::unnamable_variables`, moved its
search behind `unnamable`; its body is in the test-only `propose`.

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
  rules, and the guard with its limits (see One guard); it does not share the
  descent.
- The loops, once asked for: the finished answer, not a running list. A loop
  met while answering some other question is not kept (see Loops).
- Every want resolved, once asked for (#9).
- The goals over the work limit, once asked for (#23): the finished list.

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

## The work limit

Added in issue #23. Two small contracts took minutes or never finished.

### Why one is needed

A goal on a loop, above one, or above a chain that reaches the depth cap is
never stored (see What is never stored). So it is descended again on every
path that reaches it: the descent walks every path through such goals, not
every goal. A few goals tied into loops have more paths than anyone will
wait for. In ten seconds one of the issue's contracts ran about 12,000
descents over 18 distinct goals; the other ran about 100,000 and stored
nothing, because `{{x}}` needing `{{x}}x` answers every goal and every goal
reaches the cap.

Storing more would not bound it. A resolution is a tree, and for these
contracts the tree itself unrolls every path. Something has to stop the
work.

### What is counted

One question is one goal asked from an empty stack: `goal(name)`, each want
of `wants()`, each root of `loops()`, and of `over_work_limit()` and
`kept_not_in_full()`. Each has an allowance of its own. `conditions(promise)` is one question, with one
allowance for all the promise's conditions.

A question may start descents until `MAX_QUESTION_WORK` (256) of them have
finished without their answer being stored. A descent is of a goal or of a
gathered row. Once that many have finished, the next descent is refused: it
returns the goal with no offers, marked, and is not stored. The goals under
way at that moment, at most one per level of the depth cap, still finish.

Only the descents that are not stored are counted (and, since #29, the goals
refused as too long), for two reasons. They are
the only ones the memo cannot save, so they are where the time goes. And
their number is the same whatever was resolved before: a subtree that can be
stored costs nothing when it is already in the memo, and counts nothing when
it is descended cold.

The most any test from before the limit needs is 64, a single chain down to
the depth cap. The Kubernetes example needs none.

The candidate search keeps the same storing rule, and has an allowance of
its own (see The candidate search's allowance). It costs nothing in either
of the issue's contracts.

### An answer still does not depend on what was asked first

The refusal is checked first on the way into a descent: before the cycle
guard, before the depth cap, and before the memo. Checked after the memo, a
goal already stored would be handed out where a cold question would have
been refused, and the answer would depend on what was asked before.

Checked first, the count at every point of a question is the same cold or
warm, so the question runs out at the same place and gives the same answer.
The tests ask one contract's wants in two orders, and each want cold and
after everything else, and compare the answers, the marks and the serialized
form. One more asks a goal that runs out before it reaches a condition
someone promises outright, cold and with that condition already stored: it
is refused both times.

### What a goal that ran out looks like

- A goal refused has no offers and is marked
  (`Resolution::is_over_work_limit`).
- Once a question has run out it tries nothing more. The goals under way
  finish with what they have: no further reading is resolved and no further
  candidate search is run. A promise with no conditions costs nothing and is
  still taken.
- A goal that is kept stays kept, and is never marked: an offer found is an
  offer. It may show fewer alternatives than a full resolution would.
- A goal first met after the question ran out is refused whoever promises
  it, even outright. So a goal whose only keeping offer comes after the
  point where the work ran out shows as not kept, and marked. Which offers
  come first is fixed (agents by name, then declaration order), so this is
  the same every time; it is what "as far as resolution went" means.
- A goal not kept when its question ran out is marked. It is reported as not
  resolved in full, not as unprovided and not as a loop.
- The mark is treated like the one for the reading cap (`is_cut_short`): it
  is left out of equality and `Debug`, and serialized only when set.
- A question that ran out is not stored among the settled answers, so asking
  it again costs the same 256. "An answer cut short is never stored" holds
  as before. `wants()`, `loops()`, `over_work_limit()` and
  `kept_not_in_full()` keep their finished lists.

`over_work_limit()` lists every working behavior and every want whose
resolution is marked. `validate` reports each as a problem and fails. The
unsatisfied report gives `CauseKind::WorkLimit` first for such a want, and
does not name a goal that was refused as a cause: it was never descended.

A root that is kept is never marked, so `over_work_limit()` does not list it.
`kept_not_in_full()` does (#32), when something on the way to its answer was
not looked at because of a limit: the question ran out, a goal was too long to
read, or a candidate search it relied on ran out. That it is kept is right; the
alternatives shown for it, and the loops met from it, may be fewer than there
are. `validate` prints a note for each and does not fail for it; the editor's
strip shows them in a block of a calmer colour. The depth cap and the cap on
readings do not count here.

- A resolution remembers that a limit stopped something under it, kept or
  not. It takes this from its conditions, from the names a gathered row
  gathers, and from its own searches, and is stored with it, so the list is the
  same cold or warm. It is in-process only: no part of equality, of `Debug` or
  of the serialized form.
- Both lists are built in one pass and kept in the memo together. No goal is
  in both.
- A root can be in neither list though a limit stopped something under it: one
  that is not kept for a reason of its own, where the question itself did not
  run out. An example is a root needing one behavior nobody promises and
  another that is kept, though a goal under it was too long to read. That such
  a root is not kept is certain, so it is not marked.

### A goal too long to read (#29)

A goal longer than 4096 bytes (`MAX_GOAL_LEN`) is refused as one met out of
work is: no offers, marked, `Gap::WorkLimit`, whoever promises it. The check
sits beside the work check, before the cycle guard, the depth cap and the
memo. A gathered row is measured by its text with the variables renamed, as
the search measures a goal.

The count of descents does not bound this on its own. A condition that writes
one of its name's variables twice makes the name about twice as long every two
steps down. Nothing repeats, so the cycle guard never fires, and a descent is
counted only when it finishes: a single chain builds names no machine can hold
before the first one is. `{{w}} p {{v}}` needing `{{v}} p {{w}} q {{w}}`, asked
for `1 p 2`, took 7.6 GB in five seconds. It is now refused at once.

- The length of a goal does not depend on what was asked before, so neither
  does the answer.
- It does not end the question. The conditions beside the one refused are
  still resolved, and a goal something else keeps is kept, and not marked.
- It counts as one of the question's 256, though it is never descended. The
  answer holds a name for it, and without this a contract of a few kilobytes
  could have a question refuse tens of thousands of them.
- A goal refused is not stored, and nor is anything above it. So every descent
  above it counts too, and a promise whose conditions branch into ever new
  long names runs out of work instead of filling the memo. It is also why the
  count is the same cold or warm.
- The mark carries up to the want as a search's does. `over_work_limit()` and
  the unsatisfied report name the want.
- A goal whose own name is over the limit is reported with that as the reason,
  and its name shortened. Of any other goal the sentence says that it may rest
  on such a name (#84).

The check is written once, in the guard all the walks call (see One guard).

A condition too long to read is never built (#82). `Condition::fill`
(`condition.rs`) is the one step by which resolution puts values into a
condition: from the goal, from a reading's values, and in the candidate
search. It first adds up the condition's literal text and the values, counting
nothing for the variables still open. Over the limit by those alone, no value
can bring it back under. Then only a short name is made, its first 64 bytes
and its length (`n0 xxxx… (80022 bytes)`), and the variables it still holds
are noted. It goes to the guard with its real length, so it costs and is
marked as before.

- The answer shows the short name. A goal or want asked for by name keeps its
  own.
- A condition that only its open variables bring over the limit is built, and
  the guard refuses it.
- A short name names no behavior. Resolution never takes it for a real name,
  and the Inventory does not count it as one that is needed. So a pattern that
  only such a condition would have used is listed as unused. The Overview and
  the Trace know a behavior by its text, so there a behavior really named so
  would be drawn as the same one.
- The marks for "Mark: Bound values" leave out a condition too long to read,
  by the same measure. Where the Inventory still writes one out in full, it is
  not marked.

### One guard (#30)

There are three walks: a goal's descent, a gathered row's, and the candidate
search. Until #30 each had its own copy of the checks on the way in, and a
check added to one was missed in another: #28 and #29 were both that.

Now one function, `guard` in `descent.rs`, holds the checks and their order:
out of work, too long, loop, depth cap, memo. Each walk calls it first, with
its own key, the length of its text, its stack, its work and its store of
settled answers. The guard says which check stopped the walk, or gives the
settled answer, or says the goal is open. The walk only decides what its
answer looks like for each. So a new check is added in one place.

The way out is one function too (`leave`): an answer that stands on its own
is stored under its height, and any other counts as work.

A question's work and a search's are one type (`Work`), with one difference. A
goal too long costs a question one of its work and does not end it. It makes a
search say it ran out, and counts nothing.

One table of cases is run against the guard, with the order pinned by cases
where two checks apply at once.

Considered and dropped: three guards, with the table run against all three. A
check added to one walk would then fail a test in the others, but it would
still be written three times.

### The candidate search's allowance (#28)

Until #28 the search had no limit. A promise that answers the search for
its own conditions with ever new goals, cut short only by the cycle guard
and the depth cap, stores nothing, and asking a goal that relied on it did
not return. Amended here: this section replaces "has no limit of its own".

Each search asked from an empty stack has an allowance of its own: it may
finish `MAX_QUESTION_WORK` (256) search nodes without their answer being
stored. Every caller asks from an empty stack (the readings, the gathered
rows and `unnamable`). The rule is the question's:

- The refusal is checked first on the way into a search node: before the
  cycle guard, the depth cap and the memo.
- Only the nodes that finish without their answer being stored count.
- A node refused proposes nothing and is not stored, so nothing above it
  is.

So the count is the same cold or warm, for the same reason as a
question's, and a search's answer is still a pure function of the goal and
the working agents. A descent that used it is stored exactly as before,
and no descent's work count changes. The answer says it ran out
(`Proposals::over_work_limit`).

A goal the search reads is also refused, the same way, when its text, with its
variables renamed as the memo's key has them, is longer than 4096 bytes
(`MAX_GOAL_LEN`, the descent's limit too since #29). So the same question
under other variable names is treated alike. The node count does not bound the
issue's contract on its own: a condition that writes one of its name's
variables twice doubles the goal's text every few levels, so a single chain to
the depth cap builds names no machine can hold, and matching one such name
costs more than the rest of the search. That search stops after 19 nodes
finished unstored, at a name of 5,124 bytes. The length of a goal does not
depend on what was asked before, so the answer does not either.

The search is not charged to the question's allowance. A stored descent
skips its searches when asked warm, so the count would differ cold and
warm unless every such descent stopped being stored, and that would change
the counts and answers of contracts that resolve today.

What a goal that relied on a search that ran out looks like:

- A condition left holding a variable whose search ran out before naming
  every variable has no offers, `Gap::WorkLimit`, and the mark. Named in
  full, it is that, even if the search ran out.
- A gathered row not kept is marked when its names search ran out, or when
  a name it descended is marked. With no offers it has `Gap::WorkLimit`.
- A goal not kept is marked when a search for a promise's readings ran
  out, or when an unkept condition of its offers is marked. So the mark
  carries up to the want, as it does for a question that ran out. A goal
  that is kept is never marked.
- `unnamable` does not list a variable whose searches did not name it
  where one of them ran out: that search may not have reached the promise
  that names it.

Before a question itself runs out, a mark comes only from a search or from a
goal too long to read, and both are the same whatever was asked first. Stored
answers never carry a question's mark, nor one from a goal too long, but they
can carry a search's.

The most any search in the tests from before #28 finishes unstored is 64,
a single chain down to the depth cap, and the longest goal one reads is 82
bytes, its variables renamed. The Kubernetes example needs none.

### What the limit does not bound

The limit is on descents that cannot be stored. A contract with no loop and
no chain to the depth cap spends none of it, however large its answer. That
answer is not bounded, but it is held once per goal: see The slow shapes, the
large answer.

The text held for one promise is bounded another way (#82). It has at most
256 readings, each with its conditions, and the name of each condition is at
most 4096 bytes and the variables it still holds. So one goal's answer holds,
for each promise, at most the readings, times the conditions, times 4096
bytes, apart from what lies below them. Three things keep to that:

- A condition too long to read is never built (see A goal too long to read).
- A reading is held as its values. Up to 4096 partial ones are put in order by
  comparing their conditions as filled in, piece by piece. The texts are only
  copied where they come to 4096 bytes or less all together. Only the first
  4097 bytes of each are compared: as much as tells a condition that can be
  read from any other. Two too long to read that are the same that far are
  equal, and the conditions beside them decide.
- A reading's goals are built when it is resolved. Once the question has run
  out, the rest are never built.

It does not bound the partial readings' own values. Each of up to 4096 holds
its own, so a promise with 30 shared variables that take values of nearly
4,000 bytes can still pass 400 MB and take minutes.

`validate` asks `over_work_limit()` and `kept_not_in_full()`, which resolve
every root. Before #23 it resolved nothing.

Considered and dropped:

- *Storing answers cut short, keyed by the stack they met.* It bounds
  nothing: the answer itself is as large as the paths.
- *A limit on all descents, stored or not.* Simpler to state, but the count
  would then depend on what the memo already held, and so would the answer.
- *A time limit.* Not repeatable.

### The slow shapes

#23 began with 33 of 610 generated contracts that did not finish in 20
seconds. Its generator is lost, and five of the 33 were never looked at. The
one in `src/resolve/slow_contracts.rs` (#31) writes contracts of the same
kind, resolves each in a process of its own, and fails when one takes over 10
seconds. It is ignored; the command that runs it is at the top of the file.

Every contract found slow has one of these shapes:

| Shape | What bounds it |
|---|---|
| Goals tied into loops, or on chains to the depth cap, descended on every path (#23) | `MAX_QUESTION_WORK`, for each question |
| A candidate search that branches without end (#28) | `MAX_QUESTION_WORK`, for each search |
| A name that grows at each step until it cannot be held (#29) | `MAX_GOAL_LEN` |
| A promise folded into a collective that expands without end (#31) | `reduce()` leaves it as written; see `parameterized-behaviors.md`, the caps |
| The large answer: goals sharing conditions many levels deep (#31) | nothing, but its parts are shared; see below |

Before #31, 13 of the first 622 contracts took over a second, 8 of them over 10,
and the next passed 2 GB. The fourth shape was behind 12 of the 13. After it, none
of 4000 takes over 5 seconds on a quiet machine, everything resolution is asked
of a whole contract counted (measured again at #94). The ten or so that take over one
each have goals over the work limit. The two slowest spend it in candidate searches, many of them, each
within its allowance.

*The large answer.* A resolution reads as a tree, so where each of 24 goals
needs the next by two ways it has millions of nodes. The descent never took
that many steps, since each goal is stored, but every use of a stored answer
copied all of it. Now copies share their offers (`Arc`), so the answer is held
once per goal, whatever number of paths lead to it. What depends on how a goal
was reached is on the copy, not on what is shared (`as_reached_by`). With two
ways at each step, and two conditions nobody promises under the last, resolving
every root:

| Steps | Nodes as a tree | Copied | Shared |
|---|---|---|---|
| 14 | 32,767 | 26 ms, 56 MB | under 1 ms, 5 MB |
| 18 | 524,287 | 387 ms, 822 MB | under 1 ms, 5 MB |
| 22 | 8,388,607 | not run | under 1 ms, 5 MB |

A reader that gathers something from an answer goes through each shared part
once, not once per path (`Resolution::answer_id`): the causes of an
unsatisfied want, the Overview graph and the fold of unneeded alternatives.
The trace, the marks and the unused promises already went by name. So
`validate`, the Overview, the Trace and the Inventory do not depend on the
size of the tree.

What writes the whole tree out does, and that is accepted: `simulate`,
`check-unsatisfied` without `--summary`, the text view and the sequence
diagram. Their output is that long, and it doubles with every step.
With one such condition under the last step, `check-unsatisfied` writes 49,150
lines at 14 steps (0.2 s), 196,606 at 16 (0.9 s) and 786,430 at 18 (3.7 s, 58 MB
of text). It starts to hurt at about
16. The largest answer to a want of the Kubernetes example has 7,260 nodes.
`==` and `Debug` on a resolution walk the tree too.

A limit on the size of an answer was not added: it would leave out what a
reader that gathers can now read in full, to spare one whose output is too long
to read anyway.

## Loops

The descent records each loop as it meets it (#7); there is no second walk.
Nothing on a loop is ever stored, so a loop is met again by every descent
that reaches it, and reusing a stored answer can never hide one. `loops()`
resolves every root (each working behavior, in sort order) and reports what was recorded: each loop once,
rotated to its smallest rotation (the whole lists compared; with no text
repeated, that starts at its first name in sort order).

A loop is listed by text. A gathered row is stopped only by the same
question, its text and the parts filled in (#24), so two rows that read the
same but differ in what was filled in can both be on one loop, and then
that text appears in it twice.

Each root has its own work allowance (see The work limit), and a root that
runs out stops there. So `loops()` gives the loops met before the limit, not
necessarily all of them. `over_work_limit()` names the roots so stopped that
are marked for it, and `kept_not_in_full()` those that are kept. A root not
kept for a reason of its own is in neither (see What a goal that ran out looks
like), so two empty lists do not quite mean the loops are all of them.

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
| #23 | the work limit, and `over_work_limit()` |
| #28 | the candidate search's own allowance |
| #29 | a goal too long to read is refused by the descent too |
| #30 | one guard for the three walks |
| #82 | a condition too long to read is never built |
| #32 | `kept_not_in_full()` |
