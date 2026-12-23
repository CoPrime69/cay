# Releasing Cay

A release is a GitHub release with the installer, the zip and their hashes. The maintainer decides when it
goes out; nothing here publishes by itself.

## How it is packaged

- `tools/ci/portable_zip.py` builds `cay.exe` and `cay-stt.exe`, and zips them with the Visual C++ runtime,
  the notes on what to try and the licences. `tools/ci/licences.py` collects the crates' licence texts.
- `tools/installer/cay.iss` (Inno Setup) packs the same files. It installs for the current user, without
  admin rights, into `%LOCALAPPDATA%\Programs\Cay`.
- No model is in either. Cay's first start downloads them into `%LOCALAPPDATA%\Cay`. `llama-server` needs the
  Visual C++ runtime and its zips don't carry it, so Cay copies the one beside `cay.exe` into each build's
  folder as it unpacks it.
- Uninstalling asks whether the models, settings, saved keys and memory go too. `/VERYSILENT` keeps them,
  unless `/REMOVEDATA` is given as well.
- The `package` workflow does all of this on a fresh Windows runner. It fails over 65 MB, and runs
  `tools/installer/check.ps1`: install, start, refuse an update while Cay runs, update, uninstall with and
  without the data. The files are the run's artifact for 7 days, which anyone signed in to GitHub can
  download.

Nothing is code-signed yet, so SmartScreen warns on the first run.

## Launch risk: a browser may block the download

On 17 December 2026 Chrome showed "Dangerous download blocked" for the zip of 0.1.0-rc.5, and had let
0.1.0-rc.3 through the same day. Both were artifacts of the `package` workflow.

- **What differed.** Both hold the same files, packed the same way, with the same dependencies. `cay.exe`,
  `cay-stt.exe` and the notes were built anew, as in every build, and the sizes differ by under 2%, the notes
  aside. Microsoft Defender found nothing in rc.5 (signatures of the same day), and the files match the run's
  hashes.
- **Why.** Not known: Chrome gives no reason. The likeliest one is that each unsigned build is a file nobody has
  seen before, from no known publisher. If so, any release can be hit, and one that downloads well today says
  little about the next.
- **What may help.** Signing gives every build the same publisher, though signed files
  [have been flagged too](https://groups.google.com/a/chromium.org/g/chromium-bugs/c/MYP3avobeLs). For a site
  we own, Search Console lists such warnings under Security issues and takes a request for a review, which can
  take days. [Google's page on blocked downloads](https://support.google.com/chrome/answer/6261569) is the one
  to link for users.
- **What not to do.** Don't tell users to turn off the browser's protection. Give the hashes, and say how to
  compare them.

## Checklist for v0.1.0

Before the version is set:

- [ ] Every pull request meant for the release is merged, and `ci` is green on `main`.
- [ ] Run the `package` workflow on `main` with version `0.1.0-rc.1`, and use that installer below.
- [ ] On the baseline laptop: install, go through first-run setup, then try WHAT-TO-TRY.txt by typing and
      by voice. Delete only in a scratch folder.
- [ ] On a PC or a clean virtual machine that never had Visual Studio or the Visual C++ runtime: setup
      finishes, and a command the rules don't know gets an answer. This is the only test of the runtime files.
- [ ] On a PC with no separate graphics card: setup picks the small models, and a typed command works.
- [ ] Idle RAM and RAM with the models loaded, measured and added to docs/benchmarks.md.
- [ ] A sleep and wake, a restart with "start with Windows" on, and a second screen.
- [ ] Uninstall, once keeping the data and once not.
- [ ] The Visual C++ runtime may be passed on by someone with a Visual Studio licence that allows it. Check
      that yours does, Community included (ADR-0014, problem 9).
- [ ] The download page and README give the measured sizes, and say what doesn't work yet.

Cutting it:

- [ ] One pull request sets `0.1.0` in `VERSION`, `Cargo.toml` and `Cargo.lock` (`cargo check`), and in
      CHANGELOG.md puts `## [0.1.0] - <date>` under an empty `## [Unreleased]`. `package` runs on it.
- [ ] After it is merged, run `package` on `main`, with `cli_planner` left off (ADR-0027), and download its artifact. Check the hashes against
      `SHA256SUMS.txt`, and install it once more.
- [ ] Make a draft from those same files, `SHA256SUMS.txt` among them, since the website tells people to compare with
      it. Then read it over:
      `gh release create v0.1.0 --draft --target <merged commit> --title "Cay 0.1.0" --notes-file <notes> <files>`
- [ ] The maintainer publishes the draft.
- [ ] Download the installer from the release page in Chrome and in Edge, compare its hash and install it. If
      one blocks it, see the launch risk above before the website points there.
- [ ] Point the website's download button at the release.

If something is badly wrong after it is out, mark the release as a pre-release or delete its files, say so
in its notes, and fix it in 0.1.1. A published version's files are never replaced.
