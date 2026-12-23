import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { AgentWatch, MetricWatch, WatchConfig, WatchMode, WatchSchedule, WatchStatus } from "./types";

const MODES: { value: WatchMode; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "ask", label: "Ask me" },
  { value: "auto", label: "Start by itself" },
];

const DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

function ModeSelect({ value, onChange, label }: { value: WatchMode; onChange: (mode: WatchMode) => void; label: string }) {
  return (
    <select aria-label={label} value={value} onChange={(event) => onChange(event.target.value as WatchMode)}>
      {MODES.map((mode) => (
        <option key={mode.value} value={mode.value}>
          {mode.label}
        </option>
      ))}
    </select>
  );
}

const blankSchedule = (): WatchSchedule => ({
  name: "",
  at: "09:00",
  days: ["mon", "tue", "wed", "thu", "fri"],
  to: "head",
  task: "",
  mode: "auto",
});

const emailWatch = (): AgentWatch => ({
  name: "Business email",
  every_mins: 30,
  look: "Emails that arrived in my inbox.",
  rule: "Business: clients, prospects, partners, invoices and payments, press. Not newsletters, receipts, notifications or marketing.",
  act: "Draft a reply to this email for me to review. Don't send anything.",
  tools: [],
  mode: "ask",
  model: "haiku",
});

/** Empty tool entries are what a trailing comma leaves; they aren't tools. */
const clean = (config: WatchConfig): WatchConfig => ({
  ...config,
  agents: config.agents.map((a) => ({ ...a, tools: a.tools.map((t) => t.trim()).filter(Boolean) })),
});

const blankMetric = (): MetricWatch => ({
  name: "",
  command: "",
  every_mins: 60,
  above: null,
  below: null,
  regress_pct: 10,
  better: "lower",
  task: "",
  to: "build",
  mode: "ask",
  timeout_secs: 300,
});

/** A number field that may be left empty. */
function OptionalNumber({ label, value, onChange }: { label: string; value: number | null; onChange: (value: number | null) => void }) {
  return (
    <input
      type="number"
      aria-label={label}
      placeholder="—"
      value={value ?? ""}
      onChange={(event) => onChange(event.target.value === "" ? null : Number(event.target.value))}
    />
  );
}

const blankWatch = (): AgentWatch => ({ ...emailWatch(), name: "", look: "", rule: "", act: "", tools: [] });

/**
 * One project's watchers: what is watched, what may start by itself, and schedules.
 * Kept in the project's `.harness/watchers.json`, not in `roles.toml`, since schedules
 * are yours rather than the repository's.
 */
