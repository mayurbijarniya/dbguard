export const MAC = typeof navigator !== "undefined" && /Mac/.test(navigator.platform);

export const WINDOWS = typeof navigator !== "undefined" && /Win/.test(navigator.platform);

export const COMPUTER = MAC ? "Mac" : "computer";
/** Where DBGuard waits while its window is closed. */
export const TRAY = MAC ? "menu bar" : "tray";
export const SIDEBAR = "⌃⌘S";

/** Shortcuts are written as on a Mac, and shown as this computer calls them. */
export function keys(text: string, mac = MAC): string {
  if (mac) return text;
  return text.replaceAll(SIDEBAR, "Ctrl+B").replaceAll("⌘", "Ctrl+");
}

/** What the system asks for, to be sure who is there. */
export const PROOF = MAC ? "Touch ID or your password" : WINDOWS ? "Windows Hello" : "your password";
/** What to do when it cannot be asked for. */
export const PROOF_MISSING = MAC ? "Set a login password for this Mac first."
  : WINDOWS ? "Set up Windows Hello first, under Accounts in the Windows settings. A PIN is enough."
  : "Install polkit first, which asks for your password. Most desktops have it.";
