import { invoke } from "@tauri-apps/api/core";
import { escapeHtml as esc, getLanguage } from "./i18n";
import "./brainPanel.css";

interface Target {
  agentId: string;
  channelProvider?: string;
  channelId?: string;
  groupId?: string;
  name: string;
}

interface Memory {
  id: string;
  scope: string;
  text: string;
  updatedAtMs: number;
}

interface BrainStatus {
  enabled: boolean;
  currentScope: string;
  agentScope: string;
  memories: Memory[];
  hasThread: boolean;
  running: boolean;
  desktopEnabled: boolean;
  paused: boolean;
  driverReady: boolean;
  accessibility: boolean;
  screenRecording: boolean;
  codexAvailable: boolean;
}

type Action =
  | { action: "status" | "reset" | "resume" }
  | { action: "engine"; enabled: boolean }
  | { action: "save"; scope: string; memoryId?: string; text: string }
  | { action: "delete"; scope: string; memoryId: string };

const tr = (zh: string, en: string) => getLanguage() === "en" ? en : zh;

function scopes(status: BrainStatus, group: boolean) {
  if (group) return [{
    id: status.currentScope,
    name: tr("本群", "This group"),
    hint: tr("仅供此成员在本群使用。", "Only this agent in this group can use these memories."),
  }];
  return [
    {
      id: status.agentScope,
      name: tr("跨话题", "All topics"),
      hint: tr("适用于此成员的所有单聊话题。", "Applies to all direct chats with this agent."),
    },
    {
      id: status.currentScope === status.agentScope ? "" : status.currentScope,
      name: tr("当前话题", "This topic"),
      hint: tr("仅在当前单聊话题中使用。", "Applies only to the current direct chat topic."),
    },
    {
      id: "global",
      name: tr("个人", "Personal"),
      hint: tr("所有 Codex 成员的单聊都能引用，群聊不可见。", "Shared across Codex direct chats, never with groups."),
    },
  ].filter(item => item.id);
}

function check(label: string, ready: boolean, yes: string, no: string): string {
  return `<span class="bp-check ${ready ? "ok" : ""}">${label} <b>${ready ? yes : no}</b></span>`;
}

function engineSection(s: BrainStatus): string {
  const ready = tr("就绪", "Ready");
  const granted = tr("已授权", "Granted");
  const needed = tr("未授权", "Not granted");
  const locked = s.running ? "disabled" : "";
  return `
    <div class="bp-line">
      <div>
        <h3>${tr("会话引擎", "Chat engine")}</h3>
        <p>${s.running ? tr("执行中，结束后可更新记忆或切换引擎。", "You can change settings and memories after this turn.")
          : !s.enabled ? tr("经典 CLI 每次请求单独运行。", "Classic CLI runs each request separately.")
          : s.hasThread ? tr("下次消息将接续当前上下文。", "Your next message will resume this thread.")
          : tr("下次发送时创建新上下文。", "A new thread will start on your next message.")}</p>
        ${s.enabled ? `<p>${tr("联网搜索默认开启，按需查询公开信息。", "Web search is on by default for public information.")}</p>` : ""}
      </div>
      <div class="bp-segments" role="group" aria-label="${tr("会话引擎", "Chat engine")}">
        <button data-bp="server" aria-pressed="${s.enabled}" ${locked}>App Server</button>
        <button data-bp="cli" aria-pressed="${!s.enabled}" ${locked}>${tr("经典 CLI", "Classic CLI")}</button>
      </div>
    </div>
    <div class="bp-checks">
      ${check("Codex", s.codexAvailable, ready, tr("未找到", "Missing"))}
      ${check(tr("电脑控制", "Computer control"), s.desktopEnabled, tr("已开启", "On"), tr("已关闭", "Off"))}
      ${check(tr("驱动", "Driver"), s.driverReady, ready, tr("未就绪", "Not ready"))}
      ${check(tr("辅助功能", "Accessibility"), s.accessibility, granted, needed)}
      ${check(tr("屏幕录制", "Screen recording"), s.screenRecording, granted, needed)}
    </div>
    ${!s.desktopEnabled || !s.accessibility || !s.screenRecording
      ? `<p>${tr("请在「设置 → 电脑控制」检查开关和系统权限。", "Review permissions in Settings → Computer control.")}</p>` : ""}
    <div class="bp-line bp-controls">
      <button data-bp="reset" ${!s.hasThread ? "disabled" : locked}>${tr("重置当前上下文", "Reset thread")}</button>
      ${s.paused ? `<button data-bp="resume">${tr("解除急停", "Resume control")}</button>` : ""}
      <button class="danger" data-bp="stop">${tr("紧急停止电脑控制", "Stop computer control")}</button>
    </div>`;
}

