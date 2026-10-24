const { test } = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const vm = require('node:vm');
const source = readFileSync(join(__dirname, '../src-tauri/src/claude_web_usage.js'), 'utf8');
const orgA = '11111111-1111-1111-1111-111111111111';
const orgB = '22222222-2222-2222-2222-222222222222';
async function run({ origin = 'https://claude.ai', pathname = '/settings/usage', organizations = [{uuid: orgA, capabilities: ['chat']}], cookie = '', status = 200, usage, resetSection } = {}) {
  const calls = [];
  const context = vm.createContext({
    window: {}, location: {origin, pathname}, document: {cookie, querySelectorAll() {return resetSection ? [resetSection.heading] : [];}}, AbortSignal,
    async fetch(url, options) {
      calls.push({url, options});
      const body = url === '/api/organizations' ? organizations : usage || {
        five_hour: {utilization: 25, resets_at: new Date(Date.now() + 3600000).toISOString(), extra: 'DO-NOT-COPY'},
        seven_day: {utilization: 61, resets_at: new Date(Date.now() + 86400000).toISOString()}, token: 'DO-NOT-COPY'
      };
      return {ok: status === 200, status, async json() {return body;}};
    }
  });
  vm.runInContext(source, context);
  await new Promise(setImmediate);
  const serialized = vm.runInContext(source, context);
  return { calls, result: serialized ? JSON.parse(serialized) : null, context };
}
test('web usage reader uses only the authenticated page and copies only quota fields', async () => {
  const {calls, result} = await run({cookie: 'sessionKey=DO-NOT-COPY; lastActiveOrg=' + orgA});
  assert.equal(result.status, 'ready');
  assert.equal(result.snapshot.five_hour.utilization, 25);
  assert.equal(result.snapshot.seven_day.utilization, 61);
  assert.doesNotMatch(JSON.stringify(result), /DO-NOT-COPY|token|sessionKey/);
  assert.deepEqual(calls.map(c => c.url), ['/api/organizations', `/api/organizations/${orgA}/usage`]);
  for (const {options} of calls) {
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.redirect, 'error');
    assert.equal(options.method, 'GET');
  }
});
test('the active organization is selected instead of silently choosing another account', async () => {
  const organizations = [{uuid: orgA, capabilities: ['chat']}, {uuid: orgB, capabilities: ['chat']}];
  const chosen = await run({organizations, cookie: 'lastActiveOrg=' + orgB});
  assert.equal(chosen.calls[1].url, `/api/organizations/${orgB}/usage`);
  const unknown = await run({organizations});
  assert.equal(unknown.result.status, 'select_organization');
  assert.equal(unknown.calls.length, 1);
});
test('login pages, conversations, and lookalike domains are never queried', async () => {
  for (const options of [{pathname: '/login'}, {pathname: '/chat/private'}, {origin: 'https://claude.ai.evil.test'}]) {
    const {calls, result} = await run(options);
    assert.equal(calls.length, 0);
    assert.equal(result, null);
  }
});
test('expired sessions and rate limits are surfaced without repeated requests', async () => {
  for (const [status, expected] of [[401, 'login_required'], [429, 'rate_limited']]) {
    const {calls, result, context} = await run({status});
    assert.equal(result.status, expected);
    vm.runInContext(source, context);
    await new Promise(setImmediate);
    assert.equal(calls.length, 1);
  }
});
test('zero usage is valid and an absent window is not fabricated', async () => {
  const {result} = await run({usage: {five_hour: {utilization: 0, resets_at: new Date(Date.now() + 3600000).toISOString()}}});
  assert.equal(result.status, 'ready');
  assert.equal(result.snapshot.five_hour.utilization, 0);
  assert.equal(result.snapshot.seven_day, undefined);
});

function resetsFixture({headingText = 'Limit resets', empty = false, coupons = [], label = ''} = {}) {
  const heading = {innerText: headingText};
  const buttons = coupons.map(coupon => ({innerText: 'Reset for free', disabled: false}));
  const section = {
    innerText: [headingText, empty ? '현재 초기화 없음' : label, ...coupons.map(c => c.label)].join('\n'),
    parentElement: null,
    querySelectorAll(selector) {
      if (selector === 'button') return buttons;
      if (selector === 'time[datetime]') return [];
      return [heading];
    }
  };
  heading.parentElement = section;
  buttons.forEach((button, i) => {
    button.parentElement = {
      innerText: coupons[i].label, parentElement: section,
      querySelectorAll(selector) {
        if (selector === 'button') return [button];
        if (selector === 'time[datetime]') return coupons[i].iso ? [{getAttribute() {return coupons[i].iso;}}] : [];
        return [];
      }
    };
  });
  return {heading};
}

test('Claude reset coupons include the count and individual expiration dates', async () => {
  const {result, calls} = await run({resetSection: resetsFixture({label:'2 available', coupons:[
    {label:'Expires October 30, 2026 at 4:01 AM', iso:'2026-10-30T04:01:00+09:00'},
    {label:'2026년 11월 7일 오전 8:29 만료'}
  ]})});
  assert.equal(result.snapshot.reset_credits.available_count, 2);
  assert.equal(result.snapshot.reset_credits.credits[0].expires_at, Date.parse('2026-10-30T04:01:00+09:00') / 1000);
  assert.match(result.snapshot.reset_credits.credits[1].expiry_label, /11월 7일/);
  assert.equal(result.snapshot.reset_credits.credits[1].expires_at, null);
  assert.equal(calls.length, 2);
  assert.ok(calls.every(call => call.options.method === 'GET'));
});

test('Claude no coupons and unreadable coupons remain distinct', async () => {
  const empty = await run({resetSection:resetsFixture({headingText:'제한 초기화', empty:true})});
  assert.equal(empty.result.snapshot.reset_credits.available_count, 0);
  const absent = await run();
  assert.equal(absent.result.snapshot.reset_credits, null);
  const collapsed = await run({resetSection:resetsFixture({label:'2 available'})});
  assert.equal(collapsed.result.snapshot.reset_credits.available_count, 2);
  assert.equal(collapsed.result.snapshot.reset_credits.credits, null);
});
