import { useState } from "react";
import type { DetectedBackend, Role, Worker, WorkerActivity } from "./types";
import { compactTokens, totalInput } from "./types";

type Props = {
  workers: Worker[];
  roles: Role[];
  backends: DetectedBackend[];
  selected: string | null;
  onSelect: (id: string) => void;
  onChangeFleet: () => void;
  onStopWorker: (id: string) => void;
  onDecide: (id: string, approve: boolean, text?: string) => void;
  collapsed: boolean;
  /** Which side of the panel is showing: the workers, or the changes they made. */
  mode: "workers" | "changes";
  onMode: (mode: "workers" | "changes") => void;
  /** The changes overview, shown in place of the workers. */
  changes: React.ReactNode;
};

/** Statuses a stop can still act on. */
const STOPPABLE = new Set(["queued", "blocked", "preparing", "running"]);

/** One line for the card: the tool and what it touched, or the last thing it said. */
export function describeActivity(item: WorkerActivity): string {
  if (item.kind === "tool") return item.detail ? `${item.name} ${item.detail}` : item.name;
  const line = item.text.split("\n")[0];
  return line.length > 90 ? `${line.slice(0, 87)}…` : line;
}

const STATUS_LABEL: Record<Worker["status"], string> = {
  queued: "queued",
  blocked: "waiting for the shared lock",
  preparing: "preparing worktree",
  awaiting_approval: "waiting for you",
  running: "running",
  done: "done",
  failed: "failed",
  cancelled: "stopped",
};

