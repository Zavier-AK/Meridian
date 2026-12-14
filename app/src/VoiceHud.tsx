import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { subscribe } from "./tauriEvents";
import type { AppSettings, Heard, QuotaReport, VoicePhase } from "./types";
import { limitsLine, replyLine, speak, stopSpeaking } from "./voice";
import { applyTheme } from "./appSettings";
import { applyFont } from "./fonts";

/** The bar is its own window, so it picks up the person's theme and font itself. */
function applyLook() {
  void invoke<AppSettings>("get_settings")
    .then((settings) => {
      applyTheme(settings);
      applyFont(settings.font);
    })
    .catch(() => {});
}

const BARS = 28;

/**
 * The voice bar: a small window above everything, shown while listening and answering.
 * While listening (the key held, or hands-free after a tap) it keeps the waveform up and
 * shows the last thing done underneath, because each command runs at the pause after it.
 * It asks yes-or-no when an action needs it. It decides nothing itself.
 */
export default function VoiceHud() {
  const [phase, setPhase] = useState<VoicePhase>("idle");
  const [message, setMessage] = useState<string | null>(null);
  const [levels, setLevels] = useState<number[]>(() => Array(BARS).fill(0));
  const [heard, setHeard] = useState<Heard | null>(null);
  const [line, setLine] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** What the voice agent has done so far for this request. */
  const [steps, setSteps] = useState<string[]>([]);
  /** The browser task working in the background, if any. */
  const [browsing, setBrowsing] = useState<string | null>(null);
  const browsingRef = useRef<string | null>(null);
  const phaseRef = useRef<VoicePhase>("idle");
  /** Hands-free: listening goes on without the key held, so replies are read aloud. */
  const [handsfree, setHandsfree] = useState(false);
  const handsfreeRef = useRef(false);
  /** What the voice agent is working on, while listening goes on. */
  const [working, setWorking] = useState<string | null>(null);
  const heardThisTurn = useRef(false);
  const hideTimer = useRef<number | null>(null);

  function scheduleHide(ms: number) {
    if (hideTimer.current) window.clearTimeout(hideTimer.current);
    // Stays up while the browser works, showing its steps; × hides it.
    if (browsingRef.current) return;
    hideTimer.current = window.setTimeout(() => void invoke("voice_hide_hud").catch(() => {}), ms);
  }
  function keep() {
    if (hideTimer.current) window.clearTimeout(hideTimer.current);
    hideTimer.current = null;
  }

  /** Stop everything voice is doing: listening, speaking, the agent's request, the browser. */
  function stopAll() {
    keep();
    stopSpeaking();
    void invoke("voice_stop", { cancel: true }).catch(() => {});
    void invoke("voice_stop_browsing").catch(() => {});
    void invoke("voice_hide_hud").catch(() => {});
  }

  useEffect(() => {
    applyLook();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") stopAll();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      if (hideTimer.current) window.clearTimeout(hideTimer.current);
    };
  }, []);

  useEffect(() => {
    const offs = [
      subscribe<{ phase: VoicePhase; message: string | null }>("voice://state", ({ payload }) => {
        phaseRef.current = payload.phase;
        setPhase(payload.phase);
        setMessage(payload.message);
        if (payload.phase === "listening") {
          keep();
          // Settings may have changed since the bar was last up.
          applyLook();
          heardThisTurn.current = false;
          setHeard(null);
          setLine(null);
          setSteps([]);
          setLevels(Array(BARS).fill(0));
        } else if (payload.phase === "error") {
          setLine(payload.message);
          scheduleHide(5000);
        } else if (payload.phase === "idle" && !heardThisTurn.current) {
          // Let go without saying anything.
          scheduleHide(600);
        } else {
          keep();
        }
      }),
      subscribe<number>("voice://level", ({ payload }) => {
        setLevels((prev) => [...prev.slice(1), Math.min(1, payload * 6)]);
      }),
      subscribe<boolean>("voice://busy", ({ payload }) => {
        setBusy(payload);
        // A new request: the last one's steps are done with.
        if (payload) setSteps([]);
        else setWorking(null);
      }),
      subscribe<{ handsfree: boolean }>("voice://mode", ({ payload }) => {
        handsfreeRef.current = payload.handsfree;
        setHandsfree(payload.handsfree);
      }),
      subscribe<string>("voice://working", ({ payload }) => {
        keep();
        // A new request: the last answer is done with.
        setHeard(null);
        setLine(null);
        setWorking(payload);
      }),
      subscribe<string>("voice://step", ({ payload }) => {
        keep();
        setSteps((prev) => [...prev, payload].slice(-5));
      }),
      subscribe<{ task: string | null }>("voice://browsing", ({ payload }) => {
        browsingRef.current = payload.task;
        setBrowsing(payload.task);
        if (payload.task) {
          keep();
          setSteps([]);
        }
      }),
      subscribe<Heard>("voice://heard", async ({ payload }) => {
        heardThisTurn.current = true;
        setHeard(payload);
        let text = replyLine(payload);
        const outcome = payload.interpretation.outcome;
        if (outcome.outcome === "act" && outcome.action.action === "status" && outcome.action.topic === "limits") {
          text = limitsLine(await invoke<QuotaReport>("quotas").catch(() => null));
        }
        setLine(text);
        setWorking(null);
        // Not over the person while they hold the key and talk. Hands-free, replies are
        // read aloud, and the microphone ignores them while they are.
        const listeningNow = phaseRef.current === "listening";
        const stillTalking = listeningNow && !handsfreeRef.current;
        if (payload.speak && text && !stillTalking) void speak(text);
        if (listeningNow || payload.pending) {
          keep();
        } else if (outcome.outcome === "nothing") {
          scheduleHide(600);
        } else {
          scheduleHide(Math.max(3500, (text?.length ?? 0) * 70));
        }
      }),
    ];
    return () => offs.forEach((off) => off());
  }, []);

  // The window is as tall as the bar's content (up to a limit; then the text scrolls).
  const barRef = useRef<HTMLDivElement>(null);
  const textRef = useRef<HTMLDivElement>(null);
  const askedHeight = useRef(0);
  useEffect(() => {
    const bar = barRef.current;
    if (!bar || typeof ResizeObserver === "undefined") return;
    const fit = () => {
      const text = textRef.current;
      const hidden = text ? text.scrollHeight - text.clientHeight : 0;
      const style = getComputedStyle(bar);
      const margins = parseFloat(style.marginTop) + parseFloat(style.marginBottom);
      const height = Math.ceil(bar.offsetHeight + hidden + margins);
      if (Math.abs(height - askedHeight.current) < 2) return;
      askedHeight.current = height;
      void invoke("voice_hud_fit", { height }).catch(() => {});
    };
    const observer = new ResizeObserver(fit);
    observer.observe(bar);
    const mutations = new MutationObserver(fit);
    mutations.observe(bar, { childList: true, subtree: true, characterData: true });
    fit();
    return () => {
      observer.disconnect();
      mutations.disconnect();
    };
  }, []);

  const interpretation = heard?.interpretation;
  const source =
    interpretation?.source === "agent"
      ? `agent${interpretation.laya_ms !== null ? ` · ${(interpretation.laya_ms / 1000).toFixed(1)}s` : ""}`
      : interpretation?.source === "laya"
      ? `Laya ${interpretation.confidence !== null ? interpretation.confidence.toFixed(2) : ""}${interpretation.laya_ms !== null ? ` · ${interpretation.laya_ms} ms` : ""}`
      : interpretation?.source === "matcher"
        ? "command"
        : interpretation
          ? "→ chat box"
          : null;
  const listening = phase === "listening";
  const status =
    phase === "transcribing"
      ? "Finishing…"
      : phase === "thinking" || working
        ? "Working out what you meant…"
        : null;

  return (
    <div
      ref={barRef}
      className={`voice-hud phase-${phase} ${heard?.error || phase === "error" ? "failed" : ""}`}
      role="status"
      aria-live="polite"
    >
      <button
        className="hud-close"
        aria-label="Stop voice"
        title="Stop listening, speaking and working (Esc)"
        onClick={stopAll}
      >
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <rect x="1" y="1" width="8" height="8" rx="1.5" fill="currentColor" />
        </svg>
      </button>
      {listening && (
        <div className="hud-row">
          <span className="hud-mic listening" aria-hidden>
            ●
          </span>
          <div className="hud-wave" aria-label="Listening">
            {levels.map((level, i) => (
              <span key={i} style={{ height: `${Math.max(8, level * 100)}%` }} />
            ))}
          </div>
          <span className="hud-source" title={handsfree ? "Tap the key again, or say “stop listening”, to stop" : undefined}>
            {busy ? "…" : message ? `${message}?` : handsfree ? "hands-free · tap to stop" : "listening"}
          </span>
        </div>
      )}

      {(heard || status || steps.length > 0 || (!listening && line)) && (
        <div className="hud-row hud-body" ref={textRef}>
          {!listening && (
            <span className={`hud-mic ${phase}`} aria-hidden>
              ●
            </span>
          )}
          <div className="hud-text">
            {working ? (
              <p className="hud-transcript">“{working}”</p>
            ) : (
              interpretation?.transcript && <p className="hud-transcript">“{interpretation.transcript}”</p>
            )}
            {status && !heard && <p className="hud-status muted">{status}</p>}
            {steps.length > 0 && (
              <ul className="hud-steps">
                {steps.map((step, i) => (
                  <li key={i}>✓ {step}</li>
                ))}
              </ul>
            )}
            {line && <p className="hud-line">{line}</p>}
          </div>
          {source && !listening && <span className="hud-source">{source}</span>}
        </div>
      )}

      {browsing && (
        <div className="hud-actions hud-browsing">
          <span className="muted">🌐 Working in the browser: {browsing}</span>
          <button className="ghost" onClick={() => void invoke("voice_stop_browsing").catch(() => {})}>
            Stop
          </button>
        </div>
      )}

      {heard?.pending && (
        <div className="hud-actions">
          <span className="muted">
            {interpretation?.source === "agent" ? `${heard.pending.describe} — ` : ""}
            {listening ? "say yes, or" : "hold the key and say yes, or"}
          </span>
          <button className="ghost" onClick={() => void invoke("voice_confirm", { yes: false }).catch(() => {})}>
            Cancel
          </button>
          <button className="primary" onClick={() => void invoke("voice_confirm", { yes: true }).catch(() => {})}>
            Yes
          </button>
        </div>
      )}
    </div>
  );
}
