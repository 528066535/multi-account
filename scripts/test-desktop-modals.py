"""Run after npm run build with Python Playwright + WebKit. Uses no accounts or real network."""

import os
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright

DIST = Path(__file__).resolve().parents[1] / 'dist'
BOOT = """
const pending = new Promise(() => {});
window.commands = [];
window.__TAURI_INTERNALS__ = {
  transformCallback: () => 1,
  convertFileSrc: path => path,
  invoke: async (cmd, args) => {
    window.commands.push(cmd);
    if (cmd === 'get_manager_state') return {
      platform: 'macos', stateVersion: 1, selectedProviderId: 'muse',
      providers: [{id:'muse', name:'Muse', shortName:'Muse', enabled:true,
                   entryUrl:'https://example.com/'}],
      accounts: window.stubMuse ? [window.stubMuse] : [],
      activeAccount: window.stubMuse || null, switchingAccount:null, warmAccounts:[],
      pendingCleanup:[], conflicts:[], groupChats:[], proxyPools:[], externalAgents:[],
      settings: {uiZoomPercent:100, globalShortcut:'', webdav:{}, mcpServers:[],
                 imChannels:[], relayProxy:{}, computerUse:{enabled:!!window.stubMuse}, browserBridge:{},
                 localMcp:{}, localGateway:{}}
    };
    if (cmd === 'set_modal_active' && !args.active && window.suspend) return pending;
    if (cmd === 'check_desktop_control_permissions' && window.suspend) return pending;
    if (cmd === 'local_network_history' || cmd === 'get_im_channel_statuses') return [];
    if (cmd === 'muse_folder') {
      (window.folderActions ||= []).push(args.action);
      if (args.action === 'status') {
        if (window.stubMuse && window.autoConnect !== false && !window.paused && !(window.folders || []).length) {
          window.folders = [{uuid:window.stubMuse.uuid, folder:'demo', phase:'connected',
                             detail:'离线测试', remembered:true, wide:true, requests:0}];
        }
        return {workspaces:window.workspaces || {}, sessions:window.folders || []};
      }
      if (args.uuid !== window.stubMuse.uuid) throw Error('Unexpected Muse account');
      if (args.action === 'choose') window.workspaces = {[args.uuid]:'/tmp/demo'};
      if (args.action === 'forget') window.workspaces = {};
      if (args.action === 'resume' || args.action === 'connect' || args.action === 'connectAll') {
        window.paused = false;
        window.folders = [{uuid:args.uuid, folder:'demo', phase:'connected',
                           detail:'离线测试', remembered:true, wide:true, requests:0}];
      }
      if (args.action === 'preview') return {entries: [{name:'试验.txt', is_dir:false}]};
      if (args.action === 'stop') {
        window.paused = true;
        window.folders = [{uuid:args.uuid, folder:'demo', phase:'local',
                           detail:'已暂停', remembered:true, wide:true, requests:0}];
      }
      return null;
    }
    if (cmd === 'plugin:event|listen') return 1;
    return null;
  }
};
window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {unregisterListener: () => {}};
const raf = requestAnimationFrame.bind(window);
window.requestAnimationFrame = cb => window.suspend ? 0 : raf(cb);
window.addEventListener('unhandledrejection', e => { window.rejected = String(e.reason); });
"""
CHECKS = {
    'get_browser_bridge_status', 'get_im_channel_statuses', 'get_local_mcp_status',
    'check_desktop_control_permissions', 'get_desktop_queue_status'
}


def intercept(route):
    url = urlsplit(route.request.url)
    path = (DIST / (url.path.strip('/') or 'index.html')).resolve()
    if url.netloc == 'ui.test' and DIST in path.parents and path.is_file():
        route.fulfill(path=path)
    else:
        route.abort()


