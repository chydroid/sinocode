import { Component, type ReactNode, type ErrorInfo } from "react";

interface Props {
  children: ReactNode;
  /** 错误捕获时的回调（可用于关闭面板、上报等）。在 componentDidCatch 中同步调用。 */
  onError?: (error: Error, info: ErrorInfo) => void;
  /** 自定义错误回退 UI。若提供则替代默认错误页。 */
  fallback?: (error: Error, reset: () => void) => ReactNode;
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
    this.props.onError?.(error, info);
  }

  reset = () => {
    this.setState({ hasError: false, error: null });
  };

  render() {
    if (this.state.hasError) {
      if (this.props.fallback && this.state.error) {
        return this.props.fallback(this.state.error, this.reset);
      }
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
