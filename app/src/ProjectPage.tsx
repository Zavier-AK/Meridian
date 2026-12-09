import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import ChangesPanel from "./ChangesPanel";
import type { HarnessEvent, ProjectView, Worker } from "./types";

type Props = {
  project: ProjectView;
  /** This project's workers. */
  workers: Record<string, Worker>;
  refreshKey: number;
  onSelectWorker: (id: string) => void;
  /** Ask the head agent something about this project, from the chat. */
  onAsk: (text: string) => void;
  onOpenSettings: () => void;
  onRemove: () => void;
};

const LIVE = new Set(["queued", "blocked", "preparing", "running", "held", "awaiting_approval"]);

/**
 * One project's page: what is running in it, its branches and changes, where its
 * settings are, and the conversation its own head agent had before there was one head
 * agent for everything. It is a view of the project, not a separate chat: asking
 * something here goes to the one head agent, naming the project.
 */
export default function ProjectPage({ project, workers, refreshKey, onSelectWorker, onAsk, onOpenSettings, onRemove }: Props) {
  const [draft, setDraft] = useState("");
  const list = Object.values(workers).sort((a, b) => (b.number ?? 0) - (a.number ?? 0));
  const live = list.filter((w) => LIVE.has(w.status));
  const recent = list.filter((w) => !LIVE.has(w.status)).slice(0, 8);

  function ask() {
    const text = draft.trim();
    if (!text) return;
    onAsk(`In the ${project.name} project: ${text}`);
    setDraft("");
  }

  return (
    <div className="project-page">
      <div className="project-column">
        <header className="project-head">
          <div>
            <h1>{project.name}</h1>
            <p className="mono project-path">{project.project_root}</p>
          </div>
          <div className="project-head-actions">
            <button onClick={onOpenSettings} title="This project's fleet, checks and watchers">
              Settings
            </button>
            <button
              onClick={onRemove}
              title="Take it out of Meridian. Its folder, branches and history stay on disk; add it again to carry on."
            >
              Remove
            </button>
          </div>
        </header>

        <form
          className="project-ask"
          onSubmit={(event) => {
            event.preventDefault();
            ask();
          }}
        >
          <input
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            placeholder={`Ask the head agent to do something in ${project.name}…`}
          />
          <button type="submit" className="primary" disabled={!draft.trim()}>
            Send
          </button>
        </form>

        <section>
          <h2>
            Working now <span className="muted">{live.length || ""}</span>
          </h2>
          {live.length === 0 ? (
            <p className="muted">Nothing running here.</p>
          ) : (
            <WorkerList workers={live} onSelect={onSelectWorker} />
          )}
        </section>

        <section>
          <h2>Changes</h2>
          <div className="project-changes">
            <ChangesPanel workers={workers} refreshKey={refreshKey} onSelectWorker={onSelectWorker} />
          </div>
        </section>

        {recent.length > 0 && (
          <section>
            <h2>Recently finished</h2>
            <WorkerList workers={recent} onSelect={onSelectWorker} />
          </section>
        )}

        <EarlierChat root={project.project_root} />
      </div>
    </div>
  );
}

function WorkerList({ workers, onSelect }: { workers: Worker[]; onSelect: (id: string) => void }) {
  return (
    <ul className="project-workers">
      {workers.map((worker) => (
        <li key={worker.id}>
          <button onClick={() => onSelect(worker.id)}>
            <span className="project-worker-role">{worker.role}</span>
            <span className="project-worker-task">{firstLine(worker.task ?? worker.summary ?? "")}</span>
            <span className="muted mono">{worker.status.replace("_", " ")}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

/**
 * What this project's own head agent said, back when each project had one. Kept to
 * read, not to continue: the one head agent carries the work on.
 */
function EarlierChat({ root }: { root: string }) {
  const [lines, setLines] = useState<{ who: "you" | "head"; text: string }[] | null>(null);
  useEffect(() => {
    let current = true;
    invoke<HarnessEvent[]>("chat_history", { project: root })
      .then((events) => {
        if (!current) return;
        setLines(
          events.flatMap((event): { who: "you" | "head"; text: string }[] =>
            event.type === "user_message"
              ? [{ who: "you", text: event.text }]
              : event.type === "assistant_text" && !event.partial
                ? [{ who: "head", text: event.text }]
                : [],
          ),
        );
      })
      .catch(() => current && setLines([]));
    return () => {
      current = false;
    };
  }, [root]);

  if (!lines || lines.length === 0) return null;
  return (
    <section>
      <details className="project-history">
        <summary>
          Earlier conversation <span className="muted">from when this project had its own head agent</span>
        </summary>
        <ol>
          {lines.map((line, index) => (
            <li key={index} className={line.who}>
              <span className="muted">{line.who === "you" ? "You" : "Head agent"}</span>
              <p>{line.text}</p>
            </li>
          ))}
        </ol>
      </details>
    </section>
  );
}

function firstLine(text: string): string {
  const line = text.split("\n").find((l) => l.trim()) ?? "";
  return line.length > 140 ? `${line.slice(0, 140)}…` : line;
}
