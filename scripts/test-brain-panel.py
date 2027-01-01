"""Local UI regression suite. Run npm run build first. No real Tauri commands are sent."""

import os
from pathlib import Path
import runpy
import sys

from playwright.sync_api import expect, sync_playwright


fixture = runpy.run_path(str(Path(__file__).with_name("test-desktop-modals.py")))
boot = fixture["BOOT"] + r"""
const originalInvoke=window.__TAURI_INTERNALS__.invoke;
const callbacks={},events={};
let lastId=1;
window.__TAURI_INTERNALS__.transformCallback=fn=>{callbacks[++lastId]=fn;return lastId};
window.emitMock=(event,payload)=>{if(!events[event])throw Error('Listener not bound: '+event);for(let handler of events[event])callbacks[handler]({event,id:handler,payload})};
const cli='00000000-0000-4000-8000-000000000aba',group='10000000-0000-4000-8000-000000000bbb',muse='10000000-0000-4000-8000-000000000ccc';
const agentScope='direct:cli:'+cli,topic=agentScope+':cli:'+cli+':initial',groupScope='group:'+group+':'+cli;
const cliKey={providerId:'cli',uuid:cli};
const museKey={providerId:'muse',uuid:muse};
const now=Date.now();
const external={id:cli,name:'大脑',kind:'local_cli',command:'codex',args:['exec','--sandbox','read-only','--ephemeral','-'],baseUrl:'',apiKey:'',model:'',createdAtMs:now-20000,enableComputerUse:false,supportsVision:false,hostDeviceId:null,workdir:null};
const msg=(id,role,content)=>({id,role,sender:role==='user'?null:cliKey,senderName:role==='user'?'我':'大脑',content,createdAtMs:now-3000,status:'done',targets:[],error:null});
const groupData={id:group,name:'助手协作组',members:[cliKey,museKey],createdAtMs:now-20000,messages:[msg('g1','user','项目讨论'),msg('g2','assistant','需要先列出本周优先事项。')],sharedContext:'',sharedSkills:[],memberRoles:[],threadBindings:[]};
const direct={providerId:'cli',accountUuid:cli,activeTopicId:'initial',messages:[msg('d1','user','确认偏好'),msg('d2','assistant','已就绪。')]};
let state;
window.mock={cli,group,agentScope,topic,groupScope,decisions:[],requests:[],overlays:[],paused:false,busy:false,hasThread:true,memories:[
 {id:'a',text:'跨话题默认使用简体中文',scope:agentScope,updatedAtMs:now},
 {id:'b',text:'当前话题只关注桌面布局',scope:topic,updatedAtMs:now},
 {id:'c',text:'私有记忆不能进入群聊',scope:'global',updatedAtMs:now},
 {id:'d',text:'群聊协作优先按成员分工',scope:groupScope,updatedAtMs:now},
]};
const copy=v=>JSON.parse(JSON.stringify(v));
window.__TAURI_INTERNALS__.invoke=async(cmd,args={})=>{
 if(cmd==='plugin:event|listen'){(events[args.event]||=[]).push(args.handler);return args.handler;}
 if(cmd==='set_modal_active')mock.overlays.push(args.active);
 if(cmd==='stop_desktop_control'){mock.paused=true;return null}
 if(cmd==='brain_control'){
  const r=args.request;mock.requests.push(copy(r));
  if(r.action==='decide'){mock.decisions.push(copy(r));return null}
  if(!state || r.agentId!==cli)throw Error('invalid agent');
  const inGroup=!!r.groupId;
  if(inGroup && r.groupId!==group)throw Error('incorrect group');
  if(!inGroup && !(r.channelId===cli&&r.channelProvider==='cli'))throw Error('invalid direct channel');
  const currentScope=inGroup?groupScope:topic;
  const scopes=inGroup?[groupScope]:[agentScope,topic,'global'];
  if(r.scope&&!scopes.includes(r.scope))throw Error('cross-scope write');
  if(r.action==='save'){
   const rec={id:r.memoryId||'saved'+mock.memories.length,scope:r.scope,text:r.text,updatedAtMs:Date.now()};
   if(r.memoryId)mock.memories=mock.memories.filter(m=>m.id!==r.memoryId);
   mock.memories.unshift(rec);
  }
  if(r.action==='delete')mock.memories=mock.memories.filter(m=>m.id!==r.memoryId);
  if(r.action==='engine'){state.codexEngines[cli]=r.enabled;state.stateVersion++}
  if(r.action==='reset')mock.hasThread=false;
  if(r.action==='resume')mock.paused=false;
  return copy({enabled:state.codexEngines[cli],agentScope,currentScope,
      memories:mock.memories.filter(m=>scopes.includes(m.scope)),
      running:mock.busy,paused:mock.paused,hasThread:mock.hasThread,
      codexAvailable:true,driverReady:true,desktopEnabled:true,
      accessibility:false,screenRecording:false});
 }
 if(!['get_manager_state','switch_account','select_group_chat'].includes(cmd))return originalInvoke(cmd,args);
 if(!state)state={...await originalInvoke('get_manager_state'),activeAccount:cliKey,activeGroupId:null,stateVersion:1,
  accounts:[{...museKey,alias:'旅行助手',authState:'authenticated',lightweightChat:true,createdAtMs:now-10000,quotaText:null,quotaDetail:null,quotaPercent:null}],
  groupChats:[groupData],cueDirectChats:[direct],externalAgents:[external],codexEngines:{[cli]:true}};
 state.settings.computerUse = {...state.settings.computerUse,showBrain:true};
 if(cmd==='switch_account'){state.activeAccount={providerId:args.providerId,uuid:args.uuid};state.activeGroupId=null}
 if(cmd==='select_group_chat'){state.activeGroupId=args.groupId;state.activeAccount=null}
 state.stateVersion++;
 return copy(state);
};
"""


