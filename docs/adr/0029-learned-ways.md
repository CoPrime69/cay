# ADR-0029: Learn from how a goal went

- Status: accepted
- Date: 2026-12-22
- Deciders: CoPrime69
- Spike: none; measured on twelve whole tasks of `evals/tasks`, below

## Context

A planner ([ADR-0027](0027-planner.md)) works each goal out from nothing. Asked for the same thing on the
next day, it takes as many questions, about 1 s each, and makes the same wrong guess. "No, the other one"
reached it as a goal of its own, with no word of what "the other one" was about.
[ADR-0021](0021-personal-memory.md) keeps no words of the user's but those after "remember that", so nothing
could be learned from a goal.

## Options

1. **Keep how a goal went, as its words and the steps that worked** (recommended). The steps are taken again
   by name, on what the screen shows then, and the planner takes over where one doesn't fit. It keeps the
   words of a request, which ADR-0021 did not allow.
2. **Keep past goals and show the planner similar ones.** Every question gets longer, none is saved, and old
   goals leave the PC with new ones.
3. **Record and replay clicks.** Fast, and wrong as soon as a page changes. It would keep what pages said.

## Decision

Option 1. A **way** is a goal's words, what the user added to it (an answer, a correction), and either steps or the
commands the planner turned it into.

- **What is kept.** Only the user's own words and a fixed set of steps: what was opened, a search the user
  worded, a press on something the user named or with a plain name such as "Billing" or "Next", and keeping a page's
  text without the text itself. At the first step that is anything else the way stops, and the planner goes on from there. No text of
  a page, no message, no summary and no word a model chose is kept.
- **When.** After a goal that ended well: the check said yes and no step was unsure. Commands are kept only if
  all of them worked and hold no number, day or month the goal doesn't, since "tomorrow" is another date tomorrow. A way that failed, was
  undone or was corrected loses its steps.
- **When it is used.** For the same words, or for the same words around another search or name, as another song on the
  same site. If the whole way fits and the words are the same, the planner's own end is not checked again.
- **It gives no rights.** Each step goes through the same gate, cards and locks as a planned one. A send, a delete, a
  purchase and any other public or final act asks as before, and none of them is ever a step of a way.
- **An answer such as "yes" or "the second one"** means nothing without its question. It is not kept and the way ends
  before it, so the question is asked again.
- **What the user added** goes to the planner with that same request, and with no other. For ten minutes, the last three requests
  a planner had go with the next one, with the steps and the end of the latest, which it had already seen: whether "continue" or "something
  funnier" leans on them only the planner can tell. A command Cay did by itself goes only with a request that points back at
  it, such as "no, the blue one": the user's words, never what it found. Of a command about memory nothing goes.
- **Control.** Settings, Memory lists each way in words, with Edit for what was added, and Delete. "Don't learn" keeps
  none. "Forget everything" deletes them. Words that look like a password, a code or a card number are not kept.
  Rows are sealed as in [ADR-0025](0025-envelope-encryption.md). 200 are kept at most, and one goes after 90 days without use.

The planner may now also say more than one step at a time: up to four that follow for certain, such as the boxes
of one form, and what to look up on the site it opens. Each is checked against the screen and the gate on its own
when its turn comes, so a stop, a card or a changed page still ends the rest.

**Measured** with the command-line program's larger model, two tasks at a time, on one laptop:

| Twelve tasks | Passed | Total | Questions |
| --- | --- | --- | --- |
| before | 12 | 117 s | not counted |
| the first time | 12 and 12 | 91 and 99 s | 53 and 52 |
| the same words again | 12 and 12 | 64 and 65 s | 31 and 30 |

"Before" is one run; the others are two. These are pretend sites that answer at once. A real page adds its own loading time to each.

## Consequences

- This amends ADR-0021: the words of a request that worked are now kept, sealed, on the PC. They are listed and
  can be deleted, and the privacy page says so.
- A wrong way costs a step or two before the planner takes over, and is dropped if the goal fails.
- Steps are not run in parallel. There is one mouse and one window in front, and nearly all the time goes to the
  model's answers.
