const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const vm = require('node:vm');

const source = readFileSync(join(__dirname, '../src/quota-widget.js'), 'utf8');
async function widget(data) {
  // Keep exact reset boundaries deterministic while individual tests can advance elapsed time.
  const fixedNow = Date.now();
  class TestDate extends Date {
    constructor(...args) { super(...(args.length ? args : [fixedNow])); }
    static now() { return fixedNow; }
  }
  const elements = new Map();
  const calls = [];
  const listeners = {};
  const timers = [];
  const events = {};
  const document = {body:{dataset:{}},querySelectorAll(){return [];},getElementById(id) {
    if (!elements.has(id)) elements.set(id, {
      innerHTML: '', textContent: '', open: false, classList: { toggle() {} },
      addEventListener(name, listener) { this[name] = listener; },
      showModal() { this.open = true; }, close() { this.open = false; },
      setAttribute(name, value) { this[name] = value; }
    });
    return elements.get(id);
  }, addEventListener(name, listener) { listeners[name] = listener; }};
  const context = vm.createContext({
    window: { __TAURI__: {
      core: { async invoke(method, args) {
        calls.push([method, args]);
        if (method === 'get_state') return data;
        if (method === 'connect_claude_web') data.claude_web = {...data.claude_web, [args.id]: {enabled: true}};
        if (method === 'update_settings') Object.assign(data,args.patch);
      }},
      event: { async listen(name,listener) {events[name]=listener;} }
    }}, document, console, Date: TestDate, setInterval(listener,ms) {timers.push({listener,ms});}
  });
  vm.runInContext(source, context);
  await new Promise(setImmediate);
  return { elements, calls, listeners, timers, events, context, document };
}

test('both accounts show their own percentages and reset dates', async () => {
  const data = { quotas: {
    codex: { five_hour: { remaining_percent: 72, resets_at: 1792846200 }, weekly: { remaining_percent: 31, resets_at: 1793266200 }, checked_at: 1792828200 },
    codex_b: { five_hour: { remaining_percent: 87 }, weekly: { remaining_percent: 59 } }
  }, tools: ['codex', 'codex_b'].map(id => ({ id, installed: true, logged_in: true })) };
  const { elements } = await widget(data);
  assert.match(elements.get('quotaA').innerHTML, /72%/);
  assert.match(elements.get('quotaA').innerHTML, /31%/);
  assert.doesNotMatch(elements.get('quotaA').innerHTML, /87%/);
  assert.match(elements.get('quotaB').innerHTML, /87%/);
  assert.match(elements.get('quotaB').innerHTML, /59%/);
  assert.match(elements.get('quotaA').innerHTML, /10\/29/);
  assert.equal(elements.get('reload').disabled, false);
});

test('missing data never fabricates a percentage', async () => {
  const { elements } = await widget({ quotas: {}, tools: ['claude', 'codex', 'codex_b'].map(id => ({id, installed: false})) });
  for (const id of ['quotaC', 'quotaA', 'quotaB']) {
    assert.match(elements.get(id).innerHTML, /—/);
    assert.doesNotMatch(elements.get(id).innerHTML, /NaN|undefined|\d+%/);
    assert.match(elements.get(id).innerHTML, id === 'quotaC' ? /웹 계정 연결/ : /미설치/);
  }
});

test('Claude has its own usage row and missing connection is actionable', async () => {
  const { elements, calls } = await widget({
    quotas: {claude: {error: 'Claude usage connection required'}},
    tools: [{id: 'claude', installed: true, logged_in: true}]
  });
  assert.match(elements.get('quotaC').innerHTML, /Claude/);
  assert.match(elements.get('quotaC').innerHTML, /CLI 연결됨/);
  await elements.get('connect-claude').onclick();
  assert.equal(elements.get('claudeHelp').open, true);
  assert.equal(elements.get('reuseClaude').hidden, false);
  assert.match(elements.get('claudeHelpText').textContent, /처음 한 번 로그인/);
  await elements.get('reconnectClaude').onclick();
  assert.ok(calls.some(([name]) => name === 'connect_claude_web'));
  assert.ok(!calls.some(([name]) => name === 'connect_claude_usage'));
  assert.match(elements.get('synced').textContent, /로그인 창을 열었습니다/);
  assert.equal(elements.get('claudeHelp').open, false);
});