def run(page, engine):
    errors = []
    page.on('pageerror', lambda e: (print('PAGE ERROR', e, flush=True), errors.append(str(e))))
    page.route('**/*', fixture['intercept'])
    page.add_init_script(boot)
    page.set_default_timeout(20000)
    page.goto('http://ui.test/')
    page.wait_for_selector('.wx-chat-row')
    panel = page.locator('dialog.brain-panel[open]')

    def control(key):
        return panel.locator(f'[data-bp="{key}"]')

    def approve(key):
        return page.locator(f'dialog.brain-confirm[open] [data-verdict="{key}"]')

    def click(key):
        control(key).first.click()

    def shown():
        expect(panel).to_be_visible()
        expect(control('server')).to_be_visible()

    def escape():
        page.keyboard.press('Escape')

    def approve_emit(i, allow=True):
        page.evaluate("([id,allowTurn])=>emitMock('brain-approval',{id,name:'大脑',title:'模拟确认请求',detail:'<b>example</b> 测试任务，仅限模拟环境',allowTurn})", [i, allow])

    def actions():
        return page.evaluate('mock.decisions.map(x=>[x.id,x.decision])')

    def no_panel():
        expect(panel).to_have_count(0)

    def no_confirm():
        expect(page.locator('dialog.brain-confirm[open]')).to_have_count(0)

    def check_raises():
        assert not errors, errors
        assert not page.evaluate('window.rejected||null')

    def passed(label):
        print(engine, 'OK:', label, flush=True)
    expect(page.locator('.wx-direct-header .brain-runtime')).to_have_text('Codex App Server')
    trigger = page.locator('.wx-direct-header [data-brain-panel]')
    expect(trigger).to_be_visible()
    trigger.click()
    shown()
    search_notice = panel.get_by_text('联网搜索默认开启，按需查询公开信息。')
    expect(search_notice).to_be_visible()
    assert page.evaluate("mock.requests.at(-1).channelProvider==='cli' && mock.requests.at(-1).channelId===mock.cli && !mock.requests.at(-1).groupId")
    assert control('scope').count() == 3
    expect(panel.locator('.bp-text')).to_have_text('跨话题默认使用简体中文')
    control('scope').nth(1).click()
    expect(panel.locator('.bp-text')).to_have_text('当前话题只关注桌面布局')
    control('scope').nth(2).click()
    expect(panel.locator('.bp-text')).to_have_text('私有记忆不能进入群聊')
    control('scope').first.click()
    click('add')
    panel.locator('textarea').fill('会话用中文，保留术语 <b>plain</b>')
    panel.locator('[type="submit"]').click()
    expect(panel.locator('.bp-text').first).to_have_text('会话用中文，保留术语 <b>plain</b>')
    assert not panel.locator('.bp-text b').count()
    click('edit')
    panel.locator('textarea').fill('简体中文')
    panel.locator('[type="submit"]').click()
    expect(panel.locator('.bp-text').first).to_have_text('简体中文')
    click('delete')
    click('confirm')
    expect(panel.locator('.bp-text')).to_have_count(1)
    click('reset')
    click('confirm')
    expect(control('reset')).to_be_disabled()
    click('stop')
    expect(control('resume')).to_be_visible()
    click('resume')
    expect(control('resume')).to_have_count(0)
    check_raises()
    passed('direct, CRUD, scopes, reset, stop and resume')
    click('cli')
    expect(control('cli')).to_have_attribute('aria-pressed', 'true')
    expect(search_notice).to_have_count(0)
    expect(page.locator('.wx-direct-header .brain-runtime')).to_have_count(0)
    assert page.evaluate('mock.requests.some(r=>r.action==="engine" && !r.enabled)')
    click('close')
    no_panel()
    expect(trigger).to_be_visible()
    trigger.click()
    shown()
    expect(control('cli')).to_have_attribute('aria-pressed', 'true')
    click('server')
    expect(page.locator('.wx-direct-header .brain-runtime')).to_have_text('Codex App Server')
    expect(search_notice).to_be_visible()
    escape()
    no_panel()
    check_raises()
    passed('switch classic CLI, reopen, return to App Server')
    page.click('.wx-chat-row[data-select-group-id]')
    group_btn = page.locator('.wx-group-header [data-brain-panel]')
    expect(group_btn).to_be_visible()
    group_btn.click()
    shown()
    expect(search_notice).to_be_visible()
    assert page.evaluate('mock.requests.at(-1).groupId===mock.group')
    expect(control('scope')).to_have_count(0)
    expect(panel.locator('.bp-text')).to_have_text('群聊协作优先按成员分工')
    assert '私有记忆' not in panel.inner_text()
    click('add')
    panel.locator('textarea').fill('群内讨论不涉及个人事项')
    panel.locator('[type="submit"]').click()
    assert page.evaluate('mock.requests.at(-1).scope===mock.groupScope')
    escape()
    no_panel()
    check_raises()
    passed('group entry, no private data, group-only save')
    page.click('#rail-brain-btn')
    expect(page.locator('.brain-entry [data-brain-panel]')).to_be_visible()
    page.click('.brain-entry [data-brain-panel]')
    shown()
    escape()
    no_panel()
    expect(page.locator('.brain-modal-card')).to_be_visible()
    page.click('[data-codex-chat]')
    expect(trigger).to_be_visible()
    check_raises()
    passed('brain modal, layered Escape, open conversation')
    approve_emit('a', False)
    expect(approve('once')).to_be_visible()
    expect(approve('turn')).to_have_count(0)
    assert not page.locator('dialog.brain-confirm pre b').count()
    approve('once').evaluate('el=>el.click()')
    assert actions() == [], actions()
    approve_emit('b', True)
    approve('once').click()
    expect(approve('turn')).to_be_visible()
    approve('turn').click()
    no_confirm()
    approve_emit('c', True)
    expect(approve('deny')).to_be_visible()
    escape()
    no_confirm()
    approve_emit('d', False)
    expect(approve('once')).to_be_visible()
    page.evaluate("emitMock('brain-approval-ended','d')")
    no_confirm()
    assert actions() == [['a', 'once'], ['b', 'turn'], ['c', 'deny']], actions()
    check_raises()
    passed('approval events, no implicit grant, once/turn/Escape/expiry')
    page.evaluate("emitMock('brain-approval',{id:'m',name:'旅行助手',title:'查看应用窗口列表',detail:'<i>测试</i>',allowTurn:false,muse:true})")
    dialog = page.locator('dialog.brain-confirm[open]')
    expect(dialog.locator('header')).to_contain_text('Muse 后台操作')
    expect(dialog.locator('p')).to_contain_text('此 Muse')
    expect(approve('turn')).to_have_count(0)
    expect(dialog.locator('pre i')).to_have_count(0)
    approve('deny').click()
    no_confirm()
    assert actions()[-1] == ['m','deny']
    passed('native Muse approval with explicit target, no automatic grant')
    trigger.click()
    shown()
    approve_emit('stack', True)
    expect(approve('deny')).to_be_visible()
    escape()
    page.wait_for_timeout(220)
    assert panel.count() == 1 and (not page.locator('dialog.brain-confirm[open]').count()) and (actions()[-1] == ['stack', 'deny'])
    check_raises()
    passed('stacked approval Escape')


