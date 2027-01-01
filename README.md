# multi-account · 叠号 macOS 定制版

**简体中文** · [English](README.en.md) · [隐私说明](PRIVACY.md) · [反馈问题](https://github.com/528066535/multi-account/issues)

管理多个 AI 账号，在同一窗口切换会话。每个 Muse 账号都可以在这台 Mac 上设置自己的默认工作区。给出相对路径时，Muse 会先从该工作区查找文件。

本项目由 [@528066535](https://github.com/528066535) 独立维护，基于 [ldjx7 的叠号 v0.10.0](https://github.com/ldjx7/multi-agent-account-manager/tree/v0.10.0) 修改。定制功能以 macOS 为主，已在 Intel Mac 上验证 Muse 文件读取。其他平台保留上游源码，未在本版逐一验证。

## 用 Muse 操作 Mac 窗口

在「设置 → 电脑控制」开启电脑控制。协议单聊可直接描述任务，例如「在后台查看计算器窗口，告诉我显示的数字」。群聊请指定一个 Muse。叠号内的 Muse 网页可先点击「后台操作」，再检查草稿、补充任务并发送。独立浏览器中的 Muse 不会接入本机驱动。

在「设置 → 电脑控制 → 安全审批策略」选择「全部自动执行（含 Muse 后台窗口）」后，协议单聊、群聊的窗口操作无需逐步确认。网页任务需要你先点「后台操作」再发送，授权只对当前页面生效，最长 10 分钟。切换会话、拒绝操作或发送普通消息会结束这次自动操作。其他策略保留窗口确认。常规工具另有「设置 → 智能与保活 → 自动审批权限请求」开关。

窗口操作通过本机 cua-driver 执行，无需启动 Codex。Mac 需要辅助功能权限，截取窗口还需要屏幕录制权限。网页模式只回传文字，协议模式可请求窗口截图。连接只读文件夹时不会启用窗口操作。部分应用不支持后台输入，可用 ⌘⇧Esc 急停。

## Codex 主脑

默认隐藏主脑入口和会话，保留原有配置、记忆与历史消息。可在「设置 → 电脑控制」勾选「显示主脑入口和会话」恢复。

打开「大脑 → 主脑与记忆」可查看 App Server 状态，管理话题与长期记忆。主脑可以在确认后向指定 Muse 提问，或通过 Mac 后台驱动操作窗口。参见[配置与使用示例](docs/codex-brain.md)。

## 在 Muse 中使用本机文件

1. 在「设置 → 电脑控制」中开启本机控制。这个总开关也会影响其他支持电脑控制的助手。
2. 打开 Muse 账号，切换到「协议」单聊，点击输入框上方回形针旁的文件夹图标。
3. 可以直接点「连接所有文件夹」。如果只想共享一个项目，先点「设置工作区…」，再点「仅连接工作区」。
4. 核对账号和目录后确认连接。图标显示绿点时，可以问 Muse「请列出工作区第一层的文件名」或「请读取 README.md，概括构建步骤」。
5. 用完后再次点文件夹图标，选择「断开连接」。退出应用也会断开，工作区路径仍保存在本机。

| 访问范围 | 文件查找方式 |
| --- | --- |
| 仅连接工作区 | 限于指定目录及其子目录。不同账号可各自设置工作区。 |
| 连接所有文件夹 | 相对路径优先使用工作区，未设置时从个人主目录开始。可用 `~/` 或绝对路径访问其他位置。 |

**共享前请检查目录内容。** 文件节点仅支持列目录、按名称搜索和读取文本。它不会写入或删除文件，也不跟随符号链接。macOS 权限和敏感路径限制仍然生效。授权对该 Muse 账号的会话有效。文件名、路径和大小会按请求发送到 Muse 云端。选择「全部自动执行」并在新连接时确认自动读取后，所选范围内的浏览、搜索和读取无需逐次批准。其他模式下首次浏览外部目录与每次读取正文都要确认。每次最多返回文件开头 32 KB 的 UTF-8 文本。断开连接无法撤回已发送的内容。

## 相对上游的修改

| 范围 | 本版改动 |
| --- | --- |
| macOS 登录 | 轻量会话在 WebKit 未返回登录信息时，按账号加载本地空白页并重试。最多保留 4 个预热视图。 |
| Muse 文件访问 | 增加 Mac 只读文件节点、按账号保存的工作区和独立授权。支持把目录清单插入草稿，发送前可以编辑。 |
| 隐私与网络 | 关闭上游自动更新、推广和使用统计，移除诊断报告提交入口。网络诊断在本机内存中保留最近 300 条连接记录。详见 [PRIVACY.md](PRIVACY.md)。 |
| 桌面界面 | 调整工具栏、菜单、设置面板和深色主题。替换应用、浏览器扩展和网站图标，重新生成各平台图标资源。默认隐藏 Hark、Cue 和小豆入口。 |
| 构建与测试 | 增加 WebKit 和文件访问测试。代理测试使用示例数据。已隐藏的小豆短信登录若单独启用，需要在运行环境中提供获授权的 `XIAODOU_PASSPORT_APP_KEY`。 |

## 从源码构建

当前仓库提供源码。构建 Mac 应用需要 Node.js 22 或更新版本、Rust 工具链、Xcode 命令行工具，以及 Tauri 2 的 [macOS 构建环境](https://v2.tauri.app/start/prerequisites/)。

```bash
git clone https://github.com/528066535/multi-account.git
cd multi-account
npm ci
node scripts/fetch-sing-box.mjs
npm run tauri -- build --bundles app --config src-tauri/tauri.desktop.conf.json
```

下载脚本根据本机架构从 [sing-box 官方发布页](https://github.com/SagerNet/sing-box/releases) 获取代理核心。构建产物位于 `src-tauri/target/release/bundle/macos/`。仓库不包含本机账号、登录凭据、私有扩展或编译好的代理核心。

开发和验证可分别运行以下命令。

```bash
npm run tauri -- dev --config src-tauri/tauri.desktop.conf.json
npm run build
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib
```

## 来源、版权与许可

- 原项目为 [ldjx7/multi-agent-account-manager](https://github.com/ldjx7/multi-agent-account-manager)，基线为 [v0.10.0 · 1b93ba5](https://github.com/ldjx7/multi-agent-account-manager/commit/1b93ba5f7ccfaf2ddbdcc0418fa55d42761774b8)。原作者版权声明为 **Copyright 2026 ldjx7**。
- 本仓库由 **528066535** 修改并独立发布，沿用 [Apache License 2.0](LICENSE)。本 README 由维护者根据上游说明重写。此版本与上游的官方发行版分别维护。
- macOS 登录预热参考了 [liusongying 的 PR #133](https://github.com/ldjx7/multi-agent-account-manager/pull/133)。Muse 文件节点参考了 [xusofty-cyber 的 PR #127](https://github.com/ldjx7/multi-agent-account-manager/pull/127)，本版只接入上述三种只读文件操作。
- 保留上游对 [qybaihe/botark](https://github.com/qybaihe/botark)、[Resinat/Resin](https://github.com/Resinat/Resin) 和 [LINUX DO](https://linux.do/) 社区的致谢。第三方组件、商标和平台服务遵循各自的许可与使用条款。
