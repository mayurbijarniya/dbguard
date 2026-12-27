/** Everything that names a place or a file. The pages, the build and the tests read it from here. */
export const SITE = "https://dbguard.mayur.app";
export const REPO = "mayurbijarniya/dbguard";
export const GITHUB = `https://github.com/${REPO}`;
export const LATEST = `https://api.github.com/repos/${REPO}/releases/latest`;

export type System = "mac" | "windows" | "linux";
export interface Download {
  system: System;
  /** The same name in every release, so that a link to the latest one never changes. */
  file: string;
  chip: "arm64" | "x64";
  title: string;
  for: string;
}

/** Keep in step with the names in .github/workflows/release.yml. A test compares them. */
export const DOWNLOADS: Download[] = [
  { system: "mac", file: "DBGuard-mac-arm64.dmg", chip: "arm64", title: "Apple silicon", for: "M1 or newer. Any Mac from late 2020 on" },
  { system: "mac", file: "DBGuard-mac-x64.dmg", chip: "x64", title: "Intel", for: "Macs with an Intel processor" },
  { system: "windows", file: "DBGuard-windows-x64-setup.exe", chip: "x64", title: "Windows installer", for: "Windows 10 or 11, 64-bit. On ARM computers, Windows 11" },
  { system: "linux", file: "DBGuard-linux-x64.deb", chip: "x64", title: "deb, x64", for: "Ubuntu, Debian, Mint" },
  { system: "linux", file: "DBGuard-linux-x64.rpm", chip: "x64", title: "rpm, x64", for: "Fedora, openSUSE" },
  { system: "linux", file: "DBGuard-linux-x64.AppImage", chip: "x64", title: "AppImage, x64", for: "Any other distribution" },
  { system: "linux", file: "DBGuard-linux-arm64.deb", chip: "arm64", title: "deb, ARM64", for: "Ubuntu and Debian on ARM" },
  { system: "linux", file: "DBGuard-linux-arm64.rpm", chip: "arm64", title: "rpm, ARM64", for: "Fedora on ARM" },
  { system: "linux", file: "DBGuard-linux-arm64.AppImage", chip: "arm64", title: "AppImage, ARM64", for: "Any other distribution on ARM" },
];

export const SYSTEMS: Record<System, { name: string; needs: string }> = {
  mac: { name: "macOS", needs: "macOS 14.5 or newer" },
  windows: { name: "Windows", needs: "Windows 10 or 11" },
  linux: { name: "Linux", needs: "Ubuntu 22.04, Fedora 36 or newer" },
};

/** GitHub sends this to the newest stable release. It works without asking its API first. */
export const link = (file: string) => `${GITHUB}/releases/latest/download/${file}`;
