# Page fixtures

Synthetic saved pages for the extension's tests, one file per site and state:
`evals/pages/<site>/<state>.html`. There are none yet; each adapter adds its own.

Every file here is the output of `tools/scrub`, never a real snapshot: real snapshots stay in the
git-ignored `fixtures-private/`. [docs/fixtures.md](../../docs/fixtures.md) covers taking a snapshot,
running scrub, the leak check and reviewing a fixture before it is committed.
