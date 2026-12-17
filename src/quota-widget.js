'use strict';
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const accounts = [
  { id: 'claude', letter: 'C', name: 'Claude 개인', short: '개인', cli: 'Claude Code' },
  { id: 'claude_b', letter: 'D', name: 'Claude 회사', short: '회사', cli: 'Claude Code' },
  { id: 'codex', letter: 'A', name: 'Codex A', cli: 'Codex' },
  { id: 'codex_b', letter: 'B', name: 'Codex B', cli: 'Codex' },
];
const isClaude = (id) => id === 'claude' || id === 'claude_b';
const webOf = (id) => state?.claude_web?.[id];
const connectionOf = (id) => state?.claude_connection?.[id];
const toolOf = (id) => state?.tools?.find((tool) => tool.id === id);
const esc = (value) => String(value).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const pad = (value) => String(value).padStart(2, '0');
let state = null;
let inFlight = false;
let message = '';
let widgetSize = '';
let selectedCoupons = null;
let selectedClaude = 'claude';
let stateReceivedAt = Date.now();
let changingView = false;

function nowSeconds() {
  return Number.isFinite(state?.now) ? state.now + (Date.now() - stateReceivedAt) / 1000 : Date.now() / 1000;
}

function coupons(summary) {
  if (!Number.isInteger(summary?.available_count) || summary.available_count < 0) return null;
  const now = state?.now || Date.now() / 1000;
  const details = Array.isArray(summary.credits) ? summary.credits : [];
  const expired = details.filter(c => Number.isFinite(c.expires_at) && c.expires_at <= now).length;
  const rows = details.filter(c => !Number.isFinite(c.expires_at) || c.expires_at > now)
    .sort((a, b) => (a.expires_at || Infinity) - (b.expires_at || Infinity));
  return { count: Math.max(0, summary.available_count - expired), rows };
}

function couponExpiry(credit, full = false) {
  if (Number.isFinite(credit?.expires_at)) {
    const d = new Date(credit.expires_at * 1000);
    if (!Number.isNaN(d.getTime())) return `${full ? d.getFullYear() + '/' : ''}${d.getMonth() + 1}/${d.getDate()} ${pad(d.getHours())}:${pad(d.getMinutes())} 만료`;
  }
  return credit?.no_expiry ? '만료 기한 없음' : credit?.expiry_label || '만료일 정보 없음';
}

function couponMarkup(id, summary, compact = false) {
  const value = coupons(summary);
  if (!value?.count) return '';
  if (compact) return `<button class="coupon-mini" id="coupons-${id}" aria-label="초기화 쿠폰 ${value.count}회, 만료일 보기">쿠폰 ${value.count}</button>`;
  const dates = value.rows.map(row => [row.kind_label, couponExpiry(row, true)].filter(Boolean).join(' '));
  const nearest = couponExpiry(value.rows[0]);
  return `<button class="coupons" id="coupons-${id}" title="${esc(dates.join('\n') || '전체 쿠폰 보기')}"><strong>초기화 ${value.count}회</strong><span>${esc(nearest)}</span><span aria-hidden="true">›</span></button>`;
}

function showCoupons(id) {
  selectedCoupons = id;
  renderCouponDialog();
  if (!$('resetCreditsDialog').open) $('resetCreditsDialog').showModal();
}

function renderCouponDialog() {
  const account = accounts.find(item => item.id === selectedCoupons);
  const q = state?.quotas?.[selectedCoupons];
  const tool = state?.tools?.find(item => item.id === selectedCoupons);
  const value = q?.error?.startsWith('CODEX_') || tool?.busy === 'signing_in' ? null : coupons(q?.reset_credits);
  $('resetCreditsTitle').textContent = `${account?.name || ''} 초기화 쿠폰`;
  $('resetCreditsInfo').textContent = [q?.account_email || q?.account_organization, value ? `사용 가능 ${value.count}회` : '계정 연결과 쿠폰 정보를 확인하세요'].filter(Boolean).join('\n');
  const rows = value?.rows.slice(0, value.count) || [];
  $('resetCreditsList').innerHTML = rows.map((row, i) => `<li><span>${esc(row.kind_label || `쿠폰 ${i + 1}`)}</span><strong>${esc(couponExpiry(row, true))}</strong></li>`).join('');
  $('resetCreditsNote').textContent = value && value.count > rows.length
    ? `추가 ${value.count - rows.length}회는 서비스에서 만료일을 제공하지 않았습니다.`
    : '만료 시각은 PC의 현지 시각으로 표시합니다. 날짜를 해석할 수 없는 경우 서비스에 표시된 문구를 그대로 보여줍니다.';
}

