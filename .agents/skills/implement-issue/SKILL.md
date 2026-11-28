---
name: implement-issue
description: Plan, implement, verify, and commit a GitHub issue of this repo end to end
argument-hint: [issue-number]
disable-model-invocation: true
---

Work the GitHub issue whose number was given when the skill was invoked. Everything that touches GitHub goes through `gh`. Write a comment body to a temporary file outside the repo and pass it with `--body-file`.

## 1. Read the issue and where it sits

- Read it with `gh issue view <issue-number> --json number,title,body,state,url,labels,comments`, every comment included: later comments refine or overrule the body. Stop and say so if it is closed or is a pull request.
- Read its parent, if it has one (`gh api repos/cmceniry/promise-tracker/issues/<issue-number>/parent`). The parent holds the problem, the constraints and the order of the parts.
- List its sub-issues, if it has any (`gh api repos/cmceniry/promise-tracker/issues/<issue-number>/sub_issues`).
- A parent with open sub-issues is not implemented directly. List the open ones in the parent's order, name the first whose prerequisites are closed, and ask me which to work on.
- A sub-issue says which issues it comes after. If one of those is still open, stop and say so; go on only if I say to.

## 2. A decision issue changes no code

Some issues decide something first; the body says "Nothing here is code yet". For one of those, read the code and the design docs it names, lay out each question with its options and your recommendation, and ask me. Write the answers into `docs/design/` as the issue's "Done when" list says, then go to step 6. Steps 3 to 5 do not apply.

## 3. Plan

Ask me about anything ambiguous first; a posted plan has no open questions. Then attach the plan to the issue as a comment (`gh issue comment <issue-number> --body-file ...`). The plan says:

- what will change, and in which files;
- which tests are added, and which must pass unchanged;
- how each item of the issue's "Done when" list is met;
- which `docs/design/` passages the change touches, and plainly if it contradicts one.

An issue's line numbers are as of the commit it names. Find the code again rather than trusting them.

## 4. Implement

Start a subagent, using an appropriate model for the issue's complexity, to implement the plan (an agent that has no subagents does this step itself). Leave the work uncommitted.

## 5. Verify

Start another subagent, using an appropriate model for the issue's complexity, to verify the work: review the diff against the plan and the "Done when" list, and run the tests of every crate touched (see the Testing and Rust sections of `AGENTS.md`). An agent that has no subagents does this step itself. Fix what it finds and verify again.

## 6. Commit

When verification is clean, wait for me to check the work. Then show me the proposed commit message, and commit once I approve, following the Git section of `AGENTS.md`. The message ends with `Closes #<issue-number>` and the issue URL (`https://github.com/cmceniry/promise-tracker/issues/<issue-number>`), each on its own line. Do not push.

Interrupt and ask clarifying questions whenever needed.