def test_dialogs(page):
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.route('**/*', intercept)
    page.add_init_script(BOOT)
    page.goto('http://ui.test/')
    page.click('#settings-btn')
    page.wait_for_timeout(200)
    assert not CHECKS.intersection(page.evaluate('window.commands'))
    tabs = page.locator('[data-settings-tab]').evaluate_all('els => els.map(e => e.dataset.settingsTab)')
    assert {'computer', 'mcp', 'integrations', 'network'}.issubset(tabs)
    for tab in tabs:
        selector = f'[data-settings-tab="{tab}"]'
        page.click(selector)
        page.wait_for_timeout(160)
        assert page.get_attribute(selector, 'aria-selected') == 'true'
        assert page.locator('.settings-tab-body').inner_text().strip()
    assert CHECKS.issubset(page.evaluate('window.commands'))
    page.click('#settings-close-x-btn')
    page.wait_for_selector('.inline-modal', state='detached')
    # DOM clicks intentionally bypass Playwright's own frame-based actionability wait.
    page.evaluate("""async () => {
      window.suspend = true;
      const click = sel => document.querySelector(sel).click();
      for (let i=0; i<20; i++) {
        click('#settings-btn');
        const panel = document.querySelector('.settings-shell');
        if (!panel.offsetWidth || Number(getComputedStyle(panel).opacity) < 0.9)
          throw Error('Settings not visible without animation frames');
        if (i % 3 === 0) {
          click('[data-settings-tab=network]');
          click('#settings-open-proxy-pool-btn');
          if (!document.querySelector('#pool-sub-url-input')) throw Error('Missing subscription input');
        }
        if (i === 1) {
          click('[data-settings-tab=computer]');
          await new Promise(r => setTimeout(r, 150));
        }
        click('#modal-cancel-btn');
        if (document.querySelector('.inline-modal')) throw Error('Stuck overlay on cycle ' + i);
        await new Promise(r => setTimeout(r, 5));
      }
      window.suspend = false;
    }""")
    page.click('[data-desktop-quick-add=muse]')
    page.fill('#modal-alias-input', 'fixture')
    page.keyboard.press('Escape')
    page.wait_for_selector('.inline-modal', state='detached')
    page.click('#settings-btn')
    page.wait_for_timeout(1350)
    assert page.locator('#settings-close-x-btn').is_enabled()
    page.click('#settings-close-x-btn')
    page.wait_for_selector('.inline-modal', state='detached')
    assert not page.evaluate('window.rejected || null')
    assert not errors, errors
    print(f'OK: {len(tabs)} settings tabs, stalled frames and IPC, 20 cycles, account dialog and Escape')


def test_web_default_folder(page):
    page.route('**/*', intercept)
    page.add_init_script(BOOT + """
      window.stubMuse = {providerId:'muse', uuid:'mock-web', alias:'Demo',
                         authState:'authenticated', lightweightChat:false, createdAtMs:1};
    """)
    page.goto('http://ui.test/')
    page.click('#settings-btn')
    page.click('[data-settings-tab=computer]')
    row = page.locator('.muse-folder-row').filter(has_text='Demo')
    row.locator('[data-muse-folder=choose]').click()
    row.locator('span[title^="/tmp/demo"]').wait_for()
    assert not page.evaluate("window.folderActions.some(x=>['connect','connectAll'].includes(x))")
    row.locator('[data-muse-folder=forget]').click()
    row.locator('span[title^="/tmp/demo"]').wait_for(state='detached')
    assert not page.evaluate("window.commands.includes('send_direct_message') || window.rejected")
    print('OK: web account default folder can be selected and cleared independently')


