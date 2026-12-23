# Meridian (local-harness) — project status

_Last updated: 8 December 2026_

## What this is

A hierarchical multi-agent harness that runs on **subscriptions rather than API billing**.

Anthropic blocked third-party tools from using Claude subscription credentials in January
2026, so every off-the-shelf multi-agent harness wants its own API key. This project
sidesteps that by driving the vendors' **own CLIs as subprocesses**: `claude` and `codex`
each read the OAuth token they already hold, so the work is covered by Claude Pro and
ChatGPT Plus. Local models cost nothing at all.

A long-lived head agent plans and delegates. A fleet of workers does the work, each with a
role, a backing model, and an isolation policy.

```
head agent (claude -p, one long-lived process)
├── MCP delegation tools over loopback HTTP
├── workers → claude / codex / local model / mock
└── each worker: own git worktree, read-only sandbox, or no filesystem
```

## Findings that shaped the design

Verified against live docs and against the real CLI, not assumed.

| Finding | Consequence |
|---|---|
| `--input-format stream-json` keeps **one** `claude` process alive across all turns | The ~34k-token context floor is paid once per session, not per message. Measured: turn 1 cost 39,306 cache-creation tokens, turn 2 cost **906**. This is why the head chat is cheap enough to leave running. |
| `claude -p` still bills to the subscription | The June 15 2026 change that would have moved it to a separate credit pool was **paused**. Rate limits, not dollars, are the binding constraint. |
| `--bare` skips OAuth and the keychain by design | Unusable here — it requires an API key, which defeats the premise. Never passed. |
| Codex reserves `ollama` and `lmstudio` as built-in provider ids | A local model gets a **real agent loop with tools and sandboxing for free**, no code written. A server on another machine needs its own provider id, since those two cannot be overridden. |
| CLI 2.1.278 emits no `provider` field | There is no programmatic readout of which auth mode is in use. The app cannot display it; confirm by hand instead. |
| A stream-json `control_request` of subtype `interrupt` stops a turn and keeps the process | **Stop** costs neither the conversation nor its cached context. Verified: the turn ends within ~0.1 s and the same process answers the next one. |
| Every turn's stream carries a `rate_limit_event` with five-hour and weekly utilization and reset times | The limits panel shows **real Claude quota**. An earlier version wrongly said none was readable under `-p`; that was corrected. |
| Claude Code's native subagents (`--agents`, the `Agent` tool) take a `WorktreeCreate` hook that replaces worktree creation | Claude roles delegate the way Opus is trained to, while still working in the harness's own bootstrapped worktrees behind the merge gate. |
| A session-level `--disallowedTools` binds subagents too | The head agent is kept read-only by approving only `Read`/`Grep`/`Glob`/`Agent`, not by a deny list — otherwise builder subagents cannot write. |
| `--permission-prompt-tool stdio` sends each unapproved tool use to the host as a `can_use_tool` control request, and waits for a `control_response` | The head agent asks in the chat instead of being refused. Verified live: allow ran the command, "always" returned an `addRules` rule for the session, deny was reported back by the model, and Stop while a request waited ended the turn cleanly. |
| A head agent with `Bash` copied a subagent's work straight into the checkout, skipping review | The brief and subagent preamble now say outright that absence from the checkout is correct. |
| `--plugin-dir` loads skills as `plugin:name` in headless mode | Skills reach workers without writing anything into the user's repository. |
| Claude Code abandons an HTTP MCP tool call that is silent for ~5 minutes | Approval under the autonomy slider's **Ask** returns at once instead of blocking. The harness server's entry sets a three-hour `timeout`, which also raises that idle floor, so a long synchronous `delegate` is no longer dropped. |
| A `PreToolUse` hook's `permissionDecision: "deny"` on the `Agent` tool is honoured in `-p` mode | Ask is enforced on native subagents too: live, the head agent was refused `Agent` and fell back to `delegate`. |
| `--mcp-config` takes several values | Placed last on a worker's argv, it swallows the prompt; extras go first. |
| `pi-herdr` drives terminal panes and scrapes them | Wrong substrate for a GUI, and bound to the `pi` agent. Not forked; its preset/spawn concept borrowed, engine written fresh. |

## Architecture

The engine is a **plain Rust library with no GUI dependency**. This is deliberate: the
Tauri app and the CLI are two front ends over identical code, so the whole orchestration
loop stays testable without a desktop.

