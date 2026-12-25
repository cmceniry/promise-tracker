# Assembling the working agents

**Status**: Implemented (issues #52 to #56)
**Date**: 2026-12-24

## Goal

One module takes the declared items (Agents, SuperAgents, Instances) and the
fold choice, and returns the working agents, the membership facts the views
ask about, and who wrote each promise. `Tracker` keeps the items, calls it,
and drops the memo.

This records what issue #51 decided, so that later changes do not reopen it.

## The shape

### A function that returns a value

```rust
// src/assembly.rs
pub(crate) fn assemble(declared: &Declared, fold: bool) -> Assembly;
```

`Declared` is the three lists of items, borrowed from `Tracker`. `Assembly`
holds the working agents, who wrote what they promise and want (`Written`),
and the membership graph. The names may change; these do not:

- Assembly reads only the items and the fold choice. It never sees the memo,
  and never resolves anything.
- `Tracker::rebuild` is its only caller, and is still the only place the
  working agents are assigned and the memo dropped (`resolved-view.md`, Where
  it lives and how long).
- It does not fail. What is wrong with the items is reported through
  `Tracker::problems()`, which stays the one list.

Dropped: *`Tracker` changing itself*, as it did before. Every part of assembly
can then read every field, and nothing says which it needs.

### Adding one item at a time stays

`add_agent`, `add_superagent`, `add_instance` and `add_item` stay, and each
rebuilds. About 600 calls in the tests use them, and those tests, left
unedited, were the evidence that the move changed nothing. Production code uses
`add_items`, which rebuilds once. (The CLI's `process_file` was the one
exception. It is gone: `agents` and `simulate`, its two callers, load through
`load_tracker` as the other commands do.)

### One agent for each name

The working agents are a `BTreeMap<String, Agent>`: whatever shares a name is
merged into one. (Before #55 each name had a `Vec<Agent>`, which never held a
second.)

### Membership facts come from the items alone

The membership graph (`Membership`) is built once from the items, and `Tracker`
keeps it beside the working agents. It holds each collective's members in
declaration order, and for each whether it is a collective, an agent or
nothing. `collective_members`, `folding_collectives`, `membership_cycles` and
`unknown_members` read it, and so does assembly. One walk goes down it, depth
first, and gives the collectives, agents and loops it meets. The fold choice is
not among the graph's inputs, so their answers cannot depend on it.

## A reference names one declared thing

A SuperAgent's member and an Instance's base are references. One lookup says
what each names, a collective, an agent, or nothing:

| Reference | Names |
|---|---|
| a member, or a base with no kind | the collective of that name; if none, the agent |
| `base: SuperAgent/x` | the collective `x` |
| `base: Agent/x` | the agent `x` |

Agents declared in several documents under one name are one agent, merged, and
so are collectives. That goes for a base too: `base: Agent/b` copies every
document that declares the agent `b`, merged in the order declared, before the
bindings are filled in. (Before #54 it copied the first only, though a
collective holding `b` took them all.)

The lookup is `Membership::named`. The kind asked for is matched there and
nowhere else.

**A template is a thing, not a name.** What a reference names becomes a
template; something of the other kind with the same name does not. With an
agent `x`, a collective `x` and `base: Agent/x`, the folded collective `x`
stands, and `folding_collectives` names it. Before #54 templates were kept by
name alone: that collective did not stand, and what its members promise was
gone, with nothing said.

This also ended one of the exceptions `parameterized-behaviors.md` §8.1 listed,
"where an agent and a collective share a name".
`test_neither_folding_nor_reducing_changes_what_is_kept` has such names in
many of its contracts.

So an agent `x` can stand while the collective `x` is only a template, as an
Instance `x` built on the collective `x` does. The Overview draws a node as a
collective only if the collective of its name stands when folded.

### A reference that names nothing

**A base** that names nothing is reported (`DanglingBase`), and the instance
stands with only its own provides and wants, as before.

**A member** that names no agent and no collective contributes nothing, and:

- it is not a member: `collective_members` leaves it out, and
  `folding_collectives` gives nothing for it.
- it is a problem, `SetProblem::UnknownMember`, once for each collective and
  member. It comes right after the membership cycles in the list. It is not a
  note: something is wrong, and `validate` fails.

A member that names an Instance is the same case, since a collective takes in
Agents and SuperAgents only. Its sentence says that, rather than that nothing
is declared under the name.

Accepted: a file that lists members declared in other files no longer
validates by itself, just as an Instance whose base is elsewhere does not.
`examples/kubernetes/cluster.yaml` alone gives 17 such lines; the directory
gives none.

Dropped: *a note*, which means the simulation's answer can be trusted, and
here a promise may be missing from it; and *staying silent*, which hides a
misspelled member.

The check is `Tracker::unknown_members` (#53). `contract-reading.md` decision 3
has it among the kinds.

## What stands

A *template* describes something rather than being it, so it does not stand
as a working agent.

**Folded** (the default):

- Whatever a member or a base names is a template.
- Every other collective stands as one agent, its members merged in through
  any nesting.
- Every Instance stands, and every other agent.
- What came of a collective, a copy of one included, is reduced last, knowing
  what everything else promises (`parameterized-behaviors.md` §8.1). After
  that, whatever stands under one name is merged into one working agent.

**Unfolded**, no collective stands. Every agent one reaches, through any
nesting, stands on its own, so a promise one member makes to another is an
ordinary promise between two agents. The rule for what stays a template:

1. A collective is *copied* when an Instance is built on it, or when it is
   nested, at any depth, in one that is.
2. The agents that copied collectives reach are templates, and so is an agent
   an Instance is built on.
3. But an agent that any collective *not* copied reaches is not a template,
   whatever step 2 says.
4. Every agent that is not a template stands, and so does every Instance.

Why:

- An Instance of a collective is a copy of the whole folded collective, so it
  is materialized exactly as it is folded. Unfolding what exists only to be
  copied would put its promises on the board twice, once as itself and once
  inside every copy.
- Unfolding never loses a promise. Folded, an agent in step 3 stands inside
  the collective that is not copied, so unfolded it stands on its own.

Collectives that contain one another leave nothing standing when folded. Each
makes a template of the next. Unfolded, the agents the loop reaches stand.

`folding_collectives(member)` gives the collectives that reach `member` and
stand when folded. It asks the folded rule above, and does not write it again.

## Who wrote what

Assembly keeps the **declarations as written**: every promise and want of
every declared Agent and Instance, under the name of the document that wrote
it, with `{{!self}}` bound to that name and nothing else filled in, hoisted or
renamed. They cover every declared item, those that do not stand included.
Promises and wants are two lists of one form.

Beside the working agents, each working promise or want points into its list:

- to the declarations that **made** it. There can be several: two members may
  make the same promise, which is one promise once merged. A promise an
  Instance took from its base points to the base's declaration.
- for a promise, separately, to those **hoisted** into it: the promises whose
  conditions `reduce` put in place of one the collective meets itself. That is
  how the inner writer, and the variable name it wrote, can be found. A
  promise left as written has none.

A pointer also says whether it came through an Instance's copy of its base.

`Agent::merge` and `Agent::reduce` say where each promise and want went, and
`Traced` (`src/assembly.rs`) moves the pointers with them. Filling in values
moves nothing. `Tracker::promise_writers(agent, promise)` gives both kinds of
writer, for a promise as `Offer::promise()` has it. Equal promises of one
agent are one promise, with the writers of each. Two documents of one name
that write the same promise count as one writer.

`unnamable_variables` reads the list and builds nothing. It reads the list
rather than the pointers because a member of collectives that contain one
another is in no working agent when folded, and is still reported.

Who wrote a promise is not part of what the promise is. It is not in
`Behavior`, so it takes no part in equality, the memo or serialization, and
the memo still depends only on the working agents.

Dropped: *a hidden field on `Behavior`.* It would be carried along through
every copy, but `Behavior` would need equality, ordering and hashing written
by hand to leave it out, and wherever equal promises are dropped as repeats, a
writer would be lost without a word.

### Whom `non_ground_wants` names

The one the reader has to correct, which is the name the want stands under
unfolded:

| The want is in | Named |
|---|---|
| a folded collective | the member that wrote it; each, if several did |
| an Instance, of an agent or a collective | the Instance |
| an agent standing on its own | the agent |

So the answer is the same folded and unfolded, but for collectives that
contain one another. (Before #55, folded, it named the collective: `validate`
said `s wants …` where it now says `a wants …`.)

Dropped: *always the writer.* Of two Instances of one base, where one leaves
out a binding, it would name the base, which is right for the other.

## Comments

A working agent shows the comment written on the thing it stands for: the
Agent's, the SuperAgent's or the Instance's own. An Instance without one shows
its base's. Where several documents declare one thing, the first that has a
comment gives it. A collective without one shows none, whatever its members
say.

A collective, an Instance and an Agent of one name can stand as one working
agent. It shows the first of their own comments, in that order, which is the
order they are merged. It shows a base's only if none of them has its own, and
of several bases the first that has one. So assembly keeps a base's comment
apart from the copy until everything of one name is merged.

## Which issue does what

| Issue | From this document |
|---|---|
| #52 | the module and the function, with no change in any answer |
| #53 | the membership graph, once; a member that names nothing |
| #54 | the lookup of a reference, once; templates by kind and name; a base declared several times |
| #55 | the declarations as written and the pointers to them; `non_ground_wants`; the `Vec` goes |
| #56 | the CLI's `process_file` goes, `load_tracker` in its place; the other design docs and `AGENTS.md` describe the result |
