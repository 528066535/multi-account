import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getLanguage } from "./i18n";
import "./brainApprovals.css";

interface Request {
  id: string;
  name: string;
  title: string;
  detail: string;
  allowTurn: boolean;
  muse?: boolean;
}

// This dialog is intentionally independent of the conversation DOM. Streaming a
// response, switching topics, or refreshing the sidebar must not grant consent.
export async function bindBrainApprovals(syncOverlay: () => void): Promise<void> {
  const queue = new Map<string, Request>();
  let visible: HTMLDialogElement | undefined;
  const tr = (zh: string, en: string) => getLanguage() === "en" ? en : zh;

  function showNext(): void {
    if (visible || !queue.size) return;
    const request = queue.values().next().value!;
    const dialog = document.createElement("dialog");
    visible = dialog;
    dialog.className = "brain-confirm";
    dialog.dataset.requestId = request.id;
    dialog.setAttribute("aria-labelledby", "brain-confirm-title");
    dialog.innerHTML = `
      <header></header>
      <h2 id="brain-confirm-title"></h2>
      <pre></pre>
      <p></p>
      <footer>
        <button type="button" data-verdict="deny" autofocus>${tr("拒绝", "Deny")}</button>
        ${request.allowTurn ? `<button type="button" data-verdict="turn">${tr("本轮同类操作", "Same action this turn")}</button>` : ""}
        <button type="button" class="accept" data-verdict="once">${tr("仅允许一次", "Allow once")}</button>
      </footer>`;
    dialog.querySelector("header")!.textContent = (request.muse ? tr("Muse 后台操作", "Muse window control") : tr("主脑请求确认", "Approval requested")) + " · " + request.name;
    dialog.querySelector("h2")!.textContent = request.title;
    dialog.querySelector("pre")!.textContent = request.detail;
    dialog.querySelector("p")!.textContent = request.muse && request.title === "Muse 本机文件操作"
      ? tr("请核对文件路径和修改内容。操作结果会回传给此 Muse。", "Review the file path and changes. This Muse will receive the result.")
      : request.muse
      ? tr("操作结果可能包含窗口标题、控件文字或截图，会回传给此 Muse。请核对目标与内容。", "This Muse may receive window titles, text or screenshots. Check the target and content first.")
      : request.allowTurn
      ? tr("操作结果可能包含窗口文字或截图，将交给当前 Codex 模型。本轮授权仅适用于同一目标和操作类型。",
           "The current Codex model may receive window text or screenshots. A turn grant covers only this target and action type.")
      : tr("请核对目标与内容。仅在你发起了这项任务并同意传递相应内容时允许。",
           "Check the target and content. Only allow actions you requested and data you intend to share.");

    function decide(decision: string) {
      if (visible !== dialog || !queue.has(request.id)) return;
      queue.delete(request.id);
      void invoke("brain_control", { request: { action: "decide", id: request.id, decision } })
        .catch(() => { /* cancellation and timeout both revoke the request */ });
      dialog.close();
    }
    dialog.oncancel = ev => { ev.preventDefault(); decide("deny"); };
    dialog.onkeydown = ev => ev.stopPropagation();
    dialog.onclick = ev => {
      ev.stopPropagation();
      const button = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-verdict]");
      if (button && ev.isTrusted) decide(button.dataset.verdict || "deny");
    };
    dialog.onclose = () => {
      dialog.remove();
      visible = undefined;
      showNext();
      syncOverlay();
    };
    document.body.append(dialog);
    dialog.showModal();
    syncOverlay();
  }

  await listen<string>("brain-approval-ended", ({ payload }) => {
    queue.delete(payload);
    if (visible?.dataset.requestId === payload) visible.close();
  });
  await listen<Request>("brain-approval", ({ payload }) => {
    queue.set(payload.id, payload);
    showNext();
  });
}
