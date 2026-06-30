import Layout from "./components/Layout";
import { ToastContainer } from "./components/Toast";
import { ErrorBoundary } from "./components/ErrorBoundary";

export default function App() {
  return (
    <ErrorBoundary>
      <Layout />
      <ToastContainer />
    </ErrorBoundary>
  );
}
