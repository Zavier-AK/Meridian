<img src="docs/screenshots/icon.png" width="96" alt="Meridian's icon: a white disc divided into rounded cells, on dark teal">

# Meridian

**A Mac app for running a team of coding agents on the subscriptions you already pay for.**

A head agent plans and delegates; workers build in their own git worktrees, in parallel;
you decide what lands and how much runs without you. Every agent is the vendor's own CLI —
`claude`, `codex` — or a local model, so the work runs on Claude and ChatGPT subscriptions
instead of API billing, and local models cost nothing.

![Meridian's inbox in the Graphite theme: five things waiting across three projects, two low-risk changes ready to merge together, four agents running, and the Liquid ASCII background behind](docs/screenshots/home.png)

## What's new (December 2026)

Meridian used to be a chat with panels around it, one per project. It's now closer to a
manager's desk: you see what needs you, and the rest gets on with it.

- **An inbox is the home screen.** Everything waiting on you, from every project, sorted by
  what matters most and answered in place. [More](docs/GUIDE.md#the-chat)
- **One head agent for all your projects.** One conversation, with projects as filters in
  the sidebar, instead of a separate chat in each.
  [More](docs/GUIDE.md#one-head-agent-many-projects)
- **Messages find their own way.** Quick questions go to a side chat, so they don't cost the
  head agent context; real work goes to the head agent with a suggested role and risk.
  [More](docs/GUIDE.md#routing)
- **Watchers start work without being asked**, when CI goes red, an issue is labelled, a
  number gets worse or a schedule comes round. [More](docs/GUIDE.md#watchers)
- **Failed checks get fixed before you look.** The change goes back to its worker with what
  failed, and stuck workers get a second go.
  [More](docs/GUIDE.md#verification-before-merge)
- **Reviews are harder to fool.** Another vendor's model reviews when it can, risky changes
  are checked more thoroughly, and front-end changes come with before and after pictures.
- **Your allowance goes further.** Smaller prompts, a fresh start with a recap when the
  conversation gets long, and work that moves to another subscription or a local model when
  one runs low. [More](docs/GUIDE.md#how-many-workers-and-for-how-long)
- **A new look.** Panels float over the ASCII background, in two palettes: Graphite and Paper.

The newest of these (watching metrics, automatic fixes, second goes, cross-vendor review,
before and after pictures, moving work between subscriptions) pass their automated tests
but haven't been tried in the Mac app yet.

## What it does

### See what needs you

- **The inbox** lists permissions to give, changes to review, plans to run and what watchers
  found. Whatever blocks an agent comes first, then changes that need judgment. When two or
  more changes are low risk and passed every check, **Merge all** lands them together.
- **While you were away** sums up what Meridian did by itself: what landed, what was fixed,
  what was restarted, and what still needs you.
- **Flow** is a map of all the work: each project an island of its agents under the head
  agent, with whatever waits on you pinned where it happens.
- **A page per project** shows what's running there, every file touched and by which agent,
  and a box to ask for something in it.

![The While you were away card: one change landed by itself, one fixed after failed checks, one worker restarted, and a failing CI run found by a watcher](docs/screenshots/away.png)

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/flow.png" alt="The Flow tab: the head agent at the top, with the calendar, shop-api, website and General islands under it and five items pinned as needing you"></td>
    <td width="50%"><img src="docs/screenshots/project.png" alt="The calendar project's page in the Paper theme: two agents working, and seven files changed with who touched each"></td>
  </tr>
  <tr>
    <td><b>Flow</b>: who's doing what, and where you're needed.</td>
    <td><b>A project's page</b>, in the Paper palette.</td>
  </tr>
</table>

### Hand work over

- **Delegates in parallel.** Ask for a change; the head agent splits it up and hands the
  pieces to workers (builders, testers, reviewers), each builder in its own worktree on its
  own branch. Claude, Codex, [Gemini](docs/GUIDE.md#gemini-on-a-google-ai-plan) and local models
  (Ollama, LM Studio) can all be workers, and so can any [OpenRouter](docs/GUIDE.md#openrouter) model, on a per-token key.
- **Works across repositories.** Name a project in the chat, ask for something that spans
  several, or have the head agent start a new repository.
- **Plans and night shifts.** Multi-step work becomes a plan on a board, which runs by itself
  (or waits for you, with the slider on *Ask*). Leave a
  [night shift](docs/GUIDE.md#night-shift) a list of tasks: each is built, checked, reviewed
  by another role and sent back until it passes. Or give it a score to improve, and it keeps
  only the changes that improve it.
- **Show it, or tell it.** Paste a screenshot into the chat box and the head agent can hand it
  to a worker. Or hold ⌥Space anywhere and [talk](docs/GUIDE.md#talk-to-it): "what's waiting
  for me?", "merge the builder's change". Web tasks run in their own browser and always ask
  before sending, buying or posting.
- **Remembers between projects.** A folder of markdown notes (Obsidian works) holds what agents
  learn and how you like to work. See [notes](docs/GUIDE.md#notes).

![The chat: the head agent splits a request into three pieces, hands each to a worker, and reports that the first is ready for review](docs/screenshots/chat.png)

### Stay in charge

- **Every change is checked.** The test commands and AI reviewer you set up run on
  exactly what would land, and it gets a risk level. Merge it (with undo), discard
  it, comment on its lines and **send it back**, or **open a pull request**. A change nothing
  checked is marked *unverified*, never low risk.
- **You choose how much runs alone.** A slider, from *Ask* (every step waits for you) to *Land
  most* (verified changes up to medium risk land by themselves).
- **Asks before it acts.** The head agent can only read and delegate; a command or file change
  it wants is put to you with Allow, Always allow or Deny, unless you choose to let it go
  ahead without asking.
- **Keeps git in view.** The GitHub page has every repository a project spans, with its
  branches and pull requests: push, switch, clean up, or hand a pull request to an agent to
  review.

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/review.png" alt="Reviewing a worker's change: low risk, tests passed, reviewed by Codex, before and after pictures of the page, and the diff"></td>
    <td width="50%"><img src="docs/screenshots/github.png" alt="The GitHub page: the project's repositories, with branches to push, switch to or clean up"></td>
  </tr>
  <tr>
    <td><b>Review</b>: the checks, before and after, and a diff you can comment on.</td>
    <td><b>GitHub</b>: every repository, its branches and pull requests.</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/slider.png" alt="The autonomy slider, set to Review: delegations run freely; every merge waits for you"></td>
    <td><img src="docs/screenshots/limits.png" alt="The Limits panel: how much of each subscription's window is used, and tokens by role"></td>
  </tr>
  <tr>
    <td><b>Autonomy</b>: how much runs without you.</td>
    <td><b>Limits</b>: what's left of each subscription, and which role spent what.</td>
  </tr>
</table>

### Make it yours

- **Look.** Graphite (dark, coral) or Paper (light, rust), or your own three colours, and a
  choice of typefaces. Behind it runs a slow, moving ASCII background: *Liquid*, *Tide*,
  *Current*, *Ripple*, *Leaves* or *Sakura*, with its strength, speed and grain up to you (or
  off). It pauses while the window is hidden and holds still with Reduce Motion. See
  [look and feel](docs/GUIDE.md#look-and-feel).
- **Plugins** add skills, agent tools, one-click commands, hooks and tabs of their own. Describe
  one and an agent builds it. Nothing a plugin runs is allowed until you've reviewed it. See
  [plugins](docs/GUIDE.md#plugins).

<table>
  <tr>
    <td width="33%"><img src="docs/screenshots/background-liquid.png" alt="The Liquid background in Graphite: blobs of characters drifting behind an empty chat"></td>
    <td width="33%"><img src="docs/screenshots/background-leaves.png" alt="The Leaves background in Graphite: branches of characters framing the window"></td>
    <td width="33%"><img src="docs/screenshots/background-sakura.png" alt="The Sakura background in Paper: a blossom branch in the corner and petals falling"></td>
  </tr>
  <tr>
    <td><b>Liquid</b></td>
    <td><b>Leaves</b></td>
    <td><b>Sakura</b>, in Paper</td>
  </tr>
</table>

<sub>The screenshots show the real interface with made-up projects. To retake them, see
<a href="docs/illustrations/readme-shots/capture.mjs">capture.mjs</a>.</sub>

## Getting started

You need a Mac with macOS 11 or later, Rust, Node 20+, `git`, and `cmake` for voice
(`brew install cmake`). Install the agent CLIs you want and sign in: `claude` (`claude
auth login`), `codex` (`codex login`), `agy` for Gemini on a Google AI plan (`agy login`), and optionally Ollama or LM Studio for local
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

It opens on the inbox, with the head agent ready in its home folder. To add a project, press
**Add project** in the sidebar and pick its folder, or ask the head agent to add or create
one; Meridian sets up git and the fleet (`roles.toml`) if they're missing.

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
    ├── workers: claude │ codex │ gemini │ local models │ OpenRouter — each in a git worktree, read-only checkout, or none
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
  [routing](docs/GUIDE.md#routing),
  [watchers](docs/GUIDE.md#watchers),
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
