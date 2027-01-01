import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { escapeHtml as esc, t, tHtml } from "./i18n";
import type { ManagerSnapshot } from "./types";
import "./museFolders.css";

interface FolderStatus {
  uuid: string;
  folder: string;
  wide: boolean;
  phase: "connecting" | "connected" | "approval" | "local";
  detail: string;
  requests: number;
}
interface FolderState {
  sessions: FolderStatus[];
  workspaces: Record<string, string>;
}
interface FolderList {
  entries: Array<{ name: string; is_dir: boolean }>;
  truncated: boolean;
}

const icons = {
  folder: "M3 8V6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8ZM3 9h18",
  mac: "M4 4h16a1.5 1.5 0 0 1 1.5 1.5v10A1.5 1.5 0 0 1 20 17H4a1.5 1.5 0 0 1-1.5-1.5v-10A1.5 1.5 0 0 1 4 4ZM12 17v4m-4 0h8",
  choose: "M3 17V6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v3H7L3 19h15l4-8",
  clear: "M6 6l12 12M18 6 6 18",
  preview: "M8 6h13M8 12h13M8 18h13M3 6h.6M3 12h.6M3 18h.6",
  stop: "M12 3v9M6.5 5.5a9 9 0 1 0 11 0",
};
function icon(name: keyof typeof icons) {
  return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="${icons[name]}"/></svg>`;
}

let files: FolderState = { sessions: [], workspaces: {} };
let watching = false;
let expanded = "";
let busy = false;
let revision = 0;

async function refresh(render: () => void) {
  const request = ++revision;
  const data = await invoke<FolderState>("muse_folder", { action: "status", uuid: "" });
  if (request !== revision) return;
  files = data;
  render();
}

function currentFolder(uuid: string) {
  return files.sessions.find((s) => s.uuid === uuid);
}

function statusText(item: FolderStatus) {
  const phase = item.phase === "local" ? t("仅本机") : item.phase === "connecting" ? t("连接中") :
    item.phase === "approval" ? t("待确认") : t("只读已连接");
  const scope = item.wide ? t("所有文件夹") : t("仅工作区");
  return `${phase} · ${scope}`;
}

function item(uuid: string, action: string, glyph: keyof typeof icons, label: string) {
  return `<button type="button" role="menuitem" data-muse-folder="${action}" data-account="${esc(uuid)}" ${busy && action !== "stop" ? "disabled" : ""}>${icon(glyph)}${esc(label)}</button>`;
}

export function museFolderButton(uuid: string) {
  const path = files.workspaces[uuid];
  const session = currentFolder(uuid);
  const label = t("本机文件");
  const state = session ? statusText(session) : "";
  const title = [label, state, path].filter(Boolean).join(" · ");
  const open = expanded === uuid;
  const workspace = path
    ? `<span class="muse-menu-caption" title="${esc(path)}">${tHtml("工作区")} · ${esc(path.split("/").filter(Boolean).pop() || "/")}</span>`
    : "";
  const choices = session
    ? `<div class="muse-menu-status"><strong>${esc(state)}</strong>
         <span>${esc(session.detail)}${session.requests ? " · " + tHtml("已处理 {0} 次", session.requests) : ""}</span>
       </div>
       ${workspace}
       ${item(uuid, "preview", "preview", t("插入目录清单"))}
       ${item(uuid, "stop", "stop", t("断开连接"))}`
    : `${item(uuid, "connectAll", "mac", t("连接所有文件夹"))}
       ${path ? item(uuid, "connect", "folder", t("仅连接工作区")) : ""}
       <div class="muse-menu-divider" role="separator"></div>
       ${workspace}
       ${item(uuid, "choose", "choose", path ? t("更换工作区…") : t("设置工作区…"))}
       ${path ? item(uuid, "forget", "clear", t("清除工作区")) : ""}`;

  return `<div class="muse-files">
    <button class="btn direct-attach-btn muse-folder-tool" data-muse-folder="toggle" data-account="${esc(uuid)}"
      ${session ? `data-phase="${session.phase}"` : ""} type="button" title="${esc(title)}"
      aria-label="${esc([label, state].filter(Boolean).join(" · "))}" aria-haspopup="menu" aria-expanded="${open}">
      ${icon("folder")}
    </button>
    <div class="muse-files-menu" role="menu" aria-label="${esc(label)}" ${open ? "" : "hidden"}>${choices}</div>
  </div>`;
}

export function museFolderSettings(state: ManagerSnapshot) {
  if (state.platform !== "macos") return "";
  const rows = state.accounts.filter(a => a.providerId === "muse").map(a => {
    const session = currentFolder(a.uuid);
    const path = files.workspaces[a.uuid];
    if (!path && !session) return "";
    const info = session ? [statusText(session), session.detail].join(" · ") : path;
    return `<div class="muse-folder-row">
      <strong>${esc(a.alias || "Muse")}</strong>
      <span title="${esc(path || session?.folder || "")}">${esc(info || "")}</span>
      <button type="button" class="mini-link-btn" data-muse-folder="${session ? "stop" : "forget"}" data-account="${esc(a.uuid)}">
        ${session ? tHtml("断开连接") : tHtml("清除工作区")}
      </button>
    </div>`;
  });
  return `<section class="muse-folder-settings">
    <strong>${tHtml("Muse 本机文件")}</strong>
    <div class="modal-desc">${tHtml("在协议单聊中点文件夹图标即可连接所有文件夹。工作区可选，每个账号单独记住默认目录。")}</div>
    ${rows.join("")}
  </section>`;
}

// Showing or hiding this menu must not replace the composer or move the caret.
function setMenu(root: HTMLElement, open: boolean) {
  const trigger = root.querySelector<HTMLButtonElement>(".muse-folder-tool")!;
  const menu = root.querySelector<HTMLElement>(".muse-files-menu")!;
  expanded = open ? trigger.dataset.account || "" : "";
  trigger.setAttribute("aria-expanded", String(open));
  menu.hidden = !open;
}

function closeMenu() {
  if (!expanded) return;
  const root = document.querySelector<HTMLElement>(".muse-files");
  if (root) setMenu(root, false);
  expanded = "";
}

function bindMenu(root: HTMLElement) {
  const trigger = root.querySelector<HTMLButtonElement>(".muse-folder-tool")!;
  if (expanded !== trigger.dataset.account) expanded = "";
  root.onkeydown = (event) => {
    const options = Array.from(root.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:enabled'));
    if (!options.length || !["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    if (!expanded && !event.key.startsWith("Arrow")) return;
    event.preventDefault();
    event.stopPropagation();
    const index = options.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? options.length - 1 :
      event.key === "ArrowUp" ? (index <= 0 ? options.length - 1 : index - 1) : (index + 1) % options.length;
    setMenu(root, true);
    options[next].focus({ preventScroll: true });
  };
}

export function bindMuseFolders(
  state: ManagerSnapshot,
  render: () => void,
  notice: (s: string) => void,
  settings: () => void,
  insert: (uuid: string, text: string) => void,
) {
  if (state.platform !== "macos") return;
  const error = (err: unknown) => notice(String(err));
  if (!watching) {
    watching = true;
    const dismissOutside = (e: Event) => {
      if (expanded && e.target instanceof Element && !e.target.closest(".muse-files")) closeMenu();
    };
    document.addEventListener("pointerdown", dismissOutside, true);
    document.addEventListener("focusin", dismissOutside, true);
    document.addEventListener("keydown", (e) => {
      if (e.key !== "Escape" || !expanded) return;
      e.preventDefault();
      e.stopPropagation();
      closeMenu();
      document.querySelector<HTMLButtonElement>(".muse-folder-tool")?.focus({ preventScroll: true });
    }, true);
    void listen("muse-folder-changed", () => { void refresh(render).catch(error); })
      .then(() => refresh(render)).catch(error);
  }
  const root = document.querySelector<HTMLElement>(".muse-files");
  if (root) bindMenu(root);
  else expanded = "";
  document.querySelectorAll<HTMLButtonElement>("[data-muse-folder]").forEach((btn) => {
    btn.onclick = async (e) => {
      const action = btn.dataset.museFolder;
      const uuid = btn.dataset.account;
      if (!uuid || !action) return;
      if (action === "toggle" && root) {
        setMenu(root, expanded !== uuid);
        if (expanded && e.detail === 0) root.querySelector<HTMLButtonElement>('[role="menuitem"]:enabled')?.focus();
        return;
      }
      if (action !== "choose" && action !== "forget") closeMenu();
      if (["choose", "connect", "connectAll"].includes(action) && !state.settings.computerUse?.enabled) {
        closeMenu();
        settings();
        return;
      }
      if (busy && action !== "stop") return;
      busy = true;
      btn.disabled = true;
      try {
        const data = await invoke<FolderList | null>("muse_folder", { action, uuid });
        if (action === "preview" && data) {
          const folder = currentFolder(uuid);
          if (!folder) return;
          const names = data.entries.map((entry) => "• " + entry.name + (entry.is_dir ? "/" : ""));
          if (!names.length) return notice(t("这个文件夹中没有可列出的项目"));
          if (data.truncated) names.push(t("（清单已截断）"));
          busy = false;
          insert(uuid, [t("本机文件夹「{0}」的目录清单（仅文件名）", folder.folder), ...names].join("\n"));
          notice(t("目录清单已放入草稿，尚未发送"));
        }
      } catch (e) {
        error(e);
      } finally {
        busy = false;
        if (btn.isConnected) btn.disabled = false;
        if (action !== "preview") void refresh(render).catch(error);
      }
    };
  });
}
