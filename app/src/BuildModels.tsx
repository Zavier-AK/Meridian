import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { subscribe } from "./tauriEvents";
import FleetSetup from "./FleetSetup";
import ChecksPanel from "./ChecksPanel";
import type { DetectedBackend, FleetInspection, Role } from "./types";

type Props = {
  projectRoot: string;
  backends: DetectedBackend[];
  onRolesChanged: (roles: Role[]) => void;
};

/**
 * Build, in Settings: which model each of this project's roles runs on, what checks a
 * change before it can land, and which backends were found. Set once and left alone:
 * routing work to a role is the head agent's job, not a step the person takes.
 *
 * Workers are spawned per delegation, so a change applies to the next one and needs no
 * restart. Workers already running finish on the backend they started with.
 */
export default function BuildModels({ projectRoot, backends, onRolesChanged }: Props) {
  const [inspection, setInspection] = useState<FleetInspection | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    // Another project: its fleet, not the last one's, is what Save may change.
    setInspection(null);
    setError(null);
    const load = () =>
      invoke<FleetInspection>("inspect_fleet", { projectRoot, rolesPath: null })
        .then((found) => !cancelled && setInspection(found))
        .catch((err) => !cancelled && setError(String(err)));
    void load();
    // A role moved by voice while Settings is open.
    const off = subscribe<string>("harness://changed", ({ payload }) => {
      if (payload === "roles") void load();
    });
    return () => {
      cancelled = true;
      off();
    };
  }, [projectRoot]);

  async function saved(refreshed: FleetInspection) {
    setInspection(refreshed);
    // The engine already has the new fleet; re-probe so the rest of the app agrees.
    try {
      onRolesChanged(await invoke<Role[]>("session_roles"));
    } catch (err) {
      setError(String(err));
    }
  }

  return (
    <>
      <ul className="backend-inventory settings-backends" aria-label="Backends found">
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
                  : backend.base_url
                    ? "not detected"
                    : backend.message}
              </span>
            </span>
          </li>
        ))}
      </ul>
      {error && <p className="error">{error}</p>}
      {!inspection && !error && <p className="muted">Checking what is installed…</p>}
      {inspection && <FleetSetup key={projectRoot} projectRoot={projectRoot} inspection={inspection} onSaved={saved} />}
      {/* One per project: a draft loaded for one project must never be saved to another. */}
      <ChecksPanel key={projectRoot} projectRoot={projectRoot} />
    </>
  );
}
