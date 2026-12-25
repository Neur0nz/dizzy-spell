---
name: deliver
description: Take a dizzy-spell goal from idea to shipped. Design it, build it, run the PR gate, have a fresh agent review the diff, resolve must-fix findings, then squash-merge into integration. Use when asked to /deliver, ship, land, or merge a change.
argument-hint: <what you want accomplished>
---

# Deliver

The goal:

> $ARGUMENTS

Take this to **squash-merged into `integration` and pushed**. Stop at "merged", not at "looks
done".

A maintainer's own session may squash-merge into `integration` without asking about each change.
**Anyone else stops at an open pull request** (step 4.2), for a maintainer to merge. `main` gets that
work in batches, one squashed pull request from `integration`, when the maintainer asks. Anything
that cannot be undone (a batch or a release into `main`, a tag, a force-push, a message outside the
project) needs the maintainer's go-ahead.

## 1. Design and build

If something the work rests on is ambiguous and a wrong guess would be expensive to undo, ask one
focused question; otherwise take the most likely reading, say which, and go. Write the failing
test first where a test can show the bug or the behaviour.

## 2. Gate

`CLAUDE.md` ("What to run when") decides what runs when: `scripts/check.py fast` before each
commit you push, `scripts/check.py gate` once when the pull request is ready. Never run `deep`
from here.

## 3. Review and resolve

**Skip this phase** for docs-only, `.claude/`-only and mechanical changes (renames, version
bumps, formatting), and for diffs small enough that you can see the whole thing at once.

Otherwise, run one review in a fresh context: an Agent given the diff and the goal, not your
conclusions. Ask for **must-fix findings only**: correctness, the stated requirement, and
"is this the smallest change that does it". Nits are listed separately and never block. The
reviewer reports file, line, what is wrong and what breaks; it does not edit code.

Hand **all** must-fix findings at once to a **separate resolver agent** (or resolve them
yourself if you did not write the code under review): the one who found a problem is badly
placed to choose the fix. The resolver:

- **Verifies each finding first**, ideally with a failing test. Findings are often right about
  the facts and wrong about the consequence.
- **Rejects what does not survive**, and records why in the code or commit so that it is not
  raised again.
- **Chooses the best fix, not the smallest.** It may go wider than the finding when that is
  cleaner or matches the sibling code path.
- **Fixes the prose too.** A comment or doc that no longer matches the code is a defect.

**Stop at the first round with no must-fix findings.** A second round runs only if the first
found something, and it reviews only the resolver's diff. If the same class of finding comes
back, the design is wrong: go back to it rather than loop.

## 4. Ship

1. Push your branch and open a pull request against `integration`, following any pull request
   rules in your session (attribution lines, assignee, review request).
2. Run the gate on the final state if it has not passed on it yet.
3. Squash-merge. With only `gh api`:
   `gh api -X PUT repos/Neur0nz/dizzy-spell/pulls/<n>/merge -f merge_method=squash`.
4. If the merge is refused because `integration` moved, merge `origin/integration` into your
   branch, rerun only the gate steps the incoming changes could affect, and merge again.

If a gate failed or a phase was skipped, say which and why in the pull request.
