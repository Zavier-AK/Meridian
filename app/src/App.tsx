import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as pickFolder } from "@tauri-apps/plugin-dialog";
import ProjectPage from "./ProjectPage";
import HeadChat from "./HeadChat";
import WorkerRail, { RailToggle } from "./WorkerRail";
import ChangesPanel from "./ChangesPanel";
import FlowView from "./FlowView";
import SignInPanel from "./SignInPanel";
import DiffDrawer from "./DiffDrawer";
import ProjectRail, { type AppView } from "./ProjectRail";
import GitHubView, { BranchIcon, tracking } from "./GitHubView";
import LimitsPanel from "./LimitsPanel";
import BudgetMeter from "./BudgetMeter";
import Inbox, { type InboxItem, type InboxRunning } from "./Inbox";
import SideChat from "./SideChat";
import PreviewPanel from "./PreviewPanel";
import ToolsView from "./ToolsView";
import AutonomyDial, { nextStop } from "./AutonomyDial";
import PlanBoard from "./PlanBoard";
import NotesView from "./NotesView";
import { MeridianMark } from "./Brand";
import FloatComposer from "./FloatComposer";
import type { ChatImage } from "./images";
import PluginPanel, { type PanelContext } from "./PluginPanel";
import PluginCommands from "./PluginCommands";
import NightView from "./NightView";
import SettingsView from "./SettingsView";
import { dispatch, type VoiceHandlers } from "./voice";
import { notifyIfAway } from "./notify";
import { AWAY_LOG_MAX, AWAY_MS, awayEntry, awayFor, summarize, type AwayEntry, type AwaySummary } from "./digest";
import { applySettings } from "./appSettings";
import MoreTabs from "./MoreTabs";
import type {
  AppSettings,
  Autonomy,
  Plan,
  Route,
  NightConfig,
  NightReport,
  Heard,
  VoicePhase,
  StepInput,
  ChatItem,
  Flow,
  HarnessEvent,
  McpStatus,
  PermissionAnswer,
  ProjectHarnessEvent,
  ProjectStatus,
  ProjectView,
  Plugin,
  PluginCommandOutput,
  PluginCommandSpec,
  QuotaReport,
  RepoSummary,
  Reopened,
  SessionInfo,
  UsageRow,
  Worker,
  WorkerActivity,
  Verification,
  VerificationReport,
  WatchFinding,
  WatchStatus,
} from "./types";

