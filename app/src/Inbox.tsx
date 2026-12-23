import { useState } from "react";

/** One line of evidence on an item: a check, a fact, a finding. */
export type InboxEvidence = {
  label: string;
  value: string;
  tone: "ok" | "warn" | "bad" | "info";
};

export type InboxAction = {
  label: string;
  primary?: boolean;
  run: () => void;
};

export type InboxItem = {
  key: string;
  /** What is waiting, which sets the order: asks, approvals, watcher findings, reviews, plans, held work, reports. */
  kind: "digest" | "ask" | "approve" | "watch" | "review" | "plan" | "held" | "night";
  /** Order within a kind, lowest first: a change that needs judgment before one that only needs a yes. */
  rank?: number;
  /** Set on a change that is safe to land without reading: low risk, verified, every check passed. */
  safeMerge?: () => Promise<void>;
  /** Build is software work by workers; General is the head agent's own work. */
  category: "build" | "general";
  title: string;
  /** One line under the title: who, how big, how risky. */
  sub: string;
  /** Who did it and where, in one monospace line. Shown once the item is open. */
  meta?: string;
  evidence: InboxEvidence[];
  /** Longer text: the worker's summary, the command asked for, the task. */
  body?: string;
  files?: string[];
  actions: InboxAction[];
  /** The project it belongs to, and the worker behind it: Flow pins it there. */
  project?: string | null;
  workerId?: string;
  /** The project's name, for the line above the title. */
  where?: string;
};

export type InboxRunning = { id: string; role: string; doing: string; task?: string };

const ORDER: Record<InboxItem["kind"], number> = { digest: -1, ask: 0, approve: 1, watch: 2, review: 3, plan: 4, held: 5, night: 6 };
const KIND_LABEL: Record<InboxItem["kind"], string> = {
  digest: "Meanwhile",
  ask: "Asking",
  approve: "To approve",
  watch: "Found",
  review: "To review",
  plan: "Plan",
  held: "Held",
  night: "Night shift",
};

type Filter = "all" | InboxItem["category"];

/**
 * The home pane: everything waiting on the person, each with its evidence, answered in
 * place. Asks, delegations to approve, changes to review, a draft plan and a night
 * shift's report used to be cards and dots in different corners; here they are one
 * list, opened inline, so a normal day needs nothing but this, the chat and Flow.
 */
