# A resolution that explains itself

**Status**: Decided in issue #11. To be implemented in #12 (the promise
behind an offer) and #13 (the reason behind a gap). #14 (the behavior an
offer keeps) is implemented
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
