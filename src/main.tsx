import React from "react";
import ReactDOM from "react-dom/client";
import { MachineRoot } from "./components/Machines";
import App from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import "./index.css";

// The macOS window draws its traffic lights over the page; the layout leaves room.
if (navigator.userAgent.includes("Mac") && "__TAURI_INTERNALS__" in window)
  document.documentElement.classList.add("mac");

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ErrorBoundary>
      <MachineRoot><App /></MachineRoot>
    </ErrorBoundary>
  </React.StrictMode>,
);
