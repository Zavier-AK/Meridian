# Meridian — the full guide

Everything Meridian does, in detail. For the short version, see the [README](../README.md).

A hierarchical multi-agent harness that runs on your **subscriptions** rather than API billing.

A head agent plans and delegates; a fleet of workers does the work. The head agent is a
long-lived `claude -p` process, workers are `claude`, `codex`, or local models, and every
one of them authenticates with the OAuth token its CLI already holds.

```
┌─ Tauri app ───────────────────────────────────────────────────┐
│  React UI          head chat │ worker rail │ diff drawer │ meter│
├───────────────────────────────────────────────────────────────┤
│  src-tauri         commands + event forwarding only            │
├───────────────────────────────────────────────────────────────┤
│  harness-core      the engine — no GUI dependency              │
│    orchestrator    one long-lived `claude -p` process          │
│    mcp             axum + rmcp, loopback, bearer-token gated   │
│    agents          claude │ codex │ openai_compat │ openrouter │
│    isolation       worktree │ readonly │ shared │ none         │
│    store           SQLite: sessions, runs, events, usage       │
└───────────────────────────────────────────────────────────────┘
```

## Why this works

Anthropic blocked third-party tools from using Claude subscription credentials, so any
harness that speaks to the API directly needs its own billing. Driving the *official CLIs*
as subprocesses sidesteps that: the CLI reads its own OAuth credentials, and the work is
covered by the subscription.

Three details make it hold together:

**One process, many turns.** The orchestrator runs in streaming-input mode
(`--input-format stream-json`), so a single `claude` process serves the whole conversation.
A fresh `claude -p` call rebuilds its system prompt, tool definitions and `CLAUDE.md` every
time — tens of thousands of tokens before your prompt is even read. Measured against the
real CLI in one session:

| | cache creation | cache read |
|---|---|---|
| turn 1 | 39,306 | 77,922 |
| turn 2 | **906** | 118,666 |

The floor is paid once per session, not once per message. This is why the head chat is
cheap enough to leave running, and why `--resume` is the crash-recovery path here rather
than the normal one.

**A conversation that has grown large starts fresh.** Every request re-reads the whole
conversation, so a long-running head chat gets steadily dearer: three short questions on a
150k-token conversation cost about 1.6M tokens. Meridian notes how big the conversation is
at the end of each turn. Past 60k tokens it is not carried on: before your next message (or
at the next launch), the head agent starts afresh with a recap of the latest exchanges
(about 2.5k tokens, the words only, no tool output). Your chat history is unchanged, and
workers, reviews and notes are untouched.

**`--bare` is never passed.** It skips OAuth and the keychain by design, so it requires an
API key — exactly what this project exists to avoid. API-key environment variables are also
stripped from every child process, because with `ANTHROPIC_API_KEY` set the CLI bills the
API instead of the subscription.

**Local models get a real agent loop for free.** Codex reserves `ollama` and `lmstudio` as
built-in provider ids, so a role with `provider_opts = { model_provider = "ollama" }` gets
tools and sandboxing with no code from us. The raw OpenAI-compatible backend is reserved
for work that needs no tools at all.

## Delegation

The orchestrator does not have its delegation parsed out of prose. The engine hosts an MCP
server on loopback, and Claude Code connects to it via `--mcp-config`, so `delegate(...)` is
a first-class tool call:

| Tool | Purpose |
|---|---|
| `list_roles` | The fleet: model, isolation, what each role is for |
| `delegate` | Run a worker, wait, return its result |
| `delegate_async` | Fan out; returns a worker id immediately, and the head agent is sent a notice when it finishes |
| `check_workers` | A short status of workers still running and the latest finished |
| `collect` | Read a finished worker's result and diff |
| `request_merge` | **Propose** landing a branch — never lands it. A worker that finishes cleanly with changes is proposed by itself, so this is for a stopped or failed worker's partial change |
| `revise` | Send a finished worker's change back to it, on the same branch, with what to fix (at most twice per change) |

A worker whose change isn't waiting for review (it was stopped, or failed partway) has a
**Propose for review** button under its card in the Workers panel.

Nothing has to poll. When a worker started with `delegate_async` (or one you approved under
*Ask*) finishes, Meridian sends the head agent a notice with how it went. The chat shows
these as Meridian's lines, never as messages from you. What a worker reports is cut short
before it reaches the head agent (8,000 characters from `delegate` and `collect`, 400 per
worker from `check_workers`), so one long report can't fill its context for the rest of the
conversation. The full report stays on the worker's card.

A synchronous `delegate` can take as long as its worker needs: the harness tells Claude
Code to wait up to three hours on its tools, rather than the five quiet minutes it allows
by default.

### How many workers, and for how long

`[limits]` in `roles.toml` puts two rails on the fleet:

```toml
[limits]
max_parallel_workers = 4   # more than this wait as queued
worker_timeout_mins  = 90  # a worker running longer is stopped
# budget_tokens_5h   = 3000000  # optional: refuse new workers past this in any 5 hours
# hold_at_window_percent = 90   # edit work waits past this much of the 5-hour window; 0 never holds
# stall_secs         = 600  # quiet this long (3x while a tool runs): stopped, one more go
# retry_after_secs   = 30   # pause before retrying a provider failure
```

**Stuck workers are caught early.** The 90-minute limit is the last resort. Long before
it, a supervisor watches every worker's stream: one that shows no sign of progress for
`stall_secs` (10 minutes; 30 while one of its tools is still running, since a test suite
is quiet), or that makes the very same call six times in a row, is stopped with what it
wrote kept. A worker whose provider failed under it (overloaded, a 5xx, a dropped
connection, but not a rate limit, which sheds to a fallback role instead) is treated
the same way. Either kind gets **one more go** on its own branch, told what happened and
to take a different approach; its card says so, and the head agent hears how the second
go ends. A worker you stopped, one that hit the time limit, or one with no branch
(readonly) is left as it ended.

**Work moves to where there's allowance.** Before it comes to holding, a worker whose
role's subscription has used 80% of its five-hour window (`shift_at_window_percent`, also
in Settings › Limits) goes to the role's `fallback_role` instead, if that has clearly more
room: a local model, which has no window, or the other subscription when its figure is at
least 15 points lower (Codex's comes from its own session files, Gemini's from its CLI). It never moves work to
OpenRouter or another per-token API, since that turns a quota question into a money one,
and it never moves on a missing or stale figure. The chat says when it happens and why.
The head agent always stays on Claude.

