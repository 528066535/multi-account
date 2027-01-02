# multi-account · Diehao for macOS

[简体中文](README.md) · **English** · [Privacy notes in Chinese](PRIVACY.md) · [Report an issue](https://github.com/528066535/multi-account/issues)

Switch between AI accounts in one desktop window. Each Muse account can have its own default workspace on your Mac. Relative file paths resolve there first.

[@528066535](https://github.com/528066535) maintains this independent customization of [Diehao v0.10.0 by ldjx7](https://github.com/ldjx7/multi-agent-account-manager/tree/v0.10.0). The Muse file integration has been tested on an Intel Mac. The source for other platforms remains available, but those builds have not been individually verified here.

## Control a Mac window with Muse

Enable computer control in Settings. Describe the task in a Muse protocol chat or address one Muse in a group. In the embedded Muse web view, select **后台操作** to add instructions to the draft, review it and send it. The standalone Muse website has no connection to this driver.

Choose **Auto All (including Muse window actions)** in Settings → Computer control to run window actions without per-step confirmation in Muse protocol chats and groups. On the embedded website, click **后台操作** and send the draft to start an automatic task for up to 10 minutes in that chat. Navigation, a rejection or a new ordinary message ends that task. Other policies retain confirmation prompts. The driver uses macOS Accessibility to interact with the selected window. A protocol chat can request a screenshot with Screen Recording permission. Web chats receive text only. Background input support varies by app. Press ⌘⇧Esc to stop.

## Codex brain

The brain is hidden by default. To restore it, enable **Show the brain shortcut and chats** in Settings → Computer control. Hiding it preserves settings, memories and past conversations.

The local Codex member uses App Server for persistent per-topic sessions. Open **Brain & memory** to manage saved context and switch back to classic CLI. Approved tools can consult Muse accounts and control Mac windows through cua-driver 0.73.7. See the [setup and test guide in Chinese](docs/codex-brain.md).

## Local files and commands in Muse

Turn on computer control in Settings → Computer control. Diehao then connects the **叠号 Mac** node for each signed-in Muse account. No separate connect step or per-file approval is required.

Choose a default folder for each Muse account in Settings, or with the folder icon beside the paperclip. Relative paths start there. If no folder is selected, they start in the home directory. Explicit absolute paths and `~/` take priority.

Describe the file change or command in a protocol chat, group, or the embedded web view. Web file writes and shell commands do not require **后台操作**. Muse should use the device commands `files.list`, `files.search`, `files.read`, `files.edit`, `files.write`, `system.run` and `system.run_shell`. `files.edit` replaces one unique match. `files.write` creates or overwrites a UTF-8 file, up to 8 MB per call. A read returns up to 32 KB; if `truncated` is true, continue with `next_offset`. `system.run` runs as the signed-in user, defaults to the account folder, and may run for up to 600 seconds.

The folder menu can pause or resume the node for that account. A paused node stays offline until you resume it. Turning computer control off, using emergency stop, or signing out drops the live connection. Turning computer control back on restores nodes that were not paused.

**Review the folders Muse can reach.** The node does not follow symlinks. macOS permissions and protected-path restrictions apply. Commands run with the current user account and are not elevated. Shutdown, disk erase and `rm -rf /` are blocked. Other conversations under the same Muse account can request access. Names, paths, text and command output are sent to Muse on demand. Disconnecting cannot retract data already sent. The standalone Muse website cannot use this Mac node.

## Changes from upstream

- **macOS sign-in.** When WebKit returns an empty cookie store in lightweight mode, the app loads a blank local page for that account and retries. It keeps at most four such views.
- **Muse file access.** Added a writable Mac node with per-account workspaces. Computer control connects it automatically. Muse can edit files and run commands. You can insert a directory listing into a draft and edit it before sending.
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
- The WebKit sign-in fix was informed by [liusongying’s PR #133](https://github.com/ldjx7/multi-agent-account-manager/pull/133). The Mac file integration draws on [xusofty-cyber’s PR #127](https://github.com/ldjx7/multi-agent-account-manager/pull/127) and adds list, search, read, edit and write.
- Upstream acknowledges [qybaihe/botark](https://github.com/qybaihe/botark), [Resinat/Resin](https://github.com/Resinat/Resin) and the [LINUX DO](https://linux.do/) community. Third-party components, trademarks and services remain subject to their respective terms.