export default function WatchersPanel({ projectRoot, home }: { projectRoot: string; home: boolean }) {
  const [draft, setDraft] = useState<WatchConfig | null>(null);
  const [status, setStatus] = useState<WatchStatus | null>(null);
  const [saved, setSaved] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = () =>
    invoke<WatchStatus>("watch_status", { project: projectRoot })
      .then((loaded) => {
        setStatus(loaded);
        setDraft((current) => current ?? { ...loaded.config, agents: loaded.config.agents ?? [], metrics: loaded.config.metrics ?? [] });
      })
      .catch((err) => setError(String(err)));

  useEffect(() => {
    setDraft(null);
    void load();
  }, [projectRoot]);

  if (!draft) return error ? <p className="error">{error}</p> : null;

  const update = (patch: Partial<WatchConfig>) => {
    setDraft({ ...draft, ...patch });
    setSaved(null);
  };
  const setAgent = (index: number, patch: Partial<AgentWatch>) =>
    update({ agents: draft.agents.map((a, i) => (i === index ? { ...a, ...patch } : a)) });
  const agentLook = (name: string) => {
    const at = status?.agent_runs?.[name.trim()];
    const note = status?.agent_notes?.[name.trim()];
    if (note) return note;
    return at ? `Last looked at ${new Date(at * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}.` : "Hasn't looked yet.";
  };
  const metrics = draft.metrics ?? [];
  const setMetric = (index: number, patch: Partial<MetricWatch>) =>
    update({ metrics: metrics.map((m, i) => (i === index ? { ...m, ...patch } : m)) });
  const metricLook = (name: string) => {
    const state = status?.metrics?.[name.trim()];
    if (!state) return "Hasn't looked yet.";
    if (state.note) return state.note;
    const recent = state.readings.slice(-6).map((r) => r.value).join(" → ");
    return `${state.breached_at ? "Wrong since the last finding. " : ""}Readings: ${recent || "none yet"}.`;
  };
  const setSchedule = (index: number, patch: Partial<WatchSchedule>) =>
    update({ schedules: draft.schedules.map((s, i) => (i === index ? { ...s, ...patch } : s)) });

  async function save() {
    if (!draft) return;
    setError(null);
    try {
      await invoke("watch_save", { project: projectRoot, config: clean(draft) });
      setSaved("Saved.");
    } catch (err) {
      setError(String(err));
    }
  }

  async function checkNow() {
    if (!draft) return;
    setError(null);
    try {
      await invoke("watch_save", { project: projectRoot, config: clean(draft) });
      const started = await invoke<number>("watch_tick", {
        project: projectRoot,
        utcOffsetMins: -new Date().getTimezoneOffset(),
        force: true,
      });
      await load();
      setSaved(started > 0 ? `Checked. ${started} started.` : "Checked. Anything found is in the inbox.");
    } catch (err) {
      setError(String(err));
    }
  }

  const lastLook = status?.last_poll ? new Date(status.last_poll * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : null;

  return (
    <section className="watchers-panel" aria-label="Watchers">
      <label className="toggle-row">
        <input type="checkbox" checked={draft.enabled} onChange={(event) => update({ enabled: event.target.checked })} />
        <span>Watch this {home ? "space" : "project"}</span>
      </label>

      {!home && (
        <div className="watchers-grid">
          <span>CI goes red on your branch</span>
          <ModeSelect label="CI" value={draft.ci} onChange={(ci) => update({ ci })} />
          <span>
            Issues labelled{" "}
            <input
              className="mono watchers-label"
              aria-label="Issue label"
              value={draft.issue_label}
              onChange={(event) => update({ issue_label: event.target.value })}
            />
          </span>
          <ModeSelect label="Issues" value={draft.issues} onChange={(issues) => update({ issues })} />
          <span>A reviewer asks for changes on a pull request Meridian opened</span>
          <ModeSelect label="Reviews" value={draft.reviews} onChange={(reviews) => update({ reviews })} />
          <span>Look at GitHub every (minutes)</span>
          <input
            type="number"
            min={1}
            value={draft.interval_mins}
            onChange={(event) => update({ interval_mins: Math.max(1, Number(event.target.value) || 1) })}
          />
        </div>
      )}

      <h4>Watchers that read</h4>
      <p className="muted">
        Haiku reads through your own tools (an email connector, say) on an interval and reports only what your rule
        says counts. Each look is one short run on your Claude subscription, skipped when the usage window is nearly
        spent. It can only use the tools you list here, and Meridian refuses any that send, reply, delete or change
        things. Not sure of the names? Ask the head agent which email tools it has.
      </p>
      {draft.agents.map((agent, index) => (
        <div key={index} className="watchers-schedule">
          <div className="watchers-schedule-row">
            <input aria-label="Name" placeholder="Name" value={agent.name} onChange={(event) => setAgent(index, { name: event.target.value })} />
            <label className="watchers-inline">
              every
              <input
                type="number"
                min={5}
                aria-label="Minutes between looks"
                value={agent.every_mins}
                onChange={(event) => setAgent(index, { every_mins: Math.max(5, Number(event.target.value) || 5) })}
              />
              min
            </label>
            <ModeSelect label="When it finds something" value={agent.mode} onChange={(mode) => setAgent(index, { mode })} />
            <button
              className="secondary"
              aria-label={`Remove ${agent.name || "watcher"}`}
              onClick={() => update({ agents: draft.agents.filter((_, i) => i !== index) })}
            >
              Remove
            </button>
          </div>
          <label className="watchers-field">
            Look at
            <input value={agent.look} placeholder="Emails that arrived in my inbox." onChange={(event) => setAgent(index, { look: event.target.value })} />
          </label>
          <label className="watchers-field">
            What counts
            <textarea rows={2} value={agent.rule} onChange={(event) => setAgent(index, { rule: event.target.value })} />
          </label>
          <label className="watchers-field">
            Then ask the head agent to
            <input value={agent.act} onChange={(event) => setAgent(index, { act: event.target.value })} />
          </label>
          <label className="watchers-field">
            Tools it may use (read-only, comma-separated)
            <input
              className="mono"
              placeholder="mcp__gmail__search_threads, mcp__gmail__get_thread"
              value={agent.tools.join(", ")}
              onChange={(event) => setAgent(index, { tools: event.target.value.split(",").map((t) => t.trim()) })}
              spellCheck={false}
            />
          </label>
          <span className="muted watchers-status">{agentLook(agent.name)}</span>
        </div>
      ))}
      <div className="watchers-add">
        {!draft.agents.some((a) => a.name === "Business email") && (
          <button className="secondary" onClick={() => update({ agents: [...draft.agents, emailWatch()] })}>
            Add an email watcher
          </button>
        )}
        <button className="secondary" onClick={() => update({ agents: [...draft.agents, blankWatch()] })}>
          Add another
        </button>
      </div>

      <h4>Metrics</h4>
      <p className="muted">
        A command that prints a number (bundle size, a benchmark, failing tests, open errors), run in the project on an
        interval. When the number crosses your line, or slides by more than the percentage you set from the last good
        reading, the task goes to a worker or the head agent with the trend. It fires once per slide, not every look.
        No model runs to look.
      </p>
      {metrics.map((metric, index) => (
        <div key={index} className="watchers-schedule">
          <div className="watchers-schedule-row">
            <input aria-label="Name" placeholder="Name" value={metric.name} onChange={(event) => setMetric(index, { name: event.target.value })} />
            <label className="watchers-inline">
              every
              <input
                type="number"
                min={5}
                aria-label="Minutes between looks"
                value={metric.every_mins}
                onChange={(event) => setMetric(index, { every_mins: Math.max(5, Number(event.target.value) || 5) })}
              />
              min
            </label>
            <select aria-label="Goes to" value={metric.to} onChange={(event) => setMetric(index, { to: event.target.value as MetricWatch["to"] })}>
              <option value="build">A worker</option>
              <option value="head">Head agent</option>
            </select>
            <ModeSelect label="When it goes wrong" value={metric.mode} onChange={(mode) => setMetric(index, { mode })} />
            <button className="secondary" aria-label={`Remove ${metric.name || "metric"}`} onClick={() => update({ metrics: metrics.filter((_, i) => i !== index) })}>
              Remove
            </button>
          </div>
          <label className="watchers-field">
            Command (the number is the last one it prints)
            <input
              className="mono"
              placeholder="du -k dist/assets/index.js"
              value={metric.command}
              onChange={(event) => setMetric(index, { command: event.target.value })}
              spellCheck={false}
            />
          </label>
          <div className="watchers-schedule-row">
            <label className="watchers-inline">
              wrong above
              <OptionalNumber label="Wrong above" value={metric.above} onChange={(above) => setMetric(index, { above })} />
            </label>
            <label className="watchers-inline">
              below
              <OptionalNumber label="Wrong below" value={metric.below} onChange={(below) => setMetric(index, { below })} />
            </label>
            <label className="watchers-inline">
              or a slide of
              <OptionalNumber label="Slide percent" value={metric.regress_pct} onChange={(regress_pct) => setMetric(index, { regress_pct })} />%
            </label>
            <select aria-label="Which way is better" value={metric.better} onChange={(event) => setMetric(index, { better: event.target.value as MetricWatch["better"] })}>
              <option value="lower">lower is better</option>
              <option value="higher">higher is better</option>
            </select>
          </div>
          <label className="watchers-field">
            Then
            <input
              value={metric.task}
              placeholder="Find what made the bundle grow and bring it back down"
              onChange={(event) => setMetric(index, { task: event.target.value })}
            />
          </label>
          <span className="muted watchers-status">{metricLook(metric.name)}</span>
        </div>
      ))}
      <button className="secondary" onClick={() => update({ metrics: [...metrics, blankMetric()] })}>
        Add a metric
      </button>

      <h4>Schedules</h4>
      {draft.schedules.length === 0 && (
        <p className="muted">
          None yet. A schedule sends a task at a time you pick: a morning summary to the head agent, say, or a weekly
          dependency update to a worker.
        </p>
      )}
      {draft.schedules.map((schedule, index) => (
        <div key={index} className="watchers-schedule">
          <div className="watchers-schedule-row">
            <input
              aria-label="Name"
              placeholder="Name"
              value={schedule.name}
              onChange={(event) => setSchedule(index, { name: event.target.value })}
            />
            <input
              aria-label="Time"
              type="time"
              value={schedule.at}
              onChange={(event) => setSchedule(index, { at: event.target.value })}
            />
            <select
              aria-label="Goes to"
              value={schedule.to}
              onChange={(event) => setSchedule(index, { to: event.target.value as WatchSchedule["to"] })}
            >
              <option value="head">Head agent</option>
              <option value="build">A worker</option>
            </select>
            <ModeSelect label="When due" value={schedule.mode} onChange={(mode) => setSchedule(index, { mode })} />
            <button
              className="secondary"
              aria-label={`Remove ${schedule.name || "schedule"}`}
              onClick={() => update({ schedules: draft.schedules.filter((_, i) => i !== index) })}
            >
              Remove
            </button>
          </div>
          <div className="watchers-days" role="group" aria-label="Days">
            {DAYS.map((day) => {
              const on = schedule.days.includes(day);
              return (
                <button
                  key={day}
                  className={on ? "active" : ""}
                  aria-pressed={on}
                  onClick={() =>
                    setSchedule(index, { days: on ? schedule.days.filter((d) => d !== day) : DAYS.filter((d) => d === day || schedule.days.includes(d)) })
                  }
                >
                  {day}
                </button>
              );
            })}
            <span className="muted">{schedule.days.length === 0 ? "every day" : ""}</span>
          </div>
          <textarea
            aria-label="Task"
            rows={2}
            placeholder="What to do, as you'd type it"
            value={schedule.task}
            onChange={(event) => setSchedule(index, { task: event.target.value })}
          />
        </div>
      ))}
      <button className="secondary" onClick={() => update({ schedules: [...draft.schedules, blankSchedule()] })}>
        Add a schedule
      </button>

      <div className="checks-actions">
        <button className="primary" onClick={() => void save()}>
          Save
        </button>
        <button className="secondary" onClick={() => void checkNow()}>
          Check now
        </button>
        {saved && <span className="muted">{saved}</span>}
        {error && <span className="error">{error}</span>}
      </div>
      {(status?.note || lastLook) && (
        <p className="muted">
          {lastLook && `Last looked at GitHub at ${lastLook}. `}
          {status?.note}
        </p>
      )}
    </section>
  );
}
