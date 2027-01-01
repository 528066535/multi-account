import { t } from "./i18n";

type Field = HTMLSelectElement | HTMLInputElement;

type MenuState = { query: string; highlighted?: string };
let current: { field: Field; close: () => void; state: () => MenuState } | undefined;

// Keep the original controls as the source of truth for values, labels and form events.
// Mount the menu outside scrolling cards, but within the app's theme and render lifecycle.
function openMenu(field: Field, options: HTMLOptionElement[], initial: MenuState): void {
  current?.close();
  if (!field.isConnected || field.matches(":disabled") || !options.length) return;

  const select = field instanceof HTMLSelectElement ? field : null;
  const controller = new AbortController();
  const { signal } = controller;
  const popup = document.createElement("div");
  popup.className = "choice-popup";
  const list = document.createElement("div");
  list.id = "choice-list";
  list.className = "choice-list";
  list.setAttribute("role", "listbox");
  const caption = field.labels?.[0];
  const label = field.getAttribute("aria-label") || caption?.querySelector(".setting-label")?.textContent
    || (caption?.htmlFor && caption.firstChild?.textContent?.trim()) || field.title;
  if (label) list.setAttribute("aria-label", label);

  const search = select && options.length > 10 ? document.createElement("input") : null;
  if (search) {
    search.type = "search";
    search.value = initial.query;
    search.className = "choice-search";
    search.placeholder = t("搜索选项");
    search.setAttribute("aria-label", search.placeholder);
    search.setAttribute("role", "combobox");
    search.setAttribute("aria-autocomplete", "list");
    search.autocomplete = "off";
    popup.append(search);
  }
  const empty = document.createElement("div");
  empty.className = "choice-empty";
  empty.textContent = t("没有匹配项");
  empty.setAttribute("role", "status");
  popup.append(list, empty);

  const selected = select?.selectedOptions[0];
  const rows = options.map((option, index) => {
    const row = document.createElement("div");
    row.id = `choice-item-${index}`;
    row.className = "choice-item";
    row.dataset.index = String(index);
    row.setAttribute("role", "option");
    row.setAttribute("aria-selected", String(select ? option === selected : field.value === option.value));
    row.setAttribute("aria-disabled", String(option.matches(":disabled")));
    row.textContent = option.label || option.value;
    if (option.lang) row.lang = option.lang;
    list.append(row);
    return row;
  });

  let active = -1;
  const focus = search ?? field;
  function highlight(index: number, scroll = true): void {
    rows[active]?.classList.remove("is-current");
    active = index;
    if (index < 0) {
      focus.removeAttribute("aria-activedescendant");
      return;
    }
    const row = rows[index];
    row.classList.add("is-current");
    focus.setAttribute("aria-activedescendant", row.id);
    if (scroll) row.scrollIntoView({ block: "nearest" });
  }

  function placeMenu(): void {
    const box = field.getBoundingClientRect();
    const margin = 8;
    const gap = 5;
    // A separate native webview can cover anything beyond the sidebar.
    const column = field.closest(".wx-middle-col");
    const rightEdge = column && document.querySelector(".wx-stage-webview")
      ? column.getBoundingClientRect().right : window.innerWidth;
    const below = window.innerHeight - box.bottom - gap - margin;
    const above = box.top - gap - margin;
    const limit = rightEdge - 2 * margin;
    popup.style.minWidth = `${Math.min(limit, Math.max(box.width, 164))}px`;
    popup.style.maxWidth = `${Math.min(limit, box.width >= 240 ? box.width : 340)}px`;

    // Keep the search field next to its trigger and the menu stationary while filtering.
    const width = popup.getBoundingClientRect().width;
    const left = Math.min(box.left, rightEdge - width - margin);
    popup.style.width = `${width}px`;
    popup.style.left = `${Math.max(margin, left)}px`;
    const frameHeight = popup.offsetHeight - list.offsetHeight;
    const rowHeight = rows[0].offsetHeight || 34;
    const desired = frameHeight + Math.min(list.scrollHeight, 8 * rowHeight);
    const up = below < desired && above > below;
    const space = Math.max(0, up ? above : below);
    const wholeRows = Math.floor((space - frameHeight) / rowHeight);
    const maxHeight = wholeRows > 0 ? frameHeight + Math.min(wholeRows, 8) * rowHeight : space;
    popup.style.maxHeight = `${maxHeight}px`;
    if (up) {
      popup.classList.add("opens-up");
      popup.style.bottom = `${window.innerHeight - box.top + gap}px`;
    } else {
      popup.style.top = `${box.bottom + gap}px`;
    }
  }

  const enabled = (i: number) => !rows[i].hidden && !options[i].matches(":disabled");
  let query = initial.query;
  function filter(value: string): void {
    query = value;
    const term = value.trim().toLocaleLowerCase();
    rows.forEach((row) => { row.hidden = !row.textContent?.toLocaleLowerCase().includes(term); });
    empty.hidden = rows.some(row => !row.hidden);
    const index = selected ? options.indexOf(selected) : -1;
    const first = index >= 0 && enabled(index) ? index : rows.findIndex((_, i) => enabled(i));
    highlight(select ? first : -1);
  }

  function close(): void {
    controller.abort();
    current = undefined;
    field.setAttribute("aria-expanded", "false");
    field.removeAttribute("aria-controls");
    field.removeAttribute("aria-activedescendant");
    popup.remove();
  }

  function choose(i: number): void {
    if (i < 0 || !enabled(i) || !field.isConnected || field.matches(":disabled")) return;
    const option = options[i];
    const changed = select ? select.selectedIndex !== option.index : field.value !== option.value;
    close();
    field.focus({ preventScroll: true });
    if (!changed) return;
    if (select) select.selectedIndex = option.index;
    else field.value = option.value;
    field.dispatchEvent(new Event("input", { bubbles: true }));
    field.dispatchEvent(new Event("change", { bubbles: true }));
    // Some changes synchronously replace the panel (for example choosing a proxy pool).
    if (!field.isConnected && field.id && document.activeElement === document.body) {
      document.getElementById(field.id)?.focus({ preventScroll: true });
    }
  }

  current = { field, close, state: () => ({ query, highlighted: options[active]?.value }) };
  for (const control of search ? [field, search] : [field]) {
    control.setAttribute("aria-expanded", "true");
    control.setAttribute("aria-controls", list.id);
  }
  empty.hidden = true;
  (field.closest(".inline-modal") ?? document.body).append(popup);
  placeMenu();
  filter(query);
  const restore = options.findIndex(option => option.value === initial.highlighted);
  if (restore >= 0 && enabled(restore)) highlight(restore);
  focus.focus({ preventScroll: true });

  function optionIndex(event: MouseEvent): number {
    return event.target instanceof HTMLElement && event.target.dataset.index !== undefined
      ? Number(event.target.dataset.index) : -1;
  }
  list.addEventListener("mousedown", event => event.preventDefault());
  list.addEventListener("mousemove", event => {
    const i = optionIndex(event);
    if (i >= 0 && i !== active && enabled(i)) highlight(i, false);
  });
  list.addEventListener("click", event => choose(optionIndex(event)));
  popup.addEventListener("click", event => event.stopPropagation());
  search?.addEventListener("input", () => filter(search.value));

  let prefix = "";
  let lastKey = 0;
  window.addEventListener("keydown", event => {
    if (event.isComposing || event.keyCode === 229) {
      event.stopPropagation();
      return;
    }
    const key = event.key;
    if (key === "Tab") {
      close();
      field.focus({ preventScroll: true });
      return;
    }
    if (event.ctrlKey || event.metaKey) return;
    const typed = select && !search && key.length === 1 && key !== " ";
    if (!typed && !["Escape", "Enter", "ArrowUp", "ArrowDown"].includes(key) &&
        !(select && !search && ["Home", "End", " "].includes(key))) return;
    if (!select && key === "Enter" && active < 0) {
      close();
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (key === "Escape" || (event.altKey && key === "ArrowUp")) {
      close();
      field.focus({ preventScroll: true });
    } else if (key === "Enter" || key === " ") {
      choose(active);
    } else if (typed) {
      prefix = (event.timeStamp - lastKey < 700 ? prefix : "") + key.toLocaleLowerCase();
      lastKey = event.timeStamp;
      const i = rows.findIndex((row, n) => enabled(n) && row.textContent?.toLocaleLowerCase().startsWith(prefix));
      if (i >= 0) highlight(i);
    } else {
      const step = key === "ArrowUp" || key === "End" ? -1 : 1;
      let i = key === "Home" ? -1 : key === "End" || (active < 0 && step < 0) ? rows.length : active;
      for (i += step; i >= 0 && i < rows.length; i += step) {
        if (enabled(i)) { highlight(i); break; }
      }
    }
  }, { capture: true, signal });

  const dismissOutside = (event: Event) => {
    if (event.target !== field && !popup.contains(event.target as Node)) close();
  };
  document.addEventListener("pointerdown", dismissOutside, { capture: true, signal });
  document.addEventListener("focusin", dismissOutside, { capture: true, signal });
  const anchor = field.getBoundingClientRect();
  document.addEventListener("scroll", event => {
    if (popup.contains(event.target as Node)) return;
    const box = field.getBoundingClientRect();
    if (box.top !== anchor.top || box.left !== anchor.left) close();
  }, { capture: true, signal });
  window.addEventListener("blur", close, { signal });
  window.addEventListener("resize", close, { signal });
}

// Called after the manager replaces its DOM. Touch devices keep their system picker.
export function bindDesktopDropdowns(root: HTMLElement): void {
  // Snapshot updates rebuild the manager, including a select that may be open.
  const previous = current;
  const state = previous?.state();
  previous?.close();
  const controls = root.querySelectorAll<Field>(".wx-desktop select, .wx-desktop input[list]");
  for (const field of controls) {
    if (field instanceof HTMLSelectElement && (field.multiple || field.size > 1)) continue;
    const source = field instanceof HTMLSelectElement ? field : field.list;
    if (!source || !source.options.length || field instanceof HTMLInputElement && field.readOnly) continue;
    const show = (initial: MenuState = { query: "" }) =>
      openMenu(field, Array.from(source.options).filter(o => !o.hidden), initial);
    field.setAttribute("aria-expanded", "false");
    if (field instanceof HTMLInputElement) {
      field.removeAttribute("list");
      field.setAttribute("role", "combobox");
      field.setAttribute("aria-autocomplete", "list");
      field.addEventListener("click", () => show());
      field.addEventListener("compositionend", () => show({ query: field.value }));
      field.addEventListener("input", event => {
        if (event.isTrusted && !(event instanceof InputEvent && event.isComposing)) show({ query: field.value });
      });
    } else {
      field.addEventListener("mousedown", event => {
        if (event.button !== 0) return;
        event.preventDefault();
        if (current?.field === field) current.close();
        else show();
      });
      field.addEventListener("click", event => {
        event.preventDefault();
        if (event.detail === 0) show();
      });
    }
    if (state && field.id && previous?.field.id === field.id && field.getClientRects().length) show(state);
    field.addEventListener("keydown", event => {
      if (!(event instanceof KeyboardEvent) || event.isComposing) return;
      if (!["ArrowUp", "ArrowDown"].includes(event.key) &&
          !(field instanceof HTMLSelectElement && ["Enter", " "].includes(event.key))) return;
      event.preventDefault();
      event.stopPropagation();
      show();
    });
  }
}
