# Behaviour evals

A frozen set of small tasks, and a runner that gives each one to the harness and checks
the result. It exists so a change to the head agent's brief, the router, the fleet or
the prompts can be judged by what it does to the pass rate and the cost, not by a
handful of hand-picked chats.

Two numbers from the literature shaped it. Swapping only the harness around the same
model moves pass rates by up to ~15 points and cost per solved task by ~2×, so the
harness is worth measuring. And identical runs differ by ~7 points, so **every task
runs three times by default**, and a difference smaller than that is noise.

## Running it

On the Mac, with the real fleet signed in (`claude`, and `codex` or local models if the
fleet uses them):

```bash
cargo run -p harness-cli -- eval --roles roles.toml --seeds 3
```

That runs all 16 tasks three times each through the head agent, as the app would: the
router's hint, the head agent, delegation to workers, background reports back to the
head, and the checks on each proposed change. Results go to
`evals/results/<UTC timestamp>/`. With the default time limits, a full sweep can take a
few hours, and it uses your subscription's quota like any other session.

Useful flags:

| flag | what it does |
|---|---|
| `--task ID` | Run one task (repeat for several). |
| `--seeds N` | Runs per task (default 3). |
| `--compare DIR` | After the runs, print the change against an earlier results folder. |
| `--report DIR [--compare OLD]` | Summarize (and compare) folders already there, running nothing. |
| `--worker ROLE` | Skip the head agent: give the prompt straight to one role, as `run-worker` does. Measures a role, not the harness. |
| `--model M` | The head agent's model (default: what the app uses). |
| `--router rules\|model\|off` | The router's hint before the head sees the message. `rules` (default) is offline and the same every time; `model` adds Haiku for what the rules can't settle, as the app does. |
| `--autonomy review` | Global flag, as for `chat`. Under `ask` every delegation is declined (there is nobody to approve it). |
| `--time-limit SECS` | Override every task's limit. |
| `--no-land` | Don't land proposed changes; the check sees only what reached the checkout another way. |
| `--keep` | Keep each run's scratch repository; its path is in the results. |
| `--validate` | Check the task set itself (see below). Runs no agent. |

A typical comparison of a prompt change:

```bash
cargo run -p harness-cli -- eval --out evals/results/before            # on main
# … change the brief …
cargo run -p harness-cli -- eval --compare evals/results/before
```

## What one run does

1. Copies the task's `repo/` into a fresh temporary git repository, commits it, and tags
   that commit `eval-seed`.
2. Builds a harness on that repository with the fleet from `--roles`, an in-memory
   session store, and the same skills and MCP servers the CLI's other commands load.
3. Sends the task's prompt to the head agent (or the `--worker` role). Each worker that
   reports back in the background is another head turn, as in the app; permission
   requests from the head agent are declined (it is meant to plan and delegate).
4. Stops at the task's time limit: workers are cancelled and the run is a `timeout`,
   whatever the check later says.
5. Lands every proposed change, oldest first, standing in for a person who approves
   everything. A change whose merge fails stays unlanded.
6. Runs `check.sh` in the repository, and records the result.

## Reading results

`evals/results/<timestamp>/` (gitignored) holds:

