# ADR-0027: A planner that uses the model the user picks

- Status: accepted
- Date: 2026-12-17
- Deciders: CoPrime69
- Spike: none; measured on 30 made-up screens, one run for each model

## Context

A command that fits no rule and no single skill, such as "tell me the top story on this page", needs steps
chosen one at a time from what the screen shows. That takes a better model than the one that routes commands.
Cay's own models run on the user's PC, and many PCs have no graphics card for a bigger one.
[ADR-0024](0024-deliberate-path.md) turned a cloud planner down, because v1 was to have no cloud model.
[ADR-0026](0026-cloud-speech.md) has since let one in for speech, off by default and on the user's own key.

## Options

1. **A local model only.** Nothing leaves the PC. The best one measured picked the right step on 26 of 30
   made-up screens, and it would be slow on weak PCs (est.).
2. **The user's own choice of model, off by default** (recommended). A company's model on the user's own key,
   a server the user runs or trusts, or a command-line program the user is signed in to. Better steps on any
   PC, and no RAM for a model in Cay. What the window shows leaves the PC for whoever turns it on with a
   model that isn't on it.
3. **A key that ships with Cay.** No: anyone could take it out of the program, and one person would pay.

## Decision

Option 2. With no planner picked, nothing changes. With one, it takes every command of the user's own that the
rules miss, in place of the router model, and these hold:

- **What leaves the PC,** to the model the user picked and nobody else: the goal's words; the title of the
  window worked in, the list of its controls with what its boxes hold, and its text, which for a web page is the
  start of the whole page and not only the part on show; and the steps done so far, with the names of what they
  acted on. Text it keeps from one window to type in another goes with the later questions, cut to its start. So does what it was shown of the window it left last, and the start of what the five before that said. The check at the end sends the same with the planner's summary.
- **Before the user has finished.** Once four words of a spoken command are settled and are no command Cay knows, those
  words go to the planner once, which says what to open first. So the start of a command Cay then handles itself, or
  that the user cancels, can leave the PC. The maintainer chose this on 2026-12-17 for an earlier start. Nothing of
  the screen goes with it, and typed commands are not affected.
- **What never does:** anything of a window that shows a password box, where Cay stops and asks. Runs of 12 or
  more digits, in any script, with the spaces, dots and hyphens between them, are masked. Cay adds nothing from the
  user's files, contacts or its memory, except what a name of the user's means ("mummy is Mata Z on WhatsApp"), and
  that only when the goal uses the name. If the window worked in shows some of those, they are part of its text.
- **What the command-line program adds.** It tells its model the folder it runs in and the account's email on its
  own. Cay runs it from the drive's root, tells the model to use neither, and never searches for an email address
  the goal doesn't hold.
- **Where it may go.** The places to open first are asked for from the user's words alone, before any screen is
  shown to the model. After that only those can be opened, or ones the goal names. So a page can't choose an
  address, and nothing a page says can be put in one: an address the goal names has to be in it whole. A link on
  the page still leads where the page says.
- **Risk.** The executor's gate and cards decide it, not the model. A goal may only take screen steps, go back a page, open
  apps and pages, press a player's full screen button if the user's words ask for that, or, before any screen is shown, be turned into plain commands that run as if the user had given them. A send waits for "send it", and pay, buy and login are handed back, as for any other command.
- **What runs without asking.** The maintainer chose on 2026-12-17 that a goal does not stop for small steps. So in a
  goal, and only there, a plain button is pressed and text goes into a box without a card. What still waits for
  "yes": a button whose words commit to something (delete, accept, confirm, post and the like), one whose name can't
  be read, anything that submits a form, and a like or another public act. Nothing is put in a cart unless the goal
  asks. The risk taken: a page that saves or shares what is typed as it is typed gets the text before any card, and a
  button that does more than its name says gets pressed.
- **Who can start one.** Only the user's own live words, typed or spoken. A coding agent, a routine, or a joined
  command that has waited for something goes to the router model as before.
- **Done is checked.** When the planner says the goal is met, a second question asks if the steps and the
  window agree. It goes to a small model for Anthropic's models, else to the same one. A "no" goes back to the planner once. The
  next "done" stands, and so does the first if the check can't be made.
- **Keys** live in Windows Credential Manager, never in a file, a log or a command line. A company's key goes
  only to that company. Plain `http` is taken only for a server on this PC.
- **Nothing asked or answered** is written to a file or a log by Cay.

**Measured.** The command-line program's larger model picked the right step on 29 of 30 made-up screens, at a
median of 2.8 s a step. Its small one got 23 of 30, at 3.0 s. One run each, so a point or two is noise.
These are single steps on made-up screens, not whole goals on real sites.

## Consequences

- The command-line option uses a sign-in that belongs to another program. Its terms, read on 2026-12-23, tell
  developers to use API keys and don't let another app use its users' plan sign-ins. So only a build made with the
  `cli-planner` feature reads `cli:`. That is for the developer's own test builds, which the `package` workflow
  makes when asked. The builds people download are made without it and take such a setting as no planner.
- **No planner of Cay's own on the PC yet.** On 2026-12-23 a 4B model (Qwen3-4B, Q4_K_M, about 4.4 GB of video
  memory with room for two questions) finished 10 of the 37 whole tasks that need a planner. It answered in 0.3 s
  (median), but copied the examples it was shown, pressed the wrong button once, and often gave steps that don't
  exist. A bigger one doesn't fit beside Cay's speech on a 6 GB card. The user's own server still works.
- **Each company has a usual model,** its small one, so picking one is a press and not a name to type.
  On 2026-12-23 OpenAI's (`gpt-6-luna`, low effort) finished 62 of our 65 whole tasks, and 65 after the planner was
  told what a clicked switch is now set to. One run each; a question took 1.3 s (median). The other three companies'
  are checked against their documentation only.
- The command-line program is started ahead of each question, because starting and ending it took most of the time:
  2.3 to 3.6 s for a question before, 0.7 to 0.8 s now (one laptop, a few questions each, the larger model).
  The first starts at the press of the hotkey, before anything is said, and is told nothing until there is a
  question. While a goal runs, one waits for the next step and one for the check, about 140 MB each. They end
  with the goal, and one that is not used ends after 60 s (est.).
- A planned step can still take seconds, since it waits for the model. So a loop now stops to ask after
  25 steps or 240 s (est.), where it was 15 steps or 60 s.
- With a planner on, a command the rules miss leaves the PC even if the router model on it would have known it,
  misheard ones included.
- What the model's maker keeps, and for how long, is covered by its own terms. The user's account pays.
- The README, CONTRIBUTING and [the user's page](../cloud-speech.md#a-planner-of-your-choice) now say so, and
  so do Settings, the first-run screen and the website.
- Section 15b of [the architecture](../architecture.md) says how it works.