function shortDate(seconds, weekly) {
  if (!Number.isFinite(seconds) || seconds <= 0) return '—';
  const d = new Date(seconds * 1000);
  if (Number.isNaN(d.getTime())) return '—';
  const time = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  return weekly ? `${d.getMonth() + 1}/${d.getDate()} ${time}` : time;
}

function formatRemaining(seconds, now = nowSeconds()) {
  if (!Number.isFinite(seconds) || seconds <= 0) return null;
  const delta = seconds - now;
  if (delta <= 0) return '갱신 대기';
  if (delta < 60) return '1분 미만';
  const days = Math.floor(delta / 86400);
  if (days) {
    const totalHours = Math.ceil(delta / 3600), roundedDays = Math.floor(totalHours / 24), hours = totalHours % 24;
    return `${roundedDays}일${hours ? ` ${hours}시간` : ''}`;
  }
  const totalMinutes = Math.ceil(delta / 60);
  const hours = Math.floor(totalMinutes / 60), minutes = totalMinutes % 60;
  return hours ? `${hours}시간${minutes ? ` ${minutes}분` : ''}` : `${minutes}분`;
}

function resetMarkup(seconds, weekly) {
  const remaining = formatRemaining(seconds);
  if (remaining === null) return '<div class="reset"><span class="reset-time">시간 정보 없음</span></div>';
  const elapsed = seconds <= nowSeconds();
  const label = `${weekly ? '주간' : '5시간'} 초기화 ${shortDate(seconds, true)}`;
  return `<div class="reset${elapsed ? ' elapsed' : ''}" data-reset-at="${seconds}" role="timer" aria-live="off" aria-label="${label}"><span class="remaining"><strong class="remaining-value">${remaining}</strong><span class="remaining-label">${elapsed ? '' : '남음'}</span></span><time class="reset-time" datetime="${new Date(seconds * 1000).toISOString()}" title="${label}">${shortDate(seconds, weekly)}</time></div>`;
}