// The manager replaces #app on snapshot updates. Keep the dialog and its editor outside it.
export async function openBrainPanel(target: Target, onChanged: () => void): Promise<void> {
  if (document.querySelector("dialog.brain-panel[open]")) return;
  const dialog = document.createElement("dialog");
  dialog.className = "brain-panel";
  dialog.setAttribute("aria-labelledby", "brain-panel-heading");
  dialog.innerHTML = `
    <header>
      <h2 id="brain-panel-heading">${tr("主脑与记忆", "Brain & memory")}</h2>
      <span class="bp-name">${esc(target.name)}</span>
      <button data-bp="refresh">${tr("刷新", "Refresh")}</button>
      <button data-bp="close" aria-label="${tr("关闭", "Close")}" autofocus>×</button>
    </header>
    <div class="bp-content">
      <section class="bp-engine"></section>
      <section class="bp-memory"></section>
    </div>
    <footer role="status" aria-live="polite"></footer>`;
  document.body.append(dialog);
  const engine = dialog.querySelector<HTMLElement>(".bp-engine")!;
  const memory = dialog.querySelector<HTMLElement>(".bp-memory")!;
  const footer = dialog.querySelector<HTMLElement>("footer")!;
  const refresh = dialog.querySelector<HTMLButtonElement>('[data-bp="refresh"]')!;
  const { agentId, channelId, channelProvider, groupId } = target;
  const group = Boolean(groupId);
  let status: BrainStatus | undefined;
  let scope = "";
  let busy = false;
  let stopping = false;
  let timer: number | undefined;
  let editor: { original?: Memory; draft: string } | undefined;
  let pending: "reset" | "discard" | Memory | undefined;
  let query = "";

  function notice(message = "", error = false) {
    footer.classList.toggle("error", error);
    footer.textContent = message || tr(
      "记忆保存在本机，使用时会作为上下文发给模型。请勿保存密码或密钥。",
      "Memories stay on this device and are sent to the model when recalled. Avoid passwords and keys."
    );
  }

  function confirmBox(message: string, label: string): string {
    return `<div class="bp-confirm" role="alert">
      <p>${message}</p>
      <div class="bp-actions">
        <button data-bp="cancel">${tr("取消", "Cancel")}</button>
        <button class="danger" data-bp="confirm">${label}</button>
      </div>
    </div>`;
  }

  function drawEngine() {
    if (!status) return;
    engine.innerHTML = engineSection(status);
    engine.querySelector<HTMLButtonElement>('[data-bp="stop"]')!.disabled = stopping;
    if (pending === "reset") {
      engine.insertAdjacentHTML("beforeend", confirmBox(
        tr("断开当前 Codex 线程？保留聊天记录和手动记忆，下次仍可能引用近期消息。", "Disconnect this Codex thread? History and saved memories remain. Recent messages may still be included."),
        tr("确认重置", "Reset thread")
      ));
    }
    engine.querySelectorAll<HTMLButtonElement>('button:not([data-bp="stop"])').forEach(b => {
      b.disabled ||= busy || !!editor || (!!pending && !b.closest(".bp-confirm"));
    });
  }

  function drawMemories() {
    if (!status) return;
    const tabs = scopes(status, group);
    const selected = tabs.find(t => t.id === scope) ?? tabs[0];
    scope = selected.id;
    const records = status.memories.filter(m => m.scope === scope);
    const editing = !!editor || !!pending;
    const readOnly = editing || status.running;
    const when = new Intl.DateTimeFormat(getLanguage(), { year: "numeric", month: "short", day: "numeric" });
    const scroll = memory.querySelector(".bp-list")?.scrollTop ?? 0;
    const previousSearch = document.activeElement instanceof HTMLInputElement && memory.contains(document.activeElement);
    memory.innerHTML = `
      <div class="bp-line">
        <h3>${tr("长期记忆", "Long-term memory")} <small>${records.length} / 500</small></h3>
        <button class="primary" data-bp="add" ${readOnly || records.length >= 500 ? "disabled" : ""}>＋ ${tr("添加记忆", "Add memory")}</button>
      </div>
      ${tabs.length > 1 ? `<div class="bp-tabs" role="group" aria-label="${tr("记忆范围", "Memory scope")}">
        ${tabs.map((t, i) => `<button data-bp="scope" data-index="${i}" aria-pressed="${scope === t.id}" ${editing ? "disabled" : ""}>${t.name}</button>`).join("")}
      </div>` : ""}
      <p>${selected.hint}</p>
      ${editor ? `
        <form>
          <textarea rows="4" aria-label="${tr("记忆内容", "Memory text")}" placeholder="${tr("例如：回答时先说结论，使用简体中文。", "Example: Give the conclusion first.")}">${esc(editor.draft)}</textarea>
          <div class="bp-line">
            <small class="bp-count"></small>
            <div class="bp-actions">
              <button type="button" data-bp="cancel">${tr("取消", "Cancel")}</button>
              <button class="primary" type="submit">${tr("保存记忆", "Save memory")}</button>
            </div>
          </div>
        </form>
        ${pending === "discard" ? confirmBox(tr("放弃未保存的内容并关闭？", "Discard your draft and close?"), tr("放弃", "Discard")) : ""}
      ` : `
        ${records.length > 5 ? `<input type="search" placeholder="${tr("搜索记忆", "Search memories")}" aria-label="${tr("搜索记忆", "Search memories")}" value="${esc(query)}">` : ""}
        <div class="bp-list">
          ${records.map(m => `<article data-memory="${esc(m.id)}">
            <div class="bp-text">${esc(m.text)}</div>
            <div class="bp-line">
              <small>${when.format(m.updatedAtMs)}</small>
              <div class="bp-actions">
                <button data-bp="edit" ${readOnly ? "disabled" : ""}>${tr("编辑", "Edit")}</button>
                <button class="danger" data-bp="delete" ${readOnly ? "disabled" : ""}>${tr("删除", "Delete")}</button>
              </div>
            </div>
            ${typeof pending === "object" && pending.id === m.id
              ? confirmBox(tr("删除此记忆并断开相关线程？已有聊天记录将保留。", "Forget this memory and disconnect affected threads? Existing chat history remains."), tr("确认删除", "Delete")) : ""}
          </article>`).join("")}
          <p class="bp-empty">${records.length ? tr("没有匹配项", "No matches") : tr("暂无记忆。你可以添加偏好、项目约定或分工。", "Add a preference, project detail or responsibility to remember.")}</p>
        </div>`}`;
    const list = memory.querySelector<HTMLElement>(".bp-list");
    if (list) {
      const filter = () => {
        let count = 0;
        const term = query.trim().toLocaleLowerCase();
        list.querySelectorAll("article").forEach((row, i) => {
          row.hidden = !records[i].text.toLocaleLowerCase().includes(term);
          if (!row.hidden) count++;
        });
        list.querySelector<HTMLElement>(".bp-empty")!.hidden = count > 0;
      };
      const search = memory.querySelector("input");
      if (!search) query = "";
      else search.oninput = () => { query = search.value; filter(); };
      filter();
      list.scrollTop = scroll;
      if (previousSearch) search?.focus({ preventScroll: true });
    }
    const form = memory.querySelector("form");
    if (form && editor) {
      const text = form.querySelector("textarea")!;
      const count = form.querySelector<HTMLElement>(".bp-count")!;
      const submit = form.querySelector<HTMLButtonElement>('[type="submit"]')!;
      const input = () => {
        if (!editor) return;
        editor.draft = text.value;
        const length = Array.from(text.value.trim()).length;
        count.textContent = `${length} / 2,000`;
        submit.disabled = !!pending || length === 0 || length > 2000;
      };
      text.oninput = input;
      input();
      text.disabled = !!pending;
      if (!pending) {
        form.scrollIntoView({ block: "nearest" });
        text.focus({ preventScroll: true });
      }
      form.onsubmit = e => {
        e.preventDefault();
        if (editor && !busy && !submit.disabled) {
          void run({ action: "save", text: text.value, scope, memoryId: editor.original?.id });
        }
      };
    }
  }

  function draw() {
    drawEngine();
    drawMemories();
    refresh.disabled = busy || !!editor || !!pending;
    const confirm = dialog.querySelector<HTMLElement>(".bp-confirm");
    confirm?.scrollIntoView({ block: "nearest" });
    confirm?.querySelector("button")?.focus({ preventScroll: true });
  }

  async function run(action: Action) {
    if (!dialog.open || busy) return;
    clearTimeout(timer);
    busy = true;
    refresh.disabled = true;
    memory.inert = action.action !== "status";
    if (!status) notice(tr("正在读取主脑状态…", "Loading brain status…"));
    try {
      const data = await invoke<BrainStatus>("brain_control", {
        request: { agentId, channelProvider, channelId, groupId, ...action },
      });
      if (!dialog.open) return;
      status = data;
      if (action.action === "save") query = "";
      editor = undefined;
      pending = undefined;
      notice(action.action === "status" ? "" : tr("已更新", "Updated"));
      if (action.action === "engine") onChanged();
    } catch (error) {
      notice(String(error), true);
    } finally {
      busy = false;
      if (dialog.open) {
        memory.inert = false;
        draw();
        if (status?.running && !editor && !pending) timer = window.setTimeout(() => {
          if (!editor && !pending) void run({ action: "status" });
        }, 3000);
      }
    }
  }

  function requestClose() {
    if (memory.inert) return;
    if (editor && editor.draft !== (editor.original?.text ?? "")) {
      pending = "discard";
      draw();
      return;
    }
    dialog.close();
  }

  // A rerender can detach the focused button. Capture Escape even when the
  // browser temporarily puts focus back on body, before the manager handles it.
  const escape = (event: KeyboardEvent) => {
    if (!dialog.open || event.key !== "Escape" || document.querySelector("dialog.brain-confirm[open]")) return;
    event.stopPropagation();
    if (event.isComposing || event.keyCode === 229) return;
    event.preventDefault();
    if (pending) { pending = undefined; draw(); }
    else requestClose();
  };
  window.addEventListener("keydown", escape, true);
  dialog.onkeydown = event => event.stopPropagation();
  dialog.oncancel = event => { event.preventDefault(); requestClose(); };
  dialog.onclose = () => {
    window.removeEventListener("keydown", escape, true);
    clearTimeout(timer);
    dialog.remove();
  };
  dialog.onclick = async event => {
    event.stopPropagation();
    const button = (event.target as HTMLElement).closest<HTMLButtonElement>("button[data-bp]");
    const cmd = button?.dataset.bp;
    if (!button || !cmd || button.disabled) return;
    if (cmd === "resume") { await run({ action: "resume" }); return; }
    if (cmd === "close") { requestClose(); return; }
    if (cmd === "stop" && !stopping) {
      stopping = true;
      button.disabled = true;
      try {
        await invoke("stop_desktop_control");
        if (status) status.paused = true;
        draw();
        notice(tr("已请求紧急停止电脑控制", "Requested emergency stop for computer control."));
      } catch (error) {
        notice(String(error), true);
      } finally {
        stopping = false;
        const stopButton = engine.querySelector<HTMLButtonElement>('[data-bp="stop"]');
        if (stopButton) stopButton.disabled = false;
      }
      return;
    }
    if (busy) return;
    if (cmd === "refresh") { await run({ action: "status" }); return; }
    if (!status) return;
    if (cmd === "server" || cmd === "cli") {
      const enabled = cmd === "server";
      if (!status.running && enabled !== status.enabled) await run({ action: "engine", enabled });
      return;
    }
    notice();
    if (cmd === "cancel") {
      if (pending) pending = undefined;
      else editor = undefined;
    } else if (cmd === "confirm") {
      if (pending === "discard") dialog.close();
      else if (pending === "reset" && !status.running) await run({ action: "reset" });
      else if (typeof pending === "object") await run({ action: "delete", scope, memoryId: pending.id });
      return;
    } else if (cmd === "scope") {
      scope = scopes(status, group)[Number(button.dataset.index)].id;
      query = "";
      memory.querySelector(".bp-list")?.scrollTo(0, 0);
    } else if (cmd === "add") {
      if (status.running) return;
      editor = { draft: "" };
    } else if (cmd === "reset" && !status.running) {
      pending = "reset";
    } else {
      const id = button.closest<HTMLElement>("article")?.dataset.memory;
      const item = status.memories.find(m => m.scope === scope && m.id === id);
      if (!item) return;
      if (cmd === "edit") {
        editor = { original: item, draft: item.text };
        notice(tr("保存修改后，使用这条记忆的对话将开始新线程。", "Chats using this memory will start new threads after you save."));
      } else if (cmd === "delete") pending = item;
    }
    draw();
  };
  dialog.showModal();
  await run({ action: "status" });
}
