// Runs only on the Claude usage page in Earlybolt's dedicated browser profile.
(() => {
  if (location.origin !== 'https://claude.ai') return null;
  // Claude may show Settings as a window over a new chat. Earlybolt sets the overlay flag only
  // after it opened the usage address itself. Other pages, including chats, are never read.
  const usageAddress = /^\/settings\/usage\/?$/.test(location.pathname) || /^#\/?settings\/usage/.test(location.hash || '');
  if (!usageAddress && !(window.__earlyboltUsageOverlay && /^\/(?:new|welcome)?$/.test(location.pathname))) return null;
  // Read only the rendered Limit resets section. There is no documented coupon API.
  // Keep unparseable localized expiry dates as display text instead of guessing a timezone.
  const resetCredits = () => {
    if (typeof document.querySelectorAll !== 'function') return null;
    const text = node => String(node?.innerText || node?.textContent || '').trim();
    const lines = node => text(node).split(/\r?\n/).map(line => line.trim()).filter(Boolean);
    const isHeading = node => /^(?:limit resets?|resets|(?:제한|한도|리밋|사용량 한도) ?(?:초기화|리셋|재설정))$/i.test(text(node));
    const isResetButton = node => !node.disabled && /^(?:reset for free|use reset|무료로 ?(?:초기화|리셋|재설정)(?:하기)?|무료 (?:초기화|리셋|재설정)|(?:초기화|리셋|재설정) ?사용(?:하기)?|(?:초기화|리셋|재설정)하기)$/i.test(text(node));
    // Individual offers can have their own title, for example "Fable reset".
    const isOfferTitle = value => value.length <= 60 && /\bresets?\b|초기화|리셋|재설정/i.test(value);
    const headings = node => [...node.querySelectorAll('h1,h2,h3,h4,[role="heading"]')];
    const heading = headings(document).find(isHeading)
      || [...document.querySelectorAll('p,span,div,legend')].find(node => !node.children?.length && isHeading(node));
    if (!heading) return null;
    const details = node => {
      const rows = lines(node);
      const label = rows.find(line => (/expir|use by|만료|기한/i.test(line) && /\d|never|없음|없습니다/i.test(line)) || (/까지/.test(line) && /\d+\s*월/.test(line)));
      const time = [...node.querySelectorAll('time[datetime]')].map(t => Date.parse(t.getAttribute('datetime'))).find(Number.isFinite);
      if (!label && !Number.isFinite(time)) return null;
      const kind = rows.find(line => line !== label && isOfferTitle(line) && !isResetButton({ innerText: line }) && !isHeading({ innerText: line }));
      return {
        expires_at: Number.isFinite(time) ? Math.floor(time / 1000) : null,
        expiry_label: label ? label.slice(0, 140) : null,
        no_expiry: !!label && /never expires|no expir|기한 없음|만료 없음|만료일 없음/i.test(label),
        kind_label: kind || null
      };
    };
    let section = heading.parentElement, countOnly = null;
    for (let depth = 0; section && depth < 5; depth++, section = section.parentElement) {
      const content = text(section);
      if (content.length > 4000) break;
      if (headings(section).some(node => !isHeading(node) && !isOfferTitle(text(node)))) break;
      if (/\bno (?:limit )?resets?\b|현재 (?:초기화|리셋) 없음|(?:초기화|리셋|재설정)(?:가|이|권이)? ?없/i.test(content)) {
        return { available_count: 0, credits: [] };
      }
      const buttons = [...section.querySelectorAll('button')].filter(isResetButton);
      const countLabel = content.match(/(\d+)\s*(?:resets? available|available|(?:회|개|건)(?:의 (?:초기화|리셋))? ?사용 가능)|사용 가능[^\d\n]{0,8}(\d+)\s*(?:회|개|건)/i);
      const count = countLabel ? Number(countLabel[1] || countLabel[2]) : buttons.length;
      if (!count || count > 1000) continue;
      // The count often sits beside the heading. Keep looking outward for the offers themselves.
      if (!buttons.length) { countOnly ||= { available_count: count, credits: null }; continue; }
      const credits = buttons.map(button => {
        let card = button.parentElement;
        for (let n = 0; card && n < 4; n++, card = card.parentElement) {
          if ([...card.querySelectorAll('button')].filter(isResetButton).length > 1) break;
          const value = details(card);
          if (value) return value;
          if (card === section) break;
        }
        return { expires_at: null, expiry_label: null, no_expiry: false, kind_label: null };
      });
      return { available_count: count, credits };
    }
    // A collapsed section can provide a count without exposing individual coupon dates.
    return countOnly;
  };
  const now = Date.now();
  const state = window.__earlyboltUsageState ||= { started: now, next: 0, busy: false, organization: null, result: { status: 'waiting' } };
  // Only the non-secret selected organization ID is read, never sessionKey or an auth token.
  const selected = document.cookie.split(';').map(part => part.trim()).find(part => part.startsWith('lastActiveOrg='));
  const selectedId = selected ? decodeURIComponent(selected.slice('lastActiveOrg='.length)) : null;
  // Switching between a personal and a company organization must not leave the other one's figures.
  if (state.organization && selectedId && state.organization !== selectedId && !state.busy) {
    state.next = 0;
    state.result = { status: 'waiting' };
  }
  if (!state.busy && now >= state.next) {
    state.busy = true;
    state.next = now + 300_000;
    (async () => {
      try {
        const get = async (path) => {
          const response = await fetch(path, {
            method: 'GET', credentials: 'same-origin', redirect: 'error',
            headers: { accept: 'application/json' }, signal: AbortSignal.timeout(15_000)
          });
          if (!response.ok) throw new Error(response.status === 401 || response.status === 403 ? 'login_required' : response.status === 429 ? 'rate_limited' : 'request_failed');
          return response.json();
        };
        const organizations = await get('/api/organizations');
        if (!Array.isArray(organizations)) throw new Error('invalid_response');
        const candidates = organizations.filter(org => /^[a-f0-9-]{36}$/i.test(org?.uuid) && (!Array.isArray(org.capabilities) || org.capabilities.includes('chat')));
        const org = candidates.find(item => item.uuid === selectedId) || (candidates.length === 1 ? candidates[0] : null);
        if (!org) throw new Error('select_organization');
        state.organization = org.uuid;
        const usage = await get(`/api/organizations/${org.uuid}/usage`);
        const snapshot = { checked_at: Math.floor(Date.now() / 1000), source: 'claude_web' };
        for (const key of ['five_hour', 'seven_day']) {
          const value = usage?.[key];
          if (typeof value?.utilization === 'number' && Number.isFinite(value.utilization)
              && value.utilization >= 0 && value.utilization <= 100 && typeof value.resets_at === 'string') {
            const reset = Date.parse(value.resets_at);
            if (Number.isFinite(reset) && reset > Date.now()) snapshot[key] = { utilization: value.utilization, resets_at: Math.floor(reset / 1000) };
          }
        }
        if (!snapshot.five_hour && !snapshot.seven_day) throw new Error('no_usage_windows');
        // Weekly limits for a single model, such as Fable on premium seats.
        snapshot.model_limits = (Array.isArray(usage.limits) ? usage.limits : []).filter(row =>
          row?.kind === 'weekly_scoped' && typeof row.scope?.model?.display_name === 'string' && Number.isFinite(row.percent))
          .slice(0, 4).map(row => ({ display_name: row.scope.model.display_name.slice(0, 80), utilization: row.percent,
            resets_at: Number.isFinite(Date.parse(row.resets_at)) ? Math.floor(Date.parse(row.resets_at) / 1000) : null }));
        if (typeof org.name === 'string') snapshot.organization = org.name.slice(0, 80);
        state.result = { status: 'ready', snapshot, multiple_organizations: candidates.length > 1 };
      } catch (error) {
        const known = ['login_required', 'rate_limited', 'request_failed', 'invalid_response', 'select_organization', 'no_usage_windows'];
        state.result = { status: known.includes(error?.message) ? error.message : 'request_failed' };
      } finally { state.busy = false; }
    })();
  }
  if (state.result.status === 'ready') {
    state.result.snapshot.reset_credits = resetCredits();
    // The section renders shortly after the page opens. Until then its absence means nothing.
    state.result.resets_pending = !state.result.snapshot.reset_credits && now - state.started < 30_000;
  }
  return JSON.stringify(state.result);
})()
