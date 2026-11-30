# AGENTS.md

rigor-rs is a faithful Rust port of the Ruby reference (`reference/rigor`, a
pinned submodule). **The reference is the oracle.** For any behaviour, read the
reference source AND probe the oracle; never reconstruct semantics from memory.

## Where things live

- **Issues** (GitHub, `gh` CLI; external PRs are also a triage surface):
  `docs/agents/issue-tracker.md`. Triage labels: `docs/agents/triage-labels.md`.
- **Domain language + decisions**: `CONTEXT.md`, `docs/adr/`
  (`docs/agents/domain.md`).
- **Oracle invocation + pin bumps**: `UPSTREAM.md`. Read its three "Oracle
  invocation hazard" sections before your first probe.
- **What to pull next**: `docs/CURRENT_WORK.md` (the baton). Subsystem map:
  `docs/PORT_BACKLOG.md`. Measured outcomes: `docs/notes/`.

## Work loop (one issue → one PR)

Async agents share one GitHub account, so the claim protocol below is the only
thing that stops two agents taking the same issue.

1. **Pick.** Your thread's role (Clusters → Threads) says which queue to read.
   - Critical-path thread: the lowest-numbered open `slice` issue of the
     active cluster whose `Depends on:` issues are all closed:
     `gh issue list --label slice --label cluster:<name> --search '-label:in-progress'`.
   - Independent thread: an open `ready-for-agent` issue that is not
     absorbed: `gh issue list --label ready-for-agent --search '-label:in-progress -label:absorbed'`.
     Prefer `perf` issues, then the second cluster's parallel-safe slices.
   Either way, skip an issue with a linked open PR
   (`gh issue view N --json closedByPullRequestsReferences`). Never pick an
   `absorbed` issue: its cluster closes it. The agent brief comment (for a
   slice, the slice body) is the contract; the body is context.
2. **Claim.** `gh issue edit N --add-label in-progress`, then comment
   `Claimed: branch claude/issue-N-<slug>`. Re-read the comments: if an earlier
   claim exists with no abandon comment after it, the earlier one wins. Remove
   your comment and return to step 1.
3. **Branch.** A fresh worktree on `claude/issue-N-<slug>` cut from
   `origin/master`.
4. **Investigate.** Read the reference code path, probe both engines on the
   brief's rows (see *Probing*), and confirm the claim reproduces on master
   before writing code.
5. **Open the draft early.** After the first commit, push with an explicit
   refspec: `git push origin HEAD:refs/heads/claude/issue-N-<slug>`.
   `push.default = tracking` sends a bare `git push -u` to **master**. Then run
   `gh pr create --draft` with `Closes #N` in the body, and remove
   `in-progress`. From here the draft PR is the in-flight state.
   An issue that lands as several dependent PRs (a split, a layered change)
   stacks them with gh-stack: `harness/split/README.md` → "Stacking the PRs".
6. **Implement, push, keep going.** Run `harness/gate.sh` before each push,
   push, and read CI with `gh pr checks` while you work on (see *Gates*).
   Record the measured outcome in the PR body: the probe tables and the gate
   numbers.
7. **Review, then ready.** When the brief looks done, start the review
   (`docs/agents/review.md`) on that feature-complete head **in parallel
   with CI** — do not wait for CI to go green before starting. Reviewers
   re-probe the parity claims themselves (the `review:full` default; see
   the review tiers). Only on `Approved`, and only once the approved SHA's
   required CI is green (and, for `review:full`, the standing-set fp_audit
   is green), run `gh pr ready`. A non-draft PR means "reviewed, mergeable".
   The agent that owns the PR then merges it itself, under the conditions
   in `docs/agents/review.md` → "Self-merge"; anything outside them,
   including `review:human`, waits for a human.