export default function Inbox({
  items,
  running,
  onSelectWorker,
}: {
  items: InboxItem[];
  running: InboxRunning[];
  onSelectWorker: (id: string) => void;
}) {
  const [filter, setFilter] = useState<Filter>("all");
  const [openKey, setOpenKey] = useState<string | null>(null);
  const [tab, setTab] = useState<"evidence" | "files">("evidence");

  // Held work is listed, so it can be started early, but it doesn't need the person.
  const needs = items.filter((item) => item.kind !== "held").length;
  const held = items.length - needs;
  const [merging, setMerging] = useState<{ done: number; of: number } | null>(null);
  const [mergeError, setMergeError] = useState<string | null>(null);

  // Triage: what blocks an agent first, then what needs judgment, then what only needs a yes.
  const sorted = [...items].sort((a, b) => ORDER[a.kind] - ORDER[b.kind] || (a.rank ?? 0) - (b.rank ?? 0));
  const shown = sorted.filter((item) => filter === "all" || item.category === filter);
  const safe = shown.filter((item) => item.safeMerge);

  // One at a time: each merge moves the branch the next one lands on. One that fails
  // stops the batch (the next would land on a branch nobody expected) and says why;
  // the button comes back either way instead of staying stuck on "Merging…".
  const mergeSafe = async () => {
    const batch = safe.map((item) => ({ title: item.title, merge: item.safeMerge! }));
    setMergeError(null);
    setMerging({ done: 0, of: batch.length });
    try {
      for (let i = 0; i < batch.length; i++) {
        try {
          await batch[i].merge();
        } catch (err) {
          setMergeError(`Stopped at "${batch[i].title}": ${err instanceof Error ? err.message : String(err)}`);
          return;
        }
        setMerging({ done: i + 1, of: batch.length });
      }
    } finally {
      setMerging(null);
    }
  };
  const count = (f: Filter) => items.filter((item) => f === "all" || item.category === f).length;
  // The first item starts open, so the most urgent thing is one glance away.
  const current = shown.find((item) => item.key === openKey) ?? (openKey === null ? shown[0] : undefined);

  return (
    <div className="inbox">
      <div className="inbox-column">
        <header className="inbox-head">
          <h1>{needs === 0 ? "Nothing needs you" : `${needs} ${needs === 1 ? "thing needs" : "things need"} you`}</h1>
          <p className="inbox-working">
            {running.length === 0 ? "nothing running" : `${running.length} running`}
            {held > 0 && ` · ${held} held for the window`}
          </p>
        </header>

        {items.length > 0 && (
          <div className="inbox-filters" role="group" aria-label="Show">
            {(["all", "build", "general"] as Filter[]).map((f) => (
              <button key={f} className={filter === f ? "active" : ""} aria-pressed={filter === f} onClick={() => setFilter(f)}>
                {f === "all" ? "All" : f === "build" ? "Build" : "General"} <span className="mono">{count(f)}</span>
              </button>
            ))}
          </div>
        )}

        {(safe.length >= 2 || merging) && (
          <div className="inbox-batch">
            <span>
              {merging
                ? `Merging ${Math.min(merging.done + 1, merging.of)} of ${merging.of}…`
                : `${safe.length} low-risk changes passed every check.`}
            </span>
            <button className="primary" disabled={merging !== null} onClick={() => void mergeSafe()}>
              Merge all {merging ? merging.of : safe.length}
            </button>
          </div>
        )}
        {mergeError && (
          <p className="inbox-batch-error error" role="alert">
            {mergeError}
          </p>
        )}

        <ul className="inbox-list">
          {shown.map((item) => {
            const open = current?.key === item.key;
            return (
              <li key={item.key} className={`inbox-item ${open ? "open" : ""}`}>
                <div className="inbox-card">
                  <button
                    className="inbox-row"
                    aria-expanded={open}
                    onClick={() => {
                      setOpenKey(open ? "" : item.key);
                      setTab("evidence");
                    }}
                  >
                    <span className="inbox-row-text">
                      <span className="inbox-eyebrow mono">
                        <span className="inbox-dot" data-kind={item.kind} aria-hidden="true" />
                        {[item.where, KIND_LABEL[item.kind].toLowerCase()].filter(Boolean).join(" · ")}
                      </span>
                      <span className="inbox-title">{item.title}</span>
                      <span className="inbox-sub">{item.sub}</span>
                    </span>
                  </button>
                  {!open && (
                    <span className="inbox-quick">
                      {item.actions.slice(0, 2).map((action, i) => (
                        <button
                          key={action.label}
                          className={i === 0 ? "pill primary" : "pill"}
                          onClick={action.run}
                        >
                          {action.label}
                        </button>
                      ))}
                    </span>
                  )}
                </div>
                {open && (
                  <div className="inbox-detail">
                    {item.meta && <div className="inbox-meta mono">{item.meta}</div>}
                    {item.files && item.files.length > 0 && (
                      <div className="inbox-tabs" role="tablist">
                        <button role="tab" aria-selected={tab === "evidence"} className={tab === "evidence" ? "active" : ""} onClick={() => setTab("evidence")}>
                          Evidence
                        </button>
                        <button role="tab" aria-selected={tab === "files"} className={tab === "files" ? "active" : ""} onClick={() => setTab("files")}>
                          Changes <span className="mono">{item.files.length}</span>
                        </button>
                      </div>
                    )}
                    {tab === "files" && item.files?.length ? (
                      <ul className="inbox-files mono">
                        {item.files.map((file) => (
                          <li key={file}>{file}</li>
                        ))}
                      </ul>
                    ) : (
                      <>
                        {item.evidence.length > 0 && (
                          <ul className="inbox-evidence">
                            {item.evidence.map((e, i) => (
                              <li key={i}>
                                <span className={`inbox-tone ${e.tone}`} aria-hidden="true" />
                                <span className="inbox-evidence-label">{e.label}</span>
                                <span className="inbox-evidence-value">{e.value}</span>
                              </li>
                            ))}
                          </ul>
                        )}
                        {item.body && <p className="inbox-body">{item.body}</p>}
                      </>
                    )}
                    <div className="inbox-actions">
                      {item.actions.map((action) => (
                        <button key={action.label} className={action.primary ? "primary" : "secondary"} onClick={action.run}>
                          {action.label}
                        </button>
                      ))}
                    </div>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
        {items.length > 0 && shown.length === 0 && <p className="inbox-empty">Nothing in {filter === "build" ? "Build" : "General"}.</p>}

        {running.length > 0 && (
          <section className="inbox-running" aria-label="Running">
            <h2>Running</h2>
            <ul>
              {running.map((r) => (
                <li key={r.id}>
                  <button className="inbox-running-row" onClick={() => onSelectWorker(r.id)}>
                    <span className="inbox-running-task">{r.task ? firstLine(r.task) : r.role}</span>
                    <span className="inbox-running-who mono">{r.role}</span>
                    <span className="inbox-running-bar mono" aria-label={r.doing ? `working: ${r.doing}` : "working"}>
                      <span className="inbox-running-track" aria-hidden="true" />
                      {r.doing ? r.doing.toLowerCase() : "working"}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          </section>
        )}
      </div>
    </div>
  );
}

function firstLine(text: string): string {
  const line = text.split("\n").find((l) => l.trim()) ?? text;
  return line.length > 90 ? `${line.slice(0, 89)}…` : line;
}
