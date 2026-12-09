import { MeridianMark } from "./Brand";
import type { ProjectView } from "./types";
import { BranchIcon } from "./GitHubView";

export type AppView = "session" | "github" | "notes" | "tools" | "settings";

type Props = {
  projects: ProjectView[];
  onFocus: (projectRoot: string) => void;
  onClose: (projectRoot: string) => void;
  onAdd: () => void;
  view: AppView;
  onView: (view: AppView) => void;
  /** Labels beside the icons, or icons alone. */
  expanded: boolean;
  onToggleExpanded: () => void;
  /** Something on GitHub worth a look: commits not pushed yet. */
  githubDot: boolean;
};

/** Two letters for a project: the first of each of its first two words. */
export function monogram(name: string): string {
  const words = name.split(/[-_ .]+/).filter(Boolean);
  const letters =
    words.length >= 2 ? words[0][0] + words[1][0] : (words[0] ?? name).slice(0, 2);
  return letters.toUpperCase();
}

/** A stable hue per project name, so a dot keeps its colour between launches. */
function hue(name: string): number {
  let hash = 0;
  for (const ch of name) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  return hash % 360;
}

/**
 * A project's dot: the palette's accent and its two companions for the first three,
 * then a stable hue. Flow paints its islands with the same colours.
 */
export function projectColour(name: string, order: number): string {
  const palette = ["var(--accent)", "var(--dot-2)", "var(--dot-3)"];
  return order >= 0 && order < palette.length ? palette[order] : `hsl(${hue(name)} 55% 62%)`;
}

function projectState(project: ProjectView): string {
  // Projects have no head agent of their own to be up or down; only their work shows.
  const parts = [project.running_workers > 0 ? `${project.running_workers} running` : "idle"];
  if (project.pending_merges > 0) parts.push(`${project.pending_merges} to review`);
  return parts.join(" · ");
}

/**
 * The navigation rail: projects as a quiet list at the top, the app's other places at
 * the bottom. The first row is all work, every project's in one inbox; a project's row
 * narrows the inbox and Flow to it and opens its page. None is a separate chat:
 * there is one head agent, and it works in all of them. Names by default; it narrows to dots.
 *
 * Every project shows its own running and to-review counts, not just the one in
 * front: forgetting a session is still going somewhere else is the easiest way to lose
 * work in a tool like this.
 */
