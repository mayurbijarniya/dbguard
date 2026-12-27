import { setTheme as setWindowTheme } from "@tauri-apps/api/app";
import { api } from "./api";

export type Theme = "system" | "light" | "dark";
const KEY = "theme";

export const readTheme = (): Theme => {
  const saved = localStorage.getItem(KEY);
  return saved === "light" || saved === "dark" ? saved : "system";
};

/** Every colour uses `light-dark()`, so this one property switches them all. */
export function applyTheme(theme: Theme) {
  document.documentElement.style.colorScheme = theme === "system" ? "light dark" : theme;
  // The window's own buttons, menus and file dialogs follow too.
  setWindowTheme(theme === "system" ? null : theme).catch(() => {});
}

const ZOOM = { min: 0.8, max: 1.5 };
const readZoom = () => Number(localStorage.getItem("zoom")) || 1;
const setZoom = (to: number) => {
  document.documentElement.style.setProperty("--zoom", String(to));
  api.setZoom(to).catch(() => {});
};
export const applyZoom = () => { if (readZoom() !== 1) setZoom(readZoom()); };
/** One step larger or smaller, or with 0 back to the usual size. */
export function changeZoom(step: number) {
  const to = step ? Math.min(ZOOM.max, Math.max(ZOOM.min, Math.round((readZoom() + step / 10) * 10) / 10)) : 1;
  localStorage.setItem("zoom", String(to));
  setZoom(to);
}

export function saveTheme(theme: Theme) {
  localStorage.setItem(KEY, theme);
  applyTheme(theme);
}