def hidden_brain(page, engine):
    page.route('**/*', fixture['intercept'])
    page.add_init_script(fixture['BOOT'])
    page.set_default_timeout(20000)
    page.goto('http://ui.test/')
    page.wait_for_selector('#settings-btn')
    expect(page.locator('#rail-brain-btn, [data-brain-panel]')).to_have_count(0)
    page.click('#settings-btn')
    page.click('[data-settings-tab="computer"]')
    toggle = page.locator('#cu-show-brain-checkbox')
    expect(toggle).to_be_visible()
    expect(toggle).not_to_be_checked()
    expect(page.get_by_text('Muse 在后台操作指定窗口', exact=False)).to_be_visible()
    hint = page.locator('#cu-auto-detail')
    expect(hint).to_be_hidden()
    policy = page.locator('#cu-approval-select')
    policy.select_option("auto_all", force=True)
    expect(hint).to_be_visible()
    expect(hint).to_contain_text('自动读取窗口')
    policy.select_option("always_ask", force=True)
    expect(hint).to_be_hidden()
    toggle.check()
    expect(toggle).to_be_checked()
    page.click('#settings-close-x-btn')
    print(engine, 'OK: hidden by default, settings switch available', flush=True)


if __name__ == "__main__":
    with sync_playwright() as pw:
        engine = getattr(pw, sys.argv[1] if len(sys.argv) > 1 else "webkit")
        executable = os.environ.get("WEBKIT_EXECUTABLE") if engine.name == "webkit" else None
        browser = engine.launch(executable_path=executable)
        try:
            context = browser.new_context(viewport={"width": 1220, "height": 810}, locale="zh-CN")
            hidden_brain(context.new_page(), engine.name)
            run(context.new_page(), engine.name)
        finally:
            browser.close()
