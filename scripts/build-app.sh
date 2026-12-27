#!/bin/sh
# Builds DBGuard.app into ./release, with the agent program inside it.
#
#   --intel  for Macs with an Intel processor, instead of this Mac's own kind.
#            Needs: rustup target add x86_64-apple-darwin
#   --dmg    also make a disk image to hand to other people
#   --clean  delete the build files (1 GB or more) afterwards
#
# Without a certificate, other Macs need one command before they open the app.
# With one they do not:
#
#   APPLE_SIGNING_IDENTITY="Developer ID Application: Name (TEAMID)"
#
# To let Apple notarize it too, so that other Macs open it without a warning:
#
#   APPLE_API_ISSUER, APPLE_API_KEY and APPLE_API_KEY_PATH, or
#   APPLE_ID, APPLE_PASSWORD (an app-specific password) and APPLE_TEAM_ID
set -eu
cd "$(dirname "$0")/.."
dmg= clean= intel=
for option in "$@"; do
  case "$option" in
    --dmg) dmg=1 ;;
    --intel) intel=1 ;;
    --clean) clean=1 ;;
    *) echo "Unknown option: $option" >&2; exit 2 ;;
  esac
done
identity="${APPLE_SIGNING_IDENTITY:--}"

triple=$(rustc -vV | sed -n 's/^host: //p')
app=release/DBGuard.app
chip=arm64
if [ "${triple%%-*}" = x86_64 ]; then chip=x64; fi
if [ -n "$intel" ]; then
  triple=x86_64-apple-darwin
  app=release/DBGuard-intel.app
  chip=x64
fi
built="target/$triple/release"
cargo build --release -p dbguard-mcp --target "$triple"
mkdir -p src-tauri/binaries release
trap 'rm -rf src-tauri/binaries release/image' EXIT
cp "$built/dbguard-mcp" "src-tauri/binaries/dbguard-mcp-$triple"
npx tauri build --target "$triple" --config src-tauri/tauri.bundle.json \
  --config "{\"bundle\":{\"macOS\":{\"signingIdentity\":\"$identity\"}}}"
rm -rf "$app"
cp -R "$built/bundle/macos/DBGuard.app" "$app"
codesign --verify --deep --strict "$app"
echo "Built $app"

if [ -n "$dmg" ]; then
  image="release/DBGuard-mac-$chip.dmg" # the website expects this name
  rm -rf release/image "$image"
  mkdir release/image
  cp -R "$app" release/image/DBGuard.app
  ln -s /Applications release/image/Applications
  hdiutil create -quiet -volname DBGuard -srcfolder release/image -format UDZO "$image"
  if [ "$identity" != "-" ]; then codesign --sign "$identity" --timestamp "$image"; fi
  echo "Built $image"
fi
if [ "$identity" = "-" ]; then
  echo "It is not signed by a known developer. Other Macs open it only after:"
  echo "  xattr -cr /Applications/DBGuard.app"
elif ! xcrun stapler validate -q "$app"; then
  echo "It is signed, but not notarized. Other Macs will warn about it."
fi
if [ -n "$clean" ]; then cargo clean; fi
