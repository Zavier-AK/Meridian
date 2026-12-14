import { useState, type ReactNode } from "react";
import { isComposing } from "./keys";

/**
 * The head agent, floating over the inbox and Flow (a project page has its own, aimed at that project): one pill to ask
 * in, and its latest word above it. The whole conversation is a click away in Chat;
 * this is for the quick "go do this" that doesn't need it open.
 */
export default function FloatComposer({
  lastReply,
  busy,
  onSend,
  onOpenChat,
  mic,
}: {
  /** The head agent's latest reply, first line only. */
  lastReply: string | null;
  busy: boolean;
  onSend: (text: string) => void;
  onOpenChat: () => void;
  mic: ReactNode;
}) {
  const [draft, setDraft] = useState("");

  const submit = () => {
    const text = draft.trim();
    if (!text) return;
    onSend(text);
    setDraft("");
  };

  return (
    <div className="float-composer">
      {(lastReply || busy) && (
        <button className="float-reply" onClick={onOpenChat} title="Open the conversation">
          <span className="float-reply-who">Head</span>
          <span className="float-reply-text">{busy ? "working on it…" : lastReply}</span>
        </button>
      )}
      <form
        className="float-pill"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <label htmlFor="float-ask" className="visually-hidden">
          Message the head agent
        </label>
        <input
          id="float-ask"
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            // Enter sends, here rather than by the form's own submit, so the Enter that
            // confirms an input method's word (Japanese, Chinese, Korean) can be told apart.
            if (event.key !== "Enter") return;
            event.preventDefault();
            if (!isComposing(event.nativeEvent)) submit();
          }}
          placeholder="Ask the head agent anything…"
          autoComplete="off"
        />
        <span className="float-mic">{mic}</span>
        <button type="submit" className="float-send" disabled={!draft.trim()} aria-label="Send">
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
            <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
        </button>
      </form>
    </div>
  );
}