function updateTimes() {
  const now = nowSeconds(), date = new Date(now * 1000);
  const clock = $('currentTime');
  clock.textContent = `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  clock.setAttribute('datetime', date.toISOString());
  clock.title = `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} 현재 시각`;
  document.querySelectorAll('.reset[data-reset-at]').forEach(node => {
    const reset = Number(node.dataset.resetAt), elapsed = reset <= now;
    node.querySelector('.remaining-value').textContent = formatRemaining(reset, now);
    node.querySelector('.remaining-label').textContent = elapsed ? '' : '남음';
    node.classList.toggle('elapsed', elapsed);
  });
}

function quotaCell(w, weekly, waiting) {
  if (!w || !Number.isFinite(w.remaining_percent)) {
    return `<div class="quota-cell empty"><span class="percent">—</span><div class="track"></div><div class="reset">${waiting ? '수신 대기' : '정보 없음'}</div></div>`;
  }
  const n = Math.max(0, Math.min(100, Math.round(w.remaining_percent)));
  const color = n <= 15 ? 'low' : n <= 35 ? 'medium' : '';
  return `<div class="quota-cell ${color}"><span class="percent">${n}%</span><div class="track"><div class="fill" style="width:${n}%"></div></div>${resetMarkup(w.resets_at, weekly)}</div>`;
}

/** Weekly limits for a single model, such as Fable on premium seats. The service decides who has one. */
function modelMarkup(limits) {
  return (Array.isArray(limits) ? limits : []).filter(limit => Number.isFinite(limit?.remaining_percent)).map(limit => {
    const n = Math.max(0, Math.min(100, Math.round(limit.remaining_percent)));
    const color = n <= 15 ? 'low' : n <= 35 ? 'medium' : '';
    const name = esc(limit.name);
    return `<div class="model-limit ${color}" title="${name} 주간 한도 잔여 ${n}%"><span class="model-name">${name} 주간</span><span class="model-meter"><strong class="model-percent">${n}%</strong><span class="track"><span class="fill" style="width:${n}%"></span></span></span>${resetMarkup(limit.resets_at, true)}</div>`;
  }).join('');
}

/** Coupons exist only on the web usage page, so say how to see them when only the CLI is connected. */
function needsWebForCoupons(id, q) {
  const web = webOf(id);
  return isClaude(id) && !!(q?.five_hour || q?.weekly) && !q.reset_credits
    && (!web?.enabled || !!web.error?.includes('login required'));
}

const viewOf = () => state?.widget_mini ? 'ultra' : state?.widget_compact ? 'minimal' : 'normal';

/** One number per limit. An exhausted limit shows when it comes back, which is more useful than 0. */
function ultraValue(limit, five) {
  if (!limit || !Number.isFinite(limit.remaining_percent)) return `<span class="ultra-value">—</span>`;
  const n = Math.max(0, Math.min(100, Math.round(limit.remaining_percent)));
  const left = n === 0 && Number.isFinite(limit.resets_at) ? Math.ceil((limit.resets_at - nowSeconds()) / 60) : 0;
  const text = left <= 0 ? n : left >= 1440 ? `${Math.floor(left / 1440)}일` : `${Math.floor(left / 60)}:${pad(left % 60)}`;
  const remaining = formatRemaining(limit.resets_at);
  const title = `잔여 ${n}%${remaining ? `, 초기화까지 ${remaining}` : ''}`;
  return `<span class="ultra-value ${five ? 'five' : ''} ${n <= 15 ? 'low' : n <= 35 ? 'medium' : ''}" title="${title}" aria-label="${title}">${text}</span>`;
}

function renderUltra() {
  const models = accounts.map(({ id }) => visibleQuota(id)?.model_limits?.[0]);
  const hasModel = models.some(Boolean);
  const rows = accounts.map(({ id, letter, name, short }, i) => {
    const q = visibleQuota(id), tool = toolOf(id), web = webOf(id);
    const value = coupons(q?.reset_credits);
    const hasData = !!(q?.five_hour || q?.weekly);
    const busy = tool?.busy === 'signing_in';
    const action = tool?.installed === false && !web?.enabled ? '연결' : tool?.logged_in === false || web?.error?.includes('login required') ? '로그인' : '';
    const cells = hasData ? `${ultraValue(q.five_hour, true)}${ultraValue(q.weekly)}${!hasModel ? '' : models[i] ? ultraValue(models[i]) : '<span></span>'}`
      : action && !busy ? `<button class="ultra-action" id="ultra-action-${id}" type="button">${action}</button>` : `<span class="ultra-note">${busy ? '로그인 중' : '수신 대기'}</span>`;
    const coupon = value?.count ? `<button class="ultra-coupon" id="ultra-coupon-${id}" type="button" title="초기화 쿠폰 ${value.count}회" aria-label="${name} 초기화 쿠폰 ${value.count}회 보기">${value.count}</button>` : '';
    return `<div class="ultra-row"><span class="ultra-name" title="${esc([name, q?.account_email || q?.account_organization].filter(Boolean).join('\n'))}"><span class="account-dot ${letter}"></span>${short || name}${coupon}</span>${cells}</div>`;
  });
  $('ultra').classList.toggle('has-model', hasModel);
  $('ultraModel').textContent = models.find(Boolean)?.name || '';
  $('ultraRows').innerHTML = rows.join('');
  $('ultraPin').classList.toggle('active', !!state?.widget_pinned);
  $('ultraPin').title = state?.widget_pinned ? '고정 해제' : '화면에 고정';
  for (const { id } of accounts) {
    if (rows.some(row => row.includes(`"ultra-coupon-${id}"`))) $(`ultra-coupon-${id}`).onclick = async () => { await setUltra(false); showCoupons(id); };
    if (rows.some(row => row.includes(`"ultra-action-${id}"`))) $(`ultra-action-${id}`).onclick = async () => { await setUltra(false); if (isClaude(id)) showClaudeHelp(id); };
  }
  return hasModel ? 236 : 198;
}

const visibleQuota = (id) => {
  const q = state?.quotas?.[id];
  return !isClaude(id) && (q?.error?.startsWith('CODEX_') || toolOf(id)?.busy === 'signing_in') ? null : q;
};

function claudeHelpText() {
  const id = selectedClaude, company = id === 'claude_b';
  const existing = toolOf(id)?.logged_in === true || connectionOf(id)?.configured;
  const expired = toolOf(id)?.installed && toolOf(id)?.logged_in === false;
  const intro = company ? '개인 계정과 분리된 전용 프로필에 회사 계정을 연결합니다. 로그인할 때 회사 계정인지 확인하세요.\n\n' : '';
  const login = expired && !company ? 'Claude Code 로그인이 만료되었습니다. CLI 로그인을 눌러 다시 로그인하세요.\n\n' : '';
  const prefix = existing && !expired ? '기존 Claude Code 연결을 사용할 수 있습니다. 다시 로그인할 필요 없이 기존 연결 사용을 누르세요.\n위젯을 열 때와 5분마다 CLI에서 사용량을 직접 조회합니다. 채팅 입력은 필요하지 않습니다.\n\n' : '';
  return intro + login + prefix + '초기화 쿠폰(리셋권)은 웹 계정을 연결해야 표시됩니다. 예약 호출은 로그인한 Claude Code CLI로 실행합니다.\n설정에서 고른 브라우저(Chrome 또는 Edge)의 전용 창에서 처음 한 번 로그인하고 수락까지 마쳐주세요.\n세션을 PC에 저장하고 사용량을 자동 갱신합니다.\n로그아웃하거나 세션이 만료되면 다시 로그인해야 합니다.';
}

function claudeRefreshError(code) {
  if (!code) return '';
  if (code === 'CLAUDE_CLI_MISSING') return 'Claude Code 설치를 확인하세요.';
  if (code === 'CLAUDE_PLAN_USAGE_UNAVAILABLE') return 'Claude 구독 계정의 CLI 로그인 상태를 확인하세요.';
  if (code === 'CLAUDE_USAGE_TIMEOUT') return '사용량 조회 시간이 초과됐습니다. 연결을 확인하면 자동으로 다시 조회합니다.';
  if (code.startsWith('CLAUDE_USAGE_')) return '사용량 조회에 실패했습니다. Claude Code를 업데이트하고 CLI 로그인 상태를 확인하세요.';
  return code;
}

function claudeWebStatus() {
  const web = webOf(selectedClaude);
  const error = web?.error || '';
  if (error.includes('login required')) return 'Claude 계정으로 로그인을 마쳐주세요.';
  if (error.includes('Select a Claude')) return '연결 창에서 사용할 Claude 조직을 선택하세요.';
  if (error.includes('rate limited')) return '요청이 제한되었습니다. 5분 뒤 자동으로 다시 확인합니다.';
  if (error.includes('request failed')) return '웹 사용량을 받지 못했습니다. 연결 창의 로그인 상태와 네트워크를 확인하세요.';
  if (error && !error.includes('pending')) return `연결 상태: ${error}`;
  if (web?.checked_at && !error) {
    const name = web.organization ? `\n조직: ${web.organization}` : '';
    if (web.multiple_organizations && web.window_open) return `조직이 여러 개인 계정입니다. 연결 창에서 사용할 조직을 선택한 뒤 로그인 창을 닫으세요.${name}`;
    return `웹 사용량 연결 완료. 로그인 창은 닫아도 됩니다.${name}`;
  }
  return web?.enabled ? '로그인 후 사용량 페이지가 열리면 자동으로 연결을 확인합니다.' : '';
}

function renderClaudeHelp() {
  const id = selectedClaude, tool = toolOf(id);
  $('claudeHelpTitle').textContent = `${accounts.find(item => item.id === id).name} 사용량 연결`;
  $('claudeHelpText').textContent = claudeHelpText();
  $('claudeWebStatus').textContent = claudeWebStatus();
  $('closeClaudeWindow').hidden = !webOf(id)?.window_open;
  $('reuseClaude').hidden = tool?.logged_in !== true && !connectionOf(id)?.configured;
  $('loginClaude').hidden = !tool?.installed || tool.logged_in !== false;
  $('loginClaude').disabled = !!tool?.busy;
}

function showClaudeHelp(id) {
  selectedClaude = id;
  renderClaudeHelp();
  if (!$('claudeHelp').open) $('claudeHelp').showModal();
}

function renderAccount({ id, letter, name, cli }) {
  const q = state?.quotas?.[id];
  const t = toolOf(id);
  const claude = isClaude(id);
  const accountError = !claude && q?.error?.startsWith('CODEX_');
  const signingIn = !claude && t?.busy === 'signing_in';
  const visible = visibleQuota(id);
  const hasData = !!(visible?.five_hour || visible?.weekly);
  const compact = !!state?.widget_compact;
  const awaitingUsage = claude && hasData && ['claude_code', 'claude_cli'].includes(q.source)
    && t?.result?.ok && Number.isFinite(q.checked_at) && t.result.at > q.checked_at;
  const web = webOf(id);
  const configured = !!web?.enabled || t?.logged_in === true || !!connectionOf(id)?.configured;
  const cliExpired = claude && t?.installed === true && t?.logged_in === false && !!connectionOf(id)?.configured;
  const cliConnected = claude && !cliExpired && (t?.logged_in === true || connectionOf(id)?.configured);
  let status = hasData ? (claude ? (q.source === 'claude_cli' ? 'CLI 자동 조회' : q.source === 'claude_code' ? 'Claude Code' : web?.enabled ? '웹 계정' : 'Claude Code') : q.account_email || `계정 ${letter}`) : '확인 중';
  if (claude && hasData && (state?.now || Date.now() / 1000) - q.checked_at > 3600) status = '이전 사용량';
  if (awaitingUsage) status = '새 수치 대기';
  if (claude && !hasData) {
    status = t?.busy === 'signing_in' ? 'CLI 로그인 중' : cliConnected ? 'CLI 연결됨'
      : web?.enabled ? (web.error?.includes('login required') ? '웹 로그인 필요' : '사용량 대기')
      : cliExpired ? 'CLI 로그인 필요' : id === 'claude_b' ? '회사 계정 연결' : '웹 계정 연결';
  }
  else if (!claude && t?.installed === false) status = `${cli} 미설치`;
  else if (!claude && !hasData && t?.logged_in === false) status = '로그인 필요';
  else if (q?.error) status = '조회 실패';
  if (claude && q?.refresh_error && q.source !== 'claude_web') status = cliExpired ? 'CLI 로그인 필요' : '이전값 / 재시도';
  if (claude && !hasData && !cliExpired && !web?.enabled && t?.logged_in !== false && q?.error?.startsWith('CLAUDE_')) status = '조회 확인 필요';
  if (claude && hasData && q.same_account) status = '같은 계정 연결됨';
  if (accountError) status = q.error.startsWith('CODEX_DUPLICATE_ACCOUNT') ? '같은 계정 연결됨'
    : q.error.startsWith('CODEX_ACCOUNT_MISMATCH') ? '계정 확인 필요' : '로그인 필요';
  if (signingIn) status = '로그인 중';
  const connect = claude
    ? `<button class="connect" id="connect-${id}" title="기존 Claude Code 연결 또는 데스크톱 및 웹 사용량 연결을 관리합니다">${hasData || cliConnected ? '연결 관리' : '계정 연결'}</button>`
    : t?.installed !== false
      ? `<button class="connect" id="connectCodex${letter}" ${signingIn ? 'disabled' : ''} title="${name}에 사용할 계정을 별도로 연결합니다. Codex 앱에서 계정을 바꿔도 이 연결은 유지됩니다.">${signingIn ? '로그인 중' : hasData ? '계정 변경' : '계정 연결'}</button>` : '';
  const detail = [q?.account_email, q?.account_organization, q?.account_plan, claude ? claudeRefreshError(q?.refresh_error || q?.error) || status : q?.error || status,
    hasData && Number.isFinite(q.checked_at) ? `사용량 수신 ${shortDate(q.checked_at, true)}` : '',
    awaitingUsage ? `최근 CLI 호출 ${shortDate(t.result.at, true)} 성공. 현재 숫자는 이전에 받은 값이며 새 사용량을 자동 조회합니다.` : ''].filter(Boolean).join('\n');
  const models = modelMarkup(visible?.model_limits);
  const coupon = couponMarkup(id, visible?.reset_credits, compact);
  const couponHint = !compact && !coupon && needsWebForCoupons(id, visible)
    ? `<button class="coupons coupon-hint" id="coupon-hint-${id}"><span>초기화 쿠폰은 웹 계정을 연결하면 표시됩니다</span><span aria-hidden="true">›</span></button>` : '';
  $(`quota${letter}`).classList.toggle('has-data', hasData);
  $(`quota${letter}`).innerHTML = `<div class="account-name" title="${esc(detail)}"><div><span class="account-dot ${letter}"></span><strong>${name}</strong></div><span class="state" title="${esc(detail)}">${esc(status)}</span>${connect}${compact ? coupon : ''}</div>${quotaCell(visible?.five_hour, false, claude && configured)}${quotaCell(visible?.weekly, true, claude && configured)}${models}${compact ? '' : coupon}${couponHint}`;
  if (coupon) $(`coupons-${id}`).onclick = () => showCoupons(id);
  if (couponHint) $(`coupon-hint-${id}`).onclick = () => showClaudeHelp(id);
  if (connect && claude) $(`connect-${id}`).onclick = () => showClaudeHelp(id);
  if (connect && !claude) $(`connectCodex${letter}`).onclick = async () => {
    try { await invoke('login_tool', { id }); message = `${name}에 연결할 계정으로 로그인하세요`; }
    catch (error) { message = String(error); }
    await refresh();
  };
}

function render() {
  const view = viewOf(), compact = view === 'minimal';
  document.body.dataset.view = view;
  $('viewNormal').setAttribute('aria-pressed', String(view === 'normal'));
  $('viewMinimal').setAttribute('aria-pressed', String(compact));
  $('viewNormal').disabled = changingView;
  $('viewMinimal').disabled = changingView;
  $('viewUltra').disabled = changingView;
  accounts.forEach(renderAccount);
  const timestamps = accounts.map(({ id }) => {
    const q = state?.quotas?.[id];
    return q?.five_hour || q?.weekly ? q.checked_at || 0 : 0;
  });
  const newest = Math.max(0, ...timestamps);
  $('synced').textContent = message || (state?.quota_refreshing ? '사용량 갱신 중' : newest ? `${shortDate(newest, false)} 수신` : '사용량을 기다리는 중');
  $('ultraSynced').textContent = newest ? `${shortDate(newest, false)} 수신` : '';
  $('shortcut').textContent = state?.widget_hotkey === false ? '트레이로 열기' : 'Ctrl+Alt+Q';
  $('pin').classList.toggle('active', !!state?.widget_pinned);
  $('pin').setAttribute('aria-pressed', String(!!state?.widget_pinned));
  $('pin').title = state?.widget_pinned ? '고정 해제: 바깥을 클릭하면 닫기' : '화면에 고정';
  $('reload').disabled = inFlight || !!state?.quota_refreshing;
  $('reload').setAttribute('aria-busy', String(!!state?.quota_refreshing));
  if ($('claudeHelp').open) renderClaudeHelp();
  if ($('resetCreditsDialog').open) renderCouponDialog();
  const couponRows = accounts.filter(({ id }) => {
    const q = visibleQuota(id);
    return coupons(q?.reset_credits)?.count || needsWebForCoupons(id, q);
  }).length;
  const modelRows = accounts.reduce((sum, { id }) => sum + (modelMarkup(visibleQuota(id)?.model_limits).match(/class="model-limit/g) || []).length, 0);
  const width = view === 'ultra' ? renderUltra() : 416;
  const height = view === 'ultra' ? 144 : compact ? 392 + modelRows * 26 : 528 + (couponRows + modelRows) * 30;
  if (`${width}x${height}` !== widgetSize) { widgetSize = `${width}x${height}`; invoke('fit_quota_widget', { height, width }).catch(console.warn); }
  updateTimes();
}

async function refresh() {
  if (inFlight) return;
  inFlight = true;
  try { state = await invoke('get_state'); stateReceivedAt = Date.now(); render(); }
  catch (error) { $('synced').textContent = '확인 실패'; console.warn(error); }
  finally { inFlight = false; if (state) render(); }
}

async function changeView(patch) {
  if (changingView || Object.entries(patch).every(([key, value]) => !!state?.[key] === value)) return;
  changingView = true;
  render();
  try { await invoke('update_settings', { patch }); }
  catch (error) { message = String(error); }
  finally { changingView = false; await refresh(); }
}
const setCompact = (compact) => changeView({ widget_compact: compact });
// Leaving the smallest view returns to whichever of the other two was used before it.
const setUltra = (on) => changeView({ widget_mini: on });
async function connectClaude() {
  try {
    await invoke('connect_claude_web', { id: selectedClaude });
    message = 'Claude 웹 로그인 창을 열었습니다';
    $('claudeHelp').close();
    await refresh();
  } catch (error) {
    message = 'Claude 연결을 확인하세요';
    console.warn(error);
  }
  render();
}
$('reload').onclick = async () => { message = ''; await invoke('refresh_quota').catch(console.warn); await refresh(); };
$('pin').onclick = async () => { await invoke('set_widget_pinned', { pinned: !state?.widget_pinned }); await refresh(); };
$('home').onclick = () => invoke('open_home').catch(console.warn);
$('settings').onclick = () => invoke('open_settings');
$('viewNormal').onclick = () => setCompact(false);
$('viewMinimal').onclick = () => setCompact(true);
$('viewUltra').onclick = () => setUltra(true);
$('ultraExpand').onclick = () => setUltra(false);
$('ultraPin').onclick = () => $('pin').onclick();
$('ultraClose').onclick = () => $('close').onclick();
$('close').onclick = () => invoke('set_widget_visible', { show: false });
$('closeClaudeHelp').onclick = () => $('claudeHelp').close();
$('reconnectClaude').onclick = connectClaude;
$('reuseClaude').onclick = async () => {
  try {
    await invoke('reuse_claude_connection', { id: selectedClaude });
    message = '기존 Claude Code 연결 사용 중';
    $('claudeHelp').close();
  } catch (error) { message = String(error); }
  await refresh();
};
$('loginClaude').onclick = async () => {
  try {
    await invoke('login_tool', { id: selectedClaude });
    message = `${accounts.find(item => item.id === selectedClaude).name} 계정으로 로그인하세요`;
    $('claudeHelp').close();
  } catch (error) { message = String(error); }
  await refresh();
};
$('openClaudeUsage').onclick = () => invoke('open_claude_usage').catch(console.warn);
$('closeClaudeWindow').onclick = async () => {
  await invoke('close_claude_web', { id: selectedClaude }).catch(console.warn);
  await refresh();
};
$('closeResetCredits').onclick = () => $('resetCreditsDialog').close();
const startDrag = (event) => {
  if (event.button === 0 && !event.target.closest('button')) {
    event.preventDefault();
    invoke('drag_widget', { x: event.clientX, y: event.clientY }).catch(console.warn);
  }
};
$('dragbar').addEventListener('mousedown', startDrag);
$('ultra').addEventListener('mousedown', startDrag);
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && !$('claudeHelp').open && !$('resetCreditsDialog').open) invoke('set_widget_visible', { show: false });
});
listen('changed', refresh);
listen('widget-opened', () => { message = ''; updateTimes(); refresh(); });
refresh();
setInterval(refresh, 10_000);
setInterval(updateTimes, 1000);