def test_muse_folder(page):
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.route('**/*', intercept)
    page.add_init_script(BOOT + """
      window.stubMuse = {providerId:'muse', uuid:'mock-muse', alias:'Demo',
                         authState:'authenticated', lightweightChat:true, createdAtMs:1};
    """)
    page.goto('http://ui.test/')
    trigger = page.locator('[data-muse-folder=toggle]')
    menu = page.locator('.muse-files-menu')
    trigger.wait_for(timeout=6000)
    assert not trigger.inner_text().strip()
    assert not menu.is_visible()
    attachment = page.locator('#direct-attach-btn').bounding_box()
    initial = trigger.bounding_box()
    assert initial['width'] == attachment['width'] and initial['height'] == attachment['height']
    entry = page.locator('#cue-direct-input')
    entry.fill('保留原草稿')
    bottom = entry.bounding_box()['y']
    page.wait_for_selector('.muse-folder-tool[data-phase=connected]')
    trigger.click()
    assert menu.is_visible() and page.locator('[data-muse-folder=stop]').is_visible()
    assert not page.locator('[data-muse-folder=connect], [data-muse-folder=connectAll]').count()
    assert entry.bounding_box()['y'] == bottom
    assert menu.bounding_box()['y'] + menu.bounding_box()['height'] <= trigger.bounding_box()['y']
    entry.click()
    assert not menu.is_visible()
    trigger.focus()
    page.keyboard.press('ArrowDown')
    assert page.evaluate("document.activeElement.dataset.museFolder") == 'choose'
    page.keyboard.press('ArrowDown')
    assert page.evaluate("document.activeElement.dataset.museFolder") == 'preview'
    page.keyboard.press('Escape')
    assert not menu.is_visible()
    assert page.evaluate("document.activeElement.dataset.museFolder") == 'toggle'

    def pause():
        trigger.click()
        page.click('[data-muse-folder=stop]')
        page.wait_for_selector('.muse-folder-tool[data-phase=local]')
        assert not menu.is_visible()

    trigger.click()
    assert page.locator('.muse-menu-status').inner_text().find('离线测试') >= 0
    page.click('[data-muse-folder=preview]')
    page.wait_for_function("document.querySelector('#cue-direct-input').value.includes('试验.txt')", timeout=3000)
    assert page.input_value('#cue-direct-input').startswith('保留原草稿')
    assert not menu.is_visible()
    pause()

    trigger.click()
    page.click('[data-muse-folder=choose]')
    page.wait_for_selector('.muse-menu-caption[title="/tmp/demo"]', timeout=4000)
    if not menu.is_visible():
        trigger.click()
    assert menu.locator('.muse-menu-caption[title]').get_attribute('title') == '/tmp/demo'
    assert any(label in trigger.get_attribute('title') for label in ['默认文件夹已设置', 'Default folder set', '已暂停', 'Paused'])
    assert any(label in menu.inner_text() for label in ['新建、编辑', 'create, edit'])
    assert not page.evaluate("window.folderActions.includes('connect')")
    assert menu.locator('[role="menuitem"]').first.get_attribute('data-muse-folder') == 'choose'
    assert not trigger.inner_text().strip() and trigger.bounding_box()['width'] == initial['width']
    page.click('[data-muse-folder=resume]')
    page.wait_for_selector('.muse-folder-tool[data-phase=connected]')
    assert not menu.is_visible()
    assert any(label in trigger.get_attribute('title') for label in ['本机文件已连接', 'Local files connected'])
    trigger.click()
    assert any(label in menu.inner_text() for label in ['电脑控制开启后自动连接', 'Connects automatically while computer control is on'])
    assert any(label in menu.inner_text() for label in ['新建、编辑', 'create, edit'])
    assert any(label in menu.inner_text() for label in ['暂停本机文件', 'Pause local files'])
    trigger.click()
    pause()
    trigger.click()
    page.click('[data-muse-folder=forget]')
    page.wait_for_selector('.muse-menu-caption[title]', state='detached')
    assert not menu.locator('.muse-menu-caption[title]').count()
    assert not page.evaluate("window.commands.includes('send_direct_message') || window.rejected")
    assert not errors, errors
    print('OK: compact menu, keyboard, dismissal, fixed layout, auto-connect and optional workspace')


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.webkit.launch(executable_path=os.getenv('WEBKIT_EXECUTABLE'))
        try:
            test_dialogs(browser.new_page(viewport={'width':1152, 'height':760}))
            test_web_default_folder(browser.new_page(viewport={'width':1152, 'height':760}))
            test_muse_folder(browser.new_page(viewport={'width':1152, 'height':760}))
        finally:
            browser.close()
