import { useEffect, useRef, useState } from "react";

export type MoreTab = {
  id: string;
  label: string;
  selected: boolean;
  /** A count or word beside the label, such as "3/5". */
  badge?: string;
  title?: string;
  onSelect: () => void;
};

/**
 * The panes used less often (Night, and any plugin's panels) behind one tab, so the title
 * bar keeps to what is used all day. The tab names the pane that's open from it.
 */
export default function MoreTabs({ items, active, dot }: { items: MoreTab[]; active: boolean; dot: boolean }) {
  const [open, setOpen] = useState(false);
  /** Where the menu opens. Fixed, since the tab strip scrolls and would clip it. */
  const [at, setAt] = useState<{ top: number; left: number } | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (!rootRef.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    window.addEventListener("pointerdown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("pointerdown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  if (items.length === 0) return null;
  const current = items.find((item) => item.selected);

  return (
    <div className="more-tabs" ref={rootRef}>
      <button
        role="tab"
        aria-selected={active}
        aria-haspopup="menu"
        aria-expanded={open}
        className={active ? "active" : ""}
        onClick={(e) => {
          const rect = e.currentTarget.getBoundingClientRect();
          setAt({ top: rect.bottom + 6, left: rect.left });
          setOpen((was) => !was);
        }}
      >
        {current?.label ?? "More"}
        {dot && !open && <span className="tab-dot" aria-label="something is waiting here" />}
        <svg width="8" height="8" viewBox="0 0 8 8" aria-hidden="true" className="more-tabs-chevron">
          <path d="M1.5 3 4 5.5 6.5 3" stroke="currentColor" strokeWidth="1.4" fill="none" strokeLinecap="round" />
        </svg>
      </button>
      {open && at && (
        <ul className="more-tabs-menu" role="menu" style={{ top: at.top, left: at.left }}>
          {items.map((item) => (
            <li key={item.id}>
              <button
                role="menuitem"
                className={item.selected ? "selected" : ""}
                title={item.title}
                onClick={() => {
                  setOpen(false);
                  item.onSelect();
                }}
              >
                <span>{item.label}</span>
                {item.badge && <span className="menu-badge mono">{item.badge}</span>}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
