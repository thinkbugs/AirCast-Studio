import React from "react";
import ReactDOM from "react-dom/client";
import "./styles/stage.css";
import ReceiveStage from "./pages/ReceiveStage";

// A separate document on purpose: this window is the audience's view, so it must
// not inherit the app shell's rail, title bar or page padding.
ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ReceiveStage />
  </React.StrictMode>,
);
