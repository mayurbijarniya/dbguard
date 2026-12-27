# Publishing a version

GitHub builds and publishes DBGuard for every system. You set a version number and push a tag. It takes
about half an hour and costs nothing for a public repository.

## Once, before the first version

1. **Website.** In the repository, open **Settings > Pages** and choose **GitHub Actions** as the source.
2. **Address.** Where `mayur.app` is managed, add a `CNAME` record named `dbguard` with the value
   `mayurbijarniya.github.io`. Then enter `dbguard.mayur.app` under **Settings > Pages > Custom domain**,
   and turn on **Enforce HTTPS** when GitHub offers it.
3. **Film.** It is too large for the code, so it lives in a branch of its own that shares no history
   with `main`. Run this in a new, empty folder that holds only `dbguard-launch.mp4`:

   ```sh
   git init -b media
   git add dbguard-launch.mp4
   git commit -m "Add the launch film"
   git push https://github.com/mayurbijarniya/dbguard.git media
   ```

   Then start **Website** by hand under **Actions**. Without this branch, the page hides the film.
4. **Problem reports.** Turn on **Settings > Security > Private vulnerability reporting**.

## Every version

Numbers follow [semantic versioning](https://semver.org): `0.2.0` for something new, `0.1.1` for
repairs, `0.2.0-beta.1` for a trial. A trial never becomes the version that the website offers.

1. Write what changed in `CHANGELOG.md`, under a heading such as `## 0.2.0`. This text becomes the
   release notes on GitHub and on the website.
2. Set the number everywhere:

   ```sh
   node scripts/version.mjs 0.2.0
   ```

3. Run `./scripts/check.sh`, then commit and push.
4. Rehearse, if anything about building changed: **Actions > Release > Run workflow**. It builds and
   tries everything, and publishes nothing. The files can be downloaded there for one day.
5. Publish:

   ```sh
   git tag v0.2.0
   git push origin v0.2.0
   ```

The release appears only if the tag, the files and the changelog name the same version, and if every
installer could be installed, started and reached by an agent on its own system. The website finds the
new version by itself.

If something fails, nothing is published. Repair it, then move the tag:

```sh
git tag -f v0.2.0
git push -f origin v0.2.0
```

Never move a tag that has been published. Publish the next number instead.

## What a release holds

| File | For |
|---|---|
| `DBGuard-mac-arm64.dmg`, `DBGuard-mac-x64.dmg` | Macs with an Apple or Intel processor |
| `DBGuard-windows-x64-setup.exe` | Windows 10 and 11 |
| `DBGuard-linux-x64` and `-arm64`, as `.deb`, `.rpm` and `.AppImage` | Linux |
| `SHA256SUMS.txt` | Checksums of all files |

The names stay the same in every version, because the website and the README link to them. Anyone can
check that a file was built from this code:

```sh
gh attestation verify DBGuard-mac-arm64.dmg --repo mayurbijarniya/dbguard
```

## Warnings on first start, and what removes them

Unsigned apps work, but the systems warn about them. Removing the warnings costs money, so DBGuard
starts without it.

| System | What people see | Without paying | To remove it |
|---|---|---|---|
| macOS | "DBGuard is damaged" or "cannot be opened" | `xattr -cr /Applications/DBGuard.app` | Apple Developer Program, about $99 a year |
| Windows | "Windows protected your PC" | **More info**, then **Run anyway** | A certificate for signing code, yearly. Even then the warning only fades once enough people have installed it |
| Linux | Nothing | | |

**Signing for Apple is ready to use.** Add these under **Settings > Secrets and variables > Actions**, and
the next release is signed and notarized:

| Secret | What |
|---|---|
| `APPLE_CERTIFICATE` | The "Developer ID Application" certificate as a `.p12` file, in base64 |
| `APPLE_CERTIFICATE_PASSWORD` | The password of that file |
| `APPLE_SIGNING_IDENTITY` | Its name, such as `Developer ID Application: Name (TEAMID)` |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | For notarizing. The password is an app-specific one |

**Signing for Windows is not set up.** It needs a certificate first, and then
[`signCommand`](https://tauri.app/distribute/sign/windows/) in `src-tauri/tauri.windows.conf.json`.

## What it costs

| | Public repository | Private repository |
|---|---|---|
| Building | Free | 2,000 minutes a month are included. A minute on a Mac counts as ten, on Windows as two |
| Downloads from a release | Free, up to 2 GB for each file | The same, but only for people with access |
| Website | Free | Needs a paid plan |

The website asks GitHub for the newest version from the visitor's own browser. GitHub answers 60 such
questions an hour for each address. When it stops, the download buttons still work, because they do not
depend on the answer.
