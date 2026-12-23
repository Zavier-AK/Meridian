import { Component, type ErrorInfo, type ReactNode } from "react";

type Props = { children: ReactNode; /** What broke, for the message: "Meridian", "The voice bar". */ name?: string };
type State = { error: Error | null };

/**
 * A render error anywhere below used to unmount the whole window, leaving a blank
 * page with no way back but quitting. This keeps the window up, says what went wrong
 * and offers to try again or reload. The engine and its agents are in the shell, so
 * nothing they are doing is lost by either.
 */
export default class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: unknown): State {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error("Meridian hit a rendering error", error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="crash" role="alert">
        <h1>{this.props.name ?? "Meridian"} hit a problem drawing this window.</h1>
        <p className="muted">
          Your agents keep running in the background; reloading the window doesn't stop them.
        </p>
        <pre className="crash-detail mono">{error.message}</pre>
        <div className="crash-actions">
          <button onClick={() => this.setState({ error: null })}>Try again</button>
          <button className="primary" onClick={() => window.location.reload()}>
            Reload the window
          </button>
        </div>
      </div>
    );
  }
}