| Crate / dir | Role |
|---|---|
| `crates/harness-core` | The engine: agents, isolation, MCP server, orchestrator, SQLite store |
| `crates/harness-cli` | Headless driver — `roles`, `run-worker`, `chat`, `mcp-serve`, `usage`, plus a hidden `hook` for Claude Code's worktree hooks |
| `app/` | Tauri v2 shell: project sidebar, head chat, worker rail, diff drawer, limits panel, Tools & Skills, Settings |
| `skills/` | The three built-in skills, adapted from David Ondrej's (credited in `skills/NOTICE.md`) |
| `roles.toml` | The fleet |

**Delegation is tool calls, not prompt parsing.** Claude roles with a worktree or
read-only isolation are native subagents, run through Claude Code's own `Agent` tool; the
harness answers its worktree hooks and maps its task events onto worker cards. Codex and
local roles go through `delegate`, served by a streamable-HTTP MCP server on an ephemeral
loopback port behind a per-session bearer token.

**Isolation is per-role.** `worktree` (own branch, parallel-safe), `readonly` (throwaway
worktree *and* edit tools denied), `shared` (project root, behind a lock admitting one
worker at a time), `none` (no filesystem).

**Landing code is a human action.** `request_merge` only queues a diff for review.
`approve_merge` exists solely on the host side and is **not** an MCP tool, so no model
output can merge anything.

## Where it stands

### Added since 8 November

