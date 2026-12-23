import { useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { Flow, Plan, ProjectView, Worker } from "./types";
import type { InboxItem } from "./Inbox";
import { projectColour } from "./ProjectRail";
import { useEscape } from "./useEscape";

type Props = {
  workers: Worker[];
  flows: Flow[];
  /** What waits on the person: each pins the node it belongs to. */
  items: InboxItem[];
  projects: ProjectView[];
  homeRoot: string | null;
  headBusy: boolean;
  headModel: string | null;
  plan: Plan | null;
  onSelectWorker: (id: string) => void;
};

type NodeState = "live" | "waiting" | "done" | "failed" | "idle";
type FlowNode = {
  id: string;
  x: number;
  y: number;
  role: string;
  label: string;
  state: NodeState;
  worker?: Worker;
  item?: InboxItem;
  fresh: boolean;
};
type Island = { key: string; name: string; colour: string; x: number; y: number; w: number; h: number; nodes: FlowNode[]; hidden: number };

const LIVE = new Set(["queued", "blocked", "preparing", "running"]);
const PULSE_MS = 3500;
const NODE_W = 260;
const NODE_H = 36;
const COL_GAP = 30;
const ROW_GAP = 26;
const ISLAND_GAP = 90;
const PER_ISLAND = 10;
const HEAD = { x: 0, y: 0, w: 76, h: 32 };

const STATUS_WORD: Record<Worker["status"], string> = {
  queued: "queued",
  blocked: "waiting for lock",
  preparing: "preparing",
  awaiting_approval: "needs your OK",
  held: "held for the window",
  running: "working",
  done: "done",
  failed: "failed",
  cancelled: "stopped",
};

const KIND_LABEL: Record<Flow["kind"], string> = {
  message: "message",
  reply: "reply",
  task: "task",
  result: "result",
  review: "for review",
  checks: "checks",
  landed: "landed",
  undone: "undone",
  revision: "sent back",
  pr: "pull request",
  ask: "asks you",
};

const ITEM_ROLE: Record<InboxItem["kind"], string> = {
  digest: "head",
  ask: "head",
  approve: "builder",
  watch: "watcher",
  review: "reviewer",
  plan: "plan",
  held: "held",
  night: "night",
};

function workerState(worker: Worker): NodeState {
  if (LIVE.has(worker.status)) return "live";
  if (worker.status === "awaiting_approval" || worker.status === "held") return "waiting";
  if (worker.status === "failed") return "failed";
  if (worker.status === "cancelled") return "idle";
  return "done";
}

function clip(text: string, length: number): string {
  const line = text.replace(/\s+/g, " ").trim();
  return line.length > length ? `${line.slice(0, length - 1)}…` : line;
}

/** Islands in rows of up to three under the head agent; each island's nodes in two staggered columns. */
export function layout(groups: { key: string; name: string; colour: string; nodes: Omit<FlowNode, "x" | "y">[]; hidden?: number }[]): {
  islands: Island[];
  width: number;
  height: number;
} {
  const perRow = groups.length <= 1 ? 1 : groups.length === 2 || groups.length === 4 ? 2 : 3;
  const islandW = (n: number) => (n > 1 ? 2 * NODE_W + COL_GAP : NODE_W) + 24;
  const islandH = (n: number) => 64 + Math.ceil(n / 2) * (NODE_H + ROW_GAP) + (n > 1 ? 28 : 0);
  const islands: Island[] = [];
  let y = 120;
  let width = 0;
  for (let row = 0; row * perRow < groups.length; row++) {
    const inRow = groups.slice(row * perRow, row * perRow + perRow);
    let x = 0;
    let rowH = 0;
    inRow.forEach((group, i) => {
      // A little drift between islands, so the canvas reads as a map, not a table.
      const drift = i % 2 === 1 ? 46 : 0;
      const w = islandW(group.nodes.length);
      const h = islandH(group.nodes.length);
      const nodes = group.nodes.map((node, n) => ({
        ...node,
        x: x + 12 + (n % 2) * (NODE_W + COL_GAP),
        y: y + drift + 58 + Math.floor(n / 2) * (NODE_H + ROW_GAP) + (n % 2) * 28,
      }));
      islands.push({ key: group.key, name: group.name, colour: group.colour, x, y: y + drift, w, h, nodes, hidden: group.hidden ?? 0 });
      x += w + ISLAND_GAP;
      rowH = Math.max(rowH, h + drift);
    });
    width = Math.max(width, x - ISLAND_GAP);
    y += rowH + ISLAND_GAP / 2;
  }
  return { islands, width: Math.max(width, HEAD.w), height: y };
}

/**
 * A key for each row of the log. Two movements of the same kind between the same two
 * places in the same millisecond (two permission asks from parallel tool calls) would
 * otherwise share one, and React would mix their rows up.
 */
export function withKeys(flows: Flow[]): { flow: Flow; key: string }[] {
  const seen = new Map<string, number>();
  return flows.map((flow) => {
    const base = `${flow.at}-${flow.from}-${flow.to}-${flow.kind}`;
    const n = seen.get(base) ?? 0;
    seen.set(base, n + 1);
    return { flow, key: n === 0 ? base : `${base}-${n}` };
  });
}

/** A soft curve from the bottom of one point to the top of another. */
function curve(x1: number, y1: number, x2: number, y2: number): string {
  const mid = (y1 + y2) / 2;
  return `M ${x1} ${y1} C ${x1} ${mid}, ${x2} ${mid}, ${x2} ${y2}`;
}

/**
 * Flow as a map: each project an island of its work under the head agent, every agent
 * a node, and whatever waits on the person pinned where it happens. A pin opens its
 * card in place, with the same actions the inbox has. Drag to pan, ⌘-scroll or the
 * buttons to zoom. What moved, step by step, is one click away underneath.
 */
export default function FlowView({ workers, flows, items, projects, homeRoot, headBusy, headModel, plan, onSelectWorker }: Props) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ w: 900, h: 600 });
  const [now, setNow] = useState(() => Date.now());
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState<{ x: number; y: number } | null>(null);
  const [openPin, setOpenPin] = useState<string | null>(null);
  const [logOpen, setLogOpen] = useState(false);
  const drag = useRef<{ x: number; y: number; px: number; py: number; moved: boolean } | null>(null);

  useLayoutEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => setSize({ w: entry.contentRect.width, h: entry.contentRect.height }));
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  // Recent movements glow for a few seconds; tick while any do.
  const latest = flows[0]?.at ?? 0;
  useEffect(() => {
    setNow(Date.now());
    if (Date.now() - latest > PULSE_MS) return;
    const timer = setInterval(() => {
      setNow(Date.now());
      if (Date.now() - latest > PULSE_MS) clearInterval(timer);
    }, 500);
    return () => clearInterval(timer);
  }, [latest]);

  useEscape(() => setOpenPin(null), openPin !== null);

  const freshWorkers = useMemo(
    () => new Set(flows.filter((f) => now - f.at < PULSE_MS && f.workerId).map((f) => f.workerId!)),
    [flows, now],
  );

  // Group the work by project. Home's own work is General: the head agent's.
  const groups = useMemo(() => {
    const order = projects.filter((p) => !p.home).map((p) => p.project_root);
    const nameOf = (root: string) =>
      root === homeRoot ? "General" : (projects.find((p) => p.project_root === root)?.name ?? root.split("/").filter(Boolean).pop() ?? root);
    const colourOf = (root: string) => {
      if (root === homeRoot) return "var(--muted)";
      const index = order.indexOf(root);
      return projectColour(nameOf(root), index);
    };
    const byWorker = new Map(items.filter((i) => i.workerId).map((i) => [i.workerId!, i]));
    const map = new Map<string, Omit<FlowNode, "x" | "y">[]>();
    const add = (root: string, node: Omit<FlowNode, "x" | "y">) => {
      if (!map.has(root)) map.set(root, []);
      map.get(root)!.push(node);
    };
    const rank = (n: Omit<FlowNode, "x" | "y">) => (n.item ? 0 : n.state === "live" ? 1 : n.state === "waiting" ? 2 : 3);
    for (const worker of [...workers].sort((a, b) => b.startedAt - a.startedAt)) {
      const root = worker.project ?? homeRoot ?? "";
      const item = byWorker.get(worker.id);
      add(root, {
        id: worker.id,
        role: worker.role,
        label: clip(worker.task || worker.summary || STATUS_WORD[worker.status], 34),
        state: item ? "waiting" : workerState(worker),
        worker,
        item,
        fresh: freshWorkers.has(worker.id),
      });
    }
    // What waits without a worker behind it: the head agent's asks, watcher finds, plans.
    for (const item of items) {
      // The summary of what happened is about everything, not a place on the map.
      if (item.workerId || item.kind === "digest") continue;
      const root = item.project ?? homeRoot ?? "";
      add(root, { id: item.key, role: ITEM_ROLE[item.kind], label: clip(item.title, 34), state: "waiting", item, fresh: false });
    }
    const roots = [...map.keys()].sort((a, b) => {
      const ia = a === homeRoot ? 1e9 : order.indexOf(a);
      const ib = b === homeRoot ? 1e9 : order.indexOf(b);
      return ia - ib;
    });
    return roots.map((root) => {
      const nodes = map.get(root)!.sort((a, b) => rank(a) - rank(b));
      return { key: root, name: nameOf(root), colour: colourOf(root), nodes: nodes.slice(0, PER_ISLAND), hidden: Math.max(0, nodes.length - PER_ISLAND) };
    });
  }, [workers, items, projects, homeRoot, freshWorkers]);

  const { islands, width, height } = layout(groups);
  const head = { ...HEAD, x: width / 2 - HEAD.w / 2, y: 24 };
  const allNodes = islands.flatMap((island) => island.nodes);
  const nodeById = new Map(allNodes.map((n) => [n.id, n]));

  // Centre the map until the person moves it.
  const fit = Math.min(1, (size.w - 80) / Math.max(width, 1));
  const scale = zoom * (fit > 0 ? fit : 1);
  const origin = pan ?? { x: (size.w - width * scale) / 2, y: 24 };

  const zoomBy = (factor: number) => setZoom((z) => Math.min(2, Math.max(0.4, +(z * factor).toFixed(2))));

  const onPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if ((event.target as HTMLElement).closest("button, .flow-card")) return;
    drag.current = { x: event.clientX, y: event.clientY, px: origin.x, py: origin.y, moved: false };
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  };
  const onPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    const dx = event.clientX - d.x;
    const dy = event.clientY - d.y;
    if (!d.moved && Math.abs(dx) + Math.abs(dy) < 4) return;
    d.moved = true;
    setPan({ x: d.px + dx, y: d.py + dy });
  };
  const onPointerUp = () => {
    if (drag.current && !drag.current.moved) setOpenPin(null);
    drag.current = null;
  };

  // A plan's steps that feed later ones, drawn between their workers.
  const stepWorker = new Map((plan?.steps ?? []).filter((s) => s.worker_id).map((s) => [s.id, s.worker_id!]));
  const feeds: { key: string; d: string }[] = [];
  for (const step of plan?.steps ?? []) {
    if (!step.worker_id) continue;
    for (const dep of step.depends_on) {
      const a = nodeById.get(stepWorker.get(dep) ?? "");
      const b = nodeById.get(step.worker_id);
      if (a && b) feeds.push({ key: `${a.id}-${b.id}`, d: curve(a.x + NODE_W / 2, a.y + NODE_H, b.x + NODE_W / 2, b.y) });
    }
  }

  const pinned = openPin ? nodeById.get(openPin) : undefined;
  const waiting = allNodes.filter((n) => n.item).length;

  return (
    <section className="flow-map">
      <div
        className="flow-stage"
        ref={wrapRef}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onWheel={(event) => {
          if (event.metaKey || event.ctrlKey) {
            event.preventDefault();
            zoomBy(event.deltaY < 0 ? 1.1 : 1 / 1.1);
          } else {
            setPan({ x: origin.x - event.deltaX, y: origin.y - event.deltaY });
          }
        }}
      >
        <div
          className="flow-world"
          style={{ width, height, transform: `translate(${origin.x}px, ${origin.y}px) scale(${scale})` }}
        >
          <svg className="flow-lines" width={width} height={height} aria-hidden="true">
            {/* The head agent reaches the top of each of an island's columns; each node then
                hands down to the one under it, so lines never cut across the work. */}
            {islands.flatMap((island) =>
              island.nodes.map((node, n) => {
                const above = n >= 2 ? island.nodes[n - 2] : null;
                const d = above
                  ? curve(above.x + 18, above.y + NODE_H, node.x + 18, node.y)
                  : curve(head.x + head.w / 2, head.y + head.h, node.x + 18, node.y);
                return <path key={`${island.key}-${node.id}`} className={`flow-line ${node.state}`} d={d} />;
              }),
            )}
            {feeds.map((f) => (
              <path key={f.key} className="flow-line feeds" d={f.d} />
            ))}
          </svg>

          {islands.map((island) => (
            <div
              key={island.key}
              className="flow-island-name"
              style={{ left: island.x, top: island.y, color: island.colour }}
              aria-hidden="true"
            >
              {island.name}
              {/* Only the first few nodes fit on an island; say how many more there are. */}
              {island.hidden > 0 && <span className="flow-island-more"> · +{island.hidden} more</span>}
            </div>
          ))}

          <div className={`flow-head ${headBusy ? "busy" : ""}`} style={{ left: head.x, top: head.y }} title={headModel ?? undefined}>
            Head
          </div>

          {allNodes.map((node) => (
            <button
              key={node.id}
              className={`flow-pin-node ${node.state} ${node.fresh ? "fresh" : ""} ${openPin === node.id ? "open" : ""}`}
              style={{ left: node.x, top: node.y, maxWidth: NODE_W }}
              onClick={() => {
                if (node.item) setOpenPin(openPin === node.id ? null : node.id);
                else if (node.worker) onSelectWorker(node.worker.id);
              }}
              title={node.worker ? `${node.worker.role}: ${node.worker.task ?? ""}\n${STATUS_WORD[node.worker.status]}` : node.item?.title}
            >
              <span className="flow-node-dot" aria-hidden="true" />
              <span className="flow-node-role mono">{node.role}</span>
              <span className="flow-node-label">{node.label}</span>
              {node.item && <span className="flow-needs">needs you</span>}
            </button>
          ))}

          {pinned?.item && (
            <div className="flow-card" style={{ left: pinned.x + 8, top: pinned.y + NODE_H + 10 }} role="dialog" aria-label={pinned.item.title}>
              <div className="flow-card-meta mono">
                {[pinned.item.where, pinned.worker?.role, pinned.item.sub].filter(Boolean).join(" · ")}
              </div>
              <div className="flow-card-title">{pinned.item.title}</div>
              <div className="flow-card-actions">
                {pinned.item.actions.slice(0, 3).map((action, i) => (
                  <button
                    key={action.label}
                    className={i === 0 ? "pill primary" : "pill"}
                    onClick={() => {
                      action.run();
                      setOpenPin(null);
                    }}
                  >
                    {action.label}
                  </button>
                ))}
                {pinned.worker && (
                  <button className="pill" onClick={() => onSelectWorker(pinned.worker!.id)}>
                    Open
                  </button>
                )}
              </div>
            </div>
          )}
        </div>

        {islands.length === 0 && (
          <p className="flow-empty">Nothing is moving yet. Ask the head agent for something and its work appears here, island by island.</p>
        )}
      </div>

      <div className="flow-corner left">
        <button className={`flow-log-toggle ${logOpen ? "active" : ""}`} onClick={() => setLogOpen((open) => !open)} aria-expanded={logOpen}>
          What moved <span className="mono">{flows.length}</span>
        </button>
        {waiting > 0 && <span className="flow-waiting mono">{waiting} pinned</span>}
      </div>
      <div className="flow-corner right mono">
        <button aria-label="Zoom out" onClick={() => zoomBy(1 / 1.2)}>
          −
        </button>
        <button className="flow-zoom-level" onClick={() => {
          setZoom(1);
          setPan(null);
        }} title="Fit">
          {Math.round(zoom * 100)}%
        </button>
        <button aria-label="Zoom in" onClick={() => zoomBy(1.2)}>
          +
        </button>
      </div>

      {logOpen && (
        <div className="flow-log">
          <h3>What moved</h3>
          {flows.length === 0 ? (
            <p className="muted">Messages, tasks, results and merges show up here as they happen.</p>
          ) : (
            <ol>
              {withKeys(flows.slice(0, 80)).map(({ flow, key }) => (
                <li
                  key={key}
                  className={`flow-log-row ${flow.kind} ${flow.workerId ? "clickable" : ""} ${now - flow.at < PULSE_MS ? "fresh" : ""}`}
                  onClick={() => flow.workerId && onSelectWorker(flow.workerId)}
                >
                  <span className="flow-log-time mono">
                    {new Date(flow.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" })}
                  </span>
                  <span className="flow-log-route">
                    {flow.fromLabel} <span className="muted">→</span> {flow.toLabel}
                  </span>
                  <span className={`flow-log-kind ${flow.kind}`}>{KIND_LABEL[flow.kind]}</span>
                  {flow.text && <span className="flow-log-text">{clip(flow.text, 140)}</span>}
                </li>
              ))}
            </ol>
          )}
        </div>
      )}
    </section>
  );
}