8. **Fold after merge.** Record what landed, the measured outcome and
   follow-ups on the GitHub issue/PR; durable detail goes in a dated
   `docs/notes/` file or an ADR. Do NOT append a per-PR/per-issue line to
   `docs/CURRENT_WORK.md` — it is not a running log. Write there only
   non-obvious in-flight matters that cross issue boundaries, and prune
   entries that are done or captured elsewhere.
   For a `slice`: tick its line in the epic, run
   `python3 harness/clusters/run.py <name>` on the merged master, and post the
   table on the epic. Close every absorbed issue whose rows all match the
   oracle (Clusters → Closing). Move the epic's unassigned findings that this
   slice now covers into the next slice's body.

**Abandoning a claim:** remove `in-progress`, and comment on the issue with what
you learned and the branch holding any work worth keeping. The ADR or issue text
is the durable record; a branch alone is not.

## Clusters

A cluster is a family of issues with one root cause in one mechanism. It is
worked as an epic plus a sequence of slices, not issue by issue.

- **Epic.** One issue labelled `epic` + `cluster:<name>`: the root cause
  (with reference and port locations), the unified mechanism, the slice list
  (checkboxes, each linking a `slice` issue), the absorbed issue list, and a
  Findings section. Opening a new cluster needs the owner's OK; agents may
  propose one in a PR or issue comment.
- **Slice.** A child issue labelled `slice` + `cluster:<name>`. One slice
  is one PR. Its body states: `Depends on: #A, #B`; the reference functions it
  ports (file:line); the Rust modules it touches; `Kind: neutral` or
  `Kind: switch`; the acceptance commands; what is out of scope. Keep a
  slice under about 800 changed non-test lines; split otherwise. The normal
  claim protocol (Work loop steps 2-5) applies to slices unchanged.
- **Absorbed issues.** Existing issues the mechanism should close carry
  `absorbed` + `cluster:<name>` and no `ready-for-agent`. Nobody fixes them
  one by one. Their repro rows live in `harness/clusters/<name>/<N>.rb`.