test('existing Claude Code connection is reused without opening another login', async () => {
  const { elements, calls } = await widget({
    tools:[{id:'claude', installed:true, logged_in:true}], claude_connection:{claude:{configured:true}},
    claude_web:{claude:{enabled:true,error:'Claude web login required'}}, quotas:{claude:{error:'Waiting for Claude Code usage response'}}
  });
  assert.match(elements.get('quotaC').innerHTML, /CLI 연결됨/);
  assert.doesNotMatch(elements.get('quotaC').innerHTML, />로그인</);
  await elements.get('connect-claude').onclick();
  assert.match(elements.get('claudeHelpText').textContent, /다시 로그인할 필요 없이/);
  await elements.get('reuseClaude').onclick();
  assert.ok(calls.some(([name])=>name==='reuse_claude_connection'));
  assert.ok(!calls.some(([name])=>name==='connect_claude_web'||name==='login_tool'));
});

test('pin, settings and Escape provide direct widget controls', async () => {
  const { elements, calls, listeners } = await widget({quotas: {}, tools: [], widget_pinned: false, widget_hotkey: false});
  assert.equal(elements.get('pin')['aria-pressed'], 'false');
  assert.match(elements.get('shortcut').textContent, /트레이/);
  await elements.get('pin').onclick();
  await elements.get('settings').onclick();
  await elements.get('home').onclick();
  listeners.keydown({key: 'Escape'});
  assert.ok(calls.some(([name, args]) => name === 'set_widget_pinned' && args.pinned === true));
  assert.ok(calls.some(([name]) => name === 'open_settings'));
  assert.ok(calls.some(([name]) => name === 'open_home'));
  assert.ok(calls.some(([name, args]) => name === 'set_widget_visible' && args.show === false));
});

test('Claude percentages are independent of Codex and error titles are escaped', async () => {
  const { elements } = await widget({
    quotas: {claude: {five_hour: {remaining_percent: 64}, weekly: {remaining_percent: 49}}, codex: {error: '\"><img src=x>'}}, tools: []
  });
  assert.match(elements.get('quotaC').innerHTML, /64%/);
  assert.match(elements.get('quotaC').innerHTML, /49%/);
  assert.doesNotMatch(elements.get('quotaA').innerHTML, /64%|<img/);
});

test('sign-in failures and quota failures remain distinct', async () => {
  const { elements } = await widget({
    quotas: { codex: { error: 'failed', checked_at: 1792828200 } },
    tools: [{ id: 'codex', installed: true, logged_in: true }, { id: 'codex_b', installed: true, logged_in: false }],
    quota_refreshing: true
  });
  assert.match(elements.get('quotaA').innerHTML, /조회 실패/);
  assert.match(elements.get('quotaB').innerHTML, /로그인 필요/);
  assert.equal(elements.get('reload').disabled, true);
});

test('refresh and close dispatch the expected native commands', async () => {
  const { elements, calls } = await widget({ quotas: {}, tools: [] });
  await elements.get('reload').onclick();
  await elements.get('close').onclick();
  assert.ok(calls.some(([name]) => name === 'refresh_quota'));
  assert.ok(calls.some(([name, args]) => name === 'set_widget_visible' && args.show === false));
});

