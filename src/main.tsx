import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./styles/globals.css";

// macOS keeps the native (rounded) window frame with overlaid traffic lights;
// the custom title bar hides its Windows-style buttons and leaves room for them.
if (/Mac/i.test(navigator.platform || navigator.userAgent)) {
  document.documentElement.classList.add("platform-mac");
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
