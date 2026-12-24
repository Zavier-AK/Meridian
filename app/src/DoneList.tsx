import type { DonePoint, VerificationReport } from "./types";

const MARK: Record<DonePoint["status"], { mark: string; label: string; look: string }> = {
  met: { mark: "✓", label: "met", look: "passed" },
  unmet: { mark: "✕", label: "not met", look: "failed" },
  unsure: { mark: "?", label: "couldn't be confirmed", look: "flagged" },
  unchecked: { mark: "–", label: "not checked", look: "skipped" },
};

const met = (points: DonePoint[]) => points.filter((point) => point.status === "met").length;

/** What was agreed "done" means before the work began, each point with what shows it. */
export default function DoneList({ points }: { points: DonePoint[] }) {
  if (points.length === 0) return null;
  return (
    <div className="done-list">
      <h4>
        Agreed as done{" "}
        <span className="muted">
          {met(points)} of {points.length}
        </span>
      </h4>
      <ul className="checks">
        {points.map((point, i) => {
          const { mark, label, look } = MARK[point.status];
          return (
            <li key={i} className={`check ${look}`}>
              <span className="check-mark" role="img" aria-label={label}>
                {mark}
              </span>
              <div className="check-body">
                <div>{point.text}</div>
                {point.evidence && <div className="muted">{point.evidence}</div>}
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** The same in one line of an inbox card's evidence, naming the first point that isn't met. */
export function doneEvidence(report: VerificationReport): { label: string; value: string; tone: "ok" | "warn" | "bad" }[] {
  const points = report.done ?? [];
  if (points.length === 0) return [];
  const unmet = points.find((point) => point.status === "unmet");
  return [
    {
      label: "Agreed as done",
      value: `${met(points)} of ${points.length} met${unmet ? `; not met: ${unmet.text}` : ""}`,
      tone: unmet ? "bad" : allDone(report) ? "ok" : "warn",
    },
  ];
}

/** Whether every agreed point was found met. True when none were agreed. */
export function allDone(report: VerificationReport): boolean {
  return (report.done ?? []).every((point) => point.status === "met");
}
