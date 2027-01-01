# Agent instructions

This repository is public. Everything in it is readable by anyone.

- Never write a hostname, database URL, token, user name, or any note content here. Tests use throwaway values; the Postgres integration test takes its URL from the environment and is skipped without it.
- The code documentation is the design document. A change in behaviour changes the doc comment in the same commit, starting with the crate-level doc of `notelet-core` if the model moved.
- Three crates (`notelet-core`, `notelet-mcp`, and the umbrella `notelet` that re-exports the core), one table of spaces, one of notes, one of revisions, and the tools listed in `notelet://guides/tools`. Before adding anything, read "What is deliberately absent" in `notelet_core`'s crate doc; most additions belong next to notelet, on top of `note_dump`, not inside it.
- SQL lives only in `notelet-core/src/pg.rs`. Identifiers come from the `Field::column` / `Op::sql` allowlists; every value is a bound parameter. Never interpolate input into SQL text.
- `just check` and `just test` must pass before a commit. Do not run `cargo test --workspace`; use the recipes, which target crates.
- Pushing a topic branch, opening its pull request and merging it are done by a human, or by an agent the maintainer has told to do so for the task at hand. Releasing and deploying are done by a human; `just deploy*` recipes exist for that human.

Read `CONTRIBUTING.md` and `PUBLIC_DEVELOPMENT.md` before changing anything.

## Who does what in an agent session

- Implementation goes to a Sonnet subagent on a topic branch. The main session hands it the spec (the draft written for the issue), the files it may touch, and the verify commands (`just check`, `just test`); it does not implement in the main context.
- Review goes to an Opus subagent that reads the diff against the spec and reports findings; it does not edit. Findings go back to the implementer, not to the main context's own editor.
- The main session integrates: it writes the draft, dispatches, relays findings, commits, and reports. Who pushes and merges is said above.
- Before a push, `just check`, `just test` and `just test-pg-local` pass on the commit that is pushed. An agent merges only after the checks of the pull request pass, and never pushes to `main` directly.
- An agent that was not told to push hands the push and the pull request over as a script, never typed into the chat. It writes the script (`set -euo pipefail`, `cd` into the repo, absolute paths; the three recipes above first, so a failure stops before `git push`, then `git push -u origin <branch>` and `gh pr create --body-file`) and the PR body, and gives the human one line to run it.
- The other commands a session hands to the human (a release, a deploy) go the same way, whatever their length: a script file with an absolute path, one line to run it.
