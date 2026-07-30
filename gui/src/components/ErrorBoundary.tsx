import { Component, type ReactNode, type ErrorInfo } from "react";

interface Props {
  children: ReactNode;
}

interface State {
  hasError: boolean;
  error: Error | null;
}

export class ErrorBoundary extends Component<Props, State> {
  state: State = { hasError: false, error: null };

  static getDerivedStateFromError(error: Error): State {
    return { hasError: true, error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("ErrorBoundary caught:", error, info);
  }

  render() {
    if (this.state.hasError) {
      return (
        <div className="flex flex-col items-center justify-center h-screen gap-4 bg-surface text-text">
          <h1 className="text-xl font-bold">应用发生错误</h1>
          <pre className="text-xs text-error max-w-[80%] overflow-auto whitespace-pre-wrap">
            {this.state.error?.message}
          </pre>
          <button
            onClick={() => location.reload()}
            className="px-4 py-2 bg-accent text-white rounded hover:bg-accent-hover"
          >
            重新加载
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}