export default function WorkerRail({
  workers,
  roles,
  backends,
  selected,
  onSelect,
  onChangeFleet,
  onStopWorker,
  onDecide,
  collapsed,
  mode,
  onMode,
  changes,
}: Props) {
  // Folded, it takes no room at all: the title bar's toggle says what's running.
  if (collapsed) return null;

  return (
    <aside className="rail">
      <div className="rail-head">
        <div className="rail-tabs" role="tablist" aria-label="Side panel">
          <button
            role="tab"
            aria-selected={mode === "workers"}
            className={mode === "workers" ? "active" : ""}
            onClick={() => onMode("workers")}
          >
            Workers
          </button>
          <button
            role="tab"
            aria-selected={mode === "changes"}
            className={mode === "changes" ? "active" : ""}
            onClick={() => onMode("changes")}
          >
            Changes
          </button>
        </div>
      </div>

      {/* Only the body scrolls: the header, with its hide button, stays in view. */}
      <div className="rail-body">
      {mode === "changes" ? (
        changes
      ) : (
        <>
      <div className="rail-subhead">
        <h3 className="first">Detected</h3>
        <button className="link" onClick={onChangeFleet}>
          Change fleet
        </button>
      </div>
      <ul className="backend-inventory">
        {backends.map((backend) => (
          <li key={backend.id} title={backend.message}>
            <span className={`backend-dot ${backend.available ? "ready" : "down"}`} />
            <span>
              <span className="backend-label">{backend.label}</span>
              <span className={`muted mono fleet-backend ${backend.available ? "" : "wrap"}`}>
                {backend.available
                  ? backend.models
                      .filter((model) => model.capability === "chat")
                      .map((model) => model.id)
                      .join(", ") || "connected"
                  : // A missing CLI says how to get it; a missing server just is not running.
                    backend.base_url
                    ? "not detected"
                    : backend.message}
              </span>
            </span>
          </li>
        ))}
      </ul>

      {workers.length === 0 && (
        <div className="rail-empty">
          <p className="muted">Nothing delegated yet.</p>
          <h3>Fleet</h3>
          <ul className="fleet">
            {roles.map((role) => (
              <li
                key={role.name}
                className={role.available ? "" : "unavailable"}
                title={role.unavailable_reason ?? role.brief ?? undefined}
              >
                <div className="fleet-row">
                  <span className="role-name">{role.name}</span>
                  <div className="fleet-badges">
                    <span className={`badge ${role.can_edit_files ? "write" : "read"}`}>
                      {role.isolation}
                    </span>
                    {!role.available && <span className="badge limited">unavailable</span>}
                  </div>
                </div>
                <span className="muted mono fleet-backend">
                  {role.provider}
                  {role.model ? `/${role.model}` : ""}
                </span>
                {!role.available && (
                  // The reason used to live only in a tooltip, which is where nobody looks.
                  <span className="fleet-reason">
                    {role.unavailable_reason ?? "backend not reachable"}{" "}
                    <button className="link" onClick={onChangeFleet}>
                      Fix
                    </button>
                  </span>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}

      {workers.map((worker) =>
        worker.status === "awaiting_approval" ? (
          <ApprovalCard key={worker.id} worker={worker} onDecide={onDecide} />
        ) : (
        // The stop control sits beside the card rather than inside it: the card is itself
        // a button, and a button nested in a button is not valid markup.
        <div key={worker.id} className="worker-card-wrap">
        {STOPPABLE.has(worker.status) && (
          <button
            className="worker-stop"
            onClick={() => onStopWorker(worker.id)}
            title="Stop this worker — anything it has written is kept"
            aria-label={`Stop ${worker.role}`}
          >
            Stop
          </button>
        )}
        <button
          className={`worker-card ${worker.status} ${selected === worker.id ? "selected" : ""}`}
          onClick={() => onSelect(worker.id)}
        >
          <div className="worker-head">
            <span className="role-name">
              {worker.number !== undefined && <span className="worker-number" title={`Say "worker ${worker.number}"`}>#{worker.number}</span>}
              {worker.role}
            </span>
            <span className={`status ${worker.status}`}>{STATUS_LABEL[worker.status]}</span>
          </div>

          <div className="worker-meta muted mono">
            {worker.provider} · {worker.isolation}
          </div>

          {/* What it is doing right now, while it runs — the rail used to show only that
              a worker was running, never what it was running. */}
          {!worker.summary && worker.activity.length > 0 && (
            <p className="worker-now mono">{describeActivity(worker.activity[worker.activity.length - 1])}</p>
          )}

          {worker.summary && <p className="worker-summary">{worker.summary}</p>}

          <div className="worker-foot muted mono">
            <span>
              {totalInput(worker.usage).toLocaleString()} in /{" "}
              {worker.usage.output_tokens.toLocaleString()} out
            </span>
            {worker.promptTokens ? (
              <span
                className="worker-prompt"
                title={`Its first request carried ${worker.promptTokens.toLocaleString()} tokens — instructions, tool definitions and context — which every later request reads again`}
              >
                {compactTokens(worker.promptTokens)} prompt
              </span>
            ) : null}
            {worker.revision ? (
              <span className="badge" title="Times it was sent back for another pass">
                rev {worker.revision}
              </span>
            ) : null}
            {worker.pullRequest && (
              <span className="badge pr-open" title={worker.pullRequest.url}>
                {worker.pullRequest.number ? `PR #${worker.pullRequest.number}` : "pushed"}
              </span>
            )}
            {worker.diff && worker.diff.files_changed > 0 && (
              <span className="diff-chip">
                {worker.diff.files_changed} file{worker.diff.files_changed === 1 ? "" : "s"}
                {worker.branch ? " · review" : ""}
              </span>
            )}
            {worker.verification &&
              (worker.verification.state === "running" ? (
                <span className="badge risk-pending">checking</span>
              ) : (
                <span
                  className={`badge risk-${worker.verification.report.verified ? worker.verification.report.risk : "unverified"}`}
                  title={worker.verification.report.reasons.join("\n")}
                >
                  {worker.verification.report.verified
                    ? `${worker.verification.report.risk} risk`
                    : "unverified"}
                </span>
              ))}
          </div>
        </button>
        </div>
        ),
      )}
        </>
      )}
      </div>
    </aside>
  );
}

/**
 * A delegation the head agent proposed, waiting on you (autonomy "Ask"). Approve it as it
 * is, edit the task first, or decline — with a reason the head agent will be told.
 */
function ApprovalCard({
  worker,
  onDecide,
}: {
  worker: Worker;
  onDecide: (id: string, approve: boolean, text?: string) => void;
}) {
  const [mode, setMode] = useState<"view" | "edit" | "decline">("view");
  const [text, setText] = useState(worker.task ?? "");

  return (
    <div className="worker-card awaiting">
      <div className="worker-head">
        <span className="role-name">
          {worker.number !== undefined && <span className="worker-number">#{worker.number}</span>}
          {worker.role}
        </span>
        <span className="status awaiting_approval">waiting for you</span>
      </div>
      {mode === "view" && <p className="approval-task">{worker.task}</p>}
      {mode !== "view" && (
        <textarea
          className="approval-input"
          value={text}
          onChange={(event) => setText(event.target.value)}
          placeholder={mode === "decline" ? "Why not? (optional — the head agent is told)" : ""}
          rows={mode === "edit" ? 5 : 2}
          autoFocus
        />
      )}
      <div className="approval-actions">
        {mode === "view" && (
          <>
            <button className="primary" onClick={() => onDecide(worker.id, true)}>
              Approve
            </button>
            <button onClick={() => setMode("edit")}>Edit</button>
            <button
              className="ghost"
              onClick={() => {
                setText("");
                setMode("decline");
              }}
            >
              Decline
            </button>
          </>
        )}
        {mode === "edit" && (
          <>
            <button className="primary" onClick={() => onDecide(worker.id, true, text)} disabled={!text.trim()}>
              Approve edited
            </button>
            <button className="ghost" onClick={() => setMode("view")}>
              Cancel
            </button>
          </>
        )}
        {mode === "decline" && (
          <>
            <button className="danger" onClick={() => onDecide(worker.id, false, text)}>
              Decline
            </button>
            <button className="ghost" onClick={() => setMode("view")}>
              Cancel
            </button>
          </>
        )}
      </div>
    </div>
  );
}

/**
 * Opens and folds the side panel, from the title bar. Folded, it still says whether
 * anything is running or waiting on you.
 */
export function RailToggle({ open, workers, onToggle }: { open: boolean; workers: Worker[]; onToggle: () => void }) {
  const running = workers.filter((w) => STOPPABLE.has(w.status)).length;
  const waiting = workers.filter((w) => w.status === "awaiting_approval").length;
  const label = open ? "Hide workers" : "Show workers";
  return (
    <button
      className={`rail-toggle-bar ${open ? "open" : ""}`}
      onClick={onToggle}
      title={`${label}${running ? ` · ${running} running` : ""}${waiting ? ` · ${waiting} waiting for you` : ""}`}
      aria-label={label}
      aria-expanded={open}
    >
      {!open && running > 0 && <span className="rail-count running">{running}</span>}
      {!open && waiting > 0 && <span className="rail-count waiting">{waiting}</span>}
      <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
        <rect x="1.5" y="2.5" width="13" height="11" rx="2.5" fill="none" stroke="currentColor" strokeWidth="1.3" />
        <path d="M10 2.5v11" stroke="currentColor" strokeWidth="1.3" />
        {open && <rect x="10" y="3" width="4" height="10" rx="1.5" fill="currentColor" opacity="0.35" />}
      </svg>
    </button>
  );
}
