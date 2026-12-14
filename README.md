<img src="docs/screenshots/icon.png" width="96" alt="Meridian's icon: a white disc divided into rounded cells, on dark teal">

# Meridian

**A Mac app for running a team of coding agents on the subscriptions you already pay for.**

A head agent plans and delegates; workers build in their own git worktrees, in parallel;
nothing touches your code until you've reviewed it. Every agent is the vendor's own CLI —
`claude`, `codex` — or a local model, so the work runs on Claude and ChatGPT subscriptions
instead of API billing, and local models cost nothing.

![Meridian in the Graphite theme: the head agent splitting a request across three workers, one change checked and waiting for review, with the Liquid ASCII background moving behind the chat](docs/screenshots/home.png)

## What it does

![The chat with the head agent, side panels folded away, the Leaves background framing it](docs/screenshots/chat.png)

- **Opens straight into a chat.** No folder to pick first: Meridian starts in its own
  home folder, ready to type into, with both side panels folded away until you want
  them. One head agent works across all your projects: name one in the chat, or ask it to
  start a new repository.
- **Delegates in parallel.** Ask for a change; the head agent splits it up and hands the
  pieces to workers — builders, testers, reviewers — each in its own worktree on its own
  branch. Claude, Codex and local models (Ollama, LM Studio) can all be workers, and so can
  any [OpenRouter](docs/GUIDE.md#openrouter) model, on a per-token key.
- **Nothing lands without review.** Every change is checked (your tests, an AI reviewer)
  and given a risk level. Then merge it (with undo), discard it, comment on its lines and
  **send it back** for another pass, or **open a pull request**.
- **Shows the whole picture.** The **Flow** tab maps who's working on what and what's
  moving between them; the **Changes** panel lists every file touched, with lines added and
  removed.
- **Keeps git in view.** The title bar shows the branch and repository you're on. One click
  opens every repository the project spans, with its branches and open pull requests:
  push, switch, clean up merged branches, or hand a pull request to an agent to review.
  With `gh` signed in, the head agent can look up your repositories, pull requests and
  issues itself.
- **You choose how much runs alone.** A slider, from *Ask* (every step waits for you) to
  *Land most* (verified, low-risk changes land by themselves).
- **Plans and night shifts.** Multi-step work becomes a plan on a board, which runs by
  itself (or waits for you, with the slider on *Ask*) and can be stopped at any point.
  Leave a [night shift](docs/GUIDE.md#night-shift) a list of tasks: each is built, then
  checked by your tests and reviewed by another role, and sent back with what they found
  until it passes. In the morning, what passed is on one branch for you, and anything
  still failing is waiting with the findings. (Or give it a score to improve, and it
  keeps only the changes that improve it.)
- **Conversations you can scroll back through.** *New conversation* gives the head agent
  a fresh start (a long one costs context on every turn), but the old one stays in the
  chat above a divider, after a restart too. The head agent runs on the newest Sonnet
  unless you choose another model; `sonnet` and `opus` always mean the newest of each.
- **Remembers between projects.** A folder of markdown notes (Obsidian works) holds what
  agents learn and how you like to work. Each session gets only a short part of it up
  front and searches the rest, and every note an agent writes shows in the chat. See
  [notes](docs/GUIDE.md#notes).
- **Extend it.** Plugins add skills, agent tools, one-click commands, hooks and tabs of
  their own. Describe one and an agent builds it. Nothing a plugin runs is allowed until
  you've reviewed it. See [plugins](docs/GUIDE.md#plugins).
- **Show it, and see it.** Paste or drop a screenshot into the chat box: the head agent
  sees it and can hand it to a worker. Screenshots the agents take of what they build
  appear in the chat too.
- **Make it yours.** Two palettes, Graphite (dark, coral) and Paper (light, rust),
  or your own three colours, and a typeface. Behind it all runs a slow, moving ASCII
  background in your accent colours: *Liquid*, *Tide*, *Current*, *Ripple*, *Leaves* or
  *Sakura*, with its strength, speed and grain up to you (or off). It's drawn off the
  page's thread, pauses while the window is hidden, and holds still with Reduce Motion.
  See [look and feel](docs/GUIDE.md#look-and-feel).
- **Talk to it.** Hold ⌥Space anywhere: "what's waiting for me?", "merge the builder's
  change", "find me a cheaper flight". Web tasks run in their own browser and always ask
  before sending, buying or posting.
- **Asks before it acts.** The head agent can only read and delegate; a command or file
  change it wants is put to you with Allow / Always allow / Deny, or *Allow all* to let
  it go ahead without asking in that project.

<table>
  <tr>
    <td width="33%"><img src="docs/screenshots/background-liquid.png" alt="The Liquid background in Graphite: blobs of characters drifting and merging behind the chat"></td>
    <td width="33%"><img src="docs/screenshots/background-leaves.png" alt="The Leaves background in Graphite: a canopy of characters hanging from both top corners"></td>
    <td width="33%"><img src="docs/screenshots/background-sakura.png" alt="The Sakura background in Ember: a blossom branch in the corner and petals falling"></td>
  </tr>
  <tr>
    <td><b>Liquid</b></td>
    <td><b>Leaves</b></td>
    <td><b>Sakura</b>, in Ember</td>
  </tr>
</table>

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/flow.png" alt="The Flow tab: you, the head agent, the workers, your branch and GitHub, with what moved between them"></td>
    <td width="50%"><img src="docs/screenshots/changes.png" alt="The Changes panel: every file touched, lines added and removed, and which agent touched it"></td>
  </tr>
  <tr>
    <td><b>Flow</b> — who's doing what, and what's moving between them (Ember).</td>
    <td><b>Changes</b> — every file touched this session, by file or by agent.</td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/screenshots/review.png" alt="Reviewing a worker's change: line comments, checks, send back, merge or open a pull request"></td>
    <td width="50%"><img src="docs/screenshots/slider.png" alt="The autonomy slider in the chat bar"></td>
  </tr>
  <tr>
    <td><b>Review</b> — comment on lines and send it back, merge, or open a PR (Ember).</td>
    <td><b>Autonomy</b> — how much runs without you (Ember).</td>
  </tr>
  <tr>
    <td colspan="2"><img src="docs/screenshots/github.png" alt="The GitHub view: every repository in the project, its branches and pull requests"></td>
  </tr>
  <tr>
    <td colspan="2"><b>GitHub</b> — every repository the project spans, its branches and pull requests.</td>
  </tr>
</table>

## Getting started

You need a Mac with macOS 11 or later, Rust, Node 20+, `git`, and `cmake` for voice
(`brew install cmake`). Install the agent CLIs you want and sign in: `claude` (`claude
auth login`), `codex` (`codex login`), and optionally Ollama or LM Studio for local
models. For GitHub features, install `gh` and sign in with `gh auth login`.

```bash
git clone https://github.com/Zavier-AK/Meridian.git && cd Meridian
./scripts/install-mac.sh
```

That builds Meridian and installs it in Applications, so from then on it opens from
Launchpad, Spotlight or the Dock. **To update, run `./scripts/install-mac.sh` again**: it
switches to the latest main, rebuilds and reinstalls. Working on Meridian itself? `cd app &&
npm install && npm run tauri dev` runs it with live reload instead, and `npm test` runs the
window's tests (no shell needed).

It opens straight into a chat in its home folder. To work on a project, press **+** in the
sidebar and pick its folder; if it isn't a git repository or has no fleet
(`roles.toml`) yet, Meridian offers to set both up.

Prefer a terminal? The same engine runs headless:

```bash
cargo run -p harness-cli -- roles                       # your fleet, and what's reachable
cargo run -p harness-cli -- chat "Plan the change, then delegate it."
```

## How it works

```
Meridian (Tauri + React)
└── harness-core — the engine, no GUI
    ├── head agent: one long-lived `claude` process with delegation tools (MCP, loopback only)
    ├── workers: claude │ codex │ local models │ OpenRouter — each in a git worktree, read-only checkout, or none
    ├── checks: your commands + an AI reviewer → a risk level per change
    └── SQLite: sessions, runs, events, usage
```

The head agent is a single `claude` process for the whole conversation, so its context is
paid for once, not on every message (measured: turn 1 created 39,306 cached tokens, turn 2
just 906). API keys are stripped from every agent's environment, so they always use their
CLI's subscription sign-in. The one exception is a role you put on OpenRouter, which gets
your OpenRouter key and nothing else.

## More

- **[The full guide](docs/GUIDE.md)** — every feature in detail:
  [delegation](docs/GUIDE.md#delegation),
  [images in the chat](docs/GUIDE.md#showing-it-a-screenshot),
  [agents' screenshots](docs/GUIDE.md#seeing-what-the-agents-see),
  [verification](docs/GUIDE.md#verification-before-merge),
  [sending work back and pull requests](docs/GUIDE.md#sending-work-back-and-pull-requests),
  [branches and repositories](docs/GUIDE.md#repositories-branches-and-pull-requests),
  [the plan board](docs/GUIDE.md#the-plan-board),
  [night shift](docs/GUIDE.md#night-shift),
  [autonomy](docs/GUIDE.md#how-much-runs-without-you),
  [voice](docs/GUIDE.md#talk-to-it),
  [local models](docs/GUIDE.md#attaching-a-local-model),
  [OpenRouter](docs/GUIDE.md#openrouter),
  [notes](docs/GUIDE.md#notes),
  [themes and backgrounds](docs/GUIDE.md#look-and-feel),
  [plugins](docs/GUIDE.md#plugins),
  [sign-in problems](docs/GUIDE.md#when-claudes-sign-in-fails).
- **[Project status](docs/STATUS.md)** — what's verified, what isn't, and what's next.
- **[Behaviour evals](evals/README.md)** — a frozen task set and `harness-cli eval`, to
  measure what a change to prompts, routing or the fleet does to pass rate and cost.

Formerly *local-harness*: the crates and on-disk names (`.harness/`, `harness/…` branches)
keep the old name so existing projects carry on working.

## Credits

Skills in [`skills/`](skills/) are adapted from
[David Ondrej's agent skills](https://github.com/davidondrej/skills) (MIT); see
[`skills/NOTICE.md`](skills/NOTICE.md). Voice uses
[whisper.cpp](https://github.com/ggml-org/whisper.cpp) via
[whisper-rs](https://codeberg.org/tazz4843/whisper-rs),
[Laya](https://huggingface.co/convaiinnovations/laya) (Apache 2.0) via
[`@receptron/laya`](https://github.com/receptron/laya), and
[Kokoro](https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX) for its voice.
