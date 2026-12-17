const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

let state = null;
let view = "home";
let T = I18N.en;

// Service badges (simple monograms in each service's color)
const BADGE = {
  claude: { label: "✳", bg: "#D97757" },
  claude_b: { label: "✳", bg: "#7a5c99" },
  codex: { label: ">_", bg: "#1f1f1f" },
  codex_b: { label: ">_", bg: "#2563eb" },
  grok: { label: "G", bg: "#3b3b3f" },
  agy: { label: "A", bg: "linear-gradient(135deg,#4285F4,#34A853)" },
};

const hhmm = (m) => `${String(Math.floor(m / 60) % 24).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
const clock = (ts) => { const d = new Date(ts * 1000); return hhmm(d.getHours() * 60 + d.getMinutes()); };
const toMin = (v) => { const [h, m] = v.split(":").map(Number); return h * 60 + m; };
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

function remaining(ts) {
  const m = Math.max(0, Math.floor((ts - state.now) / 60));
  return m >= 60 ? T.inH(Math.floor(m / 60), m % 60) : T.inM(m);
}

function when(ts) {
  const d = new Date(ts * 1000);
  return new Date().toDateString() === d.toDateString() ? clock(ts) : `${d.getMonth() + 1}/${d.getDate()} ${clock(ts)}`;
}

/** Windows has two Claude accounts, so name them by use. macOS keeps the plain service name. */
const CLAUDE_NAMES = { ko: { claude: "Claude 개인", claude_b: "Claude 회사" }, en: { claude: "Claude personal", claude_b: "Claude work" } };
const isClaude = (id) => id === "claude" || id === "claude_b";
const nameOf = (t) => (state.os === "windows" && (CLAUDE_NAMES[state.lang] || CLAUDE_NAMES.en)[t.id]) || t.name;
const connectingWeb = new Set();
const webErrors = {};

const badge = (id) => `<span class="badge" style="background:${BADGE[id].bg}">${BADGE[id].label}</span>`;

/** A tool is usable when it is installed and not known to be signed out */
const ready = (t) => t.installed && t.logged_in !== false;

function applyStatic() {
  document.documentElement.lang = state.lang;
  document.querySelectorAll("[data-i18n]").forEach((el) => { el.textContent = T[el.dataset.i18n]; });
  document.querySelectorAll("[data-i18n-title]").forEach((el) => { el.title = T[el.dataset.i18nTitle]; });
}

function renderHome() {
  const s = state;
  $("enabled").checked = s.enabled;

  let status = "";
  if (!s.enabled) status = T.off;
  else if (s.progress) status = T.pinging(s.progress.done + 1, s.progress.total, s.progress.current);
  else if (s.next_slot) status = T.next(clock(s.next_slot), remaining(s.next_slot));
  $("statusLine").textContent = status;

  $("bar").style.display = s.progress ? "" : "none";
  if (s.progress) $("barFill").style.width = `${((s.progress.done + 0.5) / s.progress.total) * 100}%`;

  const r = s.last_run;
  const sum = $("summaryLine");
  if (s.progress || !r || r.total === 0) {
    sum.textContent = s.enabled && !s.progress ? (r?.total === 0 ? T.noTools : T.waiting) : "";
    sum.className = "small muted";
  } else if (r.failed.length === 0) {
    sum.textContent = T.allOk(r.ok, r.total, when(r.at));
    sum.className = "small ok";
  } else {
    sum.textContent = T.someFail(r.ok, r.total, r.failed.join(", "));
    sum.className = "small bad";
  }

  $("homeTools").innerHTML = s.tools.map((t) => {
    let stat;
    const cur = s.progress && s.progress.current === t.name;
    if (cur) stat = `<span class="muted">…</span>`;
    else if (t.busy) stat = `<span class="muted">${t.busy === "installing" ? T.installing : T.signingIn}</span>`;
    else if (t.installed === null) stat = `<span class="faint">…</span>`;
    else if (!ready(t)) stat = `<button class="link" data-goto="settings">${t.installed ? T.signInNeeded : T.notInstalled} (${T.setup}) ›</button>`;
    else if (t.result) stat = `<span class="${t.result.ok ? "ok" : "bad"}" title="${esc(t.result.message)}">${t.result.ok ? "✓" : "✕"} ${when(t.result.at)}</span>`;
    else stat = `<span class="faint">${T.noRecord}</span>`;
    return `<div class="trow ${ready(t) && t.on ? "" : "dim"}">
      ${badge(t.id)}<span class="name grow">${esc(nameOf(t))}</span><span class="stat">${stat}</span>
      <label class="switch sm"><input type="checkbox" data-tool="${t.id}" ${t.on ? "checked" : ""} ${ready(t) ? "" : "disabled"}><span></span></label>
    </div>`;
  }).join("");

  const nextHm = s.next_slot ? clock(s.next_slot) : null;
  $("chips").innerHTML = s.schedule.map((m) => `<span class="chip ${hhmm(m) === nextHm && s.enabled ? "next" : ""}">${hhmm(m)}</span>`).join("");
  $("lastCallLine").textContent = r ? T.lastCall(r.origin, when(r.scheduled_for || r.at)) : '';
  $("runNow").disabled = s.running || !s.tools.some((t) => ready(t) && t.on);
}

/** Optional web connection of one Claude account: usage, Fable limit and reset coupons */
function claudeWebRow(s, id, q) {
  const ko = s.lang === "ko", web = s.claude_web?.[id];
  const who = q?.source !== "claude_web" ? [q?.account_email, q?.account_organization].filter(Boolean).join(" / ") : "";
  const name = web?.browser === "chrome" ? "Chrome" : "Edge";
  const text = web?.checked_at && !web.error ? (ko ? `연결됨 (${name})` : `connected (${name})`)
    : web?.enabled ? (ko ? "수신 대기" : "waiting for usage") : (ko ? "선택 연결, 초기화 쿠폰 표시에 필요" : "optional, needed for reset coupons");
  const choose = web?.window_open && web.multiple_organizations
    ? (ko ? "연결 창에서 조직을 선택한 뒤 창을 닫으세요" : "Choose the organization in the window, then close it") : "";
  const note = [webErrors[id] || web?.error, choose, web?.organization].filter(Boolean).map(esc).join("<br>");
  const same = q?.same_account ? `<br>${ko ? "두 Claude 행에 같은 계정이 연결되어 있습니다" : "Both Claude rows use the same account"}` : "";
  return `<div class="hint account-hint">${who ? `${esc(who)}<br>` : ""}<span class="row"><span class="grow">${ko ? "웹 잔여량" : "Web usage"}: ${text}</span>
    <button class="mini" data-web-connect="${id}" ${connectingWeb.has(id) ? "disabled" : ""}>${ko ? "웹 계정 연결" : "Connect web"}</button>
    ${web?.window_open ? `<button class="mini" data-web-close="${id}">${ko ? "창 닫기" : "Close window"}</button>` : ""}</span>${note}${same}</div>`;
}

function renderSettings() {
  const s = state;
  // Keep a half-typed code across the 5-second refreshes
  const typed = $("code-agy") ? $("code-agy").value : "";
  const hadFocus = document.activeElement && document.activeElement.id === "code-agy";
  $("connTools").innerHTML = s.tools.map((t) => {
    let right, extra = "";
    if (t.busy === "awaiting_code") {
      // Antigravity: the browser shows a code that has to be pasted back within ~60 seconds
      const left = Math.max(0, (t.code_deadline || 0) - Math.floor(Date.now() / 1000));
      right = `<input class="code" id="code-agy" placeholder="${T.pasteCode}" spellcheck="false" autocomplete="off">
        <button class="mini primary" data-code="${t.id}">OK</button>
        <button class="mini ghost" data-reopen="1" title="${T.reopen}">↗</button>`;
      extra = `<div class="hint code-hint">${T.codeHint(left)}</div>`;
    } else if (t.busy) right = `<span class="muted">${({ installing: T.installing, verifying: T.verifying })[t.busy] || T.signingIn}</span>`;
    else if (t.installed === null) right = `<span class="faint">…</span>`;
    else if (!t.installed) right = `<button class="mini primary" data-install="${t.id}">${T.install}</button>`;
    else {
      const signed = t.logged_in === true || (t.logged_in === null && t.result && t.result.ok);
      right = signed
        ? `<span class="ok">✓ ${T.signedIn}</span><button class="mini ghost" data-login="${t.id}" title="${T.signIn}">↻</button>`
        // Antigravity's sign-in state can't be checked, so its button stays neutral until a ping succeeds
        : `<span class="faint">${T.installed}</span><button class="mini ${t.logged_in === false ? "primary" : ""}" data-login="${t.id}">${T.signIn}</button>`;
    }
    const q = s.quotas?.[t.id];
    if (isClaude(t.id)) {
      if (!t.busy && t.logged_in === true) {
        right = `<span class="ok">✓ ${s.lang === 'ko' ? 'CLI 연결됨' : 'CLI connected'}</span><button class="mini ghost" data-reuse-claude="${t.id}" title="${s.lang === 'ko' ? '다시 로그인하지 않고 기존 연결 복구' : 'Repair the existing connection without signing in again'}">↻</button>`;
      }
      if (s.os === 'windows') extra += claudeWebRow(s, t.id, q);
    }
    if (t.id === 'codex' || t.id === 'codex_b') {
      const label = q?.error?.startsWith('CODEX_DUPLICATE_ACCOUNT') ? (s.lang === 'ko' ? '다른 계정으로 연결하세요' : 'Connect a different account')
        : q?.error?.startsWith('CODEX_ACCOUNT_MISMATCH') ? (s.lang === 'ko' ? '연결한 계정을 확인하세요' : 'Reconnect the expected account') : '';
      extra += `<div class="hint account-hint" title="${esc(q?.error || '')}">${esc(q?.account_email || (s.lang === 'ko' ? '이 행에 사용할 계정을 한 번 연결하세요' : 'Connect an account for this slot once'))}${label ? `<br>${label}` : ''}</div>`;
    }
    return `<div class="trow">${badge(t.id)}<span class="name grow">${esc(nameOf(t))}</span><span class="stat row">${right}</span></div>${extra}`;
  }).join("");
  if ($("code-agy")) {
    $("code-agy").value = typed;
    if (hadFocus || !typed) $("code-agy").focus();
  }

  const mac = s.os === "macos";
  $("webBrowserRow").style.display = mac ? "none" : "";
  for (const b of $("webBrowser").children) b.classList.toggle("on", b.dataset.browser === s.web_browser);
  $("modeMini").textContent = mac ? T.miniMac : T.miniWin;
  $("modeLaptop").textContent = mac ? T.laptopMac : T.laptopWin;
  for (const b of $("mode").children) b.classList.toggle("on", b.dataset.mode === s.mode);
  $("modeHint").textContent = s.mode === "mini" ? T.miniHint : mac ? T.laptopHintMac : T.laptopHintWin;
  $("wakeBox").style.display = s.mode === "laptop" ? "" : "none";
  $("wakeMsg").textContent = s.wake_message;

  if (document.activeElement !== $("workStart")) $("workStart").value = hhmm(s.work_start);
  if (document.activeElement !== $("firstPing")) $("firstPing").value = hhmm(s.first_ping);
  $("applyRec").style.display = s.first_ping === s.recommended_first ? "none" : "";
  $("applyRec").textContent = T.use(hhmm(s.recommended_first));
  $("count").textContent = s.pings_per_day;
  $("minus").disabled = s.pings_per_day <= 1;
  $("plus").disabled = s.pings_per_day >= 4;

  $("autostart").checked = s.autostart;
  $("quotaWidget").checked = s.widget_pinned;
  $("quotaWidgetRow").style.display = mac ? "none" : "";
  $("widgetAccess").style.display = mac ? "none" : "";
  $("trayTime").checked = s.show_time_in_tray;
  $("trayTimeRow").style.display = mac ? "" : "none";
  for (const b of $("lang").children) b.classList.toggle("on", b.dataset.lang === s.lang);
  $("version").textContent = T.version(s.version);
}

let lastHeight = 0;
function fit() {
  const h = Math.ceil(document.querySelector(".view.active").getBoundingClientRect().height);
  if (h && h !== lastHeight) {
    lastHeight = h;
    invoke("fit_panel", { height: h });
  }
}

function render() {
  T = I18N[state.lang] || I18N.en;
  applyStatic();
  renderHome();
  renderSettings();
  fit();
}

function show(v) {
  view = v;
  $("home").classList.toggle("active", v === "home");
  $("settings").classList.toggle("active", v === "settings");
  if (v === "settings") invoke("refresh_tools");
  fit();
}

async function refresh() {
  state = await invoke("get_state");
  render();
}

async function patch(p) {
  await invoke("update_settings", { patch: p });
  await refresh();
}

// Home
$("enabled").onchange = (e) => patch({ enabled: e.target.checked });
$("quotaWidget").onchange = async (e) => { await invoke("set_widget_pinned", { pinned: e.target.checked }); await refresh(); };
$("openWidget").onclick = () => invoke("set_widget_visible", { show: true });
$("openSettings").onclick = () => show("settings");
$("runNow").onclick = async () => { await invoke("run_now"); setTimeout(refresh, 300); };
$("log").onclick = () => invoke("open_log");
$("guide").onclick = () => invoke("show_guide");
$("quit").onclick = () => invoke("quit");
$("homeTools").onclick = (e) => { if (e.target.dataset.goto) show("settings"); };
$("homeTools").onchange = (e) => {
  const id = e.target.dataset.tool;
  if (id) patch({ tools_on: { [id]: e.target.checked } });
};

// Settings
$("back").onclick = () => show("home");
$("connTools").onclick = (e) => {
  const d = e.target.dataset;
  if (d.install) invoke("install_tool", { id: d.install }).then(refresh);
  if (d.login) invoke("login_tool", { id: d.login }).then(refresh).catch((err) => alert(err));
  if (d.reuseClaude) invoke("reuse_claude_connection", { id: d.reuseClaude }).then(refresh).catch((err) => alert(err));
  if (d.webConnect) connectWeb(d.webConnect);
  if (d.webClose) invoke("close_claude_web", { id: d.webClose }).then(refresh).catch((err) => { webErrors[d.webClose] = String(err); render(); });
  if (d.code) submitCode();
  if (d.reopen) invoke("reopen_sign_in");
};
$("connTools").onkeydown = (e) => { if (e.key === "Enter" && e.target.id === "code-agy") submitCode(); };

function submitCode() {
  const code = $("code-agy") ? $("code-agy").value : "";
  if (code.trim()) invoke("submit_code", { code }).then(refresh).catch((err) => alert(err));
}
$("webBrowser").onclick = (e) => { const b = e.target.dataset.browser; if (b) patch({ web_browser: b }); };
$("mode").onclick = (e) => { const m = e.target.dataset.mode; if (m) patch({ mode: m }); };
$("wakeOn").onclick = async () => { await invoke("set_wake", { on: true }); refresh(); };
$("wakeOff").onclick = async () => { await invoke("set_wake", { on: false }); refresh(); };
$("workStart").onchange = (e) => e.target.value && patch({ work_start: toMin(e.target.value) });
$("firstPing").onchange = (e) => e.target.value && patch({ first_ping: toMin(e.target.value) });
$("applyRec").onclick = () => patch({ first_ping: state.recommended_first });
async function connectWeb(id) {
  if (connectingWeb.has(id)) return;
  connectingWeb.add(id);
  delete webErrors[id];
  render();
  try { await invoke("connect_claude_web", { id }); }
  catch (error) { webErrors[id] = String(error); }
  finally { connectingWeb.delete(id); await refresh(); }
}
$("minus").onclick = () => patch({ pings_per_day: state.pings_per_day - 1 });
$("plus").onclick = () => patch({ pings_per_day: state.pings_per_day + 1 });
$("autostart").onchange = async (e) => { await invoke("set_autostart", { on: e.target.checked }); refresh(); };
$("trayTime").onchange = (e) => patch({ show_time_in_tray: e.target.checked });
$("lang").onclick = (e) => { const l = e.target.dataset.lang; if (l) patch({ lang: l }); };

document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") view === "settings" ? show("home") : invoke("hide_panel");
});

listen("changed", refresh);
listen("panel-shown", () => {
  // First-time users land in Settings to connect their services
  // …and anyone mid-way through the Antigravity code step goes straight back to the code box
  if (state && (!state.tools.some(ready) || state.tools.some((t) => t.busy === "awaiting_code"))) show("settings");
  invoke("refresh_tools");
  refresh();
});
listen("show-view", (e) => show(e.payload));
setInterval(refresh, 5000);
// Tick the code countdown every second while waiting for it
setInterval(() => { if (state && state.tools.some((t) => t.busy === "awaiting_code")) refresh(); }, 1000);
refresh();
