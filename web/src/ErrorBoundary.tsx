// A render error shows a way back instead of a blank page.

import { Component, type ReactNode } from "react";

interface Props {
  children: ReactNode;
}

/** Catches an error while drawing and offers a reload. */
export class ErrorBoundary extends Component<Props, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  render() {
    if (!this.state.failed) {
      return this.props.children;
    }
    return (
      <div role="alert" style={{ padding: 24 }}>
        <p>Something went wrong drawing this page.</p>
        <button type="button" onClick={() => window.location.reload()}>
          Reload
        </button>
      </div>
    );
  }
}