- **Findings.** An adjacent gap found while working a slice whose cause is in
  the cluster's mechanism is a comment on the epic, not a new issue:

      Finding (PR #P, review round R)
      Input: <ruby>
      Reference: <tuple>   Port: <tuple>
      Kind: FP | coverage loss | message drift
      Covered by: <slice #> | unassigned

  Also add the input as a row file under `harness/clusters/<name>/`.
- **When a new issue is still right:** the cause is outside every open
  cluster's mechanism; a new FP on ordinary code introduced by the PR
  (label `regression`, fix before the next slice); a reference bug or oracle
  exception; a performance regression; a CLI/config/output divergence.
  Search for a duplicate first.
- **Closing.** After a slice merges, `harness/clusters/run.py <name>` probes
  every row file with `harness/probe.py` on master. An absorbed issue whose
  rows all match closes with a comment naming the slice PR and pasting its
  rows' result. One that still diverges stays open, absorbed, and its rows
  go on the next slice. The epic closes when its last slice lands and the
  run shows no absorbed issue left.
- **Threads.** The critical-path thread takes slices of the active
  cluster, in dependency order, one at a time; the independent thread takes
  perf, then parallel-safe slices of the second cluster that touch none of
  the first cluster's files, then unabsorbed `ready-for-agent` issues.

## Gates

Three tiers, cheapest first. Run each bare and read its exit code: a pipe
(`| tail -1`) reports the last command's status, and a `grep` count misses
clippy's ANSI-coloured lines. Both have let a failing gate through.

**Every push (local, under a minute): `harness/gate.sh`.** It runs
`docs_check.py`, `cargo test -p` for each crate the branch changed, and
`run_snapshot.rb` (0 unregistered FP). Alongside it, run **fresh-dir parity
probes** (`harness/probe.py`) on every row the change touches, plus
**must-still-fire controls**. A suppression is only proven when a nearby row
still fires.

**Every push (CI on the draft, about 6 minutes, `gh pr checks`).** Workspace
tests on Linux; `cargo clippy --workspace --all-targets -- -D
warnings` on the pinned 1.88 toolchain; `run_snapshot.rb`; `snapshot.rb
--check` against the live reference (the two together are `run.rb`); the docs
budget. macOS workspace tests are not part of PR or merge-queue CI — they
run nightly on master, before a release is published, via
`workflow_dispatch`, and on a pull request only when obviously
macOS-dependent paths change, in a **separate** workflow (`ci-macos.yml`)
that does not delay `ci.yml`. That check is advisory and is not part of
`CI required`. The path filter is `crates/rigor-cli/src/pre_eval.rs`
(the only `target_os = "macos"` compile-time branch, for `Dir.glob` case
folding) and the workflow file itself. CI is the authority for clippy: a
newer local clippy disagrees with 1.88 (e.g. `only_used_in_recursion`).
To check locally, run
`cargo +1.88.0 clippy --workspace --all-targets --locked -- -D warnings` in a
fresh `CARGO_TARGET_DIR`: a warm target skips crates that already passed.

**FP sweep.** A CI subset of small public survey corpora runs on every PR
and in the merge queue (workflow `fp-sweep-ci.yml`,
`harness/sweep-corpora-ci.yml`). That check is **advisory** until it is
promoted to required — do not block merge on it. The full standing set
(`harness/sweep-corpora.yml`: mastodon, gitlab-foss, and the same survey
trees at the machine-local checkouts) stays a local or periodic run,
because those trees are large machine-specific checkouts.

**Once, before ready (local, `review:full`).**
- `cargo build --release` then `python3 harness/fp_audit.py --gaps --sweep`:
  0 FP over the standing set, about 3 minutes. The CI subset is not a
  substitute for this. It measures `target/release`, not the debug build
  `gate.sh` makes, and refuses a release binary older than the crate
  sources.
- The review (`docs/agents/review.md`) starts on the feature-complete head
  in parallel with CI; ready and merge still wait for Approved and the
  gates above.

What the gates cannot see, so probe it by hand:

- **Project `sig/`**: the harness and the sweep run core+stdlib only. Probe
  a small project with `harness/probe.py --dir`.
- **Message drift**: the harness keys on (rule, line, col). Diff the full
  tuple, message included.
- **Retractions**: a site the reference stops flagging is invisible to the
  snapshot diff. Only the sweep sees it.
- **Source the fixtures cannot hold**: the fixtures are small, well-formed,
  all-ASCII files. They cannot contain a multi-byte character left of a
  token, a syntax error, or a name that driver code and a later `def` share.
  After a change to scoping, positions or lowering, also run `fp_audit.py` on
  the survey corpora (`harness/README.md`).
- **Time**: the gates compare output, not runtime. After adding a per-node or
  per-predicate hook to reach or flow, time `check` per file, with a timeout,
  on a large tree of installed gems. One such hook took five gem files from
  under a second to over 15 minutes with every gate green (#422).

## Probing

- **Probe with `harness/probe.py`**:
  - `-e 'SRC'` / `-f FILE` compare `check` diagnostics as full tuples plus the
    exit code.
  - `--dir PROJ -e 'SRC'` runs the same inside a copy of a project, for
    project `sig/` and `.rigor.yml`.
  - `--dir PROJ -- ARGS` compares any subcommand's stdout, stderr and exit
    code: CLI, config, baseline and output formats. Channels are a contract:
    baseline `generate` writes to stderr, `drift` to stdout.

  It gives each engine a fresh cwd, pins the checkout plugin, passes
  `--no-cache` to the reference only, and refuses a stale port binary. Each of
  those has produced a false result in a hand-rolled loop.
- By hand, the oracle command is
  `ruby -I reference/rigor/lib -I reference/rigor/plugins/rigor-rbs-inline/lib reference/rigor/exe/rigor check --no-cache …`,
  run from a fresh cwd with explicit file lists.
- Distrust a surprising number until the harness reproduces it. The audit
  harness itself has been wrong.
- **Measure before you build.** A coverage slice needs a `fp_audit --gaps`
  count predicting that it closes gaps. FP-safe flow slices have repeatedly
  closed 0 gaps (`docs/notes/20260706-flow-frontier-exhausted.md`). Predict by
  type, not text: a call chain dies at its first unresolved link, so the
  method named near a gap's column is often not the one to fix. Build the
  slice on a scratch branch and diff the gap set.
  This applies to coverage slices. A `Kind: neutral` cluster slice closes no
  gaps by contract; its measure is a zero diagnostic diff. A `Kind: switch`
  slice predicts with the cluster row run instead: the absorbed issues it
  expects to close.
- A one-file probe is necessary, not sufficient, before crediting a gap row
  to a slice. Confirm the row on the real corpus file and in
  `gap_census.py`, and check that the port's witness path can see the class
  involved: a lone file has no project, so it cannot exercise a predicate
  like "the project does not define this constant".

## Parity bars

- **`check` is diagnostic**: a strict zero-FP subset of the reference. Never
  emit a diagnostic the reference doesn't. Declining (a coverage loss) is always
  the safe side.
- **`sig-gen` and other generative tools**: byte-identity on the methods BOTH
  tools emit. Where the port's sound inference is more precise than the
  reference's current gaps, the extra signature is coverage, not an FP. Add a
  guard only to fix port unsoundness, to match a permanent reference design
  decision, or to skip an emit the port cannot yet elaborate. Prefer porting the
  reference's inference at the source over per-case output guards; the
  reference converges toward more precision.

## Orchestrating subagents

- Claude Code subagents run on Opus 5.5 for every role: investigation,
  implementation and review. Leave `model` unset so they inherit the session
  model. Where the stakes are high, run two independent investigations.
- Every subagent gets its own worktree, read-only ones included: an agent
  without one can switch the main checkout's branch under you.
- An implementer works from a spec that names the
  likely mis-implementations and requires the full *Gates* list. It may
  resolve a spec-vs-oracle conflict toward the oracle; the review confirms it.
- Implementers commit WIP early and often — provider capacity deaths have
  twice destroyed whole uncommitted sessions; a pushed draft is the resumable
  record. The spec should require a first commit + draft PR before deep
  implementation, and investigation findings belong in a commit body or a
  worktree note, not only in the agent's context.
- Implementer pre-push hygiene, alongside `gate.sh`: `git diff` (and
  `git status`) after every edit batch — silent no-op edits have been
  reported as success; `git diff | rg -n 'eprintln!|dbg!|println!'` —
  committed debug output once survived to review; never `cargo fmt --all`
  (it reformats ~120 untouched files); rebase onto `origin/master` when it
  moved — an FP from two branches interacting shows only on the rebased tree.
- Who reviews, and which verdict gates the PR: `docs/agents/review.md` →
  "Who reviews".
- A new worktree starts with an empty `reference/rigor`. Populate it with
  `git submodule update --init reference/rigor`, which reads the main
  checkout's module store at the pin. Never point `REFERENCE_RIGOR_DIR` at
  another checkout (UPSTREAM.md hazard 3).
- To wait for a long run, have its command write a marker file and poll that
  file, or wait on its PID. Two `pgrep -f` waiters match each other's command
  lines and never exit.

## Docs hygiene

- Record hard-to-reverse, surprising, real-tradeoff decisions as ADRs, with
  the slice's **measured** outcome (even "0 gaps, deferred").
- `docs/CURRENT_WORK.md` holds Now/Next only: non-obvious in-flight matters
  that cross issue boundaries. It is not a running log — ordinary facts
  (what landed, follow-ups, per-issue notes) live on the GitHub issue/PR;
  prune entries that are done. Byte budgets are enforced by
  `harness/docs_check.py`.
- Small doc-only changes go straight to master; code goes through a PR.
  Before such a commit from the main checkout, run
  `git submodule update reference/rigor` and check that `git status` shows no
  `M reference/rigor`: otherwise the commit can carry a stale gitlink and
  revert the pin.
