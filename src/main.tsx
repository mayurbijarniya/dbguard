import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./styles.css";
import { applyTheme, applyZoom, readTheme } from "./theme";
import { Safe } from "./ui";

applyTheme(readTheme());
applyZoom();
// The browser's own menu has only "Reload" outside of text.
window.addEventListener("contextmenu", (e) => {
  const on = e.target instanceof Element && e.target.closest("input, textarea, pre, code, td, .selectable");
  if (!on && !getSelection()?.toString()) e.preventDefault();
});
createRoot(document.getElementById("root")!).render(<StrictMode><Safe><App /></Safe></StrictMode>);
