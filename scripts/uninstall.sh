#!/bin/sh
# Removes DBGuard and everything it keeps on this Mac: the app, its history,
# undo data, backups, saved passwords and its entry at login.
#
# Your databases are not touched. First export the backups you want to keep,
# and disconnect your agents in the app, under Agents.
set -u
support="$HOME/Library/Application Support"
app=/Applications/DBGuard.app
case "${HOME:-}" in /*) ;; *) echo "HOME is not set." >&2; exit 1 ;; esac

if pgrep -x dbguard-app >/dev/null; then
  echo "Quit DBGuard first, from its icon in the menu bar." >&2; exit 1
fi
echo "This deletes for good, if it is there:"
for item in "$app" "$support/DBGuard" "$support/DBGuard Safety Copies" \
  "$HOME/Library/LaunchAgents/DBGuard.plist" \
  "$HOME/Library/WebKit/app.dbguard.desktop" "$HOME/Library/Caches/app.dbguard.desktop"; do
  if [ -e "$item" ]; then echo "  $item  ($(du -sh "$item" | cut -f1 | tr -d ' '))"; fi
done
echo "  the passwords that DBGuard saved in the Keychain"
printf 'Changes can then not be undone any more, and the backups are gone.\nType delete to go on: '
read -r answer
if [ "$answer" != delete ]; then echo "Nothing was deleted."; exit 1; fi

# These files are locked against accidents.
if [ -d "$support/DBGuard Safety Copies" ]; then chflags -R nouchg "$support/DBGuard Safety Copies"; fi
rm -rf "$support/DBGuard" "$support/DBGuard Safety Copies"
rm -rf "$HOME/Library/WebKit/app.dbguard.desktop" "$HOME/Library/Caches/app.dbguard.desktop"
rm -f "$HOME/Library/LaunchAgents/DBGuard.plist"
defaults delete app.dbguard.desktop >/dev/null 2>&1 # the place of its window
rm -rf "$app"
while security delete-generic-password -s dbguard >/dev/null 2>&1; do :; done

echo "DBGuard is removed."
for file in .claude.json .codex/config.toml .cursor/mcp.json .config/opencode/opencode.json \
  .gemini/settings.json .gemini/config/mcp_config.json .config/devin/mcp_config.json .kiro/settings/mcp.json \
  .config/zed/settings.json "Library/Application Support/Code/User/mcp.json" \
  "Library/Application Support/Claude/claude_desktop_config.json"; do
  if grep -qs dbguard-mcp "$HOME/$file"; then
    echo "An agent still looks for it. Take the dbguard entry out of $HOME/$file"
  fi
done
