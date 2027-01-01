# multi-account · Diehao for macOS

[简体中文](README.md) · **English** · [Privacy notes in Chinese](PRIVACY.md) · [Report an issue](https://github.com/528066535/multi-account/issues)

Switch between AI accounts in one desktop window. Each Muse account can have its own default workspace on your Mac. Relative file paths resolve there first.

[@528066535](https://github.com/528066535) maintains this independent customization of [Diehao v0.10.0 by ldjx7](https://github.com/ldjx7/multi-agent-account-manager/tree/v0.10.0). The Muse file integration has been tested on an Intel Mac. The source for other platforms remains available, but those builds have not been individually verified here.

## Control a Mac window with Muse

Enable computer control in Settings. Describe the task in a Muse protocol chat or address one Muse in a group. In the embedded Muse web view, select **后台操作** to add instructions to the draft, review it and send it. The standalone Muse website has no connection to this driver.

Choose **Auto All (including Muse window actions)** in Settings → Computer control to run window actions without per-step confirmation in Muse protocol chats and groups. On the embedded website, click **后台操作** and send the draft to start an automatic task for up to 10 minutes in that chat. Navigation, a rejection or a new ordinary message ends that task. Other policies retain confirmation prompts. The driver uses macOS Accessibility to interact with the selected window. A protocol chat can request a screenshot with Screen Recording permission. Web chats receive text only. Disconnect read-only folder sharing before using window controls. Background input support varies by app. Press ⌘⇧Esc to stop.

## Codex brain

The brain is hidden by default. To restore it, enable **Show the brain shortcut and chats** in Settings → Computer control. Hiding it preserves settings, memories and past conversations.

The local Codex member uses App Server for persistent per-topic sessions. Open **Brain & memory** to manage saved context and switch back to classic CLI. Approved tools can consult Muse accounts and control Mac windows through cua-driver 0.73.7. See the [setup and test guide in Chinese](docs/codex-brain.md).

## Share local files with Muse

1. Enable local computer control in Settings. This global switch also affects other assistants that support computer control.
2. Open a Muse account in protocol chat mode. Click the folder icon beside the paperclip.
3. Choose **Connect all folders** to start without picking a directory. To limit access to one project, choose **Set workspace…** and then **Connect workspace only**.
4. Check the account and folder in the confirmation dialog. When a green dot appears, ask Muse to list the top level of the workspace or summarize the build instructions in `README.md`.
5. Choose **Disconnect** in the same menu when finished. Quitting the app also ends access. Your workspace path stays on this Mac.

| Scope | How paths resolve |
| --- | --- |
| Workspace only | Access stays within the selected folder and its subdirectories. |
| All folders | Relative paths start in the workspace, or the home directory if no workspace is set. Use `~/` or an absolute path for other locations. |

**Review the folder before granting access.** The file integration lists directories, searches names and reads text. It cannot write or delete files and does not follow symlinks. macOS permissions and protected-path restrictions apply. Other conversations under the connected Muse account can request access. Muse receives names, paths and sizes on demand. Under Auto All, approving automatic reads when connecting allows browsing, searches and reads within the selected scope for this connection. Otherwise, confirm each read and the first visit to any external directory. A read returns up to the first 32 KB of UTF-8 text. Disconnecting cannot retract data already sent.

## Changes from upstream

- **macOS sign-in.** When WebKit returns an empty cookie store in lightweight mode, the app loads a blank local page for that account and retries. It keeps at most four such views.
- **Muse file access.** Added a read-only Mac file integration with per-account workspaces. You can insert a directory listing into a draft and edit it before sending.
- **Privacy.** Disabled upstream automatic updates, promotions and usage telemetry. Removed diagnostic report submission. The app keeps the last 300 locally recorded connection events in memory.
- **Desktop interface.** Revised the toolbar, menus, settings and dark theme. Replaced app, browser extension and website icons, including regenerated platform assets. Hark, Cue and Xiaodou are hidden by default.
- **Build and tests.** Added WebKit and file-access regression tests and replaced proxy test data with examples. The optional Xiaodou SMS integration requires an authorized `XIAODOU_PASSPORT_APP_KEY` at runtime if enabled separately.

## Build from source

Install Node.js 22 or later, Rust, Xcode Command Line Tools and the [Tauri 2 prerequisites for macOS](https://v2.tauri.app/start/prerequisites/).

```bash
git clone https://github.com/528066535/multi-account.git
cd multi-account
npm ci
node scripts/fetch-sing-box.mjs
npm run tauri -- build --bundles app --config src-tauri/tauri.desktop.conf.json
```

The download script obtains the proxy core for the host architecture from the [sing-box releases](https://github.com/SagerNet/sing-box/releases). Find the application in `src-tauri/target/release/bundle/macos/`. The repository excludes local accounts, sign-in credentials, private extensions and prebuilt proxy binaries.

For development and testing, run these commands separately.

```bash
npm run tauri -- dev --config src-tauri/tauri.desktop.conf.json
npm run build
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib
```

## Attribution and license

- Upstream [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager), [v0.10.0 · 1b93ba5](https://github.com/ldjx7/multi-agent-account-manager/commit/1b93ba5f7ccfaf2ddbdcc0418fa55d42761774b8). **Copyright 2026 ldjx7**.
- Modified and independently published by **528066535** under the [Apache License 2.0](LICENSE). This README was rewritten for the customized version.
- The WebKit sign-in fix was informed by [liusongying’s PR #133](https://github.com/ldjx7/multi-agent-account-manager/pull/133). The Mac file integration draws on [xusofty-cyber’s PR #127](https://github.com/ldjx7/multi-agent-account-manager/pull/127) and exposes only the three read-only operations described above.
- Upstream acknowledges [qybaihe/botark](https://github.com/qybaihe/botark), [Resinat/Resin](https://github.com/Resinat/Resin) and the [LINUX DO](https://linux.do/) community. Third-party components, trademarks and services remain subject to their respective terms.
