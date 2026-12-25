# A resolution that explains itself

**Status**: Decided in issue #11. #12 (the promise behind an offer), #13
(the reason behind a gap) and #14 (the behavior an offer keeps) are
implemented. #24 changed what stops a gathered row at the cycle guard;
#28 added `WorkLimit` for a candidate search that ran out; #34 made the
Trace say the reason; #83 made an offer say that readings of its promise were
passed over
**Date**: 2026-11-28

## Goal

A `Resolution` dropped facts the descent had in hand, and its readers worked
them out again: `src/query.rs` asked the tracker whether anyone promises a
goal, and ran the candidate search again, to say why a want fails; the
Inventory resolved a promise's conditions a second time to say whether it
holds; `Marks` ran the match again for every goal it walked.

The result carries those facts. Readers ask the result.

This records what issue #11 decided, so that #12 and #13 do not reopen it.
It reverses one earlier decision, in `parameterized-behaviors.md` §5.4,
which is amended there.

## What the result carries

### An offer names the promise that made it

`Offer` holds the promise's declaration itself, shared: an `Arc<Behavior>`,
read through `offer.promise() -> Option<&Behavior>`. It is the declaration
as the working agent has it, before the goal's bindings are filled in, so
its name is the name as written (`{{x}} is up`).

- `None` for an offer built by hand or read back from JSON.
- Every offer one promise makes for one goal shares one declaration. An
  offer under a gathered row is a copy of the offer for the concrete
  behavior, and names the same promise.
- The bindings are not carried. For one known promise,
  `promise.match_goal(kept)` gives them without a walk over the agents.

Considered and dropped:

- *The name as written.* What the views use, and enough to tell `{{x}} up`
  from `a up`. Not enough to tell apart one name an agent declares twice
  with different conditions, and the Inventory has to find one promise's own
  offer.