test('reset information prioritizes time remaining and omits repeated captions', async () => {
  const now = Math.floor(new Date(2026, 9, 23, 20, 0).getTime() / 1000);
  const { elements } = await widget({ now, quotas: {codex: {
    five_hour: {remaining_percent: 100, resets_at: now + 3600},
    weekly: {remaining_percent: 80, resets_at: now + 86400}, checked_at: now
  }}, tools: [] });
  const html = elements.get('quotaA').innerHTML;
  assert.match(html, /remaining-value">1시간</);
  assert.match(html, /remaining-value">1일</);
  assert.match(html, /remaining-label">남음</);
  assert.doesNotMatch(html, />초기화<|reset-date|오늘|내일/);
  assert.equal((html.match(/<time class="reset-time"/g) || []).length, 2);
  assert.match(html, />21:00<\/time>/);
  assert.doesNotMatch(html, /class="numbers"/);
});

test('Claude web login works without a CLI installation and explains session persistence', async () => {
  const { elements, calls } = await widget({
    claude_web: {claude: {enabled: true}},
    quotas: {claude: {error: 'Waiting for Claude Code usage response'}},
    tools: [{id: 'claude', installed: false, logged_in: false}]
  });
  assert.match(elements.get('quotaC').innerHTML, /사용량 대기/);
  assert.match(elements.get('quotaC').innerHTML, /수신 대기/);
  assert.doesNotMatch(elements.get('quotaC').innerHTML, /연결 필요/);
  await elements.get('connect-claude').onclick();
  assert.ok(!calls.some(([name]) => name === 'connect_claude_usage'));
  assert.match(elements.get('claudeHelpText').textContent, /처음 한 번 로그인/);
  assert.match(elements.get('claudeHelpText').textContent, /세션을 PC에 저장/);
  assert.match(elements.get('claudeHelpText').textContent, /만료되면 다시 로그인/);
});

test('pressing Escape in the connection dialog leaves the widget open', async () => {
  const { elements, calls, listeners } = await widget({quotas: {}, tools: []});
  elements.get('claudeHelp').open = true;
  listeners.keydown({key: 'Escape'});
  assert.ok(!calls.some(([name]) => name === 'set_widget_visible'));
});

test('title dragging dispatches while the pointer is held and excludes buttons', async () => {
  const { elements, calls } = await widget({quotas: {}, tools: []});
  let prevented = false;
  elements.get('dragbar').mousedown({button: 0, clientX: 210, clientY: 24, target: {closest: () => null}, preventDefault() {prevented = true;}});
  assert.ok(prevented);
  assert.equal(calls.filter(([name]) => name === 'drag_widget').length, 1);
  assert.ok(calls.some(([name, args]) => name === 'drag_widget' && args.x === 210 && args.y === 24));
  elements.get('dragbar').mousedown({button: 0, target: {closest: () => ({})}, preventDefault() {throw Error('button must stay interactive');}});
  assert.equal(calls.filter(([name]) => name === 'drag_widget').length, 1);
});

test('Codex slots show the connected email and connect the selected slot only', async () => {
  const { elements, calls } = await widget({quotas: {
    codex: {account_email: 'original-a@example.com', account_plan: 'plus', five_hour: {remaining_percent: 72}},
    codex_b: {account_email: 'separate-b@example.com', five_hour: {remaining_percent: 48}}
  }, tools: [{id:'codex', installed:true}, {id:'codex_b', installed:true}]});
  assert.match(elements.get('quotaA').innerHTML, /original-a@example.com/);
  assert.doesNotMatch(elements.get('quotaA').innerHTML, /separate-b@example.com|48%/);
  assert.match(elements.get('quotaB').innerHTML, /separate-b@example.com/);
  await elements.get('connectCodexA').onclick();
  await elements.get('connectCodexB').onclick();
  assert.deepEqual(calls.filter(([name]) => name === 'login_tool').map(([,args]) => args.id), ['codex', 'codex_b']);
});

test('mismatched or duplicate accounts never show cached usage as valid', async () => {
  const { elements } = await widget({quotas: {
    codex: {account_email:'a@example.com', error:'CODEX_ACCOUNT_MISMATCH: switched', five_hour:{remaining_percent:48}},
    codex_b: {error:'CODEX_DUPLICATE_ACCOUNT: same email', five_hour:{remaining_percent:48}}
  }, tools: [{id:'codex', installed:true}, {id:'codex_b', installed:true}]});
  assert.match(elements.get('quotaA').innerHTML, /계정 확인 필요/);
  assert.match(elements.get('quotaB').innerHTML, /같은 계정 연결됨/);
  assert.doesNotMatch(elements.get('quotaA').innerHTML + elements.get('quotaB').innerHTML, /48%/);
});

test('signing in clears the old display and identity labels escape markup', async () => {
  const { elements } = await widget({quotas: {
    codex: {account_email:'"><img src=x>', five_hour:{remaining_percent:72}},
    codex_b: {five_hour:{remaining_percent:48}}
  }, tools: [{id:'codex', installed:true}, {id:'codex_b', installed:true, busy:'signing_in'}]});
  assert.doesNotMatch(elements.get('quotaA').innerHTML, /<img/);
  assert.match(elements.get('quotaA').innerHTML, /&lt;img/);
  assert.match(elements.get('quotaB').innerHTML, /로그인 중/);
  assert.doesNotMatch(elements.get('quotaB').innerHTML, /48%/);
});

test('coupons show the nearest expiry and open a list with every expiry', async () => {
  const now = Math.floor(Date.now() / 1000);
  const first = now + 86400, second = now + 7 * 86400;
  const { elements, calls, listeners } = await widget({now, quotas: {
    codex: {account_email:'a@example.com', five_hour:{remaining_percent:72}, reset_credits: {
      available_count:2, credits:[{expires_at:second}, {expires_at:first}]
    }}
  }, tools: [{id:'codex', installed:true}]});
  assert.match(elements.get('quotaA').innerHTML, /초기화 2회/);
  assert.match(elements.get('quotaA').innerHTML, /만료/);
  assert.ok(calls.some(([name, args]) => name === 'fit_quota_widget' && args.height === 558));
  elements.get('coupons-codex').onclick();
  assert.equal(elements.get('resetCreditsDialog').open, true);
  assert.match(elements.get('resetCreditsInfo').textContent, /a@example.com/);
  assert.equal((elements.get('resetCreditsList').innerHTML.match(/<li>/g) || []).length, 2);
  assert.match(elements.get('resetCreditsList').innerHTML, new RegExp(new Date(first * 1000).getFullYear() + '/'));
  listeners.keydown({key:'Escape'});
  assert.ok(!calls.some(([name]) => name === 'set_widget_visible'));
  assert.ok(!calls.some(([name]) => /consume|redeem/i.test(name)));
});

test('coupon counts remain correct with capped details and expire locally', async () => {
  const now = Math.floor(Date.now() / 1000);
  const { elements } = await widget({now, quotas: {
    claude:{reset_credits:{available_count:1, credits:[{expiry_label:'2026년 11월 7일 만료'}]}},
    codex:{reset_credits:{available_count:2, credits:[{expires_at:now-1}]}},
    codex_b:{reset_credits:{available_count:0, credits:[]}}
  }, tools: []});
  assert.match(elements.get('quotaC').innerHTML, /초기화 1회/);
  assert.match(elements.get('quotaC').innerHTML, /11월 7일/);
  assert.match(elements.get('quotaA').innerHTML, /초기화 1회/);
  assert.doesNotMatch(elements.get('quotaB').innerHTML, /초기화 0회/);
  elements.get('coupons-codex').onclick();
  assert.match(elements.get('resetCreditsNote').textContent, /추가 1회/);
});

test('unknown and nonexpiring coupon dates are distinct and escaped', async () => {
  const { elements } = await widget({quotas: {
    codex:{reset_credits:{available_count:1, credits:null}},
    codex_b:{reset_credits:{available_count:2, credits:[{no_expiry:true}, {expiry_label:'"><img src=x>'}]}}
  }, tools: []});
  assert.match(elements.get('quotaA').innerHTML, /만료일 정보 없음/);
  assert.match(elements.get('quotaB').innerHTML, /만료 기한 없음/);
  elements.get('coupons-codex_b').onclick();
  assert.doesNotMatch(elements.get('resetCreditsList').innerHTML, /<img/);
  assert.match(elements.get('resetCreditsList').innerHTML, /&lt;img/);
});

test('web failure keeps the Claude Code source explicit and offers a close action', async () => {
  const { elements, calls } = await widget({
    claude_web:{claude:{enabled:true, window_open:true, error:'Claude web usage request failed'}},
    quotas:{claude:{source:'claude_code',five_hour:{remaining_percent:99}}}, tools:[]
  });
  assert.match(elements.get('quotaC').innerHTML, /Claude Code/);
  assert.doesNotMatch(elements.get('quotaC').innerHTML, />웹 계정</);
  await elements.get('connect-claude').onclick();
  assert.match(elements.get('claudeWebStatus').textContent, /웹 사용량을 받지 못했습니다/);
  assert.equal(elements.get('closeClaudeWindow').hidden, false);
  await elements.get('closeClaudeWindow').onclick();
  assert.ok(calls.some(([name])=>name==='close_claude_web'));
});

test('a successful CLI ping newer than its usage snapshot waits for actual data', async () => {
  const now = Math.floor(Date.now() / 1000);
  const { elements } = await widget({now,
    quotas:{claude:{source:'claude_code',checked_at:now-300,five_hour:{remaining_percent:99,resets_at:now+3600}}},
    tools:[{id:'claude',installed:true,logged_in:true,result:{ok:true,at:now-60}}]
  });
  assert.match(elements.get('quotaC').innerHTML, /새 수치 대기/);
  assert.match(elements.get('quotaC').innerHTML, /새 사용량을 자동 조회/);
  assert.match(elements.get('quotaC').innerHTML, /99%/);
  assert.match(elements.get('quotaC').innerHTML, /사용량 수신/);
});

test('countdowns handle reset boundaries without fabricating renewed quota', async () => {
  const {context} = await widget({now:1_800_000_000,quotas:{},tools:[]});
  const format = (seconds) => vm.runInContext(`formatRemaining(${seconds},1800000000)`,context);
  assert.equal(format(1_800_000_000+3600),'1시간');
  assert.equal(format(1_800_000_000+3660),'1시간 1분');
  assert.equal(format(1_800_000_000+59),'1분 미만');
  assert.equal(format(1_800_000_000),'갱신 대기');
  assert.equal(format(1_800_000_000-1),'갱신 대기');
  assert.equal(format(1_800_000_000+3*86400+7200),'3일 2시간');
  assert.equal(format(0),null);
  assert.equal(vm.runInContext('formatRemaining(undefined)',context),null);
});

test('clock advances each second without issuing provider refresh requests', async () => {
  const now = Math.floor(new Date(2026,9,24,11,0,0).getTime()/1000);
  const {elements,timers,context,calls} = await widget({now,quotas:{},tools:[]});
  assert.equal(elements.get('currentTime').textContent,'11:00:00');
  vm.runInContext('stateReceivedAt -= 2000',context);
  timers.find(timer=>timer.ms===1000).listener();
  assert.equal(elements.get('currentTime').textContent,'11:00:02');
  assert.equal(calls.filter(([name])=>name==='refresh_quota').length,0);
});

test('Claude direct query replaces the old five-hour reset without a chat message', async () => {
  const now = 1_800_000_000;
  const data = {now,quotas:{claude:{source:'claude_code',checked_at:now-1000,
    five_hour:{remaining_percent:99,resets_at:now+60}}},tools:[{id:'claude',logged_in:true}]};
  const {elements,events,calls} = await widget(data);
  data.quotas.claude = {source:'claude_cli',checked_at:now,
    five_hour:{remaining_percent:83,resets_at:now+14400}};
  await events.changed();
  assert.match(elements.get('quotaC').innerHTML,/CLI 자동 조회/);
  assert.match(elements.get('quotaC').innerHTML,/83%/);
  assert.match(elements.get('quotaC').innerHTML,/4시간/);
  assert.doesNotMatch(elements.get('quotaC').innerHTML,/99%|새 수치 대기/);
  assert.ok(!calls.some(([name])=>name==='ping_now'||name==='login_tool'));
});

test('Claude query failure identifies cached figures instead of claiming a fresh update', async () => {
  const now = 1_800_000_000;
  const {elements} = await widget({now,quotas:{claude:{source:'claude_cli',checked_at:now-600,
    refresh_error:'CLAUDE_USAGE_TIMEOUT',five_hour:{remaining_percent:81,resets_at:now+1200}}},tools:[]});
  assert.match(elements.get('quotaC').innerHTML,/이전값 \/ 재시도/);
  assert.match(elements.get('quotaC').innerHTML,/조회 시간이 초과/);
  assert.match(elements.get('quotaC').innerHTML,/81%/);
});

test('rendered countdown advances while idle and after sleep without making up a new reset', async () => {
  const now=1_800_000_000;
  const {document,context,timers,calls} = await widget({now,quotas:{},tools:[]});
  const value={textContent:''}, label={textContent:''};
  let expired=false;
  document.querySelectorAll = () => [{dataset:{resetAt:String(now+3600)},
    querySelector:selector=>selector==='.remaining-value'?value:label,
    classList:{toggle(name,on){expired=on;}}}];
  const tick=timers.find(timer=>timer.ms===1000).listener;
  vm.runInContext('stateReceivedAt -= 60000',context);
  tick();
  assert.equal(value.textContent,'59분');
  assert.equal(label.textContent,'남음');
  vm.runInContext('stateReceivedAt -= 3600000',context);
  tick();
  assert.equal(value.textContent,'갱신 대기');
  assert.equal(expired,true);
  assert.equal(label.textContent,'');
  assert.ok(!calls.some(([name])=>name==='refresh_quota'));
});

test('minimal view is persisted and keeps coupon details available without a full row', async () => {
  const {elements,calls,document} = await widget({quotas:{codex:{five_hour:{remaining_percent:72},
    reset_credits:{available_count:2,credits:[{expiry_label:'11월 7일 만료'}]}}},tools:[{id:'codex',installed:true}]});
  await elements.get('viewMinimal').onclick();
  assert.equal(document.body.dataset.view,'minimal');
  assert.equal(elements.get('viewMinimal')['aria-pressed'],'true');
  assert.ok(calls.some(([name,args])=>name==='update_settings'&&args.patch.widget_compact===true));
  assert.ok(calls.some(([name,args])=>name==='fit_quota_widget'&&args.height===392));
  assert.match(elements.get('quotaA').innerHTML,/coupon-mini/);
  elements.get('coupons-codex').onclick();
  assert.match(elements.get('resetCreditsList').innerHTML,/11월 7일/);
  await elements.get('viewNormal').onclick();
  assert.equal(document.body.dataset.view,'normal');
});

test('opening notification only updates the view and never doubles native automatic refresh', async () => {
  const {events,calls} = await widget({quotas:{},tools:[]});
  events['widget-opened']();
  await new Promise(setImmediate);
  assert.equal(calls.filter(([name])=>name==='refresh_quota').length,0);
  assert.ok(calls.filter(([name])=>name==='get_state').length>=2);
});

test('personal and company Claude accounts keep separate figures, dialogs and commands', async () => {
  const { elements, calls } = await widget({
    quotas: {claude: {source:'claude_cli', account_email:'me@example.com', five_hour:{remaining_percent:64}},
      claude_b: {source:'claude_web', account_organization:'Example Team', five_hour:{remaining_percent:21}}},
    claude_web: {claude_b: {enabled:true, checked_at:1, window_open:true, organization:'Example Team'}},
    tools: [{id:'claude', installed:true, logged_in:true}, {id:'claude_b', installed:true, logged_in:false}]
  });
  assert.match(elements.get('quotaC').innerHTML, /Claude 개인/);
  assert.match(elements.get('quotaC').innerHTML, /64%/);
  assert.doesNotMatch(elements.get('quotaC').innerHTML, /21%|Example Team/);
  assert.match(elements.get('quotaD').innerHTML, /Claude 회사/);
  assert.match(elements.get('quotaD').innerHTML, /21%/);
  assert.match(elements.get('quotaD').innerHTML, /웹 계정/);
  elements.get('connect-claude_b').onclick();
  assert.match(elements.get('claudeHelpTitle').textContent, /Claude 회사/);
  assert.match(elements.get('claudeWebStatus').textContent, /Example Team/);
  assert.equal(elements.get('loginClaude').hidden, false);
  await elements.get('loginClaude').onclick();
  await elements.get('reconnectClaude').onclick();
  await elements.get('closeClaudeWindow').onclick();
  for (const name of ['login_tool', 'connect_claude_web', 'close_claude_web'])
    assert.deepEqual(calls.filter(([method]) => method === name).map(([, args]) => args.id), ['claude_b']);
  elements.get('connect-claude').onclick();
  assert.match(elements.get('claudeHelpTitle').textContent, /Claude 개인/);
  assert.equal(elements.get('closeClaudeWindow').hidden, true);
});

test('an expired Claude Code login asks for a new login instead of looking connected', async () => {
  const { elements } = await widget({
    quotas: {claude: {error:'CLAUDE_USAGE_UNAVAILABLE'}}, claude_connection: {claude:{configured:true}},
    tools: [{id:'claude', installed:true, logged_in:false}]
  });
  assert.match(elements.get('quotaC').innerHTML, /CLI 로그인 필요/);
  elements.get('connect-claude').onclick();
  assert.equal(elements.get('loginClaude').hidden, false);
  assert.match(elements.get('claudeHelpText').textContent, /만료/);
});

test('a Fable weekly limit gets its own line only for accounts that have one', async () => {
  const now = 1_800_000_000;
  const { elements, calls } = await widget({now, quotas: {
    claude: {source:'claude_cli', five_hour:{remaining_percent:64}, reset_credits:{available_count:0, credits:[]}},
    claude_b: {source:'claude_cli', five_hour:{remaining_percent:50}, reset_credits:{available_count:0, credits:[]},
      model_limits:[{name:'Fable', remaining_percent:12, resets_at:now+86400}, {name:'"><img src=x>', remaining_percent:80}]}
  }, tools: []});
  const html = elements.get('quotaD').innerHTML;
  assert.match(html, /Fable 주간/);
  assert.match(html, /model-limit low/);
  assert.match(html, /12%/);
  assert.match(html, /remaining-value">1일</);
  assert.doesNotMatch(html, /<img/);
  assert.doesNotMatch(elements.get('quotaC').innerHTML, /model-limit/);
  assert.ok(calls.some(([name, args]) => name === 'fit_quota_widget' && args.height === 588));
  await elements.get('viewMinimal').onclick();
  assert.match(elements.get('quotaD').innerHTML, /Fable 주간/);
  assert.ok(calls.some(([name, args]) => name === 'fit_quota_widget' && args.height === 444));
});

test('Claude coupons show their kind, and a CLI-only account explains how to see them', async () => {
  const { elements } = await widget({quotas: {
    claude: {source:'claude_cli', five_hour:{remaining_percent:64}},
    claude_b: {source:'claude_web', five_hour:{remaining_percent:50}, reset_credits:{available_count:2, credits:[
      {kind_label:'Fable 리셋', expiry_label:'2027년 3월 9일 만료'}, {kind_label:'주간 리셋', expiry_label:'12월 30일 만료'}]}}
  }, claude_web: {claude_b:{enabled:true}}, tools: []});
  assert.match(elements.get('quotaD').innerHTML, /초기화 2회/);
  elements.get('coupons-claude_b').onclick();
  assert.match(elements.get('resetCreditsTitle').textContent, /Claude 회사/);
  assert.match(elements.get('resetCreditsList').innerHTML, /Fable 리셋[\s\S]*3월 9일[\s\S]*주간 리셋/);
  assert.doesNotMatch(elements.get('quotaD').innerHTML, /coupon-hint/);
  assert.match(elements.get('quotaC').innerHTML, /웹 계정을 연결하면 표시/);
  elements.get('coupon-hint-claude').onclick();
  assert.equal(elements.get('claudeHelp').open, true);
});

test('the smallest view shows numbers only and returns to the previous view', async () => {
  const now = 1_800_000_000;
  const { elements, calls, document } = await widget({now, widget_mini:true, widget_compact:true, widget_pinned:true, quotas: {
    claude: {error:'CLAUDE_USAGE_UNAVAILABLE'},
    claude_b: {source:'claude_web', five_hour:{remaining_percent:0, resets_at:now+5040}, weekly:{remaining_percent:39, resets_at:now+90000},
      model_limits:[{name:'Fable', remaining_percent:28, resets_at:now+90000}], reset_credits:{available_count:2, credits:null}},
    codex: {five_hour:{remaining_percent:79}, weekly:{remaining_percent:0, resets_at:now+3*86400}},
    codex_b: {error:'CODEX_ACCOUNT_MISMATCH: switched', five_hour:{remaining_percent:48}}
  }, tools: [{id:'claude', installed:true, logged_in:false}, {id:'claude_b', installed:true, logged_in:true}, {id:'codex', installed:true, logged_in:true}, {id:'codex_b', installed:true, logged_in:true}]});
  assert.equal(document.body.dataset.view, 'ultra');
  const html = elements.get('ultraRows').innerHTML;
  assert.equal((html.match(/class="ultra-row"/g) || []).length, 4);
  assert.match(html, />1:24</);
  assert.match(html, />3일</);
  assert.match(html, />28</);
  assert.match(html, /ultra-action-claude"[^>]*>로그인</);
  assert.doesNotMatch(html, /48|undefined|NaN/);
  assert.equal(elements.get('ultraModel').textContent, 'Fable');
  assert.ok(calls.some(([name, args]) => name === 'fit_quota_widget' && args.width === 236 && args.height === 144));
  elements.get('ultra').mousedown({button:0, clientX:50, clientY:100, target:{closest:() => null}, preventDefault() {}});
  assert.ok(calls.some(([name, args]) => name === 'drag_widget' && args.y === 100));
  await elements.get('ultra-coupon-claude_b').onclick();
  assert.equal(document.body.dataset.view, 'minimal');
  assert.equal(elements.get('resetCreditsDialog').open, true);
  await elements.get('viewUltra').onclick();
  assert.equal(document.body.dataset.view, 'ultra');
  await elements.get('ultraClose').onclick();
  assert.ok(calls.some(([name, args]) => name === 'set_widget_visible' && args.show === false));
});