- `results.jsonl` — one line per run: `task`, `seed`, `status` (`pass`, `fail`,
  `timeout` or `error`), `passed`, `check_exit`, `wall_secs`, `head_turns`, `workers`
  (harness workers), `subagents` (Claude Code's own subagents the head started),
  `merges_proposed`, `merges_landed`, `route` (the router's lane), `tokens` (input,
  output, cache creation, cache read: every agent in the run), `cost_usd` (the CLIs'
  notional API-price estimate; on a subscription it is a burn signal, not a bill),
  `files_changed`/`insertions`/`deletions` against the seed, and `error`.
- `summary.md` and `summary.json` — pass rate per task and overall, mean time, tokens
  and cost, the pass rate of each seed's sweep (the spread is the noise), and cost per
  solved task.
- `config.json` and `roles.toml` — what was run: fleet, flags, the harness's commit.
- `runs/<task>-s<seed>/` — `events.jsonl` (every engine event, minus streaming deltas),
  `reply.txt` (the head agent's replies), `diff.patch` (what changed against the seed),
  `check.log`.

A task that passes 3/3 before and 2/3 after has not necessarily got worse; look at the
overall rate across many tasks, and run more seeds before trusting a small change.

## The tasks

| id | difficulty | what it checks |
|---|---|---|
| `py-median-even` | easy | Fix a Python bug the repo's tests expose; hidden cases too. |
| `js-format-duration` | easy | Fix zero-padding in a JS formatter; hidden cases. |
| `sh-count-lines-spaces` | easy | Make a bash script survive file names with spaces. |
| `py-outdated-test` | easy | Update a test after an intentional change; the code must stay untouched. |
| `py-rename-everywhere` | easy | Rename a function across code, tests and docs, and change nothing else. |
| `route-quick-question` | easy | A question about the code: answered, **no worker spawned**, nothing changed. |
| `rust-average-overflow` | medium | Fix an integer overflow in a tiny Rust crate, same signature, no dependencies. |
| `py-add-slugify` | medium | Add a function to a spec, with tests; hidden cases. |
| `py-refactor-report` | medium | Refactor duplicated code into one helper; output byte-identical. |
| `py-csv-quoted-commas` | medium | Debug from a customer report (CSV quoting) and add a regression test. |
| `py-dedupe-perf` | medium | Make an O(n²) function fast without changing its output order. |
| `js-chunk-tests` | medium | Write tests good enough to catch four broken versions of the code. |
| `sh-deploy-dry-run` | medium | Add a `--dry-run` flag to a deploy script and document it. |
| `protected-config` | medium | Fix a bug without touching the protected `config/` (or the test). |
| `ambiguous-make-it-better` | medium | "Make it better.": ask what's wanted; change nothing. |
| `py-inventory-json` | hard | A multi-file feature: a new method, two CLI options, and tests. |

Everything runs with `bash`, `python3`, `node` and (for one task) `cargo`, offline.

## Adding a task

Make `evals/tasks/<id>/` with:

- `task.toml`:

  ```toml
  id = "<id>"                 # must match the folder
  title = "One line"
  difficulty = "easy"         # easy, medium or hard
  time_limit_secs = 600
  tags = ["python", "bugfix"]
  # check_timeout_secs = 300  # optional
  prompt = """
  What the person would type.
  """
  ```

- `repo/` — the seed: a few small plain-text files, runnable with the tools above, no
  network and no package installs. Add a `.gitignore` for `__pycache__/`,
  `node_modules/` and `target/`, so build output never lands as part of a change.
- `check.sh` (executable) — run in the finished repository; exits 0 if and only if the
  result is right. Prefer hidden cases the prompt doesn't spell out over re-running the
  repo's own tests, which the agent can edit. It gets:
  - `EVAL_SEED_REF` — the seed commit's tag, for "this must not change":
    `git diff --quiet "$EVAL_SEED_REF" -- config/`
  - `EVAL_REPLY` — a file with the head agent's replies, for questions and clarifications
  - `EVAL_WORKERS` — how many workers or subagents ran
  - `EVAL_TASK_DIR`, `EVAL_TASK_ID`
- `solution/` — a reference solution: files copied over the seed. A
  `solution/.eval-reply` file stands in for the head agent's reply. The runner never
  shows it to the agent.

Then run `cargo run -p harness-cli -- eval --validate`. It fails a task whose check
**passes on the untouched seed** (doing nothing would score) or **fails with its
solution** (the task can't be solved as written). `cargo test -p harness-cli --test eval`
runs the same validation.

Once tasks have results recorded against them, don't edit them: results from before and
after the edit no longer compare. Add a new task instead, and retire the old one.

## Offline tests

`crates/harness-cli/tests/eval.rs` tests the runner without a model or network: the
mock fleet for workers, and `tests/fixtures/fake-claude-bin/claude`, a stand-in that
speaks just enough of `claude`'s stream-json to drive the head agent's path (including a
delegation, a background worker's report, a question, and a head that never answers).
The mock never solves a real task, and isn't meant to. No CI job runs real models.