export default function App() {
  /**
   * The project in view: what the inbox, Flow, the worker rail and the project page show.
   * Home shows everything. The chat is not part of it: there is one head agent, in home,
   * and it stays the same whichever project is in view.
   */
  const [session, setSession] = useState<SessionInfo | null>(null);
  /** The home folder, where the one head agent lives. */
  const [home, setHome] = useState<SessionInfo | null>(null);
  const homeRoot = home?.project_root ?? null;
  const [chat, setChat] = useState<ChatItem[]>([]);
  /**
   * Every project's workers, in one table: worker ids are unique across projects, and
   * `workerProject` says which project each belongs to, so a button on one reaches the
   * right engine. `workers` below is the part in view.
   */
  const [allWorkers, setWorkers] = useState<Record<string, Worker>>({});
  const workerProject = useRef<Record<string, string>>({});
  const projectOf = (workerId: string) => workerProject.current[workerId] ?? null;
  const [usage, setUsage] = useState<UsageRow[]>([]);
  const [rateLimited, setRateLimited] = useState(false);
  const [selectedWorker, setSelectedWorker] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** Messages typed while the head agent was working, sent together when it finishes. */
  const [queued, setQueued] = useState<{ text: string; shown: string; images: ChatImage[] }[]>([]);
  const busyRef = useRef(false);
  busyRef.current = busy;
  const [activePane, setActivePane] = useState<"inbox" | "chat" | "plan" | "night" | "preview" | "flow" | "plugin" | "project">("inbox");
  // What moved between you, the head agent and the workers, newest first.
  const [flows, setFlows] = useState<Flow[]>([]);
  const workersRef = useRef<Record<string, Worker>>({});
  // What Meridian did on its own, and when the window last went out of focus: summed up
  // as an inbox card when you come back. See `digest.ts`.
  const awayLog = useRef<AwayEntry[]>([]);
  const awayStart = useRef<number | null>(null);
  const [away, setAway] = useState<(AwaySummary & { for: number }) | null>(null);
  /** A native subagent's run, by the tool call that started it, to its role. */
  const subagentRoles = useRef<Record<string, string>>({});
  /** The project's night shift: running, or the last one's report. */
  const [night, setNight] = useState<NightReport | null>(null);
  /** What each project's watchers found, by project. */
  const [findingsBy, setFindingsBy] = useState<Record<string, WatchFinding[]>>({});
  const [nightGoal, setNightGoal] = useState<{ goal: string | null; at: number } | null>(null);
  const [voicePhase, setVoicePhase] = useState<VoicePhase>("idle");
  const [voiceOn, setVoiceOn] = useState(false);
  /** Words said for the head agent, handed to the chat box. */
  const [dictated, setDictated] = useState<{ text: string; at: number } | null>(null);
  /** Voice asked for the chat box's draft to be sent. */
  const [sendDraft, setSendDraft] = useState(0);
  /** Voice asked the preview to show an address, or (`url: null`) to reload. */
  const [previewRequest, setPreviewRequest] = useState<{ url: string | null; at: number } | null>(null);
  /** The latest handlers, for voice events that arrive between renders. */
  const voiceHandlers = useRef<VoiceHandlers | null>(null);
  /** Each project's plan on the board: the one under review or running, else the last one. */
  const [planBy, setPlanBy] = useState<Record<string, Plan | null>>({});
  const [projects, setProjects] = useState<ProjectView[]>([]);

  // What is in view. Home is everything: every project's workers, findings and plans.
  // A project narrows them to its own.
  const scope = session?.project_root ?? null;
  const everything = !session || session.home;
  const inScope = (root: string | null | undefined) => everything || root === scope;
  const workers: Record<string, Worker> = Object.fromEntries(
    Object.entries(allWorkers)
      .filter(([id]) => everything || workerProject.current[id] === scope)
      .map(([id, worker]) => [id, { ...worker, project: workerProject.current[id] }]),
  );
  const plan: Plan | null = (scope && planBy[scope]) || null;
  const nameOf = (root: string | null | undefined) =>
    !root ? "" : root === homeRoot ? "Home" : (root.split("/").filter(Boolean).pop() ?? root);
  const [switching, setSwitching] = useState(false);
  const [limitsOpen, setLimitsOpen] = useState(false);
  /** The side chat: quick questions that don't go to the head agent. */
  const [sideOpen, setSideOpen] = useState(false);
  /** A quick question the router sent to the side chat. */
  const [sideAsk, setSideAsk] = useState<{ text: string; at: number } | null>(null);
  const [quotas, setQuotas] = useState<QuotaReport | null>(null);
  /** The session, or one of the two full-pane views that replace it. */
  const [view, setView] = useState<AppView>("session");
  // The navigation rail: projects by name, or narrowed to their dots. Names by default:
  // the floating layout has the room, and the list is the way between projects.
  const [navExpanded, setNavExpanded] = useState(true);
  function toggleNav() {
    setNavExpanded((expanded) => !expanded);
  }
  // The repositories the project spans, re-read when the code may have changed.
  const [repos, setRepos] = useState<RepoSummary[]>([]);
  const [githubRepo, setGithubRepo] = useState("");
  const [reposKey, setReposKey] = useState(0);
  // The project's plugins, and which plugin tab is showing when the pane is "plugin".
  const [plugins, setPlugins] = useState<Plugin[]>([]);
  const [pluginsKey, setPluginsKey] = useState(0);
  const [pluginTab, setPluginTab] = useState<string | null>(null);
  // Which note the Notes view opens on.
  const [notePath, setNotePath] = useState<string | null>(null);
  const [autonomy, setAutonomy] = useState<Autonomy>("review");
  /** Whether the head agent may run commands and edit files here without asking. */
  const [headTrusted, setHeadTrusted] = useState(false);
  /** Per project: which MCP servers its head agent's CLI managed to connect. */
  const [mcpStatus, setMcpStatus] = useState<Record<string, McpStatus>>({});
  // Claude's sign-in failed somewhere: the help panel, with what it said.
  const [signIn, setSignIn] = useState<{ problem: string | null } | null>(null);
  // The head agent's model, as its CLI reported it when it started.
  const [headModel, setHeadModel] = useState<string | null>(null);
  // Tokens the head agent's first request carried: what each of its turns re-reads.
  const [headPrompt, setHeadPrompt] = useState<number | null>(null);
  const [railCollapsed, setRailCollapsed] = useState(true);
  function toggleRail() {
    setRailCollapsed((collapsed) => !collapsed);
  }
  const [railMode, setRailMode] = useState<"workers" | "changes">(() => {
    try {
      return localStorage.getItem("meridian.railMode") === "changes" ? "changes" : "workers";
    } catch {
      return "workers";
    }
  });
  function changeRailMode(mode: "workers" | "changes") {
    setRailMode(mode);
    try {
      localStorage.setItem("meridian.railMode", mode);
    } catch {
      // Remembering is a convenience.
    }
  }
  // Bumped whenever something may have changed the code, so the changes panel re-reads.
  const [changesKey, setChangesKey] = useState(0);
  // False only once checked: a repository with no commits, where workers can't start.
  const [hasCommits, setHasCommits] = useState(true);
  /** Why the home chat couldn't open at launch; `null` while it is opening or open. */
  const [homeError, setHomeError] = useState<string | null>(null);

  useEffect(() => {
    const leave = () => {
      if (awayStart.current === null) awayStart.current = Date.now();
    };
    const back = () => {
      if (document.hidden || !document.hasFocus()) return;
      const since = awayStart.current;
      awayStart.current = null;
      if (since === null || Date.now() - since < AWAY_MS) return;
      const summary = summarize(awayLog.current, since);
      if (summary) setAway({ ...summary, for: Date.now() - since });
    };
    const visibility = () => (document.hidden ? leave() : back());
    window.addEventListener("blur", leave);
    window.addEventListener("focus", back);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      window.removeEventListener("blur", leave);
      window.removeEventListener("focus", back);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, []);

  useEffect(() => {
    if (!session?.project_root) {
      setRepos([]);
      return;
    }
    let current = true;
    // Coalesces a burst of events into one read.
    const timer = window.setTimeout(() => {
      invoke<{ repos: RepoSummary[] }>("github_overview")
        .then((overview) => current && setRepos(overview.repos))
        .catch(() => current && setRepos([]));
    }, 400);
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [session?.project_root, changesKey, reposKey]);

  useEffect(() => {
    if (!session?.project_root) {
      setPlugins([]);
      return;
    }
    let current = true;
    invoke<Plugin[]>("plugins_list")
      .then((list) => current && setPlugins(list))
      .catch(() => current && setPlugins([]));
    return () => {
      current = false;
    };
    // A project's own plugins arrive with a landed change, so re-read when code changes.
  }, [session?.project_root, pluginsKey, changesKey]);

  // A plugin tab whose plugin was turned off (or changed) falls back to the chat.
  useEffect(() => {
    if (activePane !== "plugin") return;
    const [key, panel] = (pluginTab ?? "").split("#");
    const still = plugins.some(
      (p) => p.key === key && p.state === "on" && p.manifest?.panels.some((x) => x.id === panel),
    );
    if (!still) setActivePane("inbox");
  }, [activePane, pluginTab, plugins]);

  useEffect(() => {
    const off = listen<string>("harness://changed", ({ payload }) => {
      if (payload === "plugins") setPluginsKey((key) => key + 1);
    });
    return () => void off.then((stop) => stop());
  }, []);

  // Every project's plans, what its watchers found, and its workers, read as projects
  // open: the inbox gathers what waits on the person from all of them, not only the one
  // in view. Live events keep them current after that.
  const projectRoots = projects.map((p) => p.project_root).join("\n");
  const loadedRoots = useRef<Set<string>>(new Set());
  useEffect(() => {
    for (const root of projectRoots.split("\n").filter(Boolean)) {
      if (loadedRoots.current.has(root)) continue;
      loadedRoots.current.add(root);
      invoke<Plan[]>("list_plans", { project: root })
        .then((plans) => {
          const live = plans.find((p) => p.status === "draft" || p.status === "running");
          setPlanBy((prev) => ({ ...prev, [root]: live ?? plans.find((p) => p.status === "finished") ?? null }));
        })
        .catch(() => {});
      invoke<WatchStatus>("watch_status", { project: root })
        .then((status) => setFindingsBy((prev) => ({ ...prev, [root]: status.findings })))
        .catch(() => {});
      invoke<HarnessEvent[]>("worker_snapshot", { project: root })
        .then((events) => {
          if (events.length === 0) return;
          const replayed = events.reduce(reduceWorkers, {} as Record<string, Worker>);
          for (const id of Object.keys(replayed)) workerProject.current[id] = root;
          // Live events win over the replay.
          setWorkers((live) => ({ ...replayed, ...live }));
          setChangesKey((key) => key + 1);
        })
        .catch(() => {});
    }
  }, [projectRoots]);

  // The watchers' clock: one pass a minute for every open project, home included. Each
  // pass checks schedules; GitHub only as often as that project's watchers say.
  const projectsRef = useRef<ProjectView[]>([]);
  projectsRef.current = projects;
  const sessionRoot = session?.project_root;
  useEffect(() => {
    if (!sessionRoot) return;
    const tick = () => {
      const roots = projectsRef.current.length > 0 ? projectsRef.current.map((p) => p.project_root) : [sessionRoot];
      const utcOffsetMins = -new Date().getTimezoneOffset();
      for (const project of roots) {
        // A watcher that can't look says why in Settings; the clock keeps going.
        void invoke("watch_tick", { project, utcOffsetMins, force: false }).catch(() => {});
      }
    };
    const first = window.setTimeout(tick, 5_000);
    const every = window.setInterval(tick, 60_000);
    return () => {
      window.clearTimeout(first);
      window.clearInterval(every);
    };
  }, [sessionRoot]);

  useEffect(() => {
    if (!session?.project_root) return;
    invoke<NightReport | null>("night_status")
      .then(setNight)
      .catch(() => setNight(null));
  }, [session?.project_root]);

  // Voice: what the shell hands over to run, and the running commentary for the chat.
  useEffect(() => {
    void invoke<{ settings: { enabled: boolean } }>("voice_status")
      .then((status) => setVoiceOn(status.settings.enabled))
      .catch(() => setVoiceOn(false));
    const offs = [
      listen<{ id: number; action: import("./types").VoiceAction }>("voice://run", async ({ payload }) => {
        // Carried out through the same handlers as the buttons; the shell hears how it went.
        let message: string | null = null;
        let error: string | null = null;
        try {
          if (!voiceHandlers.current) throw new Error("the window isn't ready yet");
          message = (await dispatch(payload.action, voiceHandlers.current)) ?? null;
        } catch (err) {
          error = err instanceof Error ? err.message : String(err);
        }
        void invoke("voice_ran", { id: payload.id, message, error }).catch(() => {});
      }),
      // Voice changed something outside this window's own controls.
      listen<string>("harness://changed", ({ payload }) => {
        if (payload === "roles") {
          void invoke<SessionInfo["roles"]>("session_roles")
            .then((roles) => setSession((current) => (current ? { ...current, roles } : current)))
            .catch(() => {});
        } else if (payload === "settings") {
          void invoke<AppSettings>("get_settings").then(applySettings).catch(() => {});
          void invoke<{ settings: { enabled: boolean } }>("voice_status")
            .then((status) => setVoiceOn(status.settings.enabled))
            .catch(() => {});
        }
      }),
      listen<{ phase: VoicePhase }>("voice://state", ({ payload }) => setVoicePhase(payload.phase)),
      listen<Heard>("voice://heard", ({ payload }) => {
        const { interpretation, done, error, pending } = payload;
        const outcome = interpretation.outcome;
        // Words for the head agent are never sent unseen: they go in the chat box.
        if (outcome.outcome === "to_head") {
          voiceHandlers.current?.askHead(outcome.text);
          return;
        }
        if (
          outcome.outcome === "nothing" ||
          (outcome.outcome === "act" && (outcome.action.action === "status" || outcome.action.action === "ask_head"))
        ) {
          return;
        }
        const said = `🎙 “${interpretation.transcript}”`;
        const result = error ?? (pending ? `${pending.describe} — waiting for your yes` : done ?? (outcome.outcome === "act" ? outcome.describe : outcome.outcome === "clarify" ? outcome.question : outcome.text));
        setChat((prev) => [...prev, { kind: "notice", tone: error ? "error" : "info", text: `${said} → ${result}` }]);
      }),
    ];
    return () => {
      offs.forEach((off) => void off.then((f) => f()));
    };
  }, []);

  async function startNight(config: NightConfig) {
    setNight(await invoke<NightReport>("start_night", { config }));
  }

  async function stopNight() {
    try {
      await invoke("stop_night");
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function proposeNight() {
    try {
      await invoke("propose_night");
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function runPlan(steps: StepInput[]) {
    if (!plan) return;
    try {
      await invoke("run_plan", { planId: plan.id, steps });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function sendPlanFeedback(
    steps: StepInput[],
    comments: { step_id: string; text: string }[],
    note: string,
  ) {
    if (!plan) return;
    try {
      await invoke("plan_feedback", { planId: plan.id, steps, comments, note });
      setBusy(true);
      setActivePane("chat");
      setChat((prev) => [
        ...prev,
        { kind: "user", text: note.trim() || "Feedback on the plan" },
        { kind: "notice", tone: "info", text: `Sent ${comments.length} comment(s) on the plan; the head agent is revising it.` },
      ]);
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function discardPlan() {
    if (!plan) return;
    try {
      await invoke("discard_plan", { planId: plan.id });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  // The project's autonomy level, read whenever a different project comes to the front.
  const activeRoot = session?.project_root;
  useEffect(() => {
    if (!activeRoot) return;
    invoke<Autonomy>("get_autonomy")
      .then(setAutonomy)
      .catch(() => setAutonomy("review"));
  }, [activeRoot]);

  async function changeAutonomy(level: Autonomy) {
    try {
      setAutonomy(await invoke<Autonomy>("set_autonomy", { level }));
      // Landing by itself trusts the checks; with none set up, it would never happen.
      if ((level === "land_safe" || level === "land_most") && session) {
        const view = await invoke<{ checks: { commands: string[]; reviewer: string | null } }>(
          "checks_settings",
          { projectRoot: session.project_root },
        ).catch(() => null);
        if (view && view.checks.commands.length === 0 && !view.checks.reviewer) {
          setChat((prev) => [
            ...prev,
            {
              kind: "notice",
              tone: "warn",
              text: "Nothing checks changes in this project yet, so nothing will land by itself. Add a test command or a reviewer in Settings, under Build.",
            },
          ]);
        }
      }
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  // Settings that live in the page (accent, notifications) apply from the first frame.
  useEffect(() => {
    invoke<AppSettings>("get_settings")
      .then(applySettings)
      .catch(() => {
        // Defaults are already in the stylesheet; nothing to undo.
      });
  }, []);

  /** The orchestrator's run id, so its events are told apart from workers'. */
  const headRun = useRef<string | null>(null);

  const refreshProjects = useCallback(async () => {
    try {
      setProjects(await invoke<ProjectView[]>("list_projects"));
    } catch {
      // The switcher is a readout; a failure here must not break the app.
    }
  }, []);

  // The head agent added or made a project from the chat: it joins the sidebar.
  useEffect(() => {
    const off = listen<string>("harness://changed", ({ payload }) => {
      if (payload === "projects") void refreshProjects();
    });
    return () => void off.then((stop) => stop());
  }, [refreshProjects]);

  /** Open (creating if need be) the home folder, the chat the app lands in. */
  const openHome = useCallback(async () => {
    setHomeError(null);
    try {
      const info = await invoke<SessionInfo>("open_home");
      setHome(info);
      startFirst(info);
      setView("session");
      setActivePane("inbox");
      await refreshProjects();
    } catch (err) {
      setHomeError(String(err));
    }
    // `startFirst` only sets state; it is safe to leave out of the dependencies.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshProjects]);

  // At launch: straight into the home chat and everything waiting, no folder to pick
  // first. The projects from last time come back beside it; none needs an agent of its
  // own, since the one head agent works in all of them.
  const opened = useRef(false);
  /** Set below, once `focusProject` exists, so launch can bring the last project back. */
  const relaunchFocus = useRef<((projectRoot: string) => Promise<void>) | null>(null);
  useEffect(() => {
    if (opened.current) return;
    opened.current = true;
    void (async () => {
      await openHome();
      const reopened = await invoke<Reopened>("reopen_projects").catch(() => null);
      await refreshProjects();
      for (const { project_root, error } of reopened?.failed ?? []) {
        const name = project_root.split("/").filter(Boolean).pop() ?? project_root;
        setChat((prev) => [
          ...prev,
          { kind: "notice", tone: "error", text: `Could not reopen ${name}: ${error}. Meridian will try again next launch.` },
        ]);
      }
      // Back to the project that was in front when the app was last closed.
      if (reopened?.active) relaunchFocus.current?.(reopened.active);
    })();
  }, [openHome, refreshProjects]);

  /**
   * Put a project in view: the inbox and Flow narrow to it, and its page opens. The chat
   * and the head agent stay as they are. Home is everything again.
   */
  const focusProject = useCallback(
    async (projectRoot: string) => {
      if (projectRoot === session?.project_root) {
        if (projectRoot !== homeRoot) setActivePane("project");
        return;
      }
      setSwitching(true);
      try {
        const info = await invoke<SessionInfo>("focus_project", { project: projectRoot });
        setSelectedWorker(null);
        setSession(info);
        setActivePane(info.home ? "inbox" : "project");
        await refreshProjects();
      } catch (err) {
        setChat((prev) => [...prev, { kind: "notice", text: String(err), tone: "error" }]);
      } finally {
        setSwitching(false);
      }
    },
    [refreshProjects, session],
  );
  relaunchFocus.current = focusProject;

  const closeProject = useCallback(
    async (projectRoot: string) => {
      await invoke("close_project", { project: projectRoot }).catch(() => {});
      const remaining = await invoke<ProjectView[]>("list_projects").catch(() => []);
      setProjects(remaining);
      loadedRoots.current.delete(projectRoot);
      setPlanBy(({ [projectRoot]: _plan, ...rest }) => rest);
      setFindingsBy(({ [projectRoot]: _found, ...rest }) => rest);
      setWorkers((prev) =>
        Object.fromEntries(Object.entries(prev).filter(([id]) => workerProject.current[id] !== projectRoot)),
      );
      // Removing the project in view goes back to everything.
      if (session?.project_root === projectRoot && homeRoot) await focusProject(homeRoot);
    },
    [session, homeRoot, focusProject],
  );

  /** Add a folder as a project: pick it, and Meridian sets up whatever it lacks. */
  const addProject = useCallback(async () => {
    const picked = await pickFolder({ directory: true, multiple: false, title: "Add a project" });
    if (typeof picked !== "string") return;
    try {
      const info = await invoke<SessionInfo>("add_project", { projectRoot: picked });
      await refreshProjects();
      setView("session");
      setSession(info);
      setActivePane("project");
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: `Could not add ${picked}: ${String(err)}` }]);
      setActivePane("chat");
    }
  }, [refreshProjects]);

  const refreshUsage = useCallback(async () => {
    try {
      setUsage(await invoke<UsageRow[]>("usage", { hours: 5 }));
    } catch {
      // Usage is a readout, not a control path; a failure here must not break the app.
    }
  }, []);

  useEffect(() => {
    if (!homeRoot) return;
    setHeadTrusted(false);
    void invoke<boolean>("head_trust").then(setHeadTrusted).catch(() => {});
  }, [homeRoot]);

  // Whether workers can start here at all: a brand-new repository has nothing to branch from.
  useEffect(() => {
    setHasCommits(true);
    void checkCommits();
  }, [session?.project_root]); // eslint-disable-line react-hooks/exhaustive-deps

  // The head agent's earlier conversation, restored at launch: it resumes its
  // conversation, and so does the chat.
  useEffect(() => {
    if (!homeRoot) return;
    let cancelled = false;
    invoke<HarnessEvent[]>("chat_history", { project: homeRoot })
      .then((events) => {
        if (cancelled) return;
        const restored = historyToChat(events);
        if (restored.length === 0) return;
        // Ending on a divider already says where this conversation starts.
        const last = restored[restored.length - 1];
        const endsDivided = last.kind === "notice" && last.text === NEW_CONVERSATION;
        setChat((prev) => [
          ...restored,
          ...(endsDivided
            ? []
            : [{ kind: "notice" as const, tone: "info" as const, text: EARLIER }]),
          ...prev,
        ]);
      })
      .catch(() => {
        // History is a convenience; a project must still open without it.
      });
    return () => {
      cancelled = true;
    };
  }, [homeRoot]);

  useEffect(() => {
    if (!session) return;

    const unlisten = listen<ProjectHarnessEvent>("harness://event", ({ payload }) => {
      // Any project's head reports its MCP servers as it starts; kept per project so the
      // Tools view shows the truth for whichever is in front.
      const fromHead = payload.project === homeRoot;
      if (payload.type === "session_started" && payload.run_id.startsWith("orchestrator-") && fromHead) {
        setHeadModel(payload.model);
        setHeadPrompt(null);
      }
      if (payload.type === "prompt_size" && payload.run_id.startsWith("orchestrator-") && fromHead) {
        setHeadPrompt(payload.tokens);
      }
      if (payload.type === "session_started" && payload.run_id.startsWith("orchestrator-")) {
        const failed = payload.mcp_failed ?? [];
        setMcpStatus((prev) => ({
          ...prev,
          [payload.project]: {
            connected: payload.mcp_servers.filter((name) => !failed.includes(name)),
            failed,
          },
        }));
      }

      // Every project emits on this one channel, each event tagged with its project. The
      // head agent's own events come from home and make the chat. A project's workers go
      // into the one worker table and Flow, tagged, and what it lands shows in the chat
      // too, since the head agent sent them; the project in view decides what is shown.
      const inView = payload.project === session.project_root;
      if (!fromHead) void refreshProjects();
      if ("worker_id" in payload && typeof payload.worker_id === "string" && !workerProject.current[payload.worker_id]) {
        workerProject.current[payload.worker_id] = payload.project;
      }

      if (payload.type === "subagent_started") {
        subagentRoles.current[payload.tool_use_id] = payload.subagent_type;
      }
      if (fromHead || PROJECT_CHAT_EVENTS.has(payload.type)) {
        setChat((prev) => reduceChat(prev, payload, headRun));
      }
      const noted = awayEntry(payload, payload.project, (id) => {
        const worker = workersRef.current[id];
        return `${worker?.number ? `#${worker.number} ` : ""}${worker?.role ?? "a worker"}`;
      });
      if (noted) awayLog.current = [...awayLog.current, noted].slice(-AWAY_LOG_MAX);
      const flow = toFlow(payload, headRun.current, workersRef.current);
      if (flow) setFlows((prev) => [{ ...flow, project: payload.project }, ...prev].slice(0, 300));
      if (CHANGES_CODE.has(payload.type) && inView) setChangesKey((key) => key + 1);
      setWorkers((prev) => reduceWorkers(prev, payload));

      if (payload.type === "api_retry") {
        setRateLimited(payload.error === "rate_limit");
      }
      if (payload.type === "turn_interrupted") setBusy(false);
      // Meridian told the head agent something (a worker failed): that starts a turn. A
      // held notice waits for its next turn instead.
      if (payload.type === "head_notice" && !payload.held && payload.run_id === headRun.current)
        setBusy(true);
      // Its process died mid-turn: nothing more is coming for that turn.
      if (payload.type === "head_exited" && payload.run_id === headRun.current) setBusy(false);
      if (payload.type === "plan_updated") {
        const incoming = payload.plan;
        setPlanBy((prev) => {
          const current = prev[payload.project] ?? null;
          // A discarded plan leaves the board only if it is the one on it.
          const next = incoming.status === "discarded" ? (current?.id === incoming.id ? null : current) : incoming;
          return { ...prev, [payload.project]: next };
        });
        if (incoming.status === "draft") {
          // A plan for the project in view opens; one elsewhere waits in the inbox.
          if (inView) setActivePane("plan");
          void notifyIfAway("The head agent proposed a plan", incoming.title);
        }
      }
      if (payload.type === "watch_updated") {
        const incoming = payload.finding;
        setFindingsBy((prev) => ({
          ...prev,
          [payload.project]: [incoming, ...(prev[payload.project] ?? []).filter((f) => f.id !== incoming.id)],
        }));
        if (incoming.state.state === "waiting") void notifyIfAway("A watcher found something", incoming.title);
      }
      if (payload.type === "night_updated") {
        const incoming = payload.report;
        if (inView) setNight(incoming);
        if (incoming.status !== "running" && !incoming.proposed_as) {
          const kept = incoming.experiments.filter((e) => e.kept).length;
          void notifyIfAway(
            "The night shift is over",
            kept > 0 ? `${kept} improvement(s) kept — review them on the Night tab.` : "Nothing was kept.",
          );
        }
      }
      if (payload.type === "sign_in_problem") {
        setSignIn({ problem: payload.message });
        void notifyIfAway("Claude's sign-in failed", "Open Meridian to reconnect or sign in again.");
      }
      if (payload.type === "permission_request" && payload.run_id === headRun.current) {
        void notifyIfAway("The head agent is asking to do something", payload.description);
      }
      if (payload.type === "run_finished") {
        if (payload.run_id === headRun.current) {
          setBusy(false);
          // It may have just made the first commit itself.
          void checkCommits();
        }
        setRateLimited(false);
        void refreshUsage();
      }
      if (payload.type === "worker_finished") {
        void refreshUsage();
        void refreshProjects();
        void notifyIfAway(
          payload.is_error ? "A worker stopped without finishing" : "A worker finished",
          firstLine(payload.summary),
        );
      }
      // Ready to review once it has been checked, not merely proposed — so the
      // notification can say how worried to be.
      if (payload.type === "verification_finished" && !payload.fixing && !landsByItself(autonomy, payload.report)) {
        const { report } = payload;
        void notifyIfAway(
          report.verified
            ? `A change is ready to review — ${report.risk} risk`
            : "A change is ready to review — unverified",
          report.reasons[0] ?? "Checks passed.",
        );
      }
      if (payload.type === "merge_landed" && payload.automatic) {
        void notifyIfAway(
          "A change landed by itself",
          `${payload.risk ?? "verified"} risk — open the app to undo it if you disagree.`,
        );
      }
      if (payload.type === "merge_not_landed") {
        void notifyIfAway("A change could not land by itself", payload.reason);
      }
      if (payload.type === "delegation_requested") {
        void notifyIfAway("The head agent wants to delegate", `${payload.role}: ${firstLine(payload.task)}`);
      }
      if (
        payload.type === "worker_spawned" ||
        payload.type === "merge_requested" ||
        payload.type === "merge_landed" ||
        payload.type === "delegation_requested"
      ) {
        void refreshProjects();
      }
    });

    // The five-hour window may already have burn in it from an earlier session in this
    // project, so show it on open rather than only after the first run finishes.
    void refreshUsage();
    void refreshProjects();

    return () => {
      void unlisten.then((off) => off());
    };
  }, [session, homeRoot, refreshUsage, refreshProjects]);

  /** `shown` is how it reads in the chat, when that differs — a 🎙 for what was said. */
  async function send(text: string, shown: string = text, images: ChatImage[] = []) {
    // While the head agent is mid-turn, hold the message and send it when the turn ends,
    // so the person can keep typing instead of waiting.
    if (busyRef.current) {
      setQueued((prev) => [...prev, { text, shown, images }]);
      return;
    }
    // The router sorts the message first: rules at once, Haiku for what they can't tell.
    // A quick question goes to the side chat; anything else reaches the head agent with
    // the route as a suggestion under it. Routing never stops a message from being sent.
    let route: Route | null = null;
    // Busy while it routes, so a second message queues behind this one.
    setBusy(true);
    busyRef.current = true;
    if (session && !images.length) {
      try {
        const answer = await invoke<{ route: Route | null; toSideChat: boolean }>("route_message", {
          projectRoot: session.project_root,
          text,
          roles: session.roles.filter((r) => r.available).map((r) => ({ name: r.name, brief: r.brief ?? null })),
        });
        route = answer.route;
        if (answer.toSideChat) {
          setSideOpen(true);
          setSideAsk({ text, at: Date.now() });
          setChat((prev) => [
            ...prev,
            {
              kind: "notice",
              tone: "info",
              text: `"${firstLine(shown)}" looked like a quick question, so the side chat is answering it. "Hand this to the head agent" there sends it on.`,
            },
          ]);
          setBusy(false);
          return;
        }
      } catch {
        // No route; the head agent sorts it out as it always has.
      }
    }
    setChat((prev) => [...prev, { kind: "user", text: shown, images: images.map((i) => i.preview), route: route ?? undefined }]);
    setBusy(true);
    try {
      await invoke("send_turn", {
        text,
        images: images.length ? images.map(({ media_type, data }) => ({ media_type, data })) : null,
        route,
      });
    } catch (err) {
      setBusy(false);
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  // The turn ended: what was typed meanwhile goes now, as one message in the order written.
  useEffect(() => {
    if (busy || queued.length === 0) return;
    const batch = queued;
    setQueued([]);
    const text = batch.map((m) => m.text).join("\n\n");
    const shown = batch.map((m) => m.shown).join("\n\n");
    void send(text, shown, batch.flatMap((m) => m.images));
    // `send` reads state through refs; it is safe to leave out.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [busy, queued]);

  /** A fresh conversation with the head agent: the long one stops costing context. */
  async function newConversation() {
    if (!window.confirm("Start a new conversation? The head agent forgets this one, but it stays in the chat to scroll back to. Workers, reviews waiting and notes stay as they are.")) return;
    try {
      await invoke("new_conversation");
      headRun.current = null;
      setHeadPrompt(null);
      setQueued([]);
      // The earlier conversation stays above, to scroll back to; only the head agent forgets it.
      setChat((prev) => {
        // A marker left at the very end says nothing the divider doesn't.
        const last = prev[prev.length - 1];
        const kept = last?.kind === "notice" && (last.text === EARLIER || last.text === NEW_CONVERSATION) ? prev.slice(0, -1) : prev;
        return [...kept, { kind: "notice", tone: "info", text: NEW_CONVERSATION }];
      });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  // App-wide shortcuts. Esc in the composer is handled there, where focus usually is;
  // this covers Esc from anywhere else, and project navigation.
  useEffect(() => {
    if (!session) return;
    const overlayOpen = Boolean(selectedWorker) || limitsOpen;

    function onKey(event: KeyboardEvent) {
      const mod = event.metaKey || event.ctrlKey;
      if (mod && event.shiftKey && event.key.toLowerCase() === "a") {
        event.preventDefault();
        void changeAutonomy(nextStop(autonomy));
      } else if (mod && event.key === ",") {
        event.preventDefault();
        setView("settings");
      } else if (mod && event.key === "\\") {
        event.preventDefault();
        toggleNav();
      } else if (event.key === "Escape" && view !== "session" && !overlayOpen) {
        // Out of Tools or Settings first; a second Esc can then stop a turn.
        event.preventDefault();
        setView("session");
      } else if (event.key === "Escape" && busy && !overlayOpen) {
        event.preventDefault();
        void stopTurn();
      } else if (mod && event.key.toLowerCase() === "n") {
        event.preventDefault();
        void addProject();
      } else if (mod && /^[1-9]$/.test(event.key)) {
        const target = projects[Number(event.key) - 1];
        if (target) {
          event.preventDefault();
          void focusProject(target.project_root);
        }
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  async function stopTurn() {
    try {
      await invoke("stop_turn");
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function stopWorker(workerId: string) {
    try {
      await invoke("stop_worker", { workerId, project: projectOf(workerId) });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function decide(workerId: string, approve: boolean, text?: string) {
    try {
      const project = projectOf(workerId);
      if (approve) await invoke("approve_delegation", { workerId, task: text ?? null, project });
      else await invoke("decline_delegation", { workerId, reason: text ?? null, project });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function checkCommits() {
    if (!session) return;
    try {
      const status = await invoke<ProjectStatus>("inspect_project", {
        projectRoot: session.project_root,
      });
      setHasCommits(!status.exists || status.has_commits);
    } catch {
      // A readout; never in the way.
    }
  }

  async function makeFirstCommit() {
    if (!session) return;
    try {
      await invoke<boolean>("make_first_commit", { projectRoot: session.project_root });
      setHasCommits(true);
      setChat((prev) => [
        ...prev,
        { kind: "notice", tone: "info", text: "Made the first commit. Workers can start now." },
      ]);
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function answerPermission(requestId: string, decision: PermissionAnswer) {
    if (decision === "trust") {
      await changeHeadTrust(true, requestId);
      return;
    }
    const mark = (state: "waiting" | "sending" | "denied") =>
      setChat((prev) =>
        prev.map((item) =>
          item.kind === "permission" && item.requestId === requestId ? { ...item, state } : item,
        ),
      );
    mark("sending");
    try {
      // The card settles when `permission_resolved` comes back.
      await invoke("answer_permission", { requestId, decision });
    } catch (err) {
      mark("denied");
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  /** Let the head agent go ahead without asking in this project, or make it ask again. */
  async function changeHeadTrust(on: boolean, requestId?: string) {
    if (requestId)
      setChat((prev) =>
        prev.map((item) =>
          item.kind === "permission" && item.requestId === requestId ? { ...item, state: "sending" } : item,
        ),
      );
    try {
      // Turned on, whatever it's waiting on is allowed, and those cards settle as usual.
      await invoke("set_head_trust", { on });
      setHeadTrusted(on);
      if (on)
        setChat((prev) => [
          ...prev,
          {
            kind: "notice",
            tone: "info",
            text: "The head agent now runs commands and edits files here without asking. To have it ask again, open the autonomy menu in the chat bar.",
          },
        ]);
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function undoMerge(workerId: string) {
    try {
      await invoke("undo_merge", { workerId, project: projectOf(workerId) });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function watchAct(command: "watch_start" | "watch_dismiss", id: string, project: string) {
    try {
      await invoke(command, { id, project });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function startHeld(workerId: string) {
    try {
      await invoke("start_held_worker", { workerId, project: projectOf(workerId) });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function proposeWorker(workerId: string) {
    try {
      // Its card moves to review through the `merge_requested` event.
      await invoke("propose_merge", { workerId, project: projectOf(workerId) });
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  async function resolveMerge(workerId: string, approve: boolean) {
    try {
      await invoke(approve ? "approve_merge" : "reject_merge", { workerId, project: projectOf(workerId) });
      // A merge announces itself (with Undo) through its `merge_landed` event.
      if (!approve) {
        setChat((prev) => [...prev, { kind: "notice", tone: "info", text: `Discarded ${workerId}.` }]);
      }
      setWorkers((prev) => {
        const next = { ...prev };
        if (next[workerId]) next[workerId] = { ...next[workerId], branch: null, discarded: !approve || next[workerId].discarded };
        return next;
      });
      setSelectedWorker(null);
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]);
    }
  }

  /** The first project of this run: the session starts, and says what's ready. */
  function startFirst(info: SessionInfo) {
    setSession(info);
    // Roles that can't run are listed, with why and a Fix link, in the workers panel; the
    // chat only says something when none can run, since then nothing asked will happen.
    const ready = info.roles.filter((r) => r.available);
    if (ready.length === 0 && info.roles.length > 0) {
      setChat([
        {
          kind: "notice",
          tone: "warn",
          text: "No role in the fleet can run right now, so nothing can be delegated. Settings, under Build, says why for each and fixes it.",
        },
      ]);
    } else {
      setChat([]);
    }
  }

  /** Waits for the chat box to hand over its draft, for "send it". */
  const sendDraftDone = useRef<((draft: string | null) => void) | null>(null);

  voiceHandlers.current = {
    navigate: (pane) => {
      if (pane === "tools" || pane === "settings") {
        setView(pane);
      } else if (pane === "projects") {
        void addProject();
      } else if (pane === "fleet") {
        // Models per role live in Settings now, under Build.
        setView("settings");
      } else if (pane === "limits") {
        if (!session) throw new Error("no project is open");
        setView("session");
        setLimitsOpen(true);
      } else {
        setView("session");
        setActivePane(pane);
      }
    },
    switchProject: (root) => void focusProject(root),
    openWorker: (id) => setSelectedWorker(id),
    // Into the chat box, to edit and send by hand.
    askHead: (text) => {
      setView("session");
      setActivePane("chat");
      setDictated({ text, at: Date.now() });
    },
    stopTurn: () => void stopTurn(),
    stopWorker: (id) => void stopWorker(id),
    resolveMerge: (id, approve) => void resolveMerge(id, approve),
    undoMerge: (id) => void undoMerge(id),
    decide: (id, approve, reason) => void decide(id, approve, reason),
    setAutonomy: (level) => void changeAutonomy(level),
    runPlan: () => {
      if (plan) void runPlan(plan.steps.map(({ id, title, role, task, context_files, depends_on }) => ({ id, title, role, task, context_files, depends_on })));
    },
    discardPlan: () => void discardPlan(),
    planFeedback: (note) => {
      if (plan) void sendPlanFeedback(plan.steps, [], note);
    },
    stopNight: () => void stopNight(),
    proposeNight: () => void proposeNight(),
    nightSetup: (goal) => {
      setView("session");
      setActivePane("night");
      setNightGoal({ goal, at: Date.now() });
    },
    openProject: async (root) => {
      const info = await invoke<SessionInfo>("start_session", { projectRoot: root, rolesPath: null, model: null });
      setView("session");
      if (!session) startFirst(info);
      else await focusProject(info.project_root);
      await refreshProjects();
    },
    closeProject: async (root) => {
      const target = root ?? session?.project_root;
      if (!target) throw new Error("no project is open");
      await closeProject(target);
    },
    sendChat: async (text) => {
      if (!session) throw new Error("no project is open");
      setView("session");
      setActivePane("chat");
      let message = text?.trim() ?? "";
      if (!message) {
        // What's in the chat box, handed over by it.
        message =
          (await new Promise<string | null>((resolve) => {
            sendDraftDone.current = resolve;
            setSendDraft(Date.now());
            window.setTimeout(() => resolve(null), 3000);
          })) ?? "";
        sendDraftDone.current = null;
        if (!message.trim()) throw new Error("the chat box is empty");
      }
      await send(message);
      return `Sent: ${message.length > 80 ? `${message.slice(0, 80)}…` : message}`;
    },
    preview: (url) => {
      if (!session) throw new Error("no project is open");
      setView("session");
      setActivePane("preview");
      setPreviewRequest({ url, at: Date.now() });
    },
  };

  if (!session) {
    // Straight into the home chat; the folder picker is only the fallback when home
    // could not start (no Claude CLI, say), and says why.
    if (homeError === null) {
      return (
        <main className="gate opening">
          <div className="window-drag" data-tauri-drag-region />
          <div className="opening-mark">
            <MeridianMark size={56} />
            <span className="muted">Starting Meridian…</span>
          </div>
        </main>
      );
    }
    // Home couldn't start (no Claude CLI, say): say why, and try again. There is no
    // folder to pick instead; everything runs through the one head agent in home.
    return (
      <main className="gate opening">
        <div className="window-drag" data-tauri-drag-region />
        <div className="opening-mark">
          <MeridianMark size={56} />
          <p className="error">The head agent could not start: {homeError}</p>
          <button className="primary" onClick={() => void openHome()}>
            Try again
          </button>
        </div>
      </main>
    );
  }

  workersRef.current = workers;

  // Everything waiting on the person: the inbox, which is the home pane.
  const toPane = (pane: "plan" | "night") => () => {
    setView("session");
    setActivePane(pane);
  };
  // Where an item lives, for its eyebrow and for Flow's islands. Home is General: the
  // head agent's own work.
  const placeOf = (root: string | null | undefined) => ({
    project: root ?? homeRoot,
    where: !root || root === homeRoot ? "General" : nameOf(root),
  });
  const inbox: InboxItem[] = [
    ...(away
      ? [{
          key: `away-${away.since}`,
          ...placeOf(homeRoot),
          kind: "digest" as const,
          category: "build" as const,
          title: `While you were away (${awayFor(away.for)})`,
          sub: away.headline,
          evidence: [],
          body: away.lines.map((line) => `• ${line}`).join("\n"),
          actions: [{ label: "Got it", primary: true, run: () => setAway(null) }],
        }]
      : []),
    ...chat.flatMap((item): InboxItem[] =>
      item.kind === "permission" && item.state === "waiting"
        ? [{
            key: `ask-${item.requestId}`,
            ...placeOf(homeRoot),
            kind: "ask" as const,
            category: "general" as const,
            title: `Allow: ${firstLine(item.description)}`,
            sub: `The head agent wants to use ${item.tool}`,
            evidence: [{ label: "Tool", value: item.tool, tone: "info" as const }],
            body: item.detail ?? undefined,
            actions: [
              { label: "Allow", primary: true, run: () => void answerPermission(item.requestId, "allow") },
              { label: "Always allow", run: () => void answerPermission(item.requestId, "always") },
              { label: "Deny", run: () => void answerPermission(item.requestId, "deny") },
            ],
          }]
        : [],
    ),
    ...Object.values(workers).flatMap((worker): InboxItem[] =>
      workerItems(worker).map((item) => ({ ...item, ...placeOf(worker.project), workerId: worker.id })),
    ),
    ...Object.entries(findingsBy)
      .filter(([root]) => inScope(root))
      .flatMap(([root, found]) => found.map((finding) => ({ root, finding })))
      .filter(({ finding }) => finding.state.state === "waiting")
      .map(({ root, finding }): InboxItem => {
        const toHead = finding.action.type === "head";
        const source = { ci: "CI", issue: "Issue", review: "Review", schedule: "Schedule", agent: "Watcher", metric: "Metric" }[finding.source];
        return {
          key: `watch-${finding.id}`,
          ...placeOf(root),
          kind: "watch",
          category: toHead && (finding.source === "schedule" || finding.source === "agent") ? "general" : "build",
          // Red CI, then what a watcher read (an email waiting on you), issues, reviews, schedules.
          rank: { ci: 0, agent: 1, metric: 2, issue: 3, review: 4, schedule: 5 }[finding.source],
          title: finding.title,
          sub: `${source} · ${finding.summary}`,
          meta: finding.url ?? undefined,
          evidence: [
            {
              label: "Goes to",
              value: toHead ? "the head agent, as a message" : `a worker (${(finding.action.type === "delegate" && finding.action.role) || "the default role"})`,
              tone: "info" as const,
            },
          ],
          body: finding.detail || undefined,
          actions: [
            {
              label: toHead ? "Send to the head agent" : finding.source === "ci" ? "Start a fix" : "Start",
              primary: true,
              run: () => void watchAct("watch_start", finding.id, root),
            },
            ...(finding.url ? [{ label: "Open on GitHub", run: () => void invoke("open_link", { url: finding.url }) }] : []),
            { label: "Dismiss", run: () => void watchAct("watch_dismiss", finding.id, root) },
          ],
        };
      }),
    ...Object.entries(planBy)
      .filter(([root, draft]) => inScope(root) && draft?.status === "draft")
      .map(([root, draft]): InboxItem => ({
        key: `plan-${draft!.id}`,
        ...placeOf(root),
        kind: "plan",
        category: "build",
        title: draft!.title,
        sub: `A plan of ${draft!.steps.length} step${draft!.steps.length === 1 ? "" : "s"}, ready to run or edit`,
        evidence: [],
        actions: [
          {
            label: "Open the plan",
            primary: true,
            // The board shows the plan of the project in view, so go there first.
            run: () => {
              setView("session");
              if (root === scope) setActivePane("plan");
              else void focusProject(root).then(() => setActivePane("plan"));
            },
          },
        ],
      })),
    ...(night && night.status !== "running" && !night.proposed_as && night.experiments.some((e) => e.kept)
      ? [{
          key: `night-${night.id}`,
          ...placeOf(scope),
          kind: "night" as const,
          category: "build" as const,
          title: "The night shift's report is ready",
          sub: `${night.experiments.filter((e) => e.kept).length} of ${night.experiments.length} kept`,
          evidence: [],
          actions: [{ label: "Open the report", primary: true, run: toPane("night") }],
        }]
      : []),
  ];
  // The head agent's latest word, for the floating composer.
  const lastAssistant = [...chat].reverse().find((item) => item.kind === "assistant");
  const lastReply = lastAssistant && lastAssistant.kind === "assistant" ? firstLine(lastAssistant.text) : null;
  const inboxNeeds = inbox.filter((item) => item.kind !== "held" && item.kind !== "digest").length;
  const running: InboxRunning[] = Object.values(workers)
    .filter((w) => w.status === "running" || w.status === "preparing")
    .map((w) => ({ id: w.id, role: w.role, doing: w.currentTool ?? "", task: w.task }));

  function workerItems(worker: Worker): InboxItem[] {
      const meta = [worker.role, worker.provider, worker.branch].filter(Boolean).join(" · ");
      if (worker.status === "awaiting_approval") {
        return [{
          key: `approve-${worker.id}`,
          kind: "approve" as const,
          category: "build" as const,
          title: `${worker.role}: ${firstLine(worker.task ?? "a delegation")}`,
          sub: "Waiting for your go-ahead before it starts",
          meta,
          evidence: [],
          body: worker.task,
          actions: [
            { label: "Start it", primary: true, run: () => void decide(worker.id, true) },
            { label: "Decline", run: () => void decide(worker.id, false) },
          ],
        }];
      }
      if (worker.status === "held" && worker.held) {
        const at = new Date(worker.held.until * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
        return [{
          key: `held-${worker.id}`,
          kind: "held" as const,
          category: "build" as const,
          title: `${worker.role}: ${firstLine(worker.task ?? "a delegation")}`,
          sub: `Starts by itself at ${at}, when the usage window resets`,
          meta,
          evidence: [{ label: "Window", value: worker.held.reason, tone: "warn" as const }],
          body: worker.task,
          actions: [
            { label: "Start now", primary: true, run: () => void startHeld(worker.id) },
            { label: "Stop", run: () => void stopWorker(worker.id) },
          ],
        }];
      }
      const settled = worker.status === "done" || worker.status === "failed" || worker.status === "cancelled";
      if (worker.branch && !worker.landed && settled) {
        return [reviewItem(worker, meta)];
      }
      return [];
  }

  function reviewItem(worker: Worker, meta: string): InboxItem {
    const diff = worker.diff;
    const report = worker.verification?.state === "done" ? worker.verification.report : null;
    const checking = worker.verification?.state === "running";
    const tone = (status: string) =>
      status === "passed" ? ("ok" as const) : status === "failed" || status === "error" ? ("bad" as const) : ("info" as const);
    const evidence = [
      ...(report
        ? [{
            label: "Risk",
            value: report.verified ? `${report.risk}${report.reasons[0] ? `: ${report.reasons[0]}` : ""}` : "unverified: nothing checked it",
            tone: !report.verified || report.risk === "high" ? ("bad" as const) : report.risk === "medium" ? ("warn" as const) : ("ok" as const),
          }]
        : [{ label: "Checks", value: checking ? "running…" : "none yet", tone: "info" as const }]),
      ...(report?.checks ?? (worker.verification?.state === "running" ? worker.verification.checks : [])).map((check) => ({
        label: check.name,
        value: check.summary,
        tone: tone(check.status),
      })),
    ];
    // Needs judgment first, then what only needs a yes; still being checked goes last.
    const failedCheck = (report?.checks ?? []).some((c) => c.status === "failed" || c.status === "error");
    const rank = !report
      ? 3
      : !report.verified || report.risk === "high" || failedCheck || worker.status === "failed"
        ? 0
        : report.risk === "medium"
          ? 1
          : 2;
    const safe = rank === 2 && worker.status === "done" && report?.checks.every((c) => c.status === "passed" || c.status === "skipped");
    const size = diff ? `+${diff.insertions} −${diff.deletions} in ${diff.files_changed} file${diff.files_changed === 1 ? "" : "s"}` : "no diff yet";
    return {
      key: `review-${worker.id}`,
      kind: "review",
      category: "build",
      rank,
      safeMerge: safe ? () => resolveMerge(worker.id, true) : undefined,
      title: `${worker.role}: ${firstLine(worker.task ?? worker.summary ?? "a change")}`,
      sub: [report ? `${report.verified ? report.risk : "unverified"} risk` : checking ? "checking" : null, size, worker.status === "failed" ? "failed" : null]
        .filter(Boolean)
        .join(" · "),
      meta,
      evidence,
      body: worker.summary || undefined,
      files: diff?.files ?? [],
      actions: [
        { label: "Merge", primary: true, run: () => void resolveMerge(worker.id, true) },
        { label: "Review in full", run: () => setSelectedWorker(worker.id) },
        { label: "Discard", run: () => void resolveMerge(worker.id, false) },
      ],
    };
  }
  const enabledPlugins = plugins.filter((plugin) => plugin.state === "on");
  const pluginPanels = enabledPlugins.flatMap((plugin) =>
    (plugin.manifest?.panels ?? []).map((panel) => ({ id: `${plugin.key}#${panel.id}`, plugin, panel })),
  );
  const openPanel = activePane === "plugin" ? pluginPanels.find((p) => p.id === pluginTab) : undefined;
  const panelContext = (): PanelContext => ({
    project: {
      root: session.project_root,
      name: session.project_root.split("/").filter(Boolean).pop() ?? session.project_root,
    },
    workers: Object.values(workersRef.current).map((w) => ({
      id: w.id,
      number: w.number,
      role: w.role,
      status: w.status,
      summary: w.summary,
      branch: w.branch,
      files: w.diff?.files_changed ?? null,
    })),
    repos: repos.map((r) => ({
      path: r.path,
      name: r.name,
      branch: r.branch,
      ahead: r.ahead,
      behind: r.behind,
      changed: r.changed,
    })),
  });
  const askInChat = (text: string) => {
    setView("session");
    setActivePane("chat");
    setDictated({ text, at: Date.now() });
  };
  async function runPluginCommand(plugin: Plugin, command: PluginCommandSpec) {
    if (command.prompt) {
      askInChat(command.prompt);
      return;
    }
    const name = plugin.manifest?.title || plugin.manifest?.name || plugin.key;
    try {
      const out = await invoke<PluginCommandOutput>("plugin_run_command", {
        key: plugin.key,
        command: command.id,
      });
      const status = out.timed_out ? "timed out" : out.exit_code === 0 ? "done" : `exited ${out.exit_code ?? "?"}`;
      setChat((prev) => [
        ...prev,
        {
          kind: "output",
          title: `${name} · ${command.title} — ${status}`,
          ok: out.exit_code === 0,
          text: out.output + (out.truncated ? "\n… (cut off)" : ""),
        },
      ]);
    } catch (err) {
      setChat((prev) => [...prev, { kind: "notice", tone: "error", text: `${name} · ${command.title}: ${String(err)}` }]);
    }
  }
  const projectRepo = repos.find((repo) => repo.path === "") ?? repos[0] ?? null;
  const workerList = Object.values(workers).sort((a, b) => b.startedAt - a.startedAt);
  const currentProject = everything ? undefined : projects.find((p) => p.project_root === scope);
  const selected = selectedWorker
    ? (workers[selectedWorker] ??
      (allWorkers[selectedWorker] ? { ...allWorkers[selectedWorker], project: projectOf(selectedWorker) ?? undefined } : null))
    : null;

  const micButton = (
    <button
      className={`mic ${voicePhase} ${voiceOn ? "" : "off"}`}
      title={voiceOn ? "Hold to talk (or hold ⌥Space anywhere)" : "Voice is off — turn it on in Settings"}
      aria-label={voiceOn ? `Voice: ${voicePhase === "idle" ? "hold to talk" : voicePhase}` : "Voice is off"}
      onPointerDown={() => {
        if (voiceOn) void invoke("voice_start").catch(() => undefined);
      }}
      onPointerUp={() => {
        if (voiceOn) void invoke("voice_stop").catch(() => undefined);
        else setView("settings");
      }}
      onPointerLeave={() => {
        if (voiceOn && voicePhase === "listening") void invoke("voice_stop").catch(() => undefined);
      }}
    >
      <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden>
        <path d="M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3Z" fill="currentColor" />
        <path d="M6 11a6 6 0 0 0 12 0M12 17v4" stroke="currentColor" strokeWidth="1.8" fill="none" strokeLinecap="round" />
      </svg>
    </button>
  );

  return (
    <div className="app">
      {/* The window has no system title bar, so this is where it's dragged from (and
          double-clicked to zoom). Only elements marked themselves start a drag; the
          buttons in it stay buttons. */}
      <header className="titlebar" data-tauri-drag-region>
        <span className="title brand" data-tauri-drag-region title={session.project_root}>
          <MeridianMark size={17} />
          <span className="titlebar-project">Meridian</span>
        </span>
        {/* The pane's tabs live in the title bar: one band across the top, not two. */}
        {view === "session" && (
        <nav className="pane-tabs" role="tablist" aria-label="Main pane">
          {!everything && (
            <span className="project-tab">
              <button
                role="tab"
                aria-selected={activePane === "project"}
                className={activePane === "project" ? "active" : ""}
                onClick={() => setActivePane("project")}
                title={session.project_root}
              >
                {nameOf(session.project_root)}
              </button>
              {homeRoot && (
                <button
                  className="scope-clear"
                  onClick={() => void focusProject(homeRoot)}
                  title="Back to all work: every project's work in one inbox"
                  aria-label="Show all work"
                >
                  ×
                </button>
              )}
            </span>
          )}
          <button
            role="tab"
            aria-selected={activePane === "inbox"}
            className={activePane === "inbox" ? "active" : ""}
            onClick={() => setActivePane("inbox")}
          >
            Inbox
            {inboxNeeds > 0 && <span className="tab-count">{inboxNeeds}</span>}
          </button>
          <button
            role="tab"
            aria-selected={activePane === "flow"}
            className={activePane === "flow" ? "active" : ""}
            onClick={() => setActivePane("flow")}
          >
            Flow
          </button>
          <button
            role="tab"
            aria-selected={activePane === "chat"}
            className={activePane === "chat" ? "active" : ""}
            onClick={() => setActivePane("chat")}
          >
            Chat
          </button>
          <MoreTabs
            active={activePane === "plan" || activePane === "preview" || activePane === "night" || activePane === "plugin"}
            dot={
              plan?.status === "draft" ||
              (!!night &&
                (night.status === "running" || (!night.proposed_as && night.experiments.some((e) => e.kept))))
            }
            items={[
              {
                id: "plan",
                label: "Plan",
                selected: activePane === "plan",
                badge:
                  plan?.status === "running"
                    ? `${plan.steps.filter((s) => s.state === "landed").length}/${plan.steps.length}`
                    : plan?.status === "draft"
                      ? "draft"
                      : undefined,
                onSelect: () => setActivePane("plan"),
              },
              {
                id: "preview",
                label: "Preview",
                selected: activePane === "preview",
                onSelect: () => setActivePane("preview"),
              },
              {
                id: "night",
                label: "Night",
                selected: activePane === "night",
                badge:
                  night?.status === "running"
                    ? `${night.experiments.filter((e) => e.kept).length}/${night.experiments.length}`
                    : night && !night.proposed_as && night.experiments.some((e) => e.kept)
                      ? "report"
                      : undefined,
                onSelect: () => setActivePane("night"),
              },
              ...pluginPanels.map((entry) => ({
                id: entry.id,
                label: entry.panel.title,
                selected: activePane === "plugin" && openPanel?.id === entry.id,
                title: `From the ${entry.plugin.manifest?.title || entry.plugin.manifest?.name} plugin`,
                onSelect: () => {
                  setPluginTab(entry.id);
                  setActivePane("plugin");
                },
              })),
            ]}
          />
          {activePane === "chat" && chat.some((item) => item.kind === "user" || item.kind === "assistant") && (
            <button
              className="new-conversation"
              onClick={() => void newConversation()}
              disabled={busy}
              title="New conversation: start the head agent afresh. Workers, reviews and notes stay as they are."
              aria-label="New conversation"
            >
              <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true">
                <path d="M7 2v10M2 7h10" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
              </svg>
            </button>
          )}
        </nav>
        )}
        {projectRepo && (
          <button
            className={`repo-chip ${view === "github" ? "active" : ""}`}
            onClick={() => {
              setGithubRepo("");
              setView(view === "github" ? "session" : "github");
            }}
            title={`${projectRepo.name} — ${projectRepo.has_commits ? tracking(projectRepo) : "no commits yet"}${
              projectRepo.changed ? `, ${projectRepo.changed} uncommitted` : ""
            }${repos.length > 1 ? `\nThis project spans ${repos.length} repositories` : ""}`}
          >
            <BranchIcon />
            <span className="repo-chip-branch mono">{projectRepo.branch ?? "detached"}</span>
            {projectRepo.ahead > 0 && <span className="repo-chip-count mono">↑{projectRepo.ahead}</span>}
            {projectRepo.behind > 0 && <span className="repo-chip-count mono">↓{projectRepo.behind}</span>}
            {projectRepo.changed > 0 && <span className="repo-chip-count mono changed">●{projectRepo.changed}</span>}
            {repos.length > 1 && <span className="repo-chip-more">+{repos.length - 1}</span>}
          </button>
        )}
        <span className="titlebar-spacer" data-tauri-drag-region />
        <BudgetMeter
          usage={usage}
          rateLimited={rateLimited}
          onOpenLimits={() => {
            setLimitsOpen(true);
            void invoke<QuotaReport>("quotas").then(setQuotas).catch(() => setQuotas(null));
          }}
        />
        <button
          className={`side-chat-toggle ${sideOpen ? "active" : ""}`}
          onClick={() => setSideOpen((open) => !open)}
          aria-pressed={sideOpen}
          title="Side chat: a quick question, without the head agent"
        >
          Ask
        </button>
        <RailToggle open={!railCollapsed} workers={workerList} onToggle={toggleRail} />
      </header>

      <div className={`panes ${railCollapsed ? "rail-collapsed" : ""} ${navExpanded ? "nav-expanded" : ""}`}>
        <ProjectRail
          projects={projects}
          onFocus={focusProject}
          onClose={closeProject}
          onAdd={() => void addProject()}
          view={view}
          onView={(next) => {
            if (next === "github") setGithubRepo("");
            if (next === "notes") setNotePath(null);
            setView(next);
          }}
          expanded={navExpanded}
          onToggleExpanded={toggleNav}
          githubDot={repos.some((repo) => repo.ahead > 0)}
        />
        <main className={`main-pane ${switching ? "switching" : ""}`}>
          {view === "notes" && (
            <NotesView key={notePath ?? ""} initialPath={notePath} onClose={() => setView("session")} />
          )}
          {view === "github" && (
            <GitHubView
              key={session.project_root}
              repos={repos}
              initialRepo={githubRepo}
              workers={workers}
              onRefresh={() => setReposKey((key) => key + 1)}
              onSelectWorker={setSelectedWorker}
              onReview={(repo, pr) => {
                setView("session");
                setActivePane("chat");
                const where = repo.path ? ` (the repository in \`${repo.path}\`)` : "";
                void send(
                  `Review pull request #${pr.number} "${pr.title}" on ${repo.name}${where}: ${pr.url}\n\n` +
                    `Read it with \`gh pr view ${pr.number}\` and \`gh pr diff ${pr.number}\`, have a reviewer go through it, ` +
                    `and tell me what should change before it merges.`,
                  `Review PR #${pr.number}: ${pr.title}`,
                );
              }}
              onClose={() => setView("session")}
            />
          )}
          {view === "tools" && (
            <ToolsView
              projectRoot={session.project_root}
              mcpStatus={(homeRoot && mcpStatus[homeRoot]) || null}
              onClose={() => setView("session")}
              onMakePlugin={(description) => {
                setView("session");
                setActivePane("chat");
                void send(
                  `Make a Meridian plugin for this project: ${description}\n\n` +
                    "Use the harness:meridian-plugins skill for the format. Have a builder create it under " +
                    "`.meridian/plugins/<name>/`, and tell me exactly what it will run, so I know what I'm approving.",
                  `Make a plugin: ${description}`,
                );
              }}
            />
          )}
          {view === "settings" && (
            <SettingsView
              onSaved={(saved) => {
                applySettings(saved);
                setVoiceOn(saved.voice.enabled);
              }}
              onClose={() => setView("session")}
              watch={{
                root: session.project_root,
                name: session.home ? "Home" : (session.project_root.split("/").filter(Boolean).pop() ?? session.project_root),
                home: !!session.home,
              }}
              project={
                session.home
                  ? null
                  : {
                      root: session.project_root,
                      name: session.project_root.split("/").filter(Boolean).pop() ?? session.project_root,
                      backends: session.backends,
                      onRolesChanged: (roles) => setSession((current) => (current ? { ...current, roles } : current)),
                    }
              }
            />
          )}
          {/* The session stays mounted underneath, so a half-typed message survives. */}
          <div className={`session-pane ${view === "session" ? "" : "hidden"}`}>
            {openPanel && (
              <div className="tab-panel plugin-panel" role="tabpanel">
                <PluginPanel
                  key={openPanel.id}
                  projectRoot={session.project_root}
                  pluginKey={openPanel.plugin.key}
                  panelId={openPanel.panel.id}
                  title={openPanel.panel.title}
                  context={panelContext}
                  onAsk={askInChat}
                />
              </div>
            )}
            {activePane === "inbox" && (
              <div className="tab-panel inbox-panel" role="tabpanel">
                <Inbox items={inbox} running={running} onSelectWorker={setSelectedWorker} />
              </div>
            )}
            {activePane === "project" && currentProject && (
              <div className="tab-panel inbox-panel" role="tabpanel">
                <ProjectPage
                  key={currentProject.project_root}
                  project={currentProject}
                  workers={workers}
                  refreshKey={changesKey}
                  onSelectWorker={setSelectedWorker}
                  onAsk={(text) => {
                    setActivePane("chat");
                    void send(text);
                  }}
                  onOpenSettings={() => setView("settings")}
                  onRemove={() => void closeProject(currentProject.project_root)}
                />
              </div>
            )}
            {activePane === "flow" && (
              <div className="tab-panel flow-panel" role="tabpanel">
                <FlowView
                  workers={workerList}
                  flows={everything ? flows : flows.filter((flow) => flow.project === scope)}
                  items={inbox}
                  projects={projects}
                  homeRoot={homeRoot}
                  headBusy={busy}
                  headModel={headModel}
                  plan={plan}
                  onSelectWorker={setSelectedWorker}
                />
              </div>
            )}
            <div
              className={`tab-panel chat-panel ${activePane === "chat" ? "" : "hidden"}`}
              role="tabpanel"
              aria-hidden={activePane !== "chat"}
            >
              <HeadChat
                dictated={dictated}
                sendDraft={sendDraft}
                onDraftForVoice={(draft) => {
                  sendDraftDone.current?.(draft);
                }}
                items={chat}
                onStop={() => void stopTurn()}
                busy={busy}
                onSend={(text, images) => void send(text, text, images)}
                labelFor={(runId) =>
                  runId === headRun.current
                    ? "Head agent"
                    : allWorkers[runId]?.role ?? subagentRoles.current[runId] ?? "A worker"
                }
                onSelectWorker={setSelectedWorker}
                onUndo={(id) => void undoMerge(id)}
                onOpenNote={(path) => {
                  setNotePath(path);
                  setView("notes");
                }}
                onPermission={(id, decision) => void answerPermission(id, decision)}
                model={headModel}
                home
                queued={queued.map((m) => m.shown || (m.images.length ? `${m.images.length} image(s)` : ""))}
                onUnqueue={(index) => setQueued((prev) => prev.filter((_, i) => i !== index))}
                promptTokens={headPrompt}
                tools={
                  <>
                    <AutonomyDial
                      level={autonomy}
                      onChange={(level) => void changeAutonomy(level)}
                      trusted={headTrusted}
                      onTrust={(on) => void changeHeadTrust(on)}
                    />
                    <PluginCommands plugins={enabledPlugins} onCommand={(plugin, command) => void runPluginCommand(plugin, command)} />
                  </>
                }
                mic={micButton}
                needsFirstCommit={!hasCommits}
                onFirstCommit={() => void makeFirstCommit()}
              />
            </div>
            <div
              className={`tab-panel plan-panel ${activePane === "plan" ? "" : "hidden"}`}
              role="tabpanel"
              aria-hidden={activePane !== "plan"}
            >
              <PlanBoard
                plan={plan}
                roles={session.roles}
                workers={workers}
                onRun={(steps) => void runPlan(steps)}
                onFeedback={(steps, comments, note) => void sendPlanFeedback(steps, comments, note)}
                onDiscard={() => void discardPlan()}
                onRetry={(stepId) => {
                  if (!plan) return;
                  void invoke("retry_plan_step", { planId: plan.id, stepId }).catch((err) =>
                    setChat((prev) => [...prev, { kind: "notice", tone: "error", text: String(err) }]),
                  );
                }}
                onSelectWorker={setSelectedWorker}
              />
            </div>
            <div
              className={`tab-panel plan-panel ${activePane === "night" ? "" : "hidden"}`}
              role="tabpanel"
              aria-hidden={activePane !== "night"}
            >
              <NightView
                report={night}
                roles={session.roles}
                onStart={startNight}
                onStop={() => void stopNight()}
                onPropose={() => void proposeNight()}
                onSelectWorker={setSelectedWorker}
                goalDraft={nightGoal}
              />
            </div>
            <div
              className={`tab-panel ${activePane === "preview" ? "" : "hidden"}`}
              role="tabpanel"
              aria-hidden={activePane !== "preview"}
            >
              <PreviewPanel
                active={activePane === "preview" && view === "session"}
                obscured={Boolean(selected)}
                projectRoot={session.project_root}
                workerRoots={workerList.map((worker) => worker.cwd)}
                request={previewRequest}
              />
            </div>
          </div>
          {view === "session" && (activePane === "inbox" || activePane === "flow") && (
            <FloatComposer
              lastReply={lastReply}
              busy={busy}
              onSend={(text) => void send(text)}
              onOpenChat={() => setActivePane("chat")}
              mic={micButton}
            />
          )}
        </main>
        <WorkerRail
          workers={workerList}
          selected={selectedWorker}
          onSelect={setSelectedWorker}
          onStopWorker={(id) => void stopWorker(id)}
          onPropose={(id) => void proposeWorker(id)}
          onDecide={(id, approve, text) => void decide(id, approve, text)}
          collapsed={railCollapsed}
          mode={railMode}
          onMode={changeRailMode}
          changes={
            <ChangesPanel workers={workers} refreshKey={changesKey} onSelectWorker={setSelectedWorker} />
          }
        />
      </div>

      {signIn && (
        <SignInPanel
          problem={signIn.problem}
          onClose={() => setSignIn(null)}
          onReconnected={() => {
            setBusy(false);
            setChat((prev) => [
              ...prev,
              { kind: "notice", tone: "info", text: "Reconnected the head agent with a fresh sign-in. Send your message again." },
            ]);
          }}
        />
      )}

      {limitsOpen && (
        <LimitsPanel quotas={quotas} usage={usage} onClose={() => setLimitsOpen(false)} />
      )}

      {sideOpen && (
        <SideChat
          projectRoot={session.project_root}
          ask={sideAsk}
          onClose={() => setSideOpen(false)}
          onHandOff={(text) => {
            setSideOpen(false);
            setView("session");
            setActivePane("chat");
            void send(text, "Handed over from the side chat");
          }}
        />
      )}

      {selected && (
        <DiffDrawer
          worker={selected}
          onClose={() => setSelectedWorker(null)}
          onApprove={() => resolveMerge(selected.id, true)}
          onReject={() => resolveMerge(selected.id, false)}
          onUndo={() => void undoMerge(selected.id)}
        />
      )}
    </div>
  );
}

/**
 * One notice per distinct cause, naming the roles it blocks.
 *
 * Several roles usually share a backend, so listing a reason per role repeats the same
 * remedy and hides how few things actually need fixing.
 */
function reduceChat(
  prev: ChatItem[],
  event: HarnessEvent,
  headRun: React.MutableRefObject<string | null>,
): ChatItem[] {
  switch (event.type) {
    case "merge_landed":
      return [
        ...prev,
        {
          kind: "landed",
          workerId: event.worker_id,
          text: event.automatic
            ? `Landed ${event.worker_id} automatically${event.risk ? ` — ${event.risk} risk` : ""}.`
            : `Merged ${event.worker_id} into your branch.`,
          undone: false,
        },
      ];

    case "merge_reverted":
      return prev.map((item) =>
        item.kind === "landed" && item.workerId === event.worker_id ? { ...item, undone: true } : item,
      );

    case "plan_updated": {
      // One line per plan, when it first appears: waiting for the person (the dial is on
      // Ask), or already running. Later updates are the Plan tab's business.
      const plan = event.plan;
      if (plan.status !== "draft" && plan.status !== "running") return prev;
      if (prev.some((item) => item.kind === "notice" && item.planId === plan.id)) return prev;
      const steps = `${plan.steps.length} step${plan.steps.length === 1 ? "" : "s"}`;
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          planId: plan.id,
          text:
            plan.status === "draft"
              ? `Proposed a plan — "${plan.title}", ${steps}. Run it from the Plan tab.`
              : `Started a plan — "${plan.title}", ${steps}. Follow it on the Plan tab.`,
        },
      ];
    }

    case "head_notice":
      if (event.run_id !== headRun.current) return prev;
      return [...prev, { kind: "notice", tone: "info", text: noticeLine(event.text) }];

    case "cache_miss":
      if (event.run_id !== headRun.current) return prev;
      return [...prev, { kind: "notice", tone: "warn", text: cacheMissLine(event.uncached) }];

    case "note_written":
      return [...prev, { kind: "note", path: event.path, created: event.created }];

    case "night_updated": {
      // Only the ending is chat-worthy; the tab carries the progress.
      const report = event.report;
      if (report.status === "running" || report.proposed_as) return prev;
      const kept = report.experiments.filter((e) => e.kept).length;
      return [
        ...prev,
        {
          kind: "notice",
          tone: kept > 0 ? "info" : "warn",
          text: `Night shift ${report.status === "stopped" ? "stopped" : "finished"} (${report.ended_because ?? "done"}): ${kept} of ${report.experiments.length} experiment(s) kept. The report is on the Night tab.`,
        },
      ];
    }

    case "plan_finished":
      return [...prev, { kind: "notice", tone: "info", text: `Plan "${event.title}" finished.` }];

    case "merge_not_landed":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "warn",
          text: `${event.worker_id} would have landed by itself but could not: ${event.reason}. It is waiting for you.`,
        },
      ];

    case "session_started":
      // The first session to appear is the head agent; workers come later.
      if (headRun.current === null) headRun.current = event.run_id;
      return prev;

    case "assistant_text": {
      if (event.run_id !== headRun.current) return prev;

      // Deltas append to the open assistant bubble; a settled block replaces it only if
      // nothing was streamed, so text is never shown twice.
      const last = prev[prev.length - 1];
      if (last?.kind === "assistant") {
        if (!event.partial) return prev;
        return [...prev.slice(0, -1), { kind: "assistant", text: last.text + event.text }];
      }
      return [...prev, { kind: "assistant", text: event.text }];
    }

    case "tool_call":
      if (event.run_id !== headRun.current) return prev;
      return [...prev, { kind: "tool", name: event.name, toolUseId: event.tool_use_id }];

    case "tool_image":
      return addShot(prev, event.run_id, event.path);

    case "tool_result": {
      // A delegation's result names the worker it started; linking the chip to it is what
      // makes "Delegating to a worker" clickable instead of a dead label.
      if (event.run_id !== headRun.current) return prev;
      const workerId = event.content.match(/w-[0-9a-f]{32}/)?.[0];
      if (!workerId) return prev;
      return prev.map((item) =>
        item.kind === "tool" && item.toolUseId === event.tool_use_id
          ? { ...item, workerId }
          : item,
      );
    }

    case "permission_request":
      if (event.run_id !== headRun.current) return prev;
      return [
        ...prev,
        {
          kind: "permission",
          requestId: event.request_id,
          tool: event.tool,
          description: event.description,
          detail: permissionDetail(event.input, event.description),
          rules: event.rules,
          state: "waiting",
        },
      ];

    case "permission_resolved":
      return prev.map((item) =>
        item.kind === "permission" && item.requestId === event.request_id
          ? { ...item, state: event.allowed ? "allowed" : "denied" }
          : item,
      );

    case "head_exited":
      // Only a head agent that's gone can't still be asking. The end of a turn is not
      // enough: a builder it started in the background keeps working, and asks, after
      // the head agent's own turn is over.
      if (event.run_id !== headRun.current) return prev;
      return prev.map((item) =>
        item.kind === "permission" && (item.state === "waiting" || item.state === "sending")
          ? { ...item, state: "lapsed" }
          : item,
      );

    case "turn_interrupted":
      if (event.run_id !== headRun.current) return prev;
      return [
        ...prev,
        { kind: "notice", tone: "info", text: "Stopped. Send a message to carry on from here." },
      ];

    case "merge_requested":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "warn",
          text: `${event.worker_id} proposes ${event.diff.files_changed} file(s) on ${event.branch}. Review before it lands.`,
        },
      ];

    case "worker_routed":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          text: `Sent ${event.worker_id} to ${event.to} instead of ${event.from}: ${event.reason}.`,
        },
      ];

    case "worker_revising":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          text:
            event.by === "checks"
              ? `${event.worker_id}'s checks failed, so it went back to fix them before you look (revision ${event.revision}).`
              : event.by === "supervisor"
                ? `${event.worker_id} stalled or lost its connection, so it's getting one more go on its branch.`
                : `Sent ${event.worker_id} back for another pass (revision ${event.revision}). Its merge will be proposed again when it's done.`,
        },
      ];

    case "pull_request_opened":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          text: event.number
            ? `Opened pull request #${event.number} for ${event.worker_id} (${event.remote_branch}).`
            : `Pushed ${event.worker_id} as ${event.remote_branch}.`,
        },
      ];

    case "api_retry":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "warn",
          text: `${event.error} — retrying (${event.attempt}/${event.max_retries}).`,
        },
      ];

    case "error":
      return [...prev, { kind: "notice", tone: "error", text: event.message }];

    case "sign_in_problem":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "error",
          text: "Claude's sign-in failed. The sign-in panel can reconnect the head agent or sign you in again.",
        },
      ];

    default:
      return prev;
  }
}

function reduceWorkers(
  prev: Record<string, Worker>,
  event: HarnessEvent,
): Record<string, Worker> {
  switch (event.type) {
    case "worker_spawned":
      return {
        ...prev,
        [event.worker_id]: {
          id: event.worker_id,
          number: event.number || undefined,
          role: event.role,
          provider: event.provider,
          isolation: event.isolation,
          cwd: event.cwd,
          status: "running",
          summary: "",
          usage: {
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
          },
          diff: null,
          branch: null,
          is_error: false,
          startedAt: Date.now(),
          currentTool: null,
          activity: [],
          verification: null,
          // An approved delegation spawns under the id it waited with; keep its task.
          task: event.task || prev[event.worker_id]?.task,
        },
      };

    case "worker_status_changed": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, status: event.status, held: event.status === "held" ? existing.held : null },
      };
    }

    case "worker_held": {
      // Held before it spawned, so the worker may not be on the board yet.
      const existing = prev[event.worker_id];
      return {
        ...prev,
        [event.worker_id]: {
          ...(existing ?? {
            id: event.worker_id,
            provider: "",
            isolation: "",
            cwd: "",
            summary: "",
            usage: { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 },
            diff: null,
            branch: null,
            is_error: false,
            startedAt: Date.now(),
            currentTool: null,
            activity: [],
            verification: null,
          }),
          role: event.role,
          task: event.task,
          status: "held",
          held: { reason: event.reason, until: event.until },
        },
      };
    }

    case "prompt_size": {
      // Workers run under their own id; anything else (the head, a reviewer) isn't one.
      const existing = prev[event.run_id];
      if (!existing) return prev;
      return { ...prev, [event.run_id]: { ...existing, promptTokens: event.tokens } };
    }

    case "worker_revising": {
      // Another pass on the same branch: the old result and checks no longer describe it.
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          status: "preparing",
          summary: "",
          is_error: false,
          verification: null,
          currentTool: null,
          revision: event.revision,
        },
      };
    }

    case "pull_request_opened": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          pullRequest: {
            url: event.url,
            number: event.number,
            remote_branch: event.remote_branch,
            via: existing.pullRequest?.via ?? "gh",
          },
        },
      };
    }

    case "worker_finished": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          // A stop arrives as its own status change first; `is_error` alone would call it
          // a failure.
          status: existing.status === "cancelled" ? "cancelled" : event.is_error ? "failed" : "done",
          currentTool: null,
          summary: event.summary,
          usage: event.usage,
          diff: event.diff,
          is_error: event.is_error,
        },
      };
    }

    case "merge_requested": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, branch: event.branch, diff: event.diff },
      };
    }

    case "delegation_requested":
      return {
        ...prev,
        [event.worker_id]: {
          id: event.worker_id,
          role: event.role,
          provider: "",
          isolation: "",
          cwd: "",
          status: "awaiting_approval",
          summary: "",
          usage: { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 },
          diff: null,
          branch: null,
          is_error: false,
          startedAt: Date.now(),
          currentTool: null,
          activity: [],
          verification: null,
          task: event.task,
        },
      };

    case "delegation_declined": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, status: "cancelled", summary: `Declined: ${event.reason}` },
      };
    }

    case "merge_landed": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          branch: null,
          landed: { commit: event.commit, automatic: event.automatic },
        },
      };
    }

    case "merge_reverted": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return { ...prev, [event.worker_id]: { ...existing, landed: null } };
    }

    case "verification_started":
    case "verification_check":
    case "verification_finished": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, verification: reduceVerification(existing.verification, event) },
      };
    }

    // A worker's own stream: its run id is its worker id. Kept, rather than dropped, so
    // the rail shows what a worker is doing instead of only that it is running.
    case "tool_call": {
      const existing = prev[event.run_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.run_id]: {
          ...existing,
          currentTool: event.name,
          activity: pushActivity(existing.activity, {
            kind: "tool",
            name: event.name,
            detail: toolDetail(event.input),
          }),
        },
      };
    }

    case "assistant_text": {
      const existing = prev[event.run_id];
      if (!existing || event.partial || !event.text.trim()) return prev;
      return {
        ...prev,
        [event.run_id]: {
          ...existing,
          activity: pushActivity(existing.activity, { kind: "text", text: event.text.trim() }),
        },
      };
    }

    default:
      return prev;
  }
}

/** The engine's landing rule (`Autonomy::lands`), so a change about to land by itself is
 * not first announced as waiting for review. */
function landsByItself(level: Autonomy, report: VerificationReport): boolean {
  if (level !== "land_safe" && level !== "land_most") return false;
  const ceiling = level === "land_safe" ? ["low"] : ["low", "medium"];
  return (
    report.verified &&
    ceiling.includes(report.risk) &&
    !report.checks.some((check) => check.status === "failed" || check.status === "error")
  );
}

function reduceVerification(prev: Verification | null, event: HarnessEvent): Verification | null {
  switch (event.type) {
    case "verification_started":
      return { state: "running", checks: [] };
    case "verification_check":
      // A check can arrive without its start when the window opened mid-run.
      return prev?.state === "done"
        ? prev
        : { state: "running", checks: [...(prev?.checks ?? []), event.check] };
    case "verification_finished":
      return { state: "done", report: event.report };
    default:
      return prev;
  }
}

/** Recent activity only: a long-running worker would otherwise grow without bound. */
const ACTIVITY_LIMIT = 40;

function pushActivity(list: WorkerActivity[], item: WorkerActivity): WorkerActivity[] {
  const next = [...list, item];
  return next.length > ACTIVITY_LIMIT ? next.slice(next.length - ACTIVITY_LIMIT) : next;
}

/** The one argument that says what a tool call is about — a path, a command, a query. */
function toolDetail(input: unknown): string | null {
  if (!input || typeof input !== "object") return null;
  const fields = input as Record<string, unknown>;
  for (const key of ["file_path", "path", "command", "pattern", "url", "description"]) {
    const value = fields[key];
    if (typeof value === "string" && value.trim()) {
      const line = value.trim().split("\n")[0];
      return line.length > 120 ? `${line.slice(0, 117)}…` : line;
    }
  }
  return null;
}

/** The command or file behind a permission request, when the description doesn't
 * already say it. */
function permissionDetail(input: unknown, description: string): string | null {
  if (!input || typeof input !== "object") return null;
  const fields = input as Record<string, unknown>;
  for (const key of ["command", "file_path", "path", "url", "pattern"]) {
    const value = fields[key];
    if (typeof value === "string" && value.trim() && !description.includes(value.trim())) {
      return value.trim();
    }
  }
  return null;
}

/** What an event moved between the parts of the system, for the flow view. */
function toFlow(
  event: HarnessEvent,
  headRun: string | null,
  workers: Record<string, Worker>,
): Flow | null {
  const at = Date.now();
  const name = (id: string, role?: string, number?: number) => {
    const worker = workers[id];
    const n = number ?? worker?.number;
    return `${n ? `#${n} ` : ""}${role ?? worker?.role ?? "worker"}`;
  };
  const flow = (from: string, fromLabel: string, to: string, toLabel: string, kind: Flow["kind"], text: string, workerId?: string): Flow => ({
    at, from, fromLabel, to, toLabel, kind, text, workerId,
  });
  switch (event.type) {
    case "user_message":
      return flow("you", "You", "head", "Head agent", "message", event.text);
    case "run_finished":
      if (event.run_id !== headRun || event.is_error || !event.text.trim()) return null;
      return flow("head", "Head agent", "you", "You", "reply", event.text);
    case "permission_request":
      if (event.run_id !== headRun) return null;
      return flow("head", "Head agent", "you", "You", "ask", `wants to: ${event.description}`);
    case "delegation_requested":
      return flow("head", "Head agent", "you", "You", "ask", `wants to start ${event.role}: ${event.task}`, event.worker_id);
    case "worker_spawned":
      return flow("head", "Head agent", event.worker_id, name(event.worker_id, event.role, event.number || undefined), "task", event.task ?? "", event.worker_id);
    case "worker_finished":
      return flow(event.worker_id, name(event.worker_id), "head", "Head agent", "result", event.summary, event.worker_id);
    case "merge_requested":
      return flow(event.worker_id, name(event.worker_id), "branch", "Your branch", "review", `${event.diff.files_changed} file(s), +${event.diff.insertions} −${event.diff.deletions}`, event.worker_id);
    case "verification_finished":
      return flow(event.worker_id, name(event.worker_id), "you", "You", "checks", `${event.report.verified ? "" : "unverified, "}${event.report.risk} risk`, event.worker_id);
    case "merge_landed":
      return flow(event.worker_id, name(event.worker_id), "branch", "Your branch", "landed", event.automatic ? "landed by itself" : "merged", event.worker_id);
    case "merge_reverted":
      return flow("branch", "Your branch", event.worker_id, name(event.worker_id), "undone", "the merge was undone", event.worker_id);
    case "worker_revising":
      if (event.by === "supervisor") {
        return flow("supervisor", "Supervisor", event.worker_id, name(event.worker_id), "revision", "stalled · one more go", event.worker_id);
      }
      return event.by === "checks"
        ? flow("checks", "Checks", event.worker_id, name(event.worker_id), "revision", `fixing failed checks · revision ${event.revision}`, event.worker_id)
        : event.by === "head"
          ? flow("head", "Head agent", event.worker_id, name(event.worker_id), "revision", `revision ${event.revision}`, event.worker_id)
          : flow("you", "You", event.worker_id, name(event.worker_id), "revision", `revision ${event.revision}`, event.worker_id);
    case "pull_request_opened":
      return flow(event.worker_id, name(event.worker_id), "github", "GitHub", "pr", event.number ? `#${event.number} · ${event.remote_branch}` : event.remote_branch, event.worker_id);
    default:
      return null;
  }
}

/** Events after which the code may look different. */
/**
 * What a project's engine says that belongs in the chat beside the head agent's own
 * words: its work landing, or not. The rest of a project's events show in the inbox,
 * Flow and the worker rail.
 */
const PROJECT_CHAT_EVENTS = new Set<HarnessEvent["type"]>(["merge_landed", "merge_reverted", "merge_not_landed", "worker_routed"]);

const CHANGES_CODE = new Set<HarnessEvent["type"]>([
  "worker_spawned",
  "worker_finished",
  "worker_revising",
  "merge_requested",
  "merge_landed",
  "merge_reverted",
  "run_finished",
  "permission_resolved",
]);

/** The head agent's earlier conversation, rebuilt from its recorded events. */
/** An agent's image joins the row of the one before it, from the same agent. */
function addShot(prev: ChatItem[], runId: string, path: string | undefined): ChatItem[] {
  if (!path) return prev;
  const last = prev[prev.length - 1];
  if (last?.kind === "shots" && last.runId === runId) {
    return [...prev.slice(0, -1), { ...last, paths: [...last.paths, path] }];
  }
  return [...prev, { kind: "shots", runId, paths: [path] }];
}

/** Where history restored after a restart or a switch ends. */
const EARLIER = "Earlier conversation above.";

/** The divider between conversations in the chat. */
const NEW_CONVERSATION =
  "New conversation from here. The head agent doesn't remember anything above this line; workers and reviews carry on as before.";

function historyToChat(events: HarnessEvent[]): ChatItem[] {
  let items: ChatItem[] = [];
  for (const event of events) {
    switch (event.type) {
      case "tool_image":
        items = addShot(items, event.run_id, event.path);
        break;
      case "user_message":
        items.push({ kind: "user", text: event.text, attached: event.attachments?.length });
        break;
      case "head_notice":
        items.push({ kind: "notice", tone: "info", text: noticeLine(event.text) });
        break;
      case "cache_miss":
        items.push({ kind: "notice", tone: "warn", text: cacheMissLine(event.uncached) });
        break;
      case "conversation_reset":
        // Earlier conversations stay readable above a divider; the head agent only
        // remembers what comes after the last one.
        if (items.length > 0) items.push({ kind: "notice", tone: "info", text: NEW_CONVERSATION });
        break;
      case "assistant_text":
        if (!event.partial) items.push({ kind: "assistant", text: event.text });
        break;
      case "tool_call":
        items.push({ kind: "tool", name: event.name, toolUseId: event.tool_use_id });
        break;
      case "turn_interrupted":
        items.push({ kind: "notice", tone: "info", text: "Stopped." });
        break;
      case "error":
        items.push({ kind: "notice", tone: "error", text: event.message });
        break;
      default:
        break;
    }
  }
  return items;
}

/** A harness notice to the head agent, as the chat shows it: Meridian's, not yours. */
/** A head agent turn that paid full price for its conversation. */
function cacheMissLine(uncached: number): string {
  const k = Math.round(uncached / 1000);
  return `That turn read ${k}k tokens without the cache. Once after a quiet hour is normal; if it keeps happening, something is changing the head agent's prompt.`;
}

function noticeLine(text: string): string {
  return `Meridian told the head agent: ${text}`;
}

function firstLine(text: string): string {
  const line = text.trim().split("\n")[0] ?? "";
  return line.length > 140 ? `${line.slice(0, 137)}…` : line;
}
