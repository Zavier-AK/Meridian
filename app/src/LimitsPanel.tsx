import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import type { ProviderQuota, QuotaReport, UsageRow } from "./types";
import { totalInput } from "./types";

type Props = {
  quotas: QuotaReport | null;
  usage: UsageRow[];
  onClose: () => void;
};

const LABEL: Record<string, string> = {
  claude: "Claude",
  codex: "Codex",
  antigravity: "Gemini",
};

const ROLE_LABEL: Record<string, string> = {
  orchestrator: "Head agent",
  "side chat": "Side chat",
  router: "Router",
};

/**
 * Subscription headroom.
 *
 * Two different kinds of number live here and they are kept visibly apart. What the
 * vendor reports as remaining is a real limit — Claude sends it on its stream with every
 * turn, Codex writes it into its session files, Gemini's CLI is asked. What this harness has spent is a real
 * measurement too, but says nothing about how much room is left. Before a provider has
 * reported anything, its limit shows as unknown rather than as zero.
 */
export default function LimitsPanel({ quotas, usage, onClose }: Props) {
  const spent = new Map(usage.map((row) => [row.provider, row]));

  return (
    <div className="drawer-scrim" onClick={onClose}>
      <aside
        className="drawer limits-panel"
        role="dialog"
        aria-label="Subscription limits"
        onClick={(event) => event.stopPropagation()}
      >
        <header className="drawer-head">
          <h2>Limits</h2>
          <button onClick={onClose}>Close</button>
        </header>

        {!quotas && <p className="muted">Checking…</p>}

        {quotas?.rate_limited.map((provider) => (
          <p className="limit-hit" key={provider}>
            {LABEL[provider] ?? provider} is rate-limited right now — work is shedding to
            fallback roles.
          </p>
        ))}

        {quotas?.providers.map((quota) => (
          <Provider key={quota.provider} quota={quota} spent={spent.get(quota.provider)} />
        ))}

        <ByRole />

        <p className="muted limits-footnote">
          Token counts are what this harness has spent in the last 5 hours, summed across
          open projects. They are a real measurement, but not a share of any limit.
        </p>
      </aside>
    </div>
  );
}

function Provider({ quota, spent }: { quota: ProviderQuota; spent?: UsageRow }) {
  return (
    <section className="quota">
      <h3>
        {LABEL[quota.provider] ?? quota.provider}
        {quota.state === "stale" && <span className="quota-age"> · last known</span>}
      </h3>

      {quota.windows.map((window) => {
        // A vendor that can't say sends no number (the shell's NaN arrives as null):
        // shown as unknown, never as a crash or "NaN% used".
        const used = Number.isFinite(window.used_percent) ? window.used_percent : null;
        return (
          <div className="quota-window" key={window.label}>
            <div className="quota-row">
              <span>{window.label}</span>
              <span className="mono">{used === null ? "unknown" : `${used.toFixed(0)}% used`}</span>
            </div>
            <div className="quota-bar">
              <div
                className={`quota-fill ${used !== null && used >= 80 ? "high" : ""}`}
                style={{ width: `${Math.min(100, Math.max(0, used ?? 0))}%` }}
              />
            </div>
            {window.resets_at && (
              <p className="muted quota-reset">resets {relative(window.resets_at)}</p>
            )}
          </div>
        );
      })}

      {quota.state === "missing" && <p className="muted quota-note">{quota.note}</p>}

      <p className="quota-spent muted">
        {spent
          ? `${totalInput(spentUsage(spent)).toLocaleString()} in · ${spent.output_tokens.toLocaleString()} out · ${spent.runs} run(s)`
          : "nothing spent yet in this window"}
      </p>
    </section>
  );
}

/**
 * Where the tokens went: per role, biggest first, with how much of what each read came
 * from cache. A low cache share on a busy role is the first thing to look at.
 */
function ByRole() {
  const [rows, setRows] = useState<UsageRow[] | null>(null);
  useEffect(() => {
    invoke<UsageRow[]>("usage_by_role", { hours: 5 })
      .then(setRows)
      .catch(() => setRows([]));
  }, []);
  if (!rows || rows.length === 0) return null;
  return (
    <section className="quota">
      <h3>By role</h3>
      {rows.map((row) => {
        const read = totalInput(spentUsage(row));
        const cached = read > 0 ? Math.round((row.cache_read_tokens / read) * 100) : 0;
        return (
          <div className="quota-row" key={row.provider}>
            <span>{ROLE_LABEL[row.provider] ?? row.provider}</span>
            <span className="mono">
              {compact(read)} in · {cached}% cached · {row.runs} run{row.runs === 1 ? "" : "s"}
            </span>
          </div>
        );
      })}
    </section>
  );
}

function compact(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(n);
}

/** `UsageRow` names its cache fields differently from `Usage`; bridge the two. */
function spentUsage(row: UsageRow) {
  return {
    input_tokens: row.input_tokens,
    output_tokens: row.output_tokens,
    cache_creation_input_tokens: row.cache_creation_tokens,
    cache_read_input_tokens: row.cache_read_tokens,
  };
}

/** "in 2h 5m", rounded to the minute first so it never reads "in 1h 60m". */
export function relative(unixSeconds: number, now = Date.now() / 1000): string {
  const seconds = unixSeconds - now;
  if (seconds <= 0) return "now";
  const total = Math.max(1, Math.round(seconds / 60));
  const hours = Math.floor(total / 60);
  const minutes = total % 60;
  if (hours >= 24) return `in ${Math.round(hours / 24)}d`;
  if (hours > 0) return `in ${hours}h ${minutes}m`;
  return `in ${minutes}m`;
}