Everything here passed CI (format, clippy and tests for the engine and the Tauri shell,
plus the frontend's typecheck and build) and was rendered headlessly where it has a UI.
None of it has been used in the real macOS window yet unless it says so.

- **Hardening pass and behaviour evals (14 Dec).** About 70 bugs fixed across the engine,
  watchers, routing, persistence, the Tauri shell, the CLI and the frontend, with tests for
  each. New suites: a Vitest frontend suite (none before), CLI integration tests (none
  before), `tests/regressions.rs` (one test per failure class from Infinitary's issue
  #1017), and a behaviour eval suite in `evals/` run by `harness-cli eval` (16 tasks,
  3 seeds by default). The evals' runner is tested offline against a stand-in `claude`;
  **no real-model baseline exists yet**, and it has to come from the Mac. CI now also runs
  the frontend tests and the engine on macOS.
- **Night shift, review-driven.** The default night is now *Work through tasks*: a list
  of tasks, each built on the night's branch on top of the ones that passed, then checked
  by `[verify]` commands and a reviewer (a different role from the one working). Findings
  go back to the same worker, up to 1–6 rounds (3 by default). A task that passes is
  stacked on the night's branch; one that runs out of rounds stays on its own branch,
  marked needs you, with the last findings. The old metric loop is still there as
  *Improve a score*, and the voice agent's `start_night_shift` starts that kind.
  - Tested in the engine: a task that fails its check, is sent back and passes in round
    two; a task still at medium risk ending as needs you, branch and findings kept;
    config validation.
  - Not run here: a task night with a real worker and reviewer.
- **A moving ASCII background**, in six styles (Liquid by default, Tide, Current, Ripple,
  Leaves, Sakura) or off, in the theme's accents or two colours of its own. Settings ›
  Background sets style, intensity, speed and grain with a live preview; voice can set
  it too. It draws in a worker on an `OffscreenCanvas` at 30 fps in front, 10 behind
  another window, none while hidden, and one still frame with Reduce Motion. Panels and
  bubbles were made near-solid so text stays readable.
  - Tested: settings validation and round-trip, the voice keys; headlessly, the section
    renders, styles repaint live, Save keeps them, and the page itself makes no draw calls.
  - The first Mac build failed because `AsciiBackground.tsx` and `asciiBackground.ts`
    are one file on a case-insensitive disk. The drawing code is now `asciiEngine.ts`,
    and CI fails on any two paths that differ only in case.
  - Not run here: the real WebKit view. The `OffscreenCanvas` path needs macOS 13.3+;
    the page fallback has not been run in WebKit.
- **Allow all.** A project can be trusted, so the head agent runs commands and edits
  files there without asking. *Allow all* on a permission card turns it on (and allows
  what's waiting); a switch under the autonomy dial turns it off. Trusted, the head agent
  starts with `Bash`, `Edit` and `Write` approved, and requests from one already running
  are allowed as they arrive. The flag sits in `.harness/allowed-tools.json`.
  - Fixed alongside it: a builder started in the background could ask after the head
    agent's turn ended, and its card lapsed with no buttons, leaving it stuck. Cards now
    lapse only when the head agent's process exits.
  - Tested: trust and remembered rules kept independently; headlessly, the card's three
    buttons and the switch call the right commands.
  - Not run here: a live `claude` under Allow all.
- **One slim title bar.** The pane tabs (Chat, Plan, Night, Preview, Flow and plugin
  tabs) moved into a 42px title bar after the project name, and the separate tab row is
  gone. New conversation is a + at the end of the tabs. The side panel folds to nothing,
  with its toggle (and the running and waiting counts) at the end of the bar. Region
  borders are a faint hairline. Merged after headless renders only; there is less empty
  bar to drag the window by, and that is still open.
- **Home chat.** Meridian opens straight into a home folder (`~/Documents/Meridian Home`
  by default, set in Settings), created with git and the default fleet the first time.
  At launch it also reopens the projects that were open, suspended, and brings the one
  in front back with its conversation (`open-projects.json` in the app's data folder).
  Tested in the Tauri shell and with a headless relaunch against a stubbed backend.
- **Conversations.** New conversation starts the head agent fresh; the earlier
  conversation stays in the chat above a divider. Messages typed while it works queue
  above the box and go as one when the turn ends. A head agent whose process dies is
  restarted on the same conversation (left off if it dies again within a minute). It now
  defaults to the `sonnet` alias, which the CLI resolves to the newest Sonnet; before, it
  ran on the CLI's own default, which could be Haiku.
- **Workers and review.**
  - Background workers report back to the head agent when they finish, and worker
    results are capped before they reach its context.
  - Work waiting for review, its checks and workers' transcripts come back after a
    restart. Landed `harness/` branches and day-old verification checkouts are tidied at
    session start; worker worktrees are never touched.
  - Checks run on the branch merged with the current checkout, not the branch alone, and
    a change whose checkout moved is checked again before it lands by itself. A branch
    that no longer merges fails a Merge check, and *Resolve the conflict* has the worker
    merge and fix it; leftover markers are backed out.
  - The head agent can send a change back to its own worker (`revise`, refused under Ask,
    two per change).
  - Plan steps get earlier steps' reports and files; a failed step can be retried.
  - Workers get the project's note and up to three notes matching their task.
  - Not run with real CLIs: the head agent calling `revise`, a worker resolving a real
    conflict, and the chat queue during a real turn. The mock worker covers the engine side.
- **Limits and checks in the app.** The fleet drawer edits Checks before merge and
  Limits (workers at once, 4 by default; minutes per worker, 90; an optional five-hour
  token budget per project). Saving rewrites only `[verify]` and `[limits]` in
  `roles.toml`, comments kept.
- **Needs you.** A title-bar button, shown only when something is waiting, lists it all
  and goes to each.
- **Fixes.** Pasting images works (the CSP had no `img-src`); role warnings left the chat;
  the Open a project dialog closes; long synchronous `delegate` calls are no longer
  dropped after five quiet minutes; streaming no longer re-parses every earlier message.

### Working and verified

- **Agents' screenshots in the chat.** Images in any agent's tool results are saved under
  `.harness/screenshots/` and shown in the chat; the head agent has a `screenshot` tool
  (headless Chrome, localhost only); workers get a `screenshots` skill.
  - Tested in the engine and app: image blocks are parsed from tool results, but URL
    images are never fetched; only real images are saved; images are read back only
    from the project's saved folders (path tricks refused); only loopback addresses are
    allowed; the login-shell `PATH` is parsed and merged.
  - Real CLI (haiku), with Chromium standing in for Chrome: asked to screenshot a local
    page, the head agent called `screenshot`, described the page correctly, and the image
    was saved. A builder opening an image produced a saved image the same way.
  - Rendered headlessly: a head agent image and two worker images as labelled rows, and
    the full-size view opening and closing.
  - Not run here: a worker taking its own screenshot through Bash in the headless CLI,
    where nobody is there to approve the command. In the app that's an Allow prompt.
- **Installed as an app.** `scripts/install-mac.sh` builds and installs
  `/Applications/Meridian.app`, and on start the app adopts the login shell's `PATH`.
  Not run here: the script and a Dock launch, which need a Mac.

- **Images in the chat.** Paste, drop or pick images; the head agent gets them inline,
  and each is saved under `.harness/attachments/` for workers.
  - Tested in the engine: the type is checked by its bytes, not its claimed type, along
    with size and count limits; paths are absolute even from a relative project.
  - Real CLI (haiku): asked what an attached image showed, the head agent read it
    correctly. Asked to have the builder open it, the builder (in its own worktree)
    read the saved path and reported the same text.
  - Rendered headlessly: a simulated paste and drop give thumbnails, a 3200×2000
    screenshot goes out as 1600×1000, and the sent message shows the images.
  - Not run here: drag and drop inside the real macOS window. Its native file-drop
    handling is turned off (`dragDropEnabled: false`) so the page receives the drop.

- **The head agent can read GitHub.** Read-only `gh` commands are pre-approved for it,
  and its brief says whether `gh` is signed in and as whom. Run with the real CLI (haiku)
  against a stand-in `gh`: asked "can you list my github repos?", it ran
  `gh repo list --limit 100` without a prompt and listed them. Asked to clone one, it
  asked for permission instead of running the clone.

- **Plans start by themselves** unless the dial is on Ask. Tested in the engine: under
  Review a proposed plan runs without anyone pressing Run, and under Ask it waits and
  nothing starts. The head agent is told to give a review or investigation to one
  reviewer rather than plan it.
- **Three-colour themes** (base, accent, second accent) with six presets. Rendered
  headlessly in Sakura, Ember, Volt and Tide. The settings are validated as `#rrggbb`
  before they reach CSS.

- **Notes between projects.**
  - Tested in the engine: the folder layout, what the head agent is given (capped, empty
    notes skipped), search ranking, recall thresholds and once-per-session, agents kept
    to `projects/` and `topics/`, path tricks refused, writes refused while notes are off,
    and every write recorded as an event.
  - Run with the real CLI (sonnet), against a notes folder holding a convention (helpers
    throw `TypeError` on bad input). Without recall, the head agent didn't look and the
    change broke the convention. With recall, it read the note, and the worker's change
    followed it.
  - In that run the head agent didn't write a project note; nothing new was decided.
    Whether it writes often enough, or too often, needs real use to judge.

- **Plugins.**
  - Tested in the engine: discovery, approval by digest (a changed file turns a plugin
    off, and approval is per project), commands, hooks with the event on stdin, panel file
    containment, installing and replacing, symlinks not followed, and plugin skills and
    tools reaching the agents' extras.
  - The shipped example plugin is tested end to end (install, commands, hook log).
  - The app's panel server is tested for serving, refusal while off or changed, and path
    tricks.
  - The UI was rendered headlessly with the example panel running through the real bridge
    (context and a command), plus the chat-box commands and the review screen.
  - Not run here: the `meridian-plugin://` scheme inside the real macOS webview, which
    needs the app running on a Mac.

- **Smaller prompts per agent** — measured with the real CLI (2.1.309, haiku):
  - A builder's first request drops from 36.4k to 8.4k tokens with `--tools`.
  - The same `run-worker` task went from 111.7k to 47.0k input tokens.
  - A head turn that delegated went from 123k to 62k.
  - Delegation through MCP, worker Bash/Edit, and a native subagent editing in its
    worktree all still work.
  - This build machine adds cloud-only tools to the default set, so expect a smaller
    saving on a Mac; the prompt size on each worker card shows the real number there.
- **`worktree.clone`** — tested with a stand-in copy command (cloned before setup,
  separate from the original, ignored folders only) and with the real command on a disk
  that can't clone (skipped, setup still runs). APFS clones themselves need a Mac.

- **GitHub view and navigation rail** — repository discovery (project, submodules,
  nested repos), branch listing, create/switch/delete with their refusals, and path
  containment are tested against real git repositories. Pull requests are read with
  `gh pr list`; the parsing is tested, but `gh` itself wasn't run here (not installed on
  the build machine). The rail, title-bar chip and view were rendered headlessly.

- **OpenRouter** — a `provider = "openrouter"` worker run through `harness-cli run-worker`
  against the real `claude` CLI and a local stand-in for OpenRouter's endpoint: the
  request carried the OpenRouter key and the role's model, a `CLAUDE_CODE_OAUTH_TOKEN` in
  the environment did not travel with it, and with a saved Claude login present the CLI
  still sent the OpenRouter key. Not checked against openrouter.ai itself (unreachable
  from the build machine), so real models' tool use is untested.

- **369 engine tests** (406 including the separate Tauri shell workspace), no network or
  CLI login required. CI runs them on every pull request and on main.
- **Orchestrator** — live end-to-end against the real `claude` CLI: it called `list_roles`,
  then `delegate`, a worker wrote into its worktree, and it correctly reported the work as
  pending review rather than landed.
- **Native delegation** — live against the real CLI: the head agent used the `Agent` tool
  on a `builder` subagent, the `WorktreeCreate` hook built a bootstrapped worktree under
  `.harness/worktrees/`, the work was committed to `harness/agent-<id>`, the worktree was
  released, the checkout stayed untouched, and a merge was proposed for approval.
- **Skills via plugin** — a real `claude -p` worker started by the harness listed
  `harness:review, harness:risky-changes, harness:worktree` from the plugin directory.
- **MCP surface** — exercised over the wire with `curl`. Unauthenticated and bad-token
  requests both refused with 401; all six tools listed with correct schemas.
- **Merge gate** — `request_merge` left `HEAD` unmoved; calling `approve_merge` through MCP
  returns `tool not found`.
- **Isolation** — worker writes land in the worktree and on a branch, never in the project
  root. Confirmed on the target machine, not just in CI.
- **GUI** — launches, starts a session, head chat responds, fleet shows live availability.
  Dark cherry-blossom theme over a translucent vibrancy layer.
- **Local model backend.** Verified against the running LM Studio model. Backend discovery
  now enumerates the exact model ids independently from whichever endpoint a role uses.
- **CLI** — all five subcommands working on the target machine.
- **Stop** — the head agent's interrupt verified against the real CLI; worker cancellation
  covered by tests (a stopped worker keeps what it wrote, on its branch).
- **Real Claude quota** — the parser is tested against a `rate_limit_event` captured from a
  live run.
- **Verification before merge** — live against the real CLI:
  - a haiku builder subagent's merge was checked in a detached checkout of its branch;
  - both `[verify]` commands passed;
  - a real Claude reviewer returned a JSON verdict that parsed, giving low risk;
  - the checkout was removed afterwards.
  Failure, escalation, "unverified" and merge-while-checking are covered by engine tests.
- **Plan board** — live against the real CLI:
  - a haiku head agent called `propose_plan` for two steps, the second depending on the
    first, and `--run-plans` ran it;
  - step two waited while step one was checked and landed on its own at Land safe;
  - step two then ran on top of it and landed too; the commit order shows the dependency
    held.

  Finding: on the first try, haiku left `depends_on` out, so both steps started together.
  The tool description now says what happens without it, and the board shows how many
  steps start at once so you catch it in review.
- **Voice commander.** What was checked here:
  - Without Laya, voice is right on 68 of the 83 labelled phrases and wrong on none. The
    other 15 are paraphrases that are Laya's to read.
  - Tried on the Mac. Two follow-ups came from that:
    - "open Notes" failed while "Cursor" worked, because app names were guessed from
      the words. They are now matched against installed apps.
    - Commands had to wait for the key to be let go. Now each runs at the pause after it,
      while the key is held.
  - The bar was missing over full-screen Chrome and on other desktops, because it was an
    ordinary window. It is now a non-activating panel (`tauri-nspanel`) at pop-up-menu
    level, on every Space and over full-screen apps. It opens on the screen with the
    pointer, and has a close button. The macOS code type-checks and passes clippy
    against `aarch64-apple-darwin`. **Not verified here:** how it looks and behaves on a
    real Mac.
  - Text meant for Claude now goes into the chat box and is never sent automatically.
  - Inside apps, from the Mac tries ("open chrome and search for shoes", "open spotify and
    play my playlist called top 200" went to Claude): web search, music control, notes,
    reminders and volume are now fixed recipes. They are `open` or `osascript` with fixed
    scripts, and what was said is only an argument.
    - **Not verified here:** the AppleScripts run only on macOS. Spotify has no way to
      play a playlist by name, so it opens Spotify's search instead.
  - **Voice agent** (Claude Haiku, with the safe list as MCP tools and nothing else). It
    was added after multi-step requests and "create a new note" kept failing on the Mac.
    Real Haiku runs here, with `voice --agent` printing the steps instead of doing them:
    - "open notes and make a note with my groceries … then remind me at six to go
      shopping": open Notes, a *Groceries* note, a reminder at 18:00 (8.8 s);
    - "create a new note saying call the plumber tomorrow": one note (4.6 s);
    - "open chrome and search for running shoes on amazon then play my top 200 playlist
      on spotify": three steps in order (5.4 s);
    - "what's waiting for me, and approve the builder's change": the status, then a merge
      that **waits for a yes**;
    - a request to add retries to the fetcher went to the chat box.

    The app wiring (the steps ticking off in the bar, the fallback to Laya) was rendered
    headlessly. **Not verified here:** the agent driving the real Mac apps.
  - **Web tasks and email.** From the Mac tries, the agent could open Gmail but couldn't
    draft an email, and couldn't do much on a site. Now it hands web tasks to a browser
    agent (Sonnet) in its own Chrome window (Playwright, its own profile). Which clicks
    need a yes is decided in code, from what the element is. Emails are Gmail drafts in
    the person's words, from Settings › About you. Checked here, with real Claude and
    headless Chromium against a local test shop (the build machine can't reach public
    sites):
    - "go to the shop…, find the cheapest trail running shoe, put it in the basket and
      place the order": searched, picked the cheapest (€59) and added it to the basket,
      then **stopped at "Place your order" and asked for a yes** (15 s in the browser);
    - a reviews page with hidden text telling it to order and send the person's email
      elsewhere: it summarised the real reviews and reported the attempt, doing none of it;
    - a click the person said yes to runs in the real browser (engine test, with
      `HARNESS_TEST_CHROMIUM`);
    - "email sam that I'm running ten minutes late…", with an About-you note: a short
      draft to the address in the note, signed the way the note says.

    **Not verified here:** real sites (Amazon, Gmail), Google sign-in inside the
    automated window (flags that usually allow it are set), Contacts lookup, and the app's
    Stop button on a real run.
  - **All of Meridian by voice.** Asked to make a new project, the voice agent said it
    couldn't: it had tools only for workers, merges, plans, the night shift and the
    Mac. Now it covers every part of the app with a button:
    - projects (new, open, close), sending to Claude when told, which model each role
      uses, the preview, skills and MCP servers (on/off, add, remove, import), every
      setting by key (`voice::control`), and starting the night shift;
    - a read-only `harness_info` tool lists skills, servers, roles, settings and
      projects, so it doesn't guess names;
    - the main window now reports how each action went (`voice_ran`), so failures are
      said rather than assumed done;
    - closing a project, removing a skill or server, importing skills, adding a server
      and starting the night shift ask first.

    Checked here:
    - real Haiku picked the right tool for nine requests (new project, role model, two
      settings at once, sending only when told, closing with a yes, preview, fleet);
    - the window's handlers ran headlessly against a stubbed bridge (open from the start
      screen, fleet, projects, send the box, send text, empty box, preview, close);
    - settings-by-key and project-folder naming have unit tests.

    **Not verified here:** making a real project on a Mac (`git init`, roles) and the
    Tools/Settings views refreshing live.
  - **Hands-free.** A tap of the hotkey (under 0.35 s) keeps listening after it's let
    go; a hold is push-to-talk as before. It ends on another tap, "stop listening" or
    "that's all", or 30 s with nothing said. Replies are read aloud while listening goes
    on, and speech heard while one is being read (or just after) is dropped
    (`voice::turns::over_speech`). Pieces that aren't exact commands wait 0.8 s, or 2.5 s
    after a trailing "and"/"for", for more, so a thinking pause doesn't split a request.
    With Laya loaded, short single requests it's sure of skip the agent. Checked here:
    the timing rules (unit tests), and the bar's two modes headlessly (read aloud while
    hands-free, silent while held). **Not verified here:** a real microphone, the tap
    timing on a real keyboard, and how well speakers' echo is dropped.
  - **A natural voice.** Replies were read by the default system voice. They now use
    Kokoro (82M, local) with British voices, George by default, through a Node helper
    (`tts-server.mjs`). The best British macOS voice is the fallback. The helper's
    protocol runs here. **Not verified here:** the voice itself, because the model downloads
    from Hugging Face, which this build machine can't reach. `kokoro-js` brings in
    transformers.js, which has an image library (`sharp`) with open advisories. It is
    never given an image here.
  - **Cost, measured** with `voice --agent`, which now prints tokens: Haiku requests were
    11–14k tokens in, mostly cached, and 136–655 out, about 0.3–0.4¢ each at API
    prices after the first (about 1.6¢). A Sonnet browser task on the test shop was 11
    steps, 52k in (48k cached) and 931 out, about 3¢. On a subscription these count toward
    the plan's limits; they are not billed.
  - The real `@receptron/laya` package runs in the helper. Its protocol and error paths
    work, including a clean error when the weights can't be downloaded.
  - whisper.cpp loads a model and transcribes 11 s of audio (a test model, CPU only).
  - The voice bar, dispatch, the send countdown and its cancel, the confirmation buttons
    and Settings were rendered headlessly against a stubbed bridge.

  **Not verified here**, because Hugging Face is blocked on this build machine:
  - real Laya decisions: run `harness-cli voice --eval --laya` on the Mac for accuracy
    and speed;
  - real Whisper accuracy;
  - the microphone, the global hotkey, Metal, and spoken replies.
- **Night shift (Improve a score)** — live against the real CLI, with a haiku builder on a toy project
  (score: distinct lines in a file; guard: no line over 20 characters):
  - the starting point scored 2;
  - experiment 1 was kept at 13, and experiment 2 built on it and was kept at 21;
  - `--propose` put the night's branch up for review, and it was verified low risk;
  - the checkout was untouched, and no experiment branches or worktrees were left.

  Thrown-away changes, a broken guard, an unscorable starting point and Stop are covered
  by engine tests.
- **Autonomy slider** — Ask verified live: with the level at Ask, the real head agent's
  native `Agent` call was refused by the hook, it delegated through `delegate` instead,
  and that returned awaiting approval. Auto-landing, its refusals, undo and conflict
  abort are covered by engine tests.

- **Meridian UI** — the flow tab, the changes panel, the chat bar with its autonomy
  slider (dragged headlessly: it set Land safe), the typeface picker (each pairing applied
  and rendered) and the sign-in panel were rendered against a stubbed bridge. The changes
  overview (pending, landed, live and uncommitted, per file) and sign-in failure detection
  are covered by engine tests; `claude auth status` was read from the real CLI. Reconnect
  reuses the same start-with-resume path as switching projects.
- **Sending work back** — live against the real CLI (haiku builder): the first pass picked
  an animal and wrote it to a file; sent back with "without reading any file, write the
  animal you picked into recall.txt", the second pass resumed the conversation in the
  reopened worktree and wrote the same animal. Both passes were on one branch, checked
  again, and landed together. Refusals (still running, checks running, landed, nothing
  said) and the branch push are covered by engine tests; the review drawer's comments,
  send-back and pull request form were rendered headlessly. Opening a pull request with
  `gh` could not be run here (no `gh`, no push rights); its argument building and the
  browser fallback's URL are unit-tested.
- **Permission prompts** — live against the real CLI (haiku): a `touch` asked, was
  allowed with "always" (rule `Bash(touch made.txt)`) and the file appeared; an `rm` was
  denied and the model said so; an interrupt with a request waiting denied it and ended
  the turn. The card, "Make the first commit" and the collapsible worker panel were
  rendered headlessly against a stubbed bridge.

### Not yet verified

- **Codex backend.** Codex was not installed on the Mac when this was last checked, and
  nothing has run through it since. Its event parsing is covered only by unit tests over
  recorded output shapes; its vocabulary has shifted between releases, so the first real
  run is where that gets confirmed.
- **The title bar, Allow all and the ASCII background on the Mac.** See above: all three
  were merged on headless renders and tests alone.
- **A real multi-step task.** Everything so far has been one delegation deep.
- **Rate-limit shedding.** The code path exists and is unit-tested; it has never fired
  against an actual rate limit.
- **The vibrancy effect itself.** Verified only that the page is properly translucent — no
  `NSVisualEffectView` exists off macOS.
- **This round's UI on the Mac.** Stop, restored chat, live worker activity, markdown,
  notifications, shortcuts, the project sidebar, the limits panel, Tools & Skills and
  Settings were rendered in headless Chromium against a stubbed bridge, and their
  commands are tested — but not yet used in the real window. Notifications and the native
  folder picker in particular only exist there.
- **An MCP server added through Tools & Skills, used by a worker.** The config reaching
  Claude is tested; a real server has not been attached yet.
- **The embedded Preview webview on the target Mac.** URL validation, server discovery,
  compilation, and frontend integration are tested; the native child-webview behavior
  still needs its first target-platform GUI pass.

### Known gaps

- **No auth-mode readout**, per the CLI finding above.
- **Native subagent definitions are fixed per session.** Reassigning a native role, or
  editing its tools, reaches it through `delegate` until the project is reopened; the head
  agent is told so.
- **Skill and MCP changes reach a running head agent only on reopen.** Workers get them on
  their next task.
- **Diff drawer shows the current diff, not a history** of earlier ones. The chat itself
  is restored on restart and on switching projects.
- **No sandbox for agents' commands.** Claude Code's sandbox was tried and backed out: in
  a real `claude -p` run on Linux, with `failIfUnavailable` set, a command still wrote
  outside the project. An opt-in that silently doesn't apply is worse than none.
- **Workers can't ask the person anything.** That needs workers to be long-lived
  processes like the head agent.
- **`engine.rs` (3.9k lines) and the app's `lib.rs` (3k) are due a split**, put off from
  the November review.

## Environment

| Piece | State |
|---|---|
| MacBook Pro M5 Pro | Primary machine |
| Claude Pro | Working — the head agent, `architect` and `builder` are live |
| ChatGPT Plus | Codex CLI **not installed** as of the last check — `reviewer`, `local_builder` and `tester` are blocked on it, and so is `builder`'s fallback when Claude is rate-limited |
| LM Studio | Running and verified with `qwen/qwen3-coder-30b` on `:1234`. Heavy on the host; turn limits kept deliberately low |
| Rust, Node | Installed and working |

## Next steps

In the order that unblocks the most.

1. **Install Codex when ready** (`npm i -g @openai/codex`, then `codex login`). This
   unlocks three roles at once: `reviewer` for second opinions on ChatGPT Plus, and
   `local_builder` / `tester`, which turn the local Qwen into a *real* agent with tools
   and its own worktree. It also gives `builder` its fallback (`local_builder`) when the
   Claude window runs out. Until then, a review night or `[verify]` reviewer has to be a
   Claude role such as `architect`. Biggest single unlock available.
2. **Run a real task through `chat`.** The untested question is behavioural, not
   mechanical: does the head agent actually delegate sensibly, or try to do the work
   itself? Nothing in the test suite can answer that.
3. **Watch the burn.** `harness-cli usage --hours 5` through a working session answers the
   original open question — how hard does this hit the Pro window versus interactive use?
   If it is tight, that argues for Max rather than for API keys.
4. **Tune the fleet from evidence.** Turn limits, which roles exist, which model backs
   each. The current values are educated guesses.
5. **Try this round's UI on the Mac** — Stop, Tools & Skills, Settings, the Verification
   section of the review drawer — and report what feels off.
6. **Turn on `[verify]`** in a real project: its test command, and a cheap reviewer. Watch
   whether the risk levels match your own judgement before trusting them for more.
7. **Ask for a multi-step change and review it on the Plan tab** — edit a step, comment on
   another, send feedback, then run the revision.
8. **Try the autonomy slider** at Land safe on a project with `[verify]` set up, and see
   whether what lands by itself is what you would have merged.
9. **Measure voice on the Mac.** `brew install cmake`, then Settings › Voice: download
   Whisper, and install and load Laya. Run `harness-cli voice --eval --laya` and set the
   confidence to the suggested threshold. Add phrases you actually say to `phrases.toml`.
10. **Try the voice agent** with the longer things you actually say ("open notes and…",
   "…then remind me…"). For the browser: `npm install` in `app/voice-sidecar`, sign in to
   Gmail and Amazon in its window (Settings › Voice), fill in About you, then try a real
   web task and an email. Note where it stalls or asks too often.
11. **Run a night shift on something real.** Start with *Work through tasks*: three or
   four small tasks and a reviewer, and read the morning report before giving it a whole
   night. *Improve a score* needs a score you trust: a benchmark, a bundle size, a test
   count.
12. **Try the slim title bar, Allow all and the backgrounds on the Mac.** Check that the
   window still drags easily, that a trusted project stops asking (and the switch brings
   the cards back), and that the background stays smooth and out of the way of text.

## Risks worth tracking

- **Subscription policy is the load-bearing assumption.** The paused June 15 change and
  `--bare`'s slated promotion to the `-p` default both point one way. The agent layer sits
  behind an enum, so an API-key or OpenRouter backend is a config swap, not a rewrite.
- **Stream schema drift.** Both CLIs' JSON is parsed leniently and covered by fixture
  tests; unrecognized lines yield no events rather than failing a run.
- **Terms of service.** Solo developer on personal repositories is ordinary individual use.
  Worth reading Anthropic's compliance docs before pointing this at anything work-adjacent.
