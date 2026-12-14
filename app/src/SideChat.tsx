import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useEscape } from "./useEscape";
import { isComposing } from "./keys";

type SideMessage = { from: "you" | "side"; text: string; isError?: boolean };
type SideChatState = { sessionId: string | null; messages: SideMessage[] };

/**
 * Quick questions about the project, without the head agent. It is its own read-only
 * conversation on a cheap model, so asking costs the head agent nothing: its context and
 * its plan stay as they were. It keeps its history per project. When a question turns
 * out to be real work, "Hand to the head agent" passes the last question and answer on.
 */
export default function SideChat({
  projectRoot,
  onClose,
  onHandOff,
  ask: incoming,
}: {
  projectRoot: string;
  onClose: () => void;
  onHandOff: (text: string) => void;
  /** A question routed here from the chat box, asked as soon as it arrives. */
  ask?: { text: string; at: number } | null;
}) {
  const [messages, setMessages] = useState<SideMessage[]>([]);
  const [draft, setDraft] = useState("");
  const [asking, setAsking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

  // The project the panel is showing now: an answer or a history read that comes back
  // after a switch belongs to the project it was asked in, not this one.
  const rootRef = useRef(projectRoot);
  rootRef.current = projectRoot;

  // One question at a time. A question the router sends while another is being answered
  // waits its turn here rather than being lost; one typed then stays in the box.
  const askingRef = useRef(false);
  const queued = useRef<string[]>([]);

  useEffect(() => {
    let current = true;
    // Questions routed here for the last project aren't this one's to ask.
    queued.current = [];
    setMessages([]);
    setError(null);
    void invoke<SideChatState>("side_chat_history", { projectRoot })
      .then((chat) => current && setMessages(chat.messages ?? []))
      .catch(() => current && setMessages([]));
    inputRef.current?.focus();
    return () => {
      current = false;
    };
  }, [projectRoot]);

  useEffect(() => {
    listRef.current?.scrollTo({ top: listRef.current.scrollHeight });
  }, [messages, asking]);

  useEscape(onClose);

  // A quick question the router sent here: asked once history has loaded.
  const askedAt = useRef<number | null>(null);
  useEffect(() => {
    if (!incoming || askedAt.current === incoming.at) return;
    askedAt.current = incoming.at;
    void ask(incoming.text);
    // `ask` only reads state through setters; it is safe to leave out.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [incoming]);

  async function ask(given?: string) {
    const text = (given ?? draft).trim();
    if (!text) return;
    if (askingRef.current) {
      if (given !== undefined) queued.current.push(text);
      return;
    }
    if (given === undefined) setDraft("");
    askingRef.current = true;
    setError(null);
    setAsking(true);
    setMessages((prev) => [...prev, { from: "you", text }]);
    const askedIn = projectRoot;
    try {
      const chat = await invoke<SideChatState>("side_chat_ask", { projectRoot: askedIn, text });
      if (rootRef.current === askedIn) setMessages(chat.messages ?? []);
    } catch (err) {
      if (rootRef.current === askedIn) setError(String(err));
    } finally {
      askingRef.current = false;
      setAsking(false);
      // The next waiting question, asked by the latest render's `ask`, so it goes to the
      // project in view now.
      const next = queued.current.shift();
      if (next !== undefined) void askRef.current(next);
    }
  }
  const askRef = useRef(ask);
  askRef.current = ask;

  async function clear() {
    await invoke("side_chat_clear", { projectRoot }).catch(() => undefined);
    setMessages([]);
  }

  const lastAnswer = [...messages].reverse().find((m) => m.from === "side" && !m.isError);
  const lastQuestion = [...messages].reverse().find((m) => m.from === "you");

  return (
    <aside className="side-chat" aria-label="Side chat">
      <header className="side-chat-head">
        <span className="side-chat-title">Side chat</span>
        <span className="side-chat-spacer" />
        {messages.length > 0 && (
          <button className="ghost" onClick={() => void clear()} title="Forget this side conversation">
            Clear
          </button>
        )}
        <button className="ghost" onClick={onClose} aria-label="Close the side chat">
          ×
        </button>
      </header>
      <div className="side-chat-list" ref={listRef}>
        {messages.length === 0 && !asking && (
          <p className="side-chat-empty">Ask about the code, a file, an error, how something works. It reads the project but can’t change it, and the head agent isn’t involved.</p>
        )}
        {messages.map((message, i) => (
          <div key={i} className={`side-chat-message ${message.from} ${message.isError ? "error" : ""}`}>
            {message.text}
          </div>
        ))}
        {asking && <div className="side-chat-message side pending">Looking…</div>}
        {error && <div className="side-chat-message side error">{error}</div>}
      </div>
      {lastAnswer && lastQuestion && !asking && (
        <button
          className="link side-chat-handoff"
          onClick={() =>
            onHandOff(
              `From the side chat. I asked: "${lastQuestion.text}"\n\nIt answered: ${lastAnswer.text}\n\nPlease take this on from here.`,
            )
          }
        >
          Hand this to the head agent
        </button>
      )}
      <form
        className="side-chat-ask"
        onSubmit={(event) => {
          event.preventDefault();
          void ask();
        }}
      >
        <label htmlFor="side-chat-input" className="visually-hidden">
          Ask the side chat
        </label>
        <textarea
          id="side-chat-input"
          ref={inputRef}
          rows={2}
          value={draft}
          placeholder="Ask a quick question…"
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey && !isComposing(event.nativeEvent)) {
              event.preventDefault();
              void ask();
            }
          }}
        />
        <button type="submit" className="primary" disabled={!draft.trim() || asking}>
          Ask
        </button>
      </form>
    </aside>
  );
}
