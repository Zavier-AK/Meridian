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
  kind: "ask" | "approve" | "watch" | "review" | "plan" | "held" | "night";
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
};

export type InboxRunning = { id: string; role: string; doing: string };

const ORDER: Record<InboxItem["kind"], number> = { ask: 0, approve: 1, watch: 2, review: 3, plan: 4, held: 5, night: 6 };
const KIND_LABEL: Record<InboxItem["kind"], string> = {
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
  onAsk,
  onOpenChat,
}: {
  items: InboxItem[];
  running: InboxRunning[];
  onAsk: (text: string) => void;
  onOpenChat: () => void;
}) {
  const [filter, setFilter] = useState<Filter>("all");
  const [openKey, setOpenKey] = useState<string | null>(null);
  const [tab, setTab] = useState<"evidence" | "files">("evidence");
  const [draft, setDraft] = useState("");
  const [sent, setSent] = useState(false);

  // Held work is listed, so it can be started early, but it doesn't need the person.
  const needs = items.filter((item) => item.kind !== "held").length;
  const held = items.length - needs;
  const [merging, setMerging] = useState<{ done: number; of: number } | null>(null);

  // Triage: what blocks an agent first, then what needs judgment, then what only needs a yes.
  const sorted = [...items].sort((a, b) => ORDER[a.kind] - ORDER[b.kind] || (a.rank ?? 0) - (b.rank ?? 0));
  const shown = sorted.filter((item) => filter === "all" || item.category === filter);
  const safe = shown.filter((item) => item.safeMerge);

  // One at a time: each merge moves the branch the next one lands on.
  const mergeSafe = async () => {
    const batch = safe.map((item) => item.safeMerge!);
    setMerging({ done: 0, of: batch.length });
    for (let i = 0; i < batch.length; i++) {
      await batch[i]();
      setMerging({ done: i + 1, of: batch.length });
    }
    setMerging(null);
  };
  const count = (f: Filter) => items.filter((item) => f === "all" || item.category === f).length;
  // The first item starts open, so the most urgent thing is one glance away.
  const current = shown.find((item) => item.key === openKey) ?? (openKey === null ? shown[0] : undefined);

  const submit = () => {
    const text = draft.trim();
    if (!text) return;
    onAsk(text);
    setDraft("");
    setSent(true);
  };

  return (
    <div className="inbox">
      <div className="inbox-column">
        <header className="inbox-head">
          <h1>{needs === 0 ? "Nothing needs you" : `${needs} ${needs === 1 ? "thing needs" : "things need"} you`}</h1>
          <p className="inbox-working">
            {running.length === 0
              ? "No agents are working right now."
              : `${running.length} working: ${running.map((r) => `${r.role}${r.doing ? ` (${r.doing})` : ""}`).join(", ")}.`}
            {held > 0 && ` ${held} held until the usage window resets.`}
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

        <ul className="inbox-list">
          {shown.map((item) => {
            const open = current?.key === item.key;
            return (
              <li key={item.key} className={`inbox-item ${open ? "open" : ""}`}>
                <button
                  className="inbox-row"
                  aria-expanded={open}
                  onClick={() => {
                    setOpenKey(open ? "" : item.key);
                    setTab("evidence");
                  }}
                >
                  <span className="inbox-dot" data-kind={item.kind} aria-hidden="true" />
                  <span className="inbox-row-text">
                    <span className="inbox-title">{item.title}</span>
                    <span className="inbox-sub">{item.sub}</span>
                  </span>
                  <span className="inbox-kind mono">{KIND_LABEL[item.kind]}</span>
                </button>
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

        <form
          className="inbox-ask"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <label htmlFor="inbox-ask-input" className="visually-hidden">
            Ask the head agent
          </label>
          <input
            id="inbox-ask-input"
            value={draft}
            onChange={(event) => {
              setDraft(event.target.value);
              setSent(false);
            }}
            placeholder="Ask for anything. Code goes to Build, the rest stays with the head agent."
          />
          <button type="submit" className="primary" disabled={!draft.trim()}>
            Send
          </button>
        </form>
        {sent && (
          <p className="inbox-sent">
            Sent to the head agent. What comes back lands here; the conversation is in{" "}
            <button className="link" onClick={onOpenChat}>
              Chat
            </button>
            .
          </p>
        )}
      </div>
    </div>
  );
}
