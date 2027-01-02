"""Exercise the embedded Muse bridge against local, synthetic pages. No model calls."""
import json
import os
from pathlib import Path
import sys

from playwright.sync_api import expect, sync_playwright

src = Path(__file__).resolve().parents[1] / "src-tauri/src"


def web_bridge():
    # This raw Rust format string is the exact injected script. Replace only
    # the transport to record requests locally instead of invoking macOS.
    rust = (src / "desktop_tools.rs").read_text().split("pub fn build_webview_desktop_bridge_js(", 1)[1]
    template = rust.split('r#"', 1)[1].split('"#,', 1)[0]
    js = template.format(hosts_json='[{"id":"__local__"}]', desktop_flag="true",
                         protocol_json='"normal"', window_hint=json.dumps('[叠号 · Mac 后台窗口控制]\n测试'))
    assert js.count("window.location.href = url;") == 1
    return js.replace("window.location.href = url;",
                      "window.requests.push({requestId,rawJson,task:new URL(url).searchParams.has('windowTask')});")


def run(browser):
    page = browser.new_page(locale="zh-CN")
    page.set_default_timeout(20000)
    page.route("**/*", lambda route: route.fulfill(content_type="text/html", body="""
      <main></main><form><textarea></textarea><button style="height:32px" type="submit" onclick="event.preventDefault();window.sent++">发送</button></form>
      <script>window.sent=0;window.requests=[]</script>
    """))
    page.add_init_script(web_bridge())
    page.goto("https://example.test/")
    badge = page.locator('[data-dh-pill="window"]')
    expect(badge).to_have_count(0)
    page.goto("https://muse.ai/chat/test")
    expect(badge).to_have_count(1)
    box = page.locator("textarea")
    box.fill("查计算器")
    badge.click()
    badge.click()
    assert box.input_value().endswith("查计算器")
    assert box.input_value().count("[叠号 · Mac 后台窗口控制]") == 1
    assert page.evaluate("sent") == 0
    box.fill("")
    # Existing replies are never auto-executed on page load.
    page.wait_for_timeout(2600)

    def request(n):
        page.evaluate("""n => {
          const pre=document.createElement('pre');
          pre.dataset.messageId='id'+n;
          pre.textContent=JSON.stringify({tool:'desktop_window',args:{action:'list_windows',pid:100+n}});
          document.querySelector('main').appendChild(pre)
        }""", n)
        page.wait_for_function("n=>requests.length===n", arg=n)

    def reply(ok):
        page.evaluate("""ok => window.__diehaoOnDesktopResult(requests.at(-1).requestId,
          {ok,summaryText:'[本机桌面控制执行结果] 测试结果'})""", ok)
        page.wait_for_timeout(400)

    request(1)
    assert not page.evaluate("requests.at(-1).task")  # draft was never sent
    reply(True)
    expect(box).to_have_value("[本机桌面控制执行结果] 测试结果")
    page.wait_for_function("window.sent===1")
    assert page.evaluate("sent") == 1
    request(2)
    box.fill("未发出的草稿")
    reply(True)
    expect(box).to_have_value("未发出的草稿")
    box.fill("")
    request(3)
    reply(False)
    expect(box).to_have_value("")
    box.fill("查计算器")
    badge.click()
    page.locator('button[type="submit"]').click()
    box.fill("")
    request(4)
    assert page.evaluate("requests.at(-1).task")
    reply(True)
    page.wait_for_function("window.sent===3")
    box.fill("")
    request(5)
    assert page.evaluate("requests.at(-1).task")  # automatic tool follow-up
    page.evaluate("history.pushState({}, '', '/chat/other')")
    reply(True)
    expect(box).to_have_value("")
    assert page.evaluate("sent") == 3
    page.wait_for_timeout(2700)
    request(6)
    assert not page.evaluate("requests.at(-1).task")
    reply(False)
    box.fill("普通聊天")
    page.evaluate("document.querySelector('[data-dh-pill]').click()")
    expect(box).to_have_value("普通聊天")
    page.locator('button[type="submit"]').click()
    box.fill("")
    request(7)
    assert not page.evaluate("requests.at(-1).task")
    reply(False)
    box.fill("再查一次")
    badge.click()
    box.press("Enter")
    box.fill("")
    request(8)
    assert page.evaluate("requests.at(-1).task")
    reply(False)
    request(9)
    assert not page.evaluate("requests.at(-1).task")
    reply(False)

    def file_request(action):
        page.evaluate("""action => {
          const pre=document.createElement('pre');
          pre.dataset.messageId='demo-'+action;
          pre.textContent=JSON.stringify({tool:'desktop_file',args:{action,path:'demo.txt',content:'test'}});
          document.querySelector('main').appendChild(pre);
        }""", action)

    file_request('create')
    page.wait_for_function("requests.length===10")
    assert page.evaluate("requests.at(-1).task")
    reply(False)
    file_request('edit')
    page.wait_for_function("requests.length===11")
    assert page.evaluate("requests.at(-1).task")
    reply(False)
    page.evaluate("""() => {
      const pre=document.createElement('pre');
      pre.dataset.messageId='demo-shell';
      pre.textContent=JSON.stringify({tool:'desktop_shell',args:{command:'pwd'}});
      document.querySelector('main').appendChild(pre);
    }""")
    page.wait_for_function("requests.length===12")
    assert page.evaluate("requests.at(-1).task")
    reply(False)
    page.evaluate("window.__diehaoUpdateHosts([], '')")
    expect(badge).to_have_count(0)
    print("OK: Muse web gestures, scoped automatic follow-ups, route changes, drafts and refusal", flush=True)


if __name__ == "__main__":
    with sync_playwright() as pw:
        engine = getattr(pw, sys.argv[1] if len(sys.argv) > 1 else "chromium")
        executable = os.environ.get("WEBKIT_EXECUTABLE") if engine.name == "webkit" else None
        browser = engine.launch(executable_path=executable)
        try:
            run(browser)
        finally:
            browser.close()
