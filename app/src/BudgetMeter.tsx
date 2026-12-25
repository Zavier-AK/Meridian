import type { UsageRow } from "./types";

/** Providers paid for by a plan, not per token and not on this machine. */
const SUBSCRIPTIONS = ["claude", "codex", "antigravity"];

type Props = { usage: UsageRow[]; rateLimited: boolean; onOpenLimits: () => void };

/**
 * Burn over the rolling five-hour window, which is the constraint that actually binds a
 * Pro subscription. Dollar figures are shown only where they mean something: under
 * subscription auth the CLI's cost estimate is notional, and local inference is free.
 * OpenRouter is the exception, billed per token, so it is counted apart.
 */
export default function BudgetMeter({ usage, rateLimited, onOpenLimits }: Props) {
  const subscription = usage.filter((row) => SUBSCRIPTIONS.includes(row.provider));
  const openrouter = usage.filter((row) => row.provider === "openrouter");
  const local = usage.filter(
    (row) => !SUBSCRIPTIONS.includes(row.provider) && row.provider !== "openrouter",
  );
  const openrouterTokens = openrouter.reduce(
    (sum, row) =>
      sum + row.input_tokens + row.cache_creation_tokens + row.cache_read_tokens + row.output_tokens,
    0,
  );
  const openrouterCost = openrouter.reduce((sum, row) => sum + (row.cost_usd ?? 0), 0);

  const subscriptionTokens = subscription.reduce(
    (sum, row) => sum + row.input_tokens + row.cache_creation_tokens + row.cache_read_tokens,
    0,
  );
  const localTokens = local.reduce(
    (sum, row) => sum + row.input_tokens + row.cache_read_tokens,
    0,
  );

  // Cache creation is the expensive part; a healthy session's ratio falls as it runs,
  // because a long-lived process reads context back instead of rebuilding it.
  const created = subscription.reduce((sum, row) => sum + row.cache_creation_tokens, 0);
  const read = subscription.reduce((sum, row) => sum + row.cache_read_tokens, 0);
  const reusePct = created + read > 0 ? Math.round((read / (created + read)) * 100) : null;

  // One figure in the title bar; the rest is in the tooltip and the limits panel.
  const details = [
    `Subscription: ${subscriptionTokens.toLocaleString()} tokens`,
    `Local: ${localTokens.toLocaleString()} tokens`,
    openrouter.length > 0
      ? `OpenRouter: ${openrouterTokens.toLocaleString()} tokens${openrouterCost > 0 ? ` · $${openrouterCost.toFixed(2)}` : ""}`
      : null,
    reusePct !== null ? `Cache reuse: ${reusePct}%` : null,
  ].filter(Boolean);

  return (
    <button
      className="meter"
      onClick={onOpenLimits}
      title={`Rolling 5-hour window\n${details.join("\n")}\nClick for limits`}
    >
      {rateLimited ? (
        <span className="badge limited">rate limited</span>
      ) : (
        <span className="meter-item">
          <span className="meter-label">5h</span>
          <span className="mono">{compact(subscriptionTokens)}</span>
        </span>
      )}
    </button>
  );
}

function compact(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 10_000) return `${Math.round(n / 1000)}k`;
  return n.toLocaleString();
}
