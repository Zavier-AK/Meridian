import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { WatchConfig, WatchMode, WatchSchedule, WatchStatus } from "./types";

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
        setDraft((current) => current ?? loaded.config);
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
  const setSchedule = (index: number, patch: Partial<WatchSchedule>) =>
    update({ schedules: draft.schedules.map((s, i) => (i === index ? { ...s, ...patch } : s)) });

  async function save() {
    if (!draft) return;
    setError(null);
    try {
      await invoke("watch_save", { project: projectRoot, config: draft });
      setSaved("Saved.");
    } catch (err) {
      setError(String(err));
    }
  }

  async function checkNow() {
    setError(null);
    try {
      await invoke("watch_save", { project: projectRoot, config: draft });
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
