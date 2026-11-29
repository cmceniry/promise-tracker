# A resolution that explains itself

**Status**: Decided in issue #11. #12 (the promise behind an offer) and
#14 (the behavior an offer keeps) are implemented; #13 (the reason behind a
gap) is to come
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
- *A position* (variant, index among its promises). Exact, but it means
  nothing without the tracker that made it, and every reader would go back
  to the tracker for the promise.

Two identical declarations of one agent are one promise.
`Tracker::get_agent_promises` already treats them so.

### A goal with no offers says why

`Resolution` holds a reason, read through `gap() -> Option<&Gap>`:

| `Gap` | The goal has no offers because |
|---|---|
| `Unpromised` | no promise matches it |
| `Loop` | it, or the gathered row, was already in progress: the cycle guard |
| `TooDeep` | the chain reached the depth cap |
| `WorkLimit` | the question was out of work and the descent was refused |
| `Unfound { variables, holds_for_any }` | it is a condition still holding declared variables, and nothing names a value for `variables`; `holds_for_any` lists the promises that answered them while holding for any value |
| `Waiting` | it is a condition whose variables are each named somewhere, but it shares one with a sibling condition that is `Unfound`, so no reading was completed |

- `None` when the resolution has offers, was built by hand, or was read
  back from JSON.
- Resolution decides between `Waiting` and `Unfound` itself. It has which
  conditions share a variable, and the search's answer. A condition that
  shares a variable, is named in full, and has no `Unfound` sibling is
  `Unfound` for all its variables, with no holders: no set of values fills
  them together.
- A gathered row for which names were found, none of which made an offer,
  takes the reason its names met: `Loop`, `TooDeep` or `WorkLimit`. A row
  named in part only is `Unfound` for all its variables.

Considered and dropped: a bare kind, without the variables and the holders.
`src/query.rs` would still run the candidate search for the detail, and the
point is that it runs nothing.

## Beside `cut_short` and `over_work_limit`, not in place of them

Neither mark is a reason for having no offers. `cut_short` sits on a goal
that has offers, none kept, where the reading cap left something untried.
`over_work_limit` sits on a goal the limit refused, and also on a goal with
failing offers whose question ran out. Both stay exactly as they are. A goal
the limit refused has the mark and `Gap::WorkLimit`, set together.

Considered and dropped: one status in place of the two marks and the reason.
It would change the serialized `cut_short` and `over_work_limit`.

## In-process only

The promise and the reason are treated like `bound`:

- **Not part of equality.** Two resolutions with the same name and offers
  are equal whatever reason or promise they carry. The tests that compare
  whole trees are the evidence that answers did not change, and they stay
  unedited. A whole-tree comparison therefore cannot see a wrong reason, so
  each reason has a test of its own that reads it through `gap()`.
- **Not in `Debug`.** CLI `simulate` prints a resolution that way, and its
  output does not change.
- **Not serialized** (`#[serde(skip)]`). What `wpt` hands to JavaScript is
  byte for byte what it was. Nothing outside the process reads either fact.

Both depend only on the goal and the working agents, never on how the goal
was reached, so the memo stores them with the answer. `Loop` and `TooDeep`
sit only in answers that are never stored.

## Where each cause in the unsatisfied report comes from

Once #13 is done, `leaf_causes` maps a reason to a `CauseKind` and decides
nothing else.

| `CauseKind` | Read from |
|---|---|
| `Unprovided` | `Gap::Unpromised` |
| `Cycle` | `Gap::Loop` or `Gap::TooDeep` |
| `Unfound { variables, holds_for_any }` | `Gap::Unfound`, field for field |
| `CutShort` | `Resolution::is_cut_short`, as today |
| `WorkLimit` | `Resolution::is_over_work_limit` on the want, as today |
| no cause | `Gap::Waiting` (its sibling is the cause) and `Gap::WorkLimit` (never descended; the want says so) |

What the report prints does not change. `Loop` and `TooDeep` are both
printed as a cycle, as before; telling them apart in print would be a new
decision.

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

`src/network_diagram.rs` was checked and gives a different answer. It links
a gathered row's provider under the row's pattern text, never under the
behavior the offer keeps. Its only consumer, the `PromiseNetworkGraph`
component, is not mounted in any view. Making it agree means deciding how
that graph draws a gathered row, a view decision left open.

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
limit stopped. Such an offer says how far resolution went, not whether the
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