- *A position* (its index among the agent's promises). Exact, but it means
  nothing without the tracker that made it, and every reader would go back
  to the tracker for the promise.

Two identical declarations of one agent are one promise.
`Tracker::get_agent_promises` already treats them so.

### A goal with no offers says why

`Resolution` holds a reason, read through `gap() -> Option<&Gap>`:

| `Gap` | The goal has no offers because |
|---|---|
| `Unpromised` | no promise matches it (at the depth cap too) |
| `Loop` | it, or the gathered row, was already in progress: the cycle guard (a row only when something names it) |
| `TooDeep` | the chain reached the depth cap, and some promise matches it (a row only when something names it) |
| `WorkLimit` | the question, or a candidate search it relied on, ran out of work before anything kept it: the descent was refused, or stopped with no offer made, or it is a condition or row whose search ran out without naming what it needed; the resolution is marked over the work limit |
| `Unfound { variables, holds_for_any }` | it is a condition still holding variables, and nothing names a value for `variables`; `holds_for_any` lists the promises that answered them while holding for any value |
| `Waiting` | it is a condition whose variables are each named somewhere, no reading filled them in, and a sibling condition of the same offer is `Unfound` |

- `None` when the resolution has offers, was built by hand, or was read
  back from JSON.
- Resolution decides between `Waiting` and `Unfound` itself, offer by
  offer, once the offer's conditions are put together: it has the search's
  answer for each condition and the offer's other conditions. A condition
  named in full with no `Unfound` sibling is `Unfound` for all its
  variables, with no holders: no set of values fills them together.
- A gathered row for which no name is found is `Unfound`, wherever it is
  met, at the cycle guard and the depth cap too: for the variables its
  search names no value for, with the holders, or, when each is named
  somewhere but no set of values fills them together, for all its
  variables with no holders. A row for which names were found, none of
  which made an offer, takes the reason its first name met. That reason is
  `Loop`, `TooDeep` or `WorkLimit`, never `Unpromised`.
- A condition or gathered row whose candidate search ran out of work
  (#28) before naming every variable is `WorkLimit`, marked, in place of
  `Unfound`: what the search did not reach could have named them.
- A resolution with no offers that ends marked over the work limit is
  `WorkLimit`, whatever else was known.

Considered and dropped: a bare kind, without the variables and the holders.
`src/query.rs` would still run the candidate search for the detail, and the
point is that it runs nothing.

## Beside `cut_short` and `over_work_limit`, not in place of them

Neither mark is a reason for having no offers. `cut_short` sits on a goal
that has offers, none kept, where the reading cap left something untried.
`over_work_limit` sits on a goal the limit refused, and also on a goal with
failing offers whose question, or a candidate search it relied on, ran out
(#28). Both stay exactly as they are. A goal with no offers that has the
mark has `Gap::WorkLimit`, set together.

Considered and dropped: one status in place of the two marks and the reason.
It would change the serialized `cut_short` and `over_work_limit`.

## In-process only

The promise, the reason and whether an offer's promise had readings passed over
(#83) are treated like `bound`:

- **Not part of equality.** Two resolutions with the same name and offers
  are equal whatever reason or promise they carry. The tests that compare
  whole trees are the evidence that answers did not change, and they stay
  unedited. A whole-tree comparison therefore cannot see a wrong reason, so
  each reason has a test of its own that reads it through `gap()`.
- **Not in `Debug`.** CLI `simulate` prints a resolution that way, and its
  output does not change.
- **Not serialized** (`#[serde(skip)]`). The serialized form is byte for
  byte what it was. Nothing outside the process reads either fact.

The promise and the reason depend only on what the memo keys an answer by (a
goal's text; a gathered row's text and the parts filled in) and on the working
agents, so the memo stores them with the answer. `Loop` and `TooDeep` sit only in
answers that are never stored.

## Where each cause in the unsatisfied report comes from

`leaf_causes` maps a reason to a `CauseKind` and decides nothing else.

| `CauseKind` | Read from |
|---|---|
| `Unprovided` | `Gap::Unpromised` |
| `Cycle` | `Gap::Loop` or `Gap::TooDeep` |
| `Unfound { variables, holds_for_any }` | `Gap::Unfound`, field for field |
| `CutShort` | `Resolution::is_cut_short`, as today |
| `WorkLimit` | `Resolution::is_over_work_limit` on the want, as today |
| no cause | `Gap::Waiting` (its sibling is the cause) and `Gap::WorkLimit` (not resolved in full; the want says so) |
| no cause | no gap: a tree resolution did not make |

`Loop` and `TooDeep` are both printed as a cycle, as before; #34 decided
that the printers stay so. What the report prints changed only in the corner
cases listed under "The reason behind a gap, as implemented".

## Which views say the reason

Decided in issue #34. The Trace says it, on the second line of a card with no
offers (`CardKind::Missing`), in the exported page too:

| `Gap` | The card says |
|---|---|
| `Unpromised` | nobody promises it |
| `Loop` | loops back to itself |
| `TooDeep` | not followed: the chain is too deep |
| `WorkLimit` | not resolved in full: resolution, or a search for values, stopped before it finished |
| `Unfound` | no value found for `x`; and, if any, who answers for any value |
| `Waiting` | waits on a condition beside it that no value was found for |
| none (a trail read back) | nothing keeps it |

- The trail places a behavior once, so a card can be reached more than one
  way, with a reason for each: a loop near the want, too deep at the end of a
  long chain. `TrailCard::gaps` holds each reason once, in the order the
  trail reached them, and the card joins them with "; ". Self folding and
  bundling keep them. The trace works nothing out: it reads `gap()`.
- `gaps` is not serialized. It is part of a card's equality, unlike the
  reason on a `Resolution`: the view redraws only when the trail differs, and
  an edit can change nothing but the reason.
- The words for `WorkLimit` and `Unfound` are the ones the Inventory's
  Unsatisfied tab uses, from one place (`frontend/src/utils/reasons.rs`).
- The inspector calls such a card "No offers here", not "Missing": a behavior
  on a loop or past the depth cap is promised, and where a loop comes back
  around it may be held on another card. Under "Rests on" it says "nothing
  further is shown", not that the card is a leaf.
- The strip's explanation of a dependency loop no longer says the behaviors
  below it read as unpromised, which the Trace does not.

The Text view, the Sequence, the Overview and the CLI's printers do not
change: they draw every goal with no offers alike.

## The behavior an offer keeps

Issue #14. An offer under a gathered row names the concrete behavior it
keeps; an offer for a concrete goal names none, since the goal's name
already says it. Every reader wrote the same fallback: the offer's
behavior, or else the goal's name.

The resolution answers it: `Resolution::kept_by(offer)` gives the offer's
own behavior when it answers a gathered row, and otherwise the resolution's
name. The diagram, the promise graph, the trace, the marks, the unsatisfied
report and `marked_offer` all ask it. No field was added, so nothing
serialized, compared or printed changes.

`Offer::get_behavior()` remains, for the other question: whether an offer
answers a gathered row at all.

`src/network_diagram.rs` gave a different answer. It and its only consumer,
the unmounted `PromiseNetworkGraph` component, were removed in issue #35.

## The promise behind an offer, as implemented

Issue #12. `descend` wraps each matching declaration, as the working agent
holds it, in one `Arc` and puts it on every offer that promise makes for
the goal: the unconditional one, the kept ones and the ones not kept. A
gathered row's copies, `as_reached_by` and
`without_unneeded_alternatives` clone offers, and keep it. Nothing
serialized, compared or printed changed.

**The Inventory.** `src/query.rs`'s `conditions` takes the agent, the
promise as declared and the behavior it keeps, and reads the offers in that
behavior's resolution that the agent made by that promise. All conditions
hold if one of them is kept; otherwise the first with the most conditions
holding says which do. The declarations compared are the ones
`get_agent_promises` holds, read off the same working agents, so they are
the ones on the offers, for a SuperAgent folded or unfolded, an Instance
and `{{!self}}` alike; they are compared with their filled-in parts
(`Behavior::is_same_declaration`).

"Held" now means one thing: what the promise's offer says in the resolution
of the behavior it keeps. Before, the Inventory resolved a promise's
conditions on their own, one step lower and with nothing in progress above
them. For a valid contract inside the work limit the two differ in two
cases, and in both the Inventory now says what the chain views say:

- a promise held only by way of the behavior it keeps, the case
  `fold-alternatives.md` describes: not held;
- a promise whose chain of conditions reaches the depth cap from the
  behavior it keeps but not from its first condition (a chain exactly at the
  cap): not held.

One case remains where it resolves the conditions itself: the question for
the behavior ran out of work before it read the promise in full. The promise
then has no offer there, or some offer of it rests on a condition the work
limit stopped, or its offers say that some of its readings were passed over
(#83, below). Such an offer says how far resolution went, not whether the
condition holds. The conditions are then judged exactly as they were before
this change: each as a question of its own, or, for a promise that declares
variables, together through `Resolved::conditions(promise)`, by the reading
where the most hold. The code says so in that one place.

Inside that case the Inventory can still differ from the chain views, as it
did before: a condition the chain shows as stopped at the limit can show as
held, and so can a promise held only by way of the behavior it keeps. A
contract none of whose questions runs out of work never takes this path. A
question can run out and still keep its goal, and then nothing is marked
over the limit (`resolved-view.md`), so `validate` passing does not by
itself mean the path was not taken.

A candidate search that ran out is not a reason (#33), nor is a goal too long
to read (#29). Each sets the same mark with no question running out, and stops
the same way wherever it is asked from. So resolving the conditions apart gets
no further, and loses what the chain knows of the others: a sibling held only
by way of the behavior the promise keeps would read as held. The Inventory therefore asks
whether the question ran out (`Resolved::goal_and_ran_out`), and does not
take it from the mark alone. Once the question has run out, the mark on a
condition does not say what set it, and any of them sends the promise apart.

A behavior whose own name is too long to read has no offers at all, so its
promises' conditions are judged apart as well.

A question can also run out inside a condition that is kept all the same, and
a kept goal is never marked. If the promise had further readings, they are
passed over, and no condition of its offers shows it. So the offers say it
themselves (#83): when `resolve_readings` leaves a reading untried because the
question has run out, every offer the promise makes for the goal says so
(`Offer::has_readings_passed_over`, crate only, and in-process only like the
promise). The Inventory then judges the promise apart. Nothing else needs to
say it:

- a promise passed over whole has no offer;
- a gathered row whose names were not all tried is kept, or it is marked;
- a condition that is kept holds, whatever was skipped inside it.

A promise whose readings were all tried is judged by its own offers, though
its question ran out later. An offer that says so is never among the settled
answers, since the question has run out.

A promise judged apart keeps what its own offers show to hold: they count
among the readings, and the one where the most hold is taken. Apart, a
condition that needs the behavior the promise keeps is no longer a loop. It is
descended in full, and can use up the work before a condition the chain
already showed as kept.

**Marks.** `Marks` walks the offers, not the working agents: for each offer
to a concrete goal, the offer's promise and `promise.match_goal(goal)` give
what was recorded before, the promise's name as kept and its conditions
with the goal's values filled in, once per goal, agent and promise. It
records what resolution reached, so two things are no longer marked:

- the conditions of a promise that matches a goal but made no offer for
  it: the goal was refused at the depth cap or the work limit, or the
  promise was skipped once the question ran out;
- what a parameterized promise "kept" by matching a gathered row's pattern
  text (`{{doc}} shows usage` with `x = {{doc}}`). The offers under a row
  are left to the walk of the concrete behavior each keeps.

## The reason behind a gap, as implemented

Issue #13. `Gap` is public (`promise_tracker::resolve::Gap`), and
`Resolution` holds it in a field that is `#[serde(skip)]` and left out of
the hand-written `PartialEq` and `Debug`. Only `resolve` sets it, and the
crate's tests (`with_gap`). A resolution with offers never carries one.

**Where each is set.**

| Where | Reason |
|---|---|
| `descend` and `resolve_gathered`, refused at the work limit or as too long (#29) | `WorkLimit`, with the mark |
| `descend`, already in progress | `Loop` |
| `descend` at the depth cap | `Unpromised` when no promise of any working agent matches the goal, else `TooDeep`; not descended, not stored |
| `resolve_gathered`, the same row (text and filled-in parts) already in progress | `Loop`: a row in progress has names; not descended, not stored |
| `resolve_gathered` at the depth cap | `WorkLimit`, with the mark, when the row's own search ran out; else the row's own `Unfound` when its search, with its own parts filled in, finds no name; else `TooDeep`; not descended, not stored |
| `descend`, finished with no offers | `Unpromised` when no promise matched, else `WorkLimit` |
| `resolve_gathered`, not kept, its search ran out or a name it descended is marked | the mark; with no offers, `WorkLimit` |
| `resolve_gathered`, no name found | `Unfound`, from the row's own search (the one `gathered_names` starts from) |
| `resolve_gathered`, names found, none made an offer | the reason of the first name descended: `Loop`, `TooDeep` or `WorkLimit`, never `Unpromised` |
| `DescentState::finish`, an answer with no offers marked over the work limit | `WorkLimit`, replacing any other |
| a condition left holding a variable (`ConditionGoal::Unbound`) | when the readings are built: `Unfound` for the variables its search names no value for, with the holders; `WorkLimit`, with the mark, when instead the search ran out; named in full, left to its offer, even when the search ran out |
| `descend`, not kept, a search for a promise's readings ran out or a condition of its offers is marked | the mark; with no offers, `WorkLimit` |
| `resolve_readings`, each offer's conditions once put together | a condition named in full: `Waiting` beside an `Unfound` sibling, else `Unfound` for all its variables, no holders |

The readings are built only while the question still has work: `descend`
passes over a promise with conditions once the question has run out, and
`Resolved::conditions` starts a question of its own. So no search runs after
the work runs out. The search at a row's guards cannot either: a row is
refused first, and a row not refused begins before the question ran out.
"Named in full" is private to `resolve`, and settled before any resolution
leaves it.

The guard that stops a row compares the row's question: its text and the
parts filled in, which is the memo's key for it and what its search reads.
Decided in issue #24; until then the guard compared the text only. The
same text reached two ways (written out by hand, and filled in through
`{{!self}}`) is two questions, and neither stops the other. A row is
stopped only by itself, and then it is `Loop`: a row in progress is
descending one of its names, so it has some. A row nothing can name is
never in progress above itself; it says its own `Unfound` where it is
resolved, and at the depth cap.

Issue #24's example is `by-self`, needing `{{!self}}/{{env}} reads R1` on
agent `web`, and `by-hand`, needing `web/{{env}} reads R1`, where
`{{who}}/prod reads R1` needs `by-hand` and `web/dev reads R1` needs
something nobody promises. `by-self` goes to its row, `web/prod reads R1`,
`by-hand`, the row written by hand, `web/dev reads R1`, and ends there.
`loops()` reports none. Before #24 it also reported none, but only because
`by-hand` sorts first and was settled before `by-self` was asked:
`goal("by-self")` asked cold met a false loop at the second row, which had
no offers there and its one offer when asked after `goal("by-hand")`. Now
the answer is the same whatever was asked first.

A loop is still a list of texts. One that really passes through two rows
reading the same (the example with `web/dev reads R1` needing `by-self`)
lists that text twice.

"Some promise matched but there is no offer" happens only once the question
has run out: until then every group of readings has at least one, so every
promise with conditions makes at least one offer. A goal no promise matches
descends into nothing and so cannot run out, and is never marked.

What the memo stores keeps its reason: it depends only on the memo's key
(a goal's text; a gathered row's text and the parts filled in) and the
working agents. `Loop` and `TooDeep` sit only in answers cut short, which
are never stored. `WorkLimit` can be stored when a candidate search set it,
and never when a question did: a question that ran out stores nothing above
the refusal (`resolved-view.md`). `as_reached_by`,
`without_unneeded_alternatives`, `want()` and `wants()` keep it.

**What changed in the unsatisfied report.** Before, `src/query.rs` asked
`has_provider` and ran the candidate search again by condition name. The
reason resolution gives differs from that in two corner cases that can
occur, and a third that cannot (item 2):

1. A gathered row whose names are found only in two steps (one variable,
   then another), each cut by a loop: a cycle (it was "no value found" for
   all its variables).
2. A gathered row with names, the first of which nobody promises (the
   wording-rule edge). This cannot occur, so no contract shows it:
   - One name is finished by one unification with one promise R. The
     search proposes it from the partly filled goal and R's name, and it is
     ground only when every aligned pair got a value.
   - What `unify` returns is a common instance: the goal and R's name give
     the same text once the values it returns are put in. The wording rule
     only refuses matches, it never accepts one. So the finished name is an
     instance of R's name.
   - `match_ground` backtracks over every split, so it finds every
     instance, and R matches the name.
   - `descend` asks the same working agents with `match_goal`, which is
     `match_ground`. So R is found, the name is promised, and its gap is
     `Loop`, `TooDeep` or `WorkLimit`, never `Unpromised`.

   The search's guards (cycle guard, depth cap) only drop proposals, the
   memo reuses an answer found the same way under the same key, and the
   renaming only renames variables, so none of them changes this. The
   second step is pinned by the test `unify_gives_a_common_instance` in
   `src/components/pattern.rs`.
3. An invalid contract with a condition variable neither in the promise's
   name nor in `forSome`, named in full: "no value found" for all its
   variables, or no cause beside a sibling that is `Unfound` (it was a
   cycle, or "no value found").

Three rules keep the rest as it was: a goal nobody promises is
`Unpromised` at the depth cap too; a row nothing names is `Unfound` at its
guards too; and anything with no offers marked over the work limit is
`WorkLimit` (a row whose first name met a loop and which then ran out of
work is not a cause). Everything else printed, compared or
serialized is unchanged. `Tracker::has_provider` was left with no caller
outside the tests, and was removed in #25.
