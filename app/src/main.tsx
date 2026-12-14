import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import VoiceHud from "./VoiceHud";
import AsciiBackground from "./AsciiBackground";
import ErrorBoundary from "./ErrorBoundary";
import "./styles.css";
import { applyFont, rememberedFont } from "./fonts";
import { applyTheme, rememberedTheme } from "./appSettings";

// The last pairing and palette saved, before settings arrive, so the first paint is
// already in them rather than flashing the defaults.
applyFont(rememberedFont());
const theme = rememberedTheme();
if (theme) applyTheme(theme);

/** The push-to-talk bar is a second window on the same bundle, told apart by its label. */
function isVoiceBar(): boolean {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: { metadata?: { currentWindow?: { label?: string } } } })
    .__TAURI_INTERNALS__;
  return internals?.metadata?.currentWindow?.label === "voice-hud" || new URLSearchParams(location.search).has("hud");
}

const voiceBar = isVoiceBar();
if (voiceBar) document.body.classList.add("hud");

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {voiceBar ? (
      <ErrorBoundary name="The voice bar">
        <VoiceHud />
      </ErrorBoundary>
    ) : (
      <>
        <AsciiBackground />
        <ErrorBoundary>
          <App />
        </ErrorBoundary>
      </>
    )}
  </React.StrictMode>,
);