**Heavy work waits for the usage window.** When Claude's (or Codex's, or Gemini's) five-hour window is
90% used, a new worker that edits files on that provider doesn't start. It's **held**
until the window resets, then starts by itself. Reviews and tests aren't held, since the
merge gate waits on them, and neither is the head agent, so you can still talk to it.
A held worker sits in the inbox with the reason and the time it will start, with
**Start now** and **Stop**. The figure comes from the provider's own report (see
[the limits panel](#what-the-limits-panel-can-and-cannot-tell-you)), so with no report
yet nothing is held. Only the five-hour window counts: the weekly one resets days away,
and waiting that long is your call. Change the line, or set 0 to turn it off, under
**Settings › Build › Limits**. A delegation the head agent waits on directly (rather than
in the background) is never held, because its tool call would time out first.

The budget counts fresh tokens in this project (input, cache writes and output; cache reads
cost a tenth and aren't counted). Once it's spent, new delegations and plan steps are
refused with the reason, which the head agent passes on; work already running finishes.

A worker stopped by the time limit fails with a note saying so, and whatever it wrote is
kept on its branch to review, as when you stop one yourself.

### If the head agent's process stops

When the head agent's `claude` process ends without being asked to (a crash, or the CLI
quitting), Meridian starts it again on the same conversation and says so in the chat. The
turn it was on does not finish, so ask again if it mattered. If it stops again within a
minute of starting, Meridian leaves it off and tells you to check `claude` in a terminal
and use **Reconnect** in Settings › Claude sign-in.

`approve_merge` is deliberately *not* an MCP tool. It exists only on the host side, driven
by a click in the app, so no amount of model output can land code on its own.

### Showing it a screenshot

Paste an image into the chat box (⌘V), drop one on it, or click **+** to pick files.
Up to six go with a message, shown as thumbnails you can remove before sending.

- **The head agent sees them itself**, in the message.
- **Workers can't**, since each sees only its task text. So every image is also saved in
  the project's `.harness/attachments/` (git-excluded). The head agent is given the
  path to put in a task brief, and a worker opens it with its own Read tool.
- **Big screenshots are scaled down first**, to 1,600 pixels on the long edge. A Retina
  capture then costs a fraction of the tokens, and the model sees as much detail as
  before. PNG, JPEG, GIF and WebP are accepted, up to 5 MB each after scaling.

The CLI takes them too: `harness-cli chat --image shot.png "make it look like this"`.

### Seeing what the agents see

Any image an agent's tools return appears in the chat as a row of thumbnails, labelled
with who took it: the head agent, or a worker's role. Click one to open it full size
(Esc closes it).

- **The head agent has a `screenshot` tool.** It captures a page served on this machine
  (the dev server, a preview) with the Chrome on your Mac, in headless mode. It sees the
  picture, and so do you. Only `localhost` pages are allowed. Chromium, Brave or Edge
  work too; set `MERIDIAN_CHROME` to use another.
- **Workers get a bundled `screenshots` skill.** It shows them how to capture the running
  app with headless Chrome and open the picture with their Read tool. That way they check
  a visual change, and compare it with any mockup they were given, before reporting.
- **Images are saved** in the project's `.harness/screenshots/` (git-excluded). The chat
  and the event log hold only the path. The app reads images back only from that folder
  and `.harness/attachments/`.

### Claude roles delegate the way Claude already does

Opus is trained to hand work to subagents with Claude Code's own `Agent` tool, so the
harness does not make it go through ours for Claude roles. At session start every Claude
role with `worktree` or `readonly` isolation is passed to the head agent as a native
subagent (`--agents`): its brief becomes the subagent's prompt, and its model, tools,
turn limit and permission mode carry over. Codex and local-model roles, which the `Agent`
tool cannot run, stay on `delegate`. The brief tells the head agent which is which.

What stays the harness's job is everything around the subagent:

- **Worktrees.** Claude Code's `WorktreeCreate` / `WorktreeRemove` hooks call back into
  the harness binary, so a native subagent gets the same worktree as a delegated worker —
  under `.harness/worktrees/`, on a `harness/` branch, with the `[worktree]` copy and
  setup steps from `roles.toml` already run.
- **The rail.** `task_started` / `task_progress` / `task_notification` from the stream
  become the usual worker events, so native subagents show up as worker cards with a
  live current tool, their token use, and a diff.
- **The merge gate.** When a subagent finishes, its work is committed to its branch and
  a merge is proposed automatically. It still lands only on your click.

Two findings shaped this. The head agent must not have a session-level deny list —
subagents inherit it — so it is kept read-only by being approved for nothing but
`Read`, `Grep`, `Glob` and `Agent`; anything else waits for you (below). Its tool list
includes every native role's tools, because a subagent can only use tools its session
defines. And in an early run a
head agent that had `Bash` copied a subagent's work straight into the checkout,
skipping review, because the work "wasn't there". The brief now says outright that
absence from the checkout is correct.

A role's subagent definition is fixed when the session starts. If you reassign a native
role mid-session, the head agent is told to reach it through `delegate` until the project
is reopened.

The MCP server binds to an ephemeral loopback port behind a per-session bearer token.
Anything that can reach that port can spend your subscription, so unauthenticated requests
are refused rather than logged.

### When the head agent asks

The head agent is approved to read and to delegate, nothing more. When it wants to do
something else itself — a `git` command, a `.gitignore`, a tool from one of your MCP
connectors such as GitHub — the request appears in the chat with **Allow**,
**Always allow** and **Deny**, and a notification if Meridian is in the background. The
turn waits for your answer.

- **Allow** runs it this once.
- **Always allow** also remembers the exact rule (e.g. `Bash(git add -A)` or a connector
  tool) for the project, in `.harness/allowed-tools.json`. Delete that file to forget them.
  It only appears when there is a rule to remember: a chained command (`a; b | c`)
  doesn't offer one.
- **Allow all** stops asking in this project. The head agent then runs commands and edits
  files without putting them to you, starting with whatever it's waiting on now. To have
  it ask again, open the autonomy menu in the chat bar and tick **Ask before the head
  agent runs a command or edits a file**. The switch is per project, and kept beside the
  remembered rules.
- **Deny** tells the head agent no, and not to look for another way round it.
- **Stop** denies anything still waiting.

The autonomy dial (*Ask* to *Land most*) is about workers' changes and how they land; it
doesn't change what the head agent asks for itself. Workers are unchanged: they run with
their role's tools and never prompt.

### A project with no commits

Workers branch from a commit, so a brand-new repository can't run them. The start screen
and the chat both offer **Make the first commit**: it runs `git init` if needed, adds a
`.gitignore` if there isn't one (`node_modules/`, `.env`, `target/`, `dist/` and the like),
and commits everything else as "Initial commit". Meridian's own `.harness/` folder is never
included. Projects made by voice get this automatically.

## Roles and isolation

Isolation is a per-role property — builders, testers and reviewers need different things.

| Mode | Where it works | Use for |
|---|---|---|
| `worktree` | Own git worktree on its own branch | Builders. Parallel-safe, diff reviewable |
| `readonly` | Throwaway worktree **and** edit tools denied | Testers, reviewers, evaluators |
| `shared` | The project root, behind an advisory lock | Work that must happen in place |
| `none` | No filesystem | Summarize, classify, draft |

`readonly` is belt and braces on purpose: the tool denial states the intent, and the
throwaway worktree means a model that writes anyway touches nothing real. `shared` admits
**one worker at a time** — without that lock, two shared workers editing the same file
silently destroy each other's work.

See [`roles.toml`](../roles.toml) for the default fleet.

### Starting a worktree quickly

`git worktree add` checks out tracked files only: no `.env`, no `node_modules`, no build
output. The `[worktree]` block in `roles.toml` fills that in, in this order:

- `clone` brings in gitignored folders such as `node_modules`, `.venv` or `target` from
  your checkout, as copy-on-write clones. On macOS (APFS) this is close to instant and
  takes no extra disk. Each worker still gets its own copy, so it can't change yours. On a
  disk that can't clone, the folder is skipped rather than copied byte by byte. Folders git
  doesn't ignore are skipped too, so a clone never shows up in a worker's diff.
- `copy` brings in single gitignored files, such as `.env`.
- `setup` runs your commands, for example `npm install --prefer-offline`. After a clone,
  that only tops up what's missing. Avoid `npm ci` here: it deletes `node_modules` first.

## What each request costs

A Claude agent's every request carries its instructions and the definitions of every
tool it has, before any of the work. Claude reads that back from a cache for a tenth of
the price, but it is still read on every request, and it still fills the context window.
Meridian keeps it small:

- **The head agent is one long-lived process**, so its setup is written to the cache once
  per session, not once per message.
- **Each agent gets only the built-in tools it can use** (`--tools`). A worker gets
  `Read`, `Grep` and `Glob`, plus its role's own tools. The head agent also gets `Bash`,
  `Edit` and `Write`, which it has to ask you before using, plus `Agent` and the tools
  of any role it runs as a subagent. Leaving out the rest cut a builder's prompt from
  36.4k to 8.4k tokens, measured with Claude Code 2.1.309. The same delegated task used
  58% fewer input tokens, and the head's turn half as many.
- **Sending work back resumes the worker's conversation**, which is still cached.

The prompt size of each run shows on its worker card ("8.4k prompt"), and the head
agent's beside its model in the chat box, so a change that makes it grow is visible.

## Verification before merge

Set it up from the app: **Settings › Build › Checks before merge** takes the commands, a
reviewer, a second opinion and the time per command, and **Limits** takes how many workers
run at once and for how long. Saving writes `[verify]` and `[limits]` in `roles.toml`,
leaving the rest of the file as it was. Choosing *Land safe* or *Land most* with no checks
set up tells you that nothing will land by itself until there are some.

Every proposed merge is checked before it reaches you, in a fresh checkout of exactly
what would land: the worker's branch merged with your branch as it is *now*, not as it was
when the worker started. Two changes that each pass alone can break together, and this is
where that shows. A branch that no longer merges cleanly fails a **Merge** check naming the
files changed on both sides, so it waits for you. A change that would land by itself is
checked again first if your branch moved while its checks ran. The idea comes from Kun Chen's
[No Mistakes](https://github.com/kunchenguid/no-mistakes), and from Boris Cherny's point
that giving an agent a way to check its work is what makes it good. The checks run
cheapest first:

1. **Change shape**, which is free and always runs. It flags:
   - size;
   - sensitive paths: migrations, auth, `.env`, CI, `roles.toml`;
   - dependency and build changes;
   - deleted files and binaries;
   - code changed without a test touched. A test added inline in the patch counts.
2. **Your commands** from `[verify] commands`, such as `cargo test`. A failure makes the
   change high risk, and its output is shown on the card.
3. **An independent review** by `[verify] reviewer`, a readonly role. It sees the diff
   and can read the checkout, and it must answer in a strict JSON format. A reply it
   can't parse is retried once, then reported as an error, never as a verdict. If the
   first reviewer says medium or high risk, `[verify] escalate_to` takes a second look,
   and its verdict wins. So a cheap local model can handle the easy majority, and Opus
   is only spent on changes that worried it.

**What "done" means is agreed before the work starts.** For work that changes files, the
head agent writes down two to five points that make it finished, drawn from what you asked
for. They sit under **Done when:** at the end of the task, so on **Ask** you can edit them on
the approval card, and a plan step has a *Done when* box. You can write the list yourself in a
request too: a line saying `Done when:` with one `- ` point per line. The worker is given the
points, and the card shows how each came out, with what shows it:

- **Met** or **not met** is the reviewer's answer from reading the code, never the worker's
  word. The reviewer also sees what you said when you sent the change back, so a point you
  have since dropped isn't held against it.
- A point that just says one of your own commands passes (``- `cargo test` passes``) is
  settled by running it. A command you haven't put in `[verify] commands` is never run
  because a list mentions it.
- **Couldn't be confirmed** means the reviewer looked and couldn't tell. **Not checked** means
  there was no reviewer to ask.

A point that isn't met makes the change at least medium risk, gets the second reviewer's
opinion, and goes back to the worker like a failed check. A change with a point not met or
not confirmed never lands by itself. With no reviewer set up, points don't hold a change
back; they only say nobody checked them.

**Failures are fixed before you look.** When a command fails, the change no longer merges
with your branch, an agreed point isn't met, or the reviewer calls it high risk (or makes
a high-severity finding), the change goes straight back to the same worker with exactly what failed and the
commands it must pass. It's checked again from scratch when it's done. That happens up to
`[verify] fix_rounds` times (2 unless you set it, at most 5; also in Settings › Checks),
and only then does the change reach you, with "sent back 2 times automatically and still
failing" at the top of its reasons if it never got there. A reviewer's medium worries and
the free signals are left to you, since chasing taste never ends. If the fixes balloon the
change (three times its first size and 400 lines more), the rounds stop there and say so:
fixes that pile on code usually mean the approach needs your eye. Under **Ask**, nothing
goes back on its own.

**How hard a change is checked depends on the change.** Each one gets a level:

- **Quick** for prose-only changes (Markdown and text, under 250 lines) or when the head
  agent delegated with `rigor: quick`. The reviewer is skipped when your commands will run
  anyway (with no commands, or with an agreed point they don't settle, it still runs), and
  failures go back at most once.
- **Standard** for everything else: `[verify]` as written.
- **Thorough** for anything that touches sensitive paths or is very large, whatever was
  asked, or when the head agent delegated with `rigor: thorough` (plan steps take it too).
  The second reviewer always looks, a reviewer's medium worries are sent back as well as
  serious ones, and the worker gets at least 3 fix rounds. A worker told up front is asked
  to test its change and review its own diff before finishing.

The level shows on the card beside the risk badge when it isn't standard, with why on
hover.

The card leads with a **low / medium / high** badge and the reasons for it. **A change
nothing actually checked is marked *unverified*, never low risk.** The same summary
reaches the head agent through `check_workers` and `collect`. When a check actually
*fails* and the automatic rounds are used up (or off), the app sends the head agent a
one-line note so it can send it back with its own view of what to fix, while you haven't
looked yet. Checks run one at a time, since tests and local models are both
heavy. You can still merge before they finish; the button says "Merge anyway".

```toml
[verify]
commands    = ["cargo test"]
reviewer    = "tester"      # cheap first pass
escalate_to = "architect"   # only when the first pass is worried
```

**A second vendor reviews.** A model reviewing its own family's work shares its blind
spots, so when the first reviewer comes from the same vendor as the model that wrote the
change (Claude reviewing Claude), another vendor's readonly reviewer looks instead, as
long as it can run. The default fleet's `reviewer` role is Codex, so this switches on by
itself the day the `codex` CLI is installed and signed in; until then the configured
reviewer stands. A readonly [Gemini](#gemini-on-a-google-ai-plan) role counts the same way. A thorough change with no reviewer at all gets one this way too. Local
models are never swapped in or out: a local first pass is a choice you made. The card
says who reviewed and why. Turn it off with `[verify] cross_review = false` (also in
Settings › Checks). For a backend whose vendor the config can't tell (an
OpenAI-compatible server that's really a hosted model), set
`provider_opts = { vendor = "google" }` on its role.

**A front-end change comes with pictures.** Tell the checks how to serve your app and a
change that touches its front end (styles, components, templates, `public/`) is shown
running: the app is started in the checkout of exactly what would land, each page you list
is screenshotted, and the same is done on your branch as it is now. The card shows them
side by side as *before* and *after*; click one to see it full size. Screenshots use the
Chrome you already have and only ever open `localhost`. They're evidence, not a verdict:
a page that won't load says so on the card but doesn't change the risk level, and with no
Chrome the step is skipped.

```toml
[verify.preview]
serve = "npm run dev -- --port {port}"   # runs in the foreground; {port} is filled in
pages = ["/", "/settings"]               # up to 6
# port = 4319, ready_secs = 90, before = true, width = 1280, height = 800
```

## Sending work back, and pull requests

A finished change doesn't have to be all or nothing. In the review drawer:

- **Comment on lines.** Click any line of the diff to leave a comment on it; add an overall
  note if you like, then **Send back**. The same worker makes another pass on its own
  branch, told exactly which lines you meant (file, line number and the line itself). A
  Claude worker picks up its earlier conversation, so it remembers what it did and why;
  other backends get the original task with your review appended. The card shows
  *revision 1, 2, …*; when it's done, the whole branch — every pass — is checked and put
  up for review again. Nothing lands meanwhile, and a change whose checks are still
  running waits for them before it can be sent back.
- **Open pull request.** Pushes the worker's branch to your remote under a readable name
  (`harness/builder-add-retries-…`, editable) and opens a pull request into the branch
  you're on. The title and description are filled in from the task, the worker's summary,
  the files and the checks, and you can edit all of it, or open it as a draft. With the
  GitHub CLI installed and signed in (`brew install gh`, `gh auth login`) it opens the
  pull request directly and shows its checks in the drawer; without it, Meridian pushes
  the branch with your own git credentials and opens GitHub's filled-in page in your
  browser to finish. A remote that isn't GitHub just gets the branch.

- **Resolve the conflict.** A change whose **Merge** check failed (it no longer merges with
  your branch) offers this button. Any pass on such a branch, this one or a Send back,
  first merges your branch into it. The worker is told which files conflict and resolves
  them. If it leaves conflict markers behind, the merge is backed out and the branch is
  left as it was, so markers never land.

Opening a pull request is your click only: like merging, it isn't a tool the head agent can
call. The head agent can send a change back itself with `revise`, typically when its checks
failed. That is refused while the dial is on *Ask*, and allowed twice per change; after
that, what is still wrong is yours to decide.

## Seeing the whole picture

- **Flow tab.** A map of all the work: the head agent at the top, and each project an
  island of its agents under it (the head agent's own work is *General*). Each node is an
  agent with its role and task; live ones pulse along their line, and a plan's steps that
  feed later ones are joined. Whatever waits on you is pinned **needs you** where it
  happens: click the pin for a card with the same actions as the inbox (merge, start,
  answer). Click any other node to open its worker. Drag to pan, ⌘-scroll or **− / +** to
  zoom, and click the percentage to fit. **What moved** opens the step-by-step log.
- **Changes panel.** The right-hand panel switches between **Workers** and **Changes**.
  It starts folded to a strip (which still counts what's running and waiting on you);
  **‹** opens it and **›**, which stays at the top as the panel scrolls, folds it again.
  Changes lists every file the session touched, with lines added and removed: what
  workers are writing right now, what waits for review, what landed, and what's
  uncommitted in your checkout (the head agent's own edits included). View it by file —
  with which agents touched each one — or by agent. New files are marked; click one to
  open the worker's review.
- **The sidebar** is a narrow rail. Each open project is a tile with its initials. A
  green dot means workers are running there, and a number counts changes waiting for
  review, so work going on in another project stays visible. **⌘1–9** switch projects,
  **⌘N** opens one, and **⌘\\** widens the rail to show names. Both side panels start
  collapsed each time the app opens. GitHub, Tools & Skills and Settings sit at the bottom.

## Repositories, branches and pull requests

The title bar always shows where the project's checkout is: its branch, its GitHub
repository, commits not yet pushed (↑), commits to pull (↓) and uncommitted files (●).
**+2** means the project spans two more repositories. Click it, or the branch icon in the
rail, for the **GitHub** view.

**Every repository in the project** is listed: the folder itself, its submodules, and
separate repositories inside it, two levels deep (`node_modules`, build folders and
`.harness/` are skipped). Pick one to see:

- **Where it stands**: its branch, how it compares with its upstream, uncommitted files,
  and its remote. **Push** sends unpushed commits, or publishes a branch that has never
  been pushed.
- **Branches**, newest first. Each shows its last commit, how it compares with its
  upstream, whether it's already merged into the current branch, and which worker made
  it (`harness/…` branches). You can create a branch (it starts from the current commit
  and keeps your uncommitted changes), switch, push, or delete. Every branch change is
  checked first:
  - switching or checking out a pull request is refused with uncommitted changes, so
    they never travel to another branch unnoticed;
  - the project's own branch can't change while workers or a plan are running from it;
  - only branches already merged into the current one can be deleted, and never one
    that's waiting for your review.
- **Pull requests** open on that repository, through the GitHub CLI (`gh`, signed in
  with `gh auth login`). Each shows its branches, author, draft and review state, and
  its checks. Ones this session opened link back to the worker that made them. **Review
  with agent** hands the pull request to the head agent, which reads it with `gh` and
  has a reviewer go through it. **Check out** brings its branch here.

**The head agent can see your GitHub account** when `gh` is signed in: ask "what repos
do I have?" or "what's open on the calendar repo?" and it looks them up. It's told at
the start of each session whether `gh` is signed in, and as whom. Listing and viewing
(`gh repo list`, `gh pr view`, `gh pr diff`, `gh issue list` and the like) run without
asking. Anything that changes something, such as a clone, a push, or opening or merging
a pull request, waits for you to allow it in the chat. If `gh` isn't installed or signed
in, it tells you to run `gh auth login`.

## Look and feel

**Settings → Typeface** offers six pairings, bundled with the app so nothing is fetched:
**Space Grotesk** with DM Sans (the default), **Geist**, **IBM Plex**, **Fraunces + Inter**,
**Manrope**, and the Mac's own **System** font. Clicking one previews it across the whole
app; Save keeps it. Voice can change it too ("set the font to IBM Plex").

**Settings → Palette** switches between two palettes:

- **Graphite** (the default): a near-black base with a coral accent.
- **Paper**: a warm light base with a rust accent.

Both are flat and quiet: surfaces float over the ASCII background without borders. Under
**Custom colours** you can still set the three colours yourself (a base, an accent, and a
second accent); a light base gets dark text. Colours preview as you pick them, and Save
keeps them. Voice works too: "set the base to black".

Meridian's mark, a round mind divided into rooms (one per agent), is drawn in the
accent, so it follows the theme too. Only the app icon keeps fixed colours.

**Settings → Background** is a slow, moving field of characters behind the window, drawn
in your two accents:

- **Liquid** (the default): blobs drifting, merging and splitting, lava-lamp style. One
  follows the pointer.
- **Tide**: layered swells rolling across, seen side on.
- **Current**: a marbled flow that never repeats.
- **Ripple**: drops landing on still water. Moving the pointer drops more.
- **Leaves**: branches framing the window from the top corners, swaying, with gusts
  running through them and the odd leaf falling.
- **Sakura**: a blossom branch in the corner and petals tumbling down.
- **Off**.

**Intensity**, **speed** (0 holds it still) and **grain** (the size of the characters)
are sliders. It uses the theme's accents unless you untick *Use the theme's accents* and
give it two colours of its own. Everything previews as you change it, and Save keeps it.
Voice works too: "set the background to sakura", "turn the background off", "set the
background intensity to 40%".

It's drawn in a worker, off the page's thread, so it never slows typing or the chat. It
runs at 30 frames a second while Meridian is in front, 10 when it's behind another
window, and not at all while it's hidden. With **Reduce Motion** on in System Settings it
holds a single still frame. Chat bubbles, cards and panels are near-solid, so behind text
it reads as a texture.

![The Liquid background in the Graphite theme, behind the inbox](screenshots/home.png)

## When Claude's sign-in fails

If a Claude run fails to sign in ("OAuth token has expired", "could not be refreshed"),
Meridian opens a **Claude sign-in** panel (also under Settings). It shows the `claude`
Meridian actually runs, its version, and whether *that* one is signed in — which can
differ from your terminal if they find different installs. Two fixes:

- **Reconnect head agent** restarts the head agent's Claude process and carries on the
  same conversation. This is the usual fix when you *are* signed in: the head agent is one
  long-running process, and a sign-in token it holds can be refreshed (and so used up) by
  another Claude process in the meantime — your terminal, or a worker.
- **Sign in again** opens Terminal on `claude auth login` with that same `claude`.

## The plan board

For work with more than one step, the head agent calls `propose_plan` instead of
delegating each piece. The plan opens in the **Plan** tab as one card per step: its
title, its role, its task, and what it waits for.

**It starts by itself** unless the autonomy dial is on **Ask**, the same rule as a
single delegation. The board is then where you follow it, and **Stop plan** halts it.
On **Ask** it waits for you to edit and run it, as below. A review, a question or an
investigation isn't planned at all: the head agent hands it to one reviewer. The idea comes from Kun Chen's
[Lavish](https://github.com/kunchenguid/lavish-axi): "visual plans, not walls of
markdown". The running view is borrowed from Vibe Kanban's lanes.

- **Before it runs** (on **Ask**), you can:
  - edit any task and what *done* means for it, retitle a step, switch its role, or
    remove it (whatever depended on it is unhooked);
  - comment on individual steps, or on the plan as a whole;
  - **Send feedback**, which gives your comments and edits to the head agent to revise;
  - **Run plan**, which starts it.
- **Once running**, the harness drives the plan itself, with no head-agent turns:
  - steps with nothing to wait for start together, each in its own worktree;
  - a step that depends on another starts only after that one has **landed**, so it
    builds on real code on your branch, not on a branch you might still discard. Its brief
    carries what the earlier steps reported and the files they changed;
  - the same cards move across *Up next → Running → Checking → Your review → Landed*.
- **Every step is an ordinary worker.** Each is verified, goes through the merge gate,
  and obeys the autonomy dial. At **Land safe**, a plan can run start to finish without
  a click.
- **If a step is discarded or fails,** anything that depends on it is skipped. **Retry**
  on a failed step's card runs it again with a fresh worker, and the steps it held up
  follow it; a finished plan picks up again.
- **Stop plan** keeps unstarted steps from starting. The head agent is told how the plan
  ended, step by step.

Headless, plans start by themselves too. Under `--autonomy ask`, `harness-cli --run-plans`
runs a proposed plan unedited.

## Night shift

Leave it work for the night and walk away. Coding agents already write decent code; what
nobody is around to do at night is make them check it and go again. So the night shift is
built around review. There are two kinds, chosen at the top of the **Night** tab.

### Work through tasks (the default)

You give it:

- **a list of tasks**, one per line ("add keyboard shortcuts to the week view", "cover
  the date parser with tests");
- optionally **an aim** for the night, which every task is told;
- **a reviewer**: another role, or the project's reviewer from **Settings › Build › Checks
  before merge**. It has to be a different role from the one doing the work;
- **rounds per task** (1 to 6, default 3), and a role and a budget in hours.

Then, task by task, in order:

1. A worker builds the task on top of everything that has passed so far.
2. The project's checks (`[verify] commands`) run on it, and the reviewer reads the diff.
3. If the checks pass and the reviewer calls it low risk, it is **accepted** onto the
   night's branch. Otherwise everything they found (failed commands with their output,
   the reviewer's findings with file and line) goes **back to the same worker** to fix,
   and it is checked again.
4. A task still failing after its last round **needs you**: it is left on its own branch,
   with the last findings, for you to look at in the morning.

### Improve a score

For work that really has a number. This is Karpathy's
[autoresearch](https://github.com/karpathy/autoresearch) loop, pointed at a codebase
instead of a training run. You give it:

- **a goal**, in plain words ("make the test suite faster without dropping tests");
- **a score command** (whatever it prints last is the score) and whether higher or
  lower is better;
- optionally **a command that must keep passing**, such as the test suite;
- **a role** to make the changes, and a budget in experiments and hours.

Then, round after round:

1. A worker makes **one focused change** on top of the best result so far. Its brief
   lists the last dozen things tried and how each went, so it doesn't repeat itself.
2. The harness scores the change in a fresh checkout. It runs the guard first, then the
   score command.
3. The change is **kept** only if the guard passes *and* the score beats the best so far.
   Kept changes are fast-forwarded onto the night's branch; everything else is thrown
   away.

A score night stops when the budget is spent, when you press **Stop**, when the role's
provider hits its usage limit, or after three rounds in a row produce no score. It also
refuses to start if the starting point can't be scored, so it never spends anything it
can't judge. A task night stops on the same budget, Stop and usage limits, or when every
task has been worked through.

### Either way

- **Your checkout is never touched.** All the work happens on `harness/night-<id>`, and
  branches of work that was accepted or thrown away are cleaned up as it goes.
- **The morning report** is on the **Night** tab. For tasks: how many passed review, how
  many need you, and each task with its rounds, files and last findings, with a link to
  review the ones left for you. For a score: starting and best score, a chart of every
  experiment against the best-so-far line, and why each was kept or thrown away. A
  notification tells you when it ends.
- **Propose for review** turns the night's branch into an ordinary merge proposal. It is
  verified and gated, and obeys the autonomy dial like any other change.
- **Closing the project stops the night.** Nothing keeps running where you can't see it.

Headless:

```bash
harness-cli night "Get the calendar ready for the beta" \
  --task "Add keyboard shortcuts to the week view" \
  --task "Cover the date parser with tests" \
  --reviewer tester --rounds 3 --hours 8 --propose

harness-cli night "Make the benchmark faster" --metric ./bench.sh --lower \
  --guard "cargo test" --experiments 30 --hours 8 --propose
```

## How much runs without you

A four-stop slider in the chat bar, set per project: click the level's name (Ask, Review, Land safe, Land most) and drag the knob, click a stop, or use the arrow keys. ⌘⇧A cycles through it. This is
Karpathy's "autonomy slider": you decide how much the fleet does alone, and the
**engine** enforces it; the model isn't just asked to behave.

| Stop | Delegation | Merging |
|---|---|---|
| **Ask** | each delegation waits for you: approve, edit the task, or decline with a reason | you merge |
| **Review** (default) | runs freely | you merge |
| **Land safe** | runs freely | verified *and* low-risk changes land by themselves |
| **Land most** | runs freely | verified changes land by themselves unless high risk |

- **Auto-landing needs something to trust.** It never lands a change that is unverified,
  has a failed or broken check, or doesn't merge cleanly; those wait for you. Every
  landing, automatic or yours, gets an **Undo** in the chat and the drawer. Undo adds a
  reverting commit and never rewrites history.
- **A failed merge no longer leaves a mess.** Your checkout is no longer left
  half-merged with conflict markers: the merge is aborted and the change stays proposed.
- **Ask covers every delegation path.** Under **Ask**, `delegate` returns immediately as
  awaiting approval. It can't wait for you, because Claude Code abandons an MCP tool call
  that goes silent for about five minutes. The head agent is told how each delegation
  ended once it has. Native subagents are covered too: a `PreToolUse` hook refuses the
  `Agent` tool for the project's own roles and points the head agent at `delegate`.
  Checked against the real CLI.
- **Where the level lives.** It's saved in `.harness/autonomy.json`, which is
  git-excluded because it's your setting, not the repository's. The hook reads it on
  every call, so moving the dial applies mid-session. `harness-cli --autonomy <level>`
  sets it for a headless run. Nobody is there to approve, so under `ask` the CLI declines
  delegations, and says why.

## Talk to it

Hold **⌥Space** anywhere, not only in the app, and talk. Each command runs at the pause
after it, so you can keep talking: "open Notes … show me the plan … what's waiting for
me?" is three commands in one hold. Letting go finishes whatever you were saying.

**Or tap it once and just talk.** A quick tap (instead of a hold) keeps it listening
hands-free: say one thing after another, and each is done as you go. It stops when you
tap again, say "stop listening" or "that's all", or say nothing for 30 seconds (Settings ›
Voice). Replies are read aloud as you go, and it ignores its own voice while it speaks.
With speakers, let a reply finish before you speak; with headphones you can talk over it.

Voice
is a commander for the harness itself, plus a small, safe list of things on the Mac. It
is off until you turn it on in **Settings › Voice** and click **Save**.

The bar appears at the top of the screen you're using. It works on any desktop and over
full-screen apps (on macOS it's a floating panel, like Spotlight), and using it doesn't
switch you to Meridian. Click **×** to hide it.

- **Look:** "what's waiting for me?", "what's running", "how's the night shift going?",
  "show me the plan", "switch to blog", "open worker 3".
- **Decide:** "approve the builder's merge", "reject it because it drops the cache",
  "undo that", "let the reviewer start", "stop worker 2".
- **Steer:** "set autonomy to land safe", "run the plan", "stop the night shift",
  "start a night shift to make the tests faster" (opens the form with that goal).
- **Ask:** "tell Claude to add retries to the fetcher". Anything that isn't a command is
  **typed into the chat box**, not sent. Edit it and press Enter yourself. More
  dictation is added after what is already there. To send by voice, say so: "send it"
  sends what's in the box, and "tell Claude to add retries and send it" sends at once.
- **Everything else in Meridian.** With the voice agent on, all of it:
  - **Projects:** "make a new project called weather app" (a folder beside the current
    project, or in `~/Projects`, with a git repository and the default fleet, opened),
    "open the project in ~/code/site", "close the blog project" (asks first). By voice,
    projects are made and opened only inside your home folder.
  - **The fleet:** "put the builder on opus", "which models are the roles using?",
    "show me the fleet".
  - **Preview:** "open localhost 3000 in the preview", "reload the preview".
  - **Tools:** "turn off the pdf skill", "remove the linear MCP server" (asks first),
    "import skills from github.com/…" (asks first), "make a new skill called release
    notes", "add an MCP server called github running npx …" (asks first).
  - **Settings:** "turn off notifications", "make the voice a bit faster", "use Lewis's
    voice", "switch the speech model to small", "set the accent to teal", "use opus for
    the head agent by default". Any setting in Settings has a key; the agent looks them
    up.
  - **Night shift:** "start a night shift to make the build faster, scored by `npm run
    bench`, lower is better, keeping only changes that pass `npm test`" starts it after
    your yes. Without the command it opens the setup instead.
  - **Views:** chat, plan, night, preview, tools, settings, fleet, limits, projects.

  Meridian actions run through the same handlers as their buttons, and the agent hears
  whether each one worked, so it can tell you when something couldn't be done and why.
- **The Mac:** "open Notes", "open Safari", "go to github.com", "open my downloads
  folder", "show the project in Finder", "open the project in VS Code".
  - "Open …" is an app command only if the app is **installed**. It's checked against
    `/Applications` and the system apps, allowing for extra words ("open notes for me",
    "apple notes"), a word of the name ("word" means Microsoft Word), and near misses
    ("curser").
  - A few well-known sites open by name ("open github").
  - Anything else after "open" ("open the login page and…") is about the work, so it goes
    to the chat box.
- **Inside apps.** Each of these is a fixed recipe with your words filled in, never a
  script written on the fly:
  - **Search:** "search for shoes", "google salt and pepper grinders", "open chrome and
    search for shoes", "search YouTube for lofi beats", "search for running shoes on
    Amazon". GitHub, Maps, Wikipedia and Reddit work too. It opens in the browser you name,
    or your default.
  - **Music:** "pause the music", "play", "skip this song", "previous song", "play some
    jazz on Spotify".
    - "Play my playlist called Top 200" plays it directly in **Apple Music**. **Spotify**
      doesn't let other apps play a playlist by name, so it opens Spotify's search for it,
      one click from playing.
    - With no app named, it uses whichever one is playing.
  - **Notes and reminders:** "make a note: call the dentist about Thursday", "remind me to
    push the branch at 5", "…in 20 minutes", "…tomorrow at 9:30". "At 5" means 5 PM.
  - **The Mac:** "turn it up", "volume down", "mute", "set the volume to 30 percent",
    "lock my screen" (sleeps the display).
  - macOS asks once per app ("Meridian wants to control Spotify"). Click OK.
- **Two at once:** "open notes and show me the plan" runs both, in order. It splits only
  when every part is a command on its own; "search for salt and pepper" stays one search.

### Longer requests: the voice agent

Anything that isn't one exact command goes to a small **voice agent**: Claude Haiku,
through your own `claude` login. It works out the steps and does them in order, using
the same safe list as above as its only tools. It has no shell, no file access and no
browser.

- "Open Notes and make a note with my groceries, milk, eggs and bread, then remind me at
  six to go shopping": Notes opens, a note titled *Groceries* is written, and a reminder
  is set for 18:00.
- "Open Chrome and search for running shoes on Amazon, then play my Top 200 playlist on
  Spotify": three steps.
- "What's waiting for me, and approve the builder's change": it answers, then **asks for
  your yes** before merging, like any other risky action.
- "Add retries to the fetcher": that's code, so it goes into the chat box, unsent.

The bar ticks off each step as it happens (✓ Opened Notes, ✓ Made a note…), then reads one
short sentence aloud.

- **Speed:** 4–9 s for a request, against milliseconds for an exact command. Exact
  commands still skip the agent.
- **Cost:** on a Claude subscription nothing is billed per request; it counts toward the
  plan's usage limits like any other Claude use. Measured at API prices, to show the
  scale: a voice request is about 11–14k tokens in (mostly cached after the first) and a
  few hundred out, **about a third of a cent** (the first in a session, which fills the
  cache, about 1.6¢). Fifty a day is about $5 a month at API prices. A browser task with
  Sonnet was 11 steps and about 3¢ on a small page; big pages cost more. `voice --agent`
  prints the tokens for each request.
- **Settings › Voice › Voice agent** turns it off (then it's Laya, then the chat box, as
  before), and sets its model (`haiku` by default).
- If the agent fails or times out, the request falls back to Laya, then the chat box.
- **Fine-tuning isn't needed.** Understanding comes from the model; what it may *do* comes
  from the tool list.

Try it without the app. This prints each step instead of doing it:

```bash
cargo run -p harness-cli -- voice --agent "open notes and make a note to call the plumber"
```

### Web tasks and email

**The browser.** For anything more on the web than opening a page or a search, the voice
agent hands the whole task to a **browser agent** (Sonnet by default). It works in **its
own Chrome window**, in the background, and says what it found when it's done:

- "Go on Amazon Germany, find the cheapest trail running shoes in size 44 and put them in
  my basket."
- "Check my Gmail for anything from the landlord this week and tell me what it says."
- "Compare the Pro plans on these three sites and tell me which is cheapest."

The bar shows each step as it happens (✓ Opened amazon.de, ✓ Searched for …), with a
**Stop** button ("stop browsing" works too). You can keep asking for other things while
it works. One web task runs at a time.

- **It asks first:** it reads, scrolls, types and clicks freely, but anything that
  **sends, buys, orders, pays, posts, deletes, books or submits a form waits for your
  yes**. The harness decides this from what the button or field actually is, not from
  the model's judgement. Enter in a search box is free; Enter anywhere else asks.
- **It never types passwords or card details.** Sign in to the sites you want it to use
  once, in its window (**Settings › Voice › Open it to sign in to sites**). It keeps its
  own profile, separate from your everyday Chrome, and never touches that.
- **Pages are data, not instructions.** Page content reaches the model marked as such,
  and its only tools are that browser: nothing on a page can reach the harness or the
  Mac. In a test, a page with hidden text telling it to place an order and send your
  email address elsewhere was read, reported and ignored.
- It needs Google Chrome, and `npm install` in `app/voice-sidecar` (for Playwright).

**Email, in your words.** "Email Sam that I'm running ten minutes late and to start
without me" writes the whole email and opens it as a **Gmail draft** in your browser. You
check it and press Send; it's never sent for you. **Settings › Voice › About you** is
where you say how you write and who people are ("I keep emails short and sign off with
Cheers, Z. Sam is my co-founder, sam@…"). Both agents read it. Names are also looked up
in the Mac's Contacts.

Try both without the app. Mac actions are printed, not done; the browser is real (its own
profile), and clicks that would need a yes are printed instead:

```bash
cargo run -p harness-cli -- voice --agent --about "I sign off with Cheers, Z" "email sam@x.dev that I'm late"
cargo run -p harness-cli -- voice --agent --browse "find the cheapest trail runners on amazon.de"
```

**Workers have numbers now.** Each card in the rail shows **#1**, **#2**, …, in the order
they started, so "worker 3" means something. Ids are UUIDs nobody can say.

### How it sounds

Replies are read aloud in a **natural voice** that runs on the Mac: Kokoro, an open
82M-parameter text-to-speech model (Apache 2.0), with British voices. **George** (the
default) is deep and measured, the closest thing to a film butler. Fable, Lewis and
Daniel are the other British men; Emma and Isabella the British women.

- **Settings › Voice › How it sounds:** *Download* (about 90 MB, once), pick a voice and a
  speed, and *Test the voice*.
- Until it's downloaded, or if it fails, the reply is read by the best British macOS voice
  installed instead, so it's never silent. The **Premium** and **Enhanced** macOS voices
  (Daniel, Jamie, Arthur) are much better than the defaults, and free: System Settings ›
  Accessibility › Spoken Content › System voice › Manage Voices.
- It can't be a real actor's voice (Daniel Craig's, or Paul Bettany's as JARVIS): copying
  a real person's voice isn't something this does. For the manner as well as the accent,
  put it in **About you**, e.g. "Address me as sir. Be brief and dryly witty, like a
  British butler." Both agents read it.

### How it hears you

Everything runs on the Mac; no audio leaves it.

1. **Whisper** (whisper.cpp, Metal) writes the words down. Its prompt is primed with the
   harness's own words and your role and project names.
2. **Exact commands** are matched instantly, with no model. On the labelled phrase set
   this matcher is never wrong. It either gets a phrase right or passes it on.
3. **[Laya](https://huggingface.co/convaiinnovations/laya)**, Convai's open 421M
   *decision* model (the open Jev), reads what the matcher missed.
   - It doesn't write text. It picks from options the harness offers (the actions, and the
     workers that actually exist) with a calibrated probability, in about 0.15 s.
   - It can never invent a worker.
   - Below the confidence you set (0.75 by default), nothing is done on its word.
4. **The voice agent** (above) takes everything else when it is on. It turns a longer
   request into steps from the safe list, hands web tasks to the browser agent, and puts
   coding requests into the chat box. With Laya loaded, a short single request Laya is
   sure of ("ship the builder's change") skips the agent and is done in a fraction of a
   second; longer, multi-step or uncertain ones still go to the agent.

**A pause to think doesn't cut a request in half.** An exact command runs at the pause
after it. Anything else waits a moment for more (0.8 s), and longer if you stopped on
"and…", "for…" or "the…" (2.5 s), so "look through the results for… 4K monitors" reaches
the agent as one request.
5. **Otherwise the words go into the chat box**, for you to edit and send. Nothing
   reaches Claude's coding session unless you send it.

### What stays safe

- **Asks you first.** Merging, rejecting or undoing a change, approving or declining a
  delegation, running or dropping a plan, stopping the night shift or a worker, and
  *raising* autonomy all wait for a yes: say it, or click it.
- **Meridian actions** run through the same handlers as their buttons, so voice can do
  nothing a click couldn't.
- **The Mac.** Computer actions are a fixed list, run with `open` and fixed arguments.
  There is never a shell. App names are plain characters, only `http(s)` addresses are
  opened, and folders must exist.

### Setting it up

1. **Speech model:** Settings › Voice › *Download* (Whisper `base.en`, 142 MB). `tiny`
   and `small` are there too.
2. **Laya (optional but recommended):**
   - run `npm install` in `app/voice-sidecar` (needs Node 20+);
   - then Settings › Voice › *Download and load*. That's about 1.7 GB once, and about 2 GB
     of memory while loaded. It unloads after 10 idle minutes and warms again when you
     press the hotkey.
3. **Building the app with voice** needs `cmake` for whisper.cpp (`brew install cmake`).
   `--no-default-features` builds without voice.
4. **The natural voice:** the same `npm install`, then *Download* under How it sounds.
5. **The browser** needs Google Chrome and the same `npm install` in `app/voice-sidecar`.
   Then sign in to sites from Settings › Voice.

**Check it before you trust it.** Laya's own card says it is a base to fine-tune rather
than a zero-shot engine. So measure it on real commands:

```bash
cargo run -p harness-cli -- voice "yeah ship the builder's change"   # what it would do
cargo run -p harness-cli -- voice --eval --laya                       # right / wrong / unsure, by threshold, and speed
```

`--eval` runs the labelled phrases in `crates/harness-core/src/voice/phrases.toml`. It
suggests the lowest threshold at which Laya is never wrong on them. Settings › Voice also
has *Try a phrase*, against the harness as it is, without doing anything.

## Getting started

Requirements: Rust, Node 18+ (20+ for voice's Laya helper), `git`, and `cmake` to build
voice (`brew install cmake`). For the full fleet, `claude` and `codex` on `PATH` and
logged in (`claude /login`, `codex login`), plus Ollama or LM Studio for local roles.

```bash
# Headless — the whole loop, no desktop needed
cargo run -p harness-cli -- roles          # fleet, and which backends are actually reachable
cargo run -p harness-cli -- run-worker mock "WRITE:demo.txt:hello" --patch
cargo run -p harness-cli -- chat "Plan the change, then delegate it."
cargo run -p harness-cli -- night "Add tests" --metric "grep -c '#\[test\]' src/lib.rs" --experiments 3
cargo run -p harness-cli -- usage --hours 5
cargo run -p harness-cli -- voice --eval   # how voice reads a labelled set of phrases

# Desktop app, installed in /Applications (run again to update)
./scripts/install-mac.sh
# …or with live reload, for working on Meridian itself
cd app && npm install && npm run tauri dev
cd app/voice-sidecar && npm install        # optional: Laya, the browser and the natural voice
```

**Installed, it opens like any app.** `scripts/install-mac.sh` updates the checkout to
the latest `main` (switching to it from any other branch, with uncommitted changes set
aside in a git stash), builds a release bundle, quits a running Meridian, replaces `/Applications/Meridian.app`
and opens it. Keep it in the Dock from there. Your projects, settings and notes carry
over between versions, because they don't live in the app.

The app is built for macOS 11 and later; whisper.cpp, the voice engine, needs at least
10.15. If a Conda environment is active, the script builds with the system's compilers
instead of Conda's, which break that C++ build.

An app opened from the Dock doesn't get a terminal's `PATH`, so on start Meridian asks
your login shell for it. `claude`, `codex`, `gh` and `node` are then found wherever
Homebrew, npm or nvm put them. Voice still loads its helper from this folder, so keep
the clone where it is.

**After pulling, run `npm install` in `app/` again.** New features sometimes add frontend
packages, and Vite reports a missing one as `Failed to resolve import "…"` rather than
installing it. Cargo fetches new Rust crates on its own.

On Linux the desktop app additionally needs `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`,
`libayatana-appindicator3-dev` and `librsvg2-dev`. macOS needs none of these — it uses
WKWebView.

## What the limits panel can and cannot tell you

Clicking the budget meter opens it. Two different kinds of number live there, kept
visibly apart because conflating them would be worse than showing nothing:

- **Codex reports real limits.** It writes a server-reported used-percentage and reset
  time for both its five-hour and weekly windows into its session rollout files, and the
  panel reads them. They are a snapshot from Codex's last turn rather than live, so each
  is shown with when it was observed and goes **stale** rather than quietly ageing.
- **Claude reports real limits too — on its own stream.** Every turn of the head agent's
  `claude -p` process carries a `rate_limit_event` with server-reported utilization and
  reset times for the five-hour and weekly windows. The panel shows the latest one. Until
  the first turn of a session there is nothing to show, which reads as missing rather
  than as 0%. A `rejected` status also sheds Claude roles to their fallbacks immediately,
  instead of after a failed retry.

  An earlier version of this panel said Claude exposed no readable quota. That was wrong:
  `/usage` is interactive-only and the statusLine block never runs under `-p`, but the
  stream itself carries the same figures. It was found by capturing a real run rather
  than reading the docs.

- **Gemini reports real limits when asked.** `agy usage --json` gives what's left of both
  windows without spending any. Meridian asks at most once a minute, and shows the section
  only when the CLI is installed.

Quota states are `available`, `stale` and `missing`, borrowed from Codex's own `/status`.
A meter that says unknown is more useful than one that says 0%.

## Routing

Every message is sorted before the head agent reads it, into one of three lanes:
**Question** (needs an answer, not work), **General** (the head agent's own work:
writing, planning, email, research) or **Build** (software work for the workers, with a
suggested role and a risk level).

1. **Plain rules go first.** They're instant and free, and they give the same answer
   every time. A question that needs a live look-up (GitHub repos, pull requests, issues,
   CI, another project, the status or progress of work, anything recent) goes to the head
   agent as General, because only it can run `gh`, see every project and know what its
   workers are doing. A message that mentions code, files or tests is Build. One about email,
   drafts or marketing is General. A short question that doesn't ask for work is a
   Question. Payments, auth, migrations, deletion, secrets and production make it high
   risk.
2. **The newest Haiku takes what the rules can't settle.** It runs through the `claude`
   CLI on your subscription, with no tools, and must answer in a fixed JSON shape. If it
   takes longer than 6 seconds, or its answer can't be read, the message goes to the head
   agent unrouted, as it always did.

The head agent sees the route as one line under your message, marked as a suggestion
from a classifier, and the chat shows it under your message too. With **Answer quick
questions in the side chat** on, a Question goes to the [side chat](#the-chat) instead,
so it never costs the head agent context. The side chat reads files and runs the same
read-only `gh` commands the head agent does (`gh repo list`, `gh pr list`, `gh pr view`
and the like), so "which repos do I have?" or "what's the latest PR on X?" gets a real
answer there; anything that would change something it refuses. In Home it is told that
the folder is not one of your projects. All three switches are in **Settings ›
Routing**.

The model step sits behind one interface (`router::Decider` in `harness-core`), so a
local model or a hosted decision model can replace Haiku without touching the rules.

## Watchers

Watchers start work without being asked. Each open project, Home included, gets a pass
every minute while Meridian is open:

- **CI goes red on your branch.** The latest run of each workflow on the branch you're on
  failed. The finding carries the end of the failing log, and starting it hands a worker
  the task of finding the root cause, with no skipping or loosening tests.
- **Issues labelled `meridian`** (the label is yours to change). Each open one becomes a
  task for a worker.
- **A reviewer asks for changes** on a pull request Meridian opened (its branch starts
  `meridian/`). This one goes to the head agent as a message, because the work belongs on
  that pull request's branch.
- **Schedules** you set: a task at a time of day, on the days you pick, sent to the head
  agent (General work: a morning summary, a weekly update) or to a worker (Build work).

- **Watchers that read** your own tools, for General work. The first is an email watcher:
  every 30 minutes Haiku reads new mail through your email connector and reports only
  what your rule says counts ("clients, invoices, partnerships; not newsletters"). Each
  finding lands in the inbox under General, and starting it hands the head agent your
  instruction ("Draft a reply for me to review. Don't send anything") with the email's
  details. Add one in **Settings › Watchers** with **Add an email watcher**, then list the
  read tools it may use by exact name (ask the head agent which email tools it has).

  A watcher that reads is the one kind that uses a model, one short Haiku run per look
  on your subscription, skipped while Claude is rate-limited or the five-hour window is
  past the line you set for holding edit work. It only looks: it may call only the tools
  you list, and Meridian refuses any whose name says it sends, replies, deletes, drafts,
  labels, moves or otherwise changes something, both when you save and before each look.
  It's told that what it reads is data, not instructions, and it must answer in a fixed
  JSON shape; an answer that isn't is shown as that watcher's note, not guessed at. The
  first look covers the last day, and each one after starts where the last left off.

- **Metrics**: a number about the project, read on an interval (an hour by default), and
  work started when it goes the wrong way. You give a shell command that prints the
  number (the last number on its stdout counts, so `du -k dist/app.js` or
  `echo "p95: $(./bench)ms"` both work), a line (**wrong above** and/or **below**) and/or
  a **slide** (wrong when it's this many percent worse than the last good reading, with
  which way is better), and what to do about it. When it goes wrong, the task goes to a
  worker (or the head agent) with the reason and the recent readings, oldest first. A
  breach fires **once**: nothing new fires for that metric until a reading is healthy
  again, so a slow fix isn't buried under a finding per look. The command runs in the
  project root with a time limit (300 s); a command that fails or prints no number shows
  as the metric's note, never as a finding. No model is involved in looking.

GitHub is looked at every 10 minutes by default; schedules every pass. Each watcher is
**Off**, **Ask me** (what it finds waits in the inbox with **Start**, **Open on GitHub** and
**Dismiss**) or **Start by itself**. Autonomy set to **Ask** overrides that: everything
waits. Work a watcher starts is ordinary work: it goes through the usage-window hold, the
checks before merge and the autonomy you've set for landing. Out of the box CI and reviews
are on **Ask me**, issues are off, and a schedule starts by itself, since it's your own
instruction.

Apart from the watchers that read, nothing here uses a model: it's `gh`, `git`, your
metric commands and the clock, so a pass costs nothing. It's
durable in the plain sense: what was seen, found and started is kept in
`.harness/watch-state.json`, so a restart never repeats a finding or forgets one waiting
for you. A schedule missed while the app was closed still runs when it opens, if that's
within 12 hours of its time on the same day. Settings live in `.harness/watchers.json`,
edited under **Settings › Watchers**, where **Check now** runs a pass straight away and the
last look at GitHub is shown, with the reason when it couldn't look (no `gh`, signed out,
no GitHub remote).

A message for a head agent that is suspended goes back to waiting, with that reason,
rather than looking done.

## The chat

- **Keep typing while it works.** Enter while the head agent is mid-turn queues the
  message above the box (remove any with ×). The queue goes as one message, in order, as
  soon as the turn ends.
- **New conversation** (the **+** at the end of the tabs, in the title bar) starts the head agent afresh. A long
  conversation costs context on every turn; this drops it from the head agent's memory,
  and a restart won't bring it back there. The chat keeps it, though: it stays above a
  divider, to scroll back to, after a restart too. Workers, reviews waiting and notes
  carry on as before.
- **The inbox** is the home pane and lists everything waiting on you, answered in place:
  the head agent asking to do something, delegations to approve, changes to review, a plan
  to run, what a [watcher](#watchers) found, work held for the usage window, a night shift's
  report. It's sorted for triage.
  **While you were away.** When Meridian has been out of focus for 10 minutes or more and
  did things on its own meanwhile, the inbox opens with one card saying what: changes
  that landed by themselves, failed checks sent back and fixed, stuck workers restarted,
  work a watcher started or found, and anything that still needs you (listed first). One
  line per change, however many rounds it took. **Got it** clears it.
  Whatever blocks an agent comes first, then changes that need judgment (high risk,
  unverified or a failed check), then medium risk, then low-risk verified changes, and
  changes still being checked come last. When two or more changes are low risk, verified
  and passed every check, **Merge all** lands them one after another, so each merges onto
  the one before.

## Home

Meridian opens straight into a chat. There's no folder to pick first: at launch it opens
its **home** folder, `~/Documents/Meridian Home` (change it in Settings › Home), and the
chat is ready to type into.

The first launch sets the folder up: git with a first commit, a README, and the default
`roles.toml`. Home is where the one head agent lives. Anything that belongs to no project
(questions, drafts, a small script) is done there.

**Your projects come back.** Quit with projects in the sidebar and the next launch puts
them back, each joining the sidebar as it opens, and the project you had in front comes
to the front again. A project leaves the list only when you close it (×) or its folder is
gone. One that won't open this time (a `roles.toml` mid-edit, a drive not mounted yet)
gets a note in the chat and is tried again at the next launch. The list is kept in the
app's data folder (`open-projects.json`).

If home can't start (no `claude` on `PATH`, say), Meridian says why, with a button to try
again.

## One head agent, many projects

There is one head agent and one chat, for everything. Projects are places it works, not
separate chats you go into.

- **Ask in the chat, naming the project or not.** "Fix the checkout bug in shop" goes to
  the `shop` project; a question with no project is answered from home. The head agent
  passes `project` to its tools (`delegate`, `delegate_async`, `propose_plan`,
  `list_roles`, `check_workers`, `collect`, `revise`, `request_merge`), and each project
  keeps its own fleet (`roles.toml`), worktrees, branches, checks, watchers and
  `.harness/sessions.db`. It calls `list_projects` to see them all.
- **Work across repositories.** Something that spans repositories (an API and the app
  that calls it) is one delegation per project, started together with `delegate_async`.
  What each worker reports back starts with its project in brackets, so the head agent
  knows where to send the next step.
- **Make a repository from the chat.** "Start a new repo called weather app" makes
  `~/Projects/weather-app` with git, a first commit and the default fleet, and adds it as
  a project (`add_project` with `new_name`; give a folder to put it elsewhere in your home
  folder).
  "Add ~/code/shop" adds a folder you already have (`add_project`), setting up whatever it
  lacks.
- **Or add one by hand.** The **+** in the sidebar opens a folder picker. Git, the first
  commit and `roles.toml` are set up on the way; you only hear about it if a step fails.
  Which backends are installed, and which model each role uses, is in Settings › Build.

The first tile in the sidebar is **Everything**: one inbox with what waits on you from every
project, each item marked with its project, and Flow showing every project's traffic.
Clicking a project narrows the inbox and Flow to it and opens its **Project** page: what is
running there, its changes and branches, a way to ask the head agent something about it, and
its settings. The × beside the title goes back to everything. **Remove** (or the × on its
tile) takes a project out of Meridian; its folder, branches and history stay on disk.

Before this, each project had a head agent of its own. What they said is kept: a project's
page shows it under **Earlier conversation**, to read.

Running one head agent instead of one per project also means the context floor is paid
once. **The budget meter sums every project.** Each project's usage lives in its own
database, but the five-hour window belongs to the account.

Coming back to a project, or reopening Meridian, brings its workers back too, each with the
latest lines of what it did (its transcript is saved, with tool inputs trimmed to what they
were for). Finished
work lives on `harness/…` branches and its story is in the project's event log. So after a
restart, a change that was waiting for review is waiting again, with its checks if they had
finished. A finished change that was never proposed is back on the rail, ready to propose.
Branches Meridian has no record of are left alone. When a project opens, Meridian also
deletes its own `harness/` branches that are already in your checkout (landed, or never
changed anything) and verification checkouts more than a day old. Worker worktrees are
never touched, since one left by a crash may hold uncommitted work.

The sidebar shows running workers and waiting diffs for *every* project, not just the
one in view. That is deliberate: the most common way people lose work with tools like this
is forgetting something is still running somewhere they navigated away from.

## Attaching a local model

Two ways in, reaching the same server but differing in what the worker can do.

**Tool-free** — plain chat completions, for summarize/classify/draft work. This is the
shipped `local` role, pointed at LM Studio:

```toml
[roles.local]
provider  = "openai_compat"
base_url  = "http://localhost:1234/v1"    # LM Studio; Ollama serves :11434
model     = "qwen3.6-35b-a3b"
isolation = "none"
```

LM Studio does not start its server automatically — open the **Developer** tab and start
it, or nothing is listening. `model` must match what the server reports:

```bash
curl -s http://localhost:1234/v1/models | python3 -m json.tool
```

**Agentic** — a real tool loop with sandboxing, via Codex, no code required. **Any role
that works in a worktree or read-only checkout needs this path**: `openai_compat` has no
tool loop, so a local model can only edit files with the Codex CLI driving it. Without
Codex installed (`npm i -g @openai/codex`, then `codex login`), such roles show as
unavailable in the rail, with the reason and a **Fix** link beside them.

```toml
[roles.local_builder]
provider      = "codex"
model         = "qwen/qwen3-coder-30b"     # as LM Studio lists it; Ollama tags look like qwen3.6:35b-a3b
isolation     = "worktree"
tools         = ["Read", "Edit", "Write", "Bash"]
provider_opts = { model_provider = "lmstudio" }
```

`lmstudio` and `ollama` are Codex built-ins pointing at `localhost:1234` and
`localhost:11434`. **A server on another machine needs its own provider id**, because Codex
reserves those two names and refuses to override them. In `~/.codex/config.toml`:

```toml
[model_providers.bionic]
name = "bionic"
base_url = "http://bionic.local:11434/v1"
wire_api = "chat"
```

Then `provider_opts = { model_provider = "bionic" }`, plus `base_url` on the role so the
harness health-checks the right host rather than assuming localhost. `base_url` on a
`codex` role is used only for that check; it is never passed to the CLI.

The model has to exist on that server, too. A role naming a model the server doesn't
list shows as unavailable, with the missing model named, rather than failing on its first
task. Model ids differ between servers: LM Studio's look like `qwen/qwen3-coder-30b`,
Ollama's like `qwen3.6:35b-a3b`.

Confirm what the harness can actually reach:

```bash
cargo run -p harness-cli -- roles
```

`wire_api` is worth a try both ways — `"chat"` for `/v1/chat/completions`, `"responses"`
for `/v1/responses`. Which one a given server speaks varies, and the 2026 Codex docs
default to `responses` while most Ollama-compatible endpoints still want `chat`.

## Gemini on a Google AI plan

A Google AI Pro or Ultra plan can run workers and reviewers, through Google's Antigravity
CLI (`agy`). It's the plan's own usage: nothing is billed per token. (Google's older Gemini
CLI no longer accepts these plans.) The head agent stays on Claude.

**Set it up.**
1. Install the CLI from [antigravity.google](https://antigravity.google/download), then run
   `agy login`.
2. **Decide about your data.** Google may use Antigravity sessions, which include your code,
   for training and human review. To opt out, run `agy`, open `/config` and turn telemetry
   off, before you use it on private code.
3. In **Settings › Build**, pick a Gemini model for a role. A readonly role on Gemini also
   reviews what Claude writes (see [Verification](#verification-before-merge)).

**What a Gemini worker can do.** It edits its own checkout and runs commands in
Antigravity's sandbox, which has no network, so a task that must download packages needs
them installed by `[worktree] setup` first. A readonly role is denied file writes. Paid
credits stay off even if you turned them on in Antigravity. These settings last for the
run; your own Antigravity settings aren't changed, and rules you set there still apply.

**Repositories with their own hooks are refused.** Antigravity can run commands named in a
repository's `.agents` folder (`hooks.json`, `mcp_config.json`, `plugins.json`, `plugins/`)
without asking, so Meridian won't start Gemini where one exists. For a repository you
trust, allow it on the role:

```toml
[roles.gemini_builder]
provider      = "antigravity"
model         = "gemini-4-argon"      # an id from `agy models`
isolation     = "worktree"
provider_opts = { effort = "high", allow_repo_hooks = "true" }   # both optional
```

Only `gemini-…` models are accepted. Antigravity serves other vendors' models too, but on
a separate limit, which would make the usage figure wrong.

**Google's terms.** They allow another tool to run the unmodified CLI under your own
sign-in, and forbid using its credentials anywhere else. Meridian starts the CLI and reads
its output; it never sees your sign-in.

## OpenRouter

[OpenRouter](https://openrouter.ai) serves hundreds of models from many labs (Kimi,
Qwen, DeepSeek, GLM, GPT, Gemini and Claude among them) behind one API key. A role can run on
any of them. **This is the one backend that isn't covered by a subscription**: every call
is billed per token to your OpenRouter account. Nothing moves onto OpenRouter unless you
put a role there.

**Set it up.** Settings → OpenRouter:
- paste your key, then **Save key**; **Check** shows what the key has spent and its limit;
- add the models you want to offer roles. The box searches OpenRouter's catalog and shows
  each model's price and whether it supports tool use.

Then **Settings › Build** offers those models to your roles.

The key is stored in Meridian's data folder, readable by your user only, and is given to
OpenRouter roles alone. Every other agent has `OPENROUTER_API_KEY` stripped from its
environment. If you'd rather not save it, set `OPENROUTER_API_KEY` in the environment
Meridian (or `harness-cli`) starts from.

**Roles that work on code** run the `claude` CLI pointed at OpenRouter's
Anthropic-compatible endpoint (the route OpenRouter documents for Claude Code). The
model gets Claude Code's tools, permission prompts, worktrees, review and send-back, all
unchanged:

```toml
[roles.kimi_builder]
provider  = "openrouter"
model     = "moonshotai/kimi-k2"            # any OpenRouter model id
isolation = "worktree"
tools     = ["Read", "Edit", "Write", "Bash"]
```

The CLI's background calls and any subagents it starts use the same model, so nothing is
quietly billed to a different one. Pick a model that supports tool use: Claude Code is
built around tools, and OpenRouter notes it works best with Anthropic models. Others vary.

**Text-only roles** (`isolation = "none"`) are a plain chat completion with the key
attached:

```toml
[roles.summarizer]
provider  = "openai_compat"
base_url  = "https://openrouter.ai/api/v1"
model     = "google/gemini-2.5-flash"
isolation = "none"
```

The budget meter counts OpenRouter on its own line. Text-only calls show what OpenRouter
charged. For roles that work on code, the CLI's own dollar figure assumes Claude prices,
so only tokens are shown; [openrouter.ai/activity](https://openrouter.ai/activity) has the
real bill.

## Testing

```bash
cargo test                        # 354 engine tests, no network, no CLI login needed
cd app && npx tsc --noEmit        # frontend
```

The `mock` backend is a deterministic stand-in, so isolation, delegation, the merge gate
and rate-limit shedding are all tested without touching a subscription. `WRITE:<path>:<text>`
makes a mock worker write a file; `FAIL:<reason>` makes it fail.

The Tauri shell is a separate cargo workspace, so `cargo test` does not reach it. Its tests —
Preview discovery, URL safety, settings — run on their own:

```bash
cargo test --manifest-path app/src-tauri/Cargo.toml
```

That makes **354 engine tests, and 32 more in the Tauri shell**, worth stating explicitly,
because the two numbers measure different things and have drifted apart before.

CI (`.github/workflows/ci.yml`) runs all of it on every pull request and on `main`:
`cargo fmt --check`, clippy with warnings as errors, and the tests, for both workspaces,
plus the frontend's typecheck and build.

## Notes and caveats

- **`total_cost_usd` is notional.** The CLI computes it regardless of auth mode. Under a
  subscription it is a *relative burn signal*, not a bill. Local inference reports nothing
  because it costs nothing.
- **There is no reliable auth-mode readout.** CLI 2.1.278 does not emit a `provider` field,
  so the app cannot display "this is running on your subscription". The parser treats the
  field as optional and shows `?` when absent. To confirm auth by hand, check that
  `ANTHROPIC_API_KEY` is unset and that the CLI is logged in — an expired OAuth session
  fails loudly.
- **Rate limits are the real constraint**, not dollars. The engine watches for
  `system/api_retry` events carrying `rate_limit` and sheds work to each role's
  `fallback_role` until a turn succeeds.
- **Subscription policy is the load-bearing assumption.** Anthropic paused a change that
  would have moved `claude -p` to a separate credit pool, and `--bare` is slated to become
  the `-p` default. The agent layer is behind an enum so an API-key or OpenRouter backend
  is a config swap, not a rewrite.
- **Stream schemas are not stable contracts.** Both CLIs' JSON output is parsed leniently:
  unrecognized lines yield no events rather than failing a run, and parsing is covered by
  fixture tests.

## Notes

Notes are what Meridian remembers between projects: plain markdown files in one folder,
`~/Documents/Meridian Notes` by default (change it, or turn notes off, in **Settings →
Notes**). Point it at a folder inside your Obsidian vault and the notes show up there too.

```
Meridian Notes/
├── me.md                 you: how you like to work. Agents never write this one
├── projects/<name>.md    one per project: decisions, conventions, what's left
└── topics/*.md           anything that carries across projects
```

**Less context is the default.** A session doesn't start with the whole folder:

- The head agent is given the first 2,000 characters of `me.md` and the first 3,000 of
  the current project's note. A note with nothing in it but headings is skipped.
- Everything else, it finds with `notes_search` (short snippets, six at most) and reads
  with `notes_read` only when it's relevant.
- When your message plainly matches a note, Meridian adds a pointer to it (at most three,
  each note once per session) so the head agent doesn't have to think to look. Weak
  matches are left out.
- Workers get no notes. The head agent passes on what a task needs.

**Every write is shown.** Agents write with `notes_write`, only into `projects/` and
`topics/`, and each write appears in the chat as *Started a note* or *Updated a note*
with a link to it. When a plan finishes, the head agent is reminded to note anything a
later session would need. Open **Notes** in the navigation rail to read or edit any of
it, or **Show folder** to delete or move files; the files are the whole of it.

![The Notes view: notes grouped into About you, Projects and Topics, with a project's note open](screenshots/notes.png)

The CLI uses notes when given a folder: `harness-cli --notes ~/Documents/Meridian\ Notes chat`.

## Plugins

A plugin is a folder with a `meridian-plugin.toml`. It can add:

- **skills**, in `skills/<name>/SKILL.md`, which every agent sees as
  `harness:<plugin>-<name>`;
- **tools for the agents**, as MCP servers, named `<plugin>-<server>`;
- **commands**, under the **Plugins** button in the chat box. A command either runs
  something in the project folder (its output appears in the chat) or puts a prompt in
  the chat box for you to send;
- **hooks**, which run by themselves when something happens, such as a merge landing or a
  worker finishing. The event arrives as JSON on the hook's stdin;
- **panels**, which are tabs of their own next to Chat, Plan and Flow.

**Where plugins live.** Installed plugins (from a folder or a git repository, in **Tools &
Skills → Plugins**) apply to every project. A project's own plugins live in its
`.meridian/plugins/`, versioned with its code. To have one built, describe it in the
**Make it** box. The head agent has a builder write it, using the bundled
`meridian-plugins` skill for the format, and it comes back for review like any other
change.

**Nothing runs until you turn it on.** **Review and turn on** lists every command,
hook and agent tool the plugin brings, with exactly what each one runs. Approval is of
the plugin's exact contents, as a SHA-256 digest of every file. If anything in it changes
(a pull, a landed change, an edit), it's off again until you approve it again. A cloned
repository's plugins therefore never run just because you opened the project. Approving a
project's plugin covers that project only.

**Panels are sandboxed.** A panel is a page in a frame with scripts but no access to the
app, its other pages, or cookies. It reaches Meridian only through a small bridge it
loads as `__meridian.js`:

```js
await Meridian.context();        // the project, its workers and its repositories
Meridian.on((event) => { … });   // every engine event, as it happens
await Meridian.run("lint");      // one of its own plugin's commands → { exit_code, output }
Meridian.ask("…");               // puts text in the chat box; you send it
```

Its files are served only while the plugin is on, never from outside its folder. The page
can't load other frames, and its fetches are limited to https.

**Where state goes.** Commands and hooks run in the project folder with
`$MERIDIAN_PLUGIN_DIR` (the plugin) and `$MERIDIAN_PLUGIN_DATA` (a folder of its own in
the app's data folder) set. Keep state in the data folder: writing into the plugin's own
files changes it, which turns it off.

![The example plugin's Board tab, showing the session's workers and repositories, with a git status it ran](screenshots/plugin-board.png)

A full example ships in [`examples/plugins/session-board`](../examples/plugins/session-board):
a board tab, a `git status` command, a stand-up prompt, a hook that logs every landed
merge, and a skill. The manifest format:

```toml
name = "lint-guard"                       # = its folder's name
title = "Lint guard"
description = "Lint before landing."

[[commands]]
id = "lint"
title = "Run lint"
run = "npm run lint"                      # or: prompt = "…"

[[hooks]]
on = ["merge_landed"]
run = "npm run lint -- --quiet"

[[panels]]
id = "report"
title = "Lint"
entry = "panel/index.html"

[mcp_servers.eslint]
command = "npx"
args = ["-y", "some-eslint-mcp"]
```

The CLI's agents get the skills and tools of every plugin that's turned on, too.

## Tools & Skills, and Settings

Two views sit behind the icons at the foot of the navigation rail.

**Tools & Skills** holds what the fleet can use:

- **Plugins**, above. See [Plugins](#plugins).
- **Skills.** A library shared by every project. Four are built in: `worktree`,
  `review`, `risky-changes` and `meridian-plugins`. You can add your own from a folder, from a git
  repository (every folder with a `SKILL.md` in it is imported, with its source kept
  for credit), or as a blank skill to write. Each one can be switched off.
- **Tools, by role.** Each role's allow-list for the open project. Rules can be
  scoped, like `Bash(git *)`, and `mcp__<server>` grants that server's tools. It is
  written back into `roles.toml` without disturbing its comments.
- **MCP servers.** A command or an HTTP URL. They are connected for the head agent and
  every Claude worker. The view shows whether each one actually connected, as reported
  when the head agent last started.

Skills reach Claude as a plugin passed with `--plugin-dir`, so they appear as
`harness:<name>`. **Nothing is written into your repository or `~/.claude`**. Earlier
versions copied skills into every worktree and kept them out of commits with a
pathspec; that is gone. The plugin directory is content-addressed, so changing a skill
builds a new one instead of rewriting a directory a running worker may be reading.
Workers pick up changes on their next task; head agents pick them up when a project is
next opened.

An MCP server's tools are available to a role only if that role lists them. The head
agent never lists them, so it stays a planner.

**Settings** (⌘,) holds:

- the head agent's default model (the newest Sonnet unless you choose; `sonnet` and
  `opus` always mean the newest of each) and its turn limit;
- whether to send notifications;
- the theme's three colours (see [look and feel](#look-and-feel)). Everything else is
  derived from them.

The CLI and the app share the extensions library in the app's data folder. Pass
`--extensions <dir>` to the CLI to use a different one.

## Credits

The skills in [`skills/`](../skills/) are adapted from
[David Ondrej's agent skills](https://github.com/davidondrej/skills) (MIT). See
[`skills/NOTICE.md`](../skills/NOTICE.md) for the licence and exactly what was changed.

That repository also earned its keep before any of it was vendored: the `git-worktree`
skill's "complete the setup" checklist — env files, dependencies, ports, generated
output — named a real gap here. `git worktree add` checks out tracked files only, so
builders were being told to run tests in a tree with no dependencies installed. That is
what the `[worktree]` block in `roles.toml` now fixes.

Voice stands on [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (MIT) through
[whisper-rs](https://codeberg.org/tazz4843/whisper-rs), and on
[Laya](https://huggingface.co/convaiinnovations/laya) by Convai Innovations (Apache 2.0),
run with [`@receptron/laya`](https://github.com/receptron/laya) (MIT).
