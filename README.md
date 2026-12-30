# FetchDock

English · [简体中文](README.zh-CN.md)

FetchDock is a desktop download manager built with Rust and Tauri 2. It can download every asset from the latest stable release of a GitHub, Gitee, GitLab, GitCode or Gitea repository and manage direct HTTP(S) file downloads.

![FetchDock showing GitHub release assets](docs/fetchdock.png)

## Get started

Get a macOS DMG or Windows installer from [GitHub Releases](https://github.com/sliencio/fetchdock/releases) when available.

### Git releases

1. Open **Git repositories** and select **Add repository**.
2. Paste a repository or Releases URL, or enter `owner/repo`. GitHub, Gitee, GitLab and GitCode URLs are detected automatically; select the service for a self-hosted GitLab, GitHub Enterprise or Gitea host.
3. Use the download button beside an asset to download it individually. Choose **Download all assets** for one repository or **Download all repositories** in the sidebar.
4. In **Settings**, choose a download folder and optionally include source archives where the service provides them (GitHub and GitLab).

FetchDock saves an individual asset directly to your download folder. A bulk release download uses one subfolder named `<owner>-<repo>-<tag>`. When GitHub supplies a SHA-256 checksum, FetchDock verifies the file and skips any already verified copy. Files with conflicting names are saved separately. Removing a repository leaves its downloaded files on disk.

For a **private repository**, create an access token for the service and paste it under **Settings → Private repositories**: a fine-grained GitHub token with **Contents: Read-only**, a Gitee or GitCode access token, a GitLab personal access token with `read_api`, or a Gitea token. On macOS or Windows, select **Remember token on this device** to save tokens in the system credential store and restore them at startup. Tokens are only sent to the service that owns the repository; release files are fetched over HTTPS, so SSH keys cannot be used for private downloads. [Create a GitHub token](https://github.com/settings/personal-access-tokens/new)

Under **Settings → When closing the window**, choose whether closing the window quits FetchDock or minimizes it to the system tray on Windows and Linux. On macOS the Dock icon brings the hidden window back.

### Direct downloads

Open **Direct downloads** and add an HTTP(S) file URL. You can download a single file or all saved links, and you can set a filename or let FetchDock detect it. Files go to `<download folder>/Direct Downloads/`.

Repositories, direct links, and the download folder are saved locally. Saved URLs include their query parameters. If a cloud storage page requires browser sign-in or a download button, first obtain the actual file URL in your browser.

## Updates

Select **Check for updates** to compare your installed version with the latest stable FetchDock release on GitHub. If a newer signed build is available, select **Install update** to install it and reopen the app. If the release only has regular installers, FetchDock opens the release page instead. Install version 0.4.0 or later manually once to get the updater.

## Languages

FetchDock follows your system’s preferred language, with English as the fallback. Use **Settings → Language** to change it. Available languages are Arabic, English, French, German, Hindi, Japanese, Portuguese, Russian, Simplified Chinese, and Spanish. Arabic uses a right-to-left layout.

## Run from source

Install Node.js 22 or later, npm, Rust stable, and the platform prerequisites below.

```sh
git clone https://github.com/sliencio/fetchdock.git
cd fetchdock
npm ci
npm run tauri -- dev
```

## Build installers

| Platform | Command | Output |
| --- | --- | --- |
| macOS, native architecture | `./scripts/package-mac.sh` | DMG and APP in `package/macos/` |
| macOS, Apple Silicon and Intel | `./scripts/package-mac.sh universal` | Universal DMG and APP in `package/macos/` |
| Windows | `scripts\package-win.bat` | NSIS installer in `package\windows\` |

On macOS, install Xcode Command Line Tools. Local builds use ad-hoc signing by default. On Windows, install the Rust MSVC toolchain, Visual Studio Build Tools with Desktop development with C++, and WebView2. Each script clears old packages for its platform before building.

### GitHub Actions

Open **Actions → Package and release → Run workflow** to build the macOS universal DMG and Windows x64 installer in parallel. Both packages are available as workflow artifacts. Enable **Publish Release** to publish them together with the signed update assets, `latest.json`, and SHA-256 checksums. You can enter release notes when running the workflow.

Pushing a version tag such as `v0.3.0` also builds and publishes a release when it matches the app version. Before tagging a new version, update `package.json` and `package-lock.json`, `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`, and `src-tauri/tauri.conf.json`.

Official CI builds use the `FETCHDOCK_UPDATE_SIGNING_KEY` repository secret. If your signing key has a password, set `FETCHDOCK_UPDATE_SIGNING_PASSWORD` as well. Keep the same signing key for future releases so installed copies can verify updates. Local scripts create signed update assets when `TAURI_SIGNING_PRIVATE_KEY` is set.

## Feedback

Issues are welcome. Share bugs, ideas, or download sources you would like FetchDock to support. For bug reports, include your operating system, FetchDock version, and steps to reproduce. Remove tokens and other private data from screenshots and links before posting. [Open an issue](https://github.com/sliencio/fetchdock/issues/new) · [Browse issues](https://github.com/sliencio/fetchdock/issues)