export default function ProjectRail({
  projects,
  onFocus,
  onClose,
  onAdd,
  view,
  onView,
  expanded,
  onToggleExpanded,
  githubDot,
}: Props) {
  const place = (target: AppView) => () => onView(view === target ? "session" : target);

  return (
    <aside className={`nav-rail ${expanded ? "expanded" : ""}`} aria-label="Projects and places">
      <ul className="rail-projects">
        <li className="rail-heading" aria-hidden="true">Projects</li>
        {projects.map((project, index) => {
          const count = project.running_workers + project.pending_merges;
          return (
            <li key={project.project_root}>
              <button
                className={`rail-item rail-project ${project.active ? "active" : ""}`}
                onClick={() => {
                  onView("session");
                  onFocus(project.project_root);
                }}
                title={
                  project.home
                    ? `All work: every project's work in one inbox${index < 9 ? `\n⌘${index + 1}` : ""}`
                    : `${project.name}: ${projectState(project)}\n${project.project_root}${index < 9 ? `\n⌘${index + 1}` : ""}`
                }
                aria-label={`${project.home ? "All work" : project.name}, ${projectState(project)}`}
                aria-current={project.active ? "page" : undefined}
              >
                {project.home ? (
                  <span className="rail-dot-slot" aria-hidden>
                    <MeridianMark size={13} />
                  </span>
                ) : (
                  <span className="rail-dot-slot" aria-hidden>
                    <span
                      className={`project-dot ${project.running_workers > 0 ? "running" : ""}`}
                      style={{ background: projectColour(project.name, index - 1) }}
                    />
                    <span className="rail-monogram">{monogram(project.name)}</span>
                  </span>
                )}
                <span className="rail-label">
                  <span className="rail-name">{project.home ? "All work" : project.name}</span>
                </span>
                {count > 0 && (
                  <span className={`rail-count ${project.pending_merges > 0 ? "waiting" : ""}`} aria-hidden>
                    {count}
                  </span>
                )}
              </button>
              {/* All work is always there to come back to; only projects close. */}
              {!project.home && (
                <button
                  className="rail-close"
                  onClick={() => onClose(project.project_root)}
                  aria-label={`Remove ${project.name}`}
                  title="Remove from Meridian. Its folder, branches and history stay on disk."
                >
                  ×
                </button>
              )}
            </li>
          );
        })}
        <li>
          <button className="rail-item rail-add" onClick={onAdd} title="Add a project: pick a folder (⌘N). Or ask the head agent to make a new repository." aria-label="Add a project">
            <span className="rail-dot-slot" aria-hidden>
              <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
                <path d="M8 3v10M3 8h10" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
              </svg>
            </span>
            <span className="rail-label">
              <span className="rail-name">Add project</span>
            </span>
          </button>
        </li>
      </ul>

      <nav className="rail-places" aria-label="App">
        <button
          className={`rail-item ${view === "github" ? "active" : ""}`}
          onClick={place("github")}
          aria-pressed={view === "github"}
          title="Repositories, branches and pull requests"
        >
          <span className="rail-icon">
            <BranchIcon size={15} />
            {githubDot && <span className="rail-dot" aria-label="commits not pushed" />}
          </span>
          <span className="rail-label">
            <span className="rail-name">GitHub</span>
          </span>
        </button>
        <button
          className={`rail-item ${view === "notes" ? "active" : ""}`}
          onClick={place("notes")}
          aria-pressed={view === "notes"}
          title="Notes: what agents have learned, kept between projects"
        >
          <span className="rail-icon">
            {/* An open book. */}
            <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
              <path
                d="M8 4.2C6.6 3.2 4.6 2.9 2.5 3.2v8.9c2.1-.3 4.1 0 5.5 1 1.4-1 3.4-1.3 5.5-1V3.2c-2.1-.3-4.1 0-5.5 1zM8 4.2v8.9"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.3"
                strokeLinejoin="round"
              />
            </svg>
          </span>
          <span className="rail-label">
            <span className="rail-name">Notes</span>
          </span>
        </button>
        <button
          className={`rail-item ${view === "tools" ? "active" : ""}`}
          onClick={place("tools")}
          aria-pressed={view === "tools"}
          title="Tools & Skills"
        >
          <span className="rail-icon">
            <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
              <path
                d="M10.5 2.2a3.3 3.3 0 0 0-3.9 4.3L2.4 10.7a1.3 1.3 0 0 0 1.9 1.9l4.2-4.2a3.3 3.3 0 0 0 4.3-3.9l-2 2-1.8-.3-.3-1.8z"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.3"
                strokeLinejoin="round"
              />
            </svg>
          </span>
          <span className="rail-label">
            <span className="rail-name">Tools & Skills</span>
          </span>
        </button>
        <button
          className={`rail-item ${view === "settings" ? "active" : ""}`}
          onClick={place("settings")}
          aria-pressed={view === "settings"}
          title="Settings (⌘,)"
        >
          <span className="rail-icon">
            <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
              <path d="M3 4h10M3 8h10M3 12h10" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
              <circle cx="6" cy="4" r="1.6" fill="var(--panel-strong)" stroke="currentColor" strokeWidth="1.3" />
              <circle cx="10.5" cy="8" r="1.6" fill="var(--panel-strong)" stroke="currentColor" strokeWidth="1.3" />
              <circle cx="5" cy="12" r="1.6" fill="var(--panel-strong)" stroke="currentColor" strokeWidth="1.3" />
            </svg>
          </span>
          <span className="rail-label">
            <span className="rail-name">Settings</span>
          </span>
        </button>
        <button
          className="rail-item nav-toggle"
          onClick={onToggleExpanded}
          aria-pressed={expanded}
          title={expanded ? "Narrow the sidebar (⌘\\)" : "Show names (⌘\\)"}
          aria-label={expanded ? "Narrow the sidebar" : "Show names"}
        >
          <span className="rail-icon">
            <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
              <rect x="2.5" y="3" width="11" height="10" rx="2" fill="none" stroke="currentColor" strokeWidth="1.3" />
              <path d="M6.5 3v10" stroke="currentColor" strokeWidth="1.3" />
            </svg>
          </span>
          <span className="rail-label">
            <span className="rail-name">Narrow</span>
          </span>
        </button>
      </nav>
    </aside>
  );
}
