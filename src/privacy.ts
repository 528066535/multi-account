import { invoke } from "@tauri-apps/api/core";
import { escapeHtml } from "./i18n";

type Visit = { time: number; host: string; purpose: string };

export function privacyPanel(isMac: boolean): string {
  return `<section class="setting-field local-privacy">
    <div class="setting-field-head">
      <span class="modal-desc">本地隐私保护</span><span class="privacy-active">已启用</span>
    </div>
    <div class="modal-hint">已关闭使用统计、官方云同步、日志上报及公共翻译服务。${isMac ? "通过叠号按钮复制的 Cookie、密钥和同步配置仅保留 60 秒。复制新内容后不会误清。" : ""}</div>
    <div class="setting-field-head">
      <span class="modal-desc">本次运行的网络请求</span>
      <div class="privacy-actions">
        <button id="privacy-refresh" class="btn mini-test-btn" type="button">刷新</button>
        <button id="privacy-clear" class="btn mini-test-btn" type="button">清空</button>
      </div>
    </div>
    <div class="modal-hint">最近 300 条，退出后清空。仅记录应用请求、代理连接和网页导航的时间、主机与用途。包含连接尝试，不覆盖网页全部子资源或代理内核内部流量。</div>
    <div id="privacy-visits" class="privacy-visits" aria-live="polite">正在读取…</div>
  </section>`;
}

export function bindPrivacyPanel(): void {
  const list = document.querySelector<HTMLElement>("#privacy-visits");
  if (!list) return;
  let revision = 0;
  async function refresh(target: HTMLElement, clear: boolean) {
    const current = ++revision;
    try {
      const rows = await invoke<Visit[]>("local_network_history", {clear});
      if (!target.isConnected || revision !== current) return;
      target.innerHTML = rows.length ? rows.map(({time,host,purpose}) =>
        `<div class="privacy-visit"><time>${escapeHtml(new Date(time).toLocaleTimeString("zh-CN",{hour12:false}))}</time><code>${escapeHtml(host)}</code><span>${escapeHtml(purpose)}</span></div>`
      ).join("") : '<div class="modal-hint">暂无网络记录</div>';
    } catch {
      if (current === revision) target.textContent = "读取失败，请刷新重试";
    }
  }
  document.querySelector("#privacy-refresh")?.addEventListener("click",()=>void refresh(list,false));
  document.querySelector("#privacy-clear")?.addEventListener("click",()=>void refresh(list,true));
  void refresh(list,false);
}
