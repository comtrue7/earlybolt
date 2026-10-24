// Runs only on the Claude usage page in Earlybolt's dedicated browser profile.
(() => {
  if (location.origin !== 'https://claude.ai' || !/^\/settings\/usage\/?$/.test(location.pathname)) return null;
  // Read only the rendered Resets section. There is no documented coupon API.
  // Keep unparseable localized expiry dates as display text instead of guessing a timezone.
  const resetCredits = () => {
    if (typeof document.querySelectorAll !== 'function') return null;
    const text = node => String(node?.innerText || node?.textContent || '').trim();
    const isHeading = node => /^(?:limit resets?|resets|제한 초기화|한도 초기화)$/i.test(text(node));
    const heading = [...document.querySelectorAll('h1,h2,h3,h4,[role="heading"]')].find(isHeading);
    if (!heading) return null;
    const isResetButton = node => !node.disabled && /^(?:reset for free|use reset|무료로 초기화|무료 초기화|무료로 재설정|초기화 사용|초기화하기)$/i.test(text(node));
    const expiry = node => {
      const lines = text(node).split(/\r?\n/).map(line => line.trim()).filter(Boolean);
      const label = lines.find(line => /expir|만료|기한/i.test(line) && /\d|never|없음|없습니다/i.test(line));
      const time = [...node.querySelectorAll('time[datetime]')].map(t => Date.parse(t.getAttribute('datetime'))).find(Number.isFinite);
      if (!label && !Number.isFinite(time)) return null;
      return {
        expires_at: Number.isFinite(time) ? Math.floor(time / 1000) : null,
        expiry_label: label ? label.slice(0, 140) : null,
        no_expiry: !!label && /never expires|no expir|기한 없음|만료 없음|만료일 없음/i.test(label)
      };
    };
    let section = heading.parentElement;
    for (let depth = 0; section && depth < 5; depth++, section = section.parentElement) {
      const content = text(section);
      if (content.length > 4000) break;
      const headings = [...section.querySelectorAll('h1,h2,h3,h4,[role="heading"]')];
      if (headings.some(node => !isHeading(node))) break;
      if (/\bno (?:limit )?resets?(?: available)?\b|현재 초기화 없음|초기화(?:가|권이)? 없/i.test(content)) {
        return { available_count: 0, credits: [] };
      }
      const buttons = [...section.querySelectorAll('button')].filter(isResetButton);
      const countLabel = content.match(/(\d+)\s*(?:resets? available|available|회 사용 가능|개 사용 가능)/i);
      const count = countLabel ? Number(countLabel[1]) : buttons.length;
      if (!count || count > 1000) continue;
      const credits = buttons.map(button => {
        let card = button.parentElement;
        for (let n = 0; card && n < 4; n++, card = card.parentElement) {
          if ([...card.querySelectorAll('button')].filter(isResetButton).length > 1) break;
          const value = expiry(card);
          if (value) return value;
          if (card === section) break;
        }
        return { expires_at: null, expiry_label: null, no_expiry: false };
      });
      // A collapsed section can provide a count without exposing individual coupon dates.
      return { available_count: count, credits: credits.length ? credits : null };
    }
    return null;
  };
  const now = Date.now();
  const state = window.__earlyboltUsageState ||= { next: 0, busy: false, result: { status: 'waiting' } };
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
        // Only the non-secret selected organization ID is read, never sessionKey or an auth token.
        const selected = document.cookie.split(';').map(part => part.trim()).find(part => part.startsWith('lastActiveOrg='));
        const selectedId = selected ? decodeURIComponent(selected.slice('lastActiveOrg='.length)) : null;
        const org = candidates.find(item => item.uuid === selectedId) || (candidates.length === 1 ? candidates[0] : null);
        if (!org) throw new Error('select_organization');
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
        state.result = { status: 'ready', snapshot };
      } catch (error) {
        const known = ['login_required', 'rate_limited', 'request_failed', 'invalid_response', 'select_organization', 'no_usage_windows'];
        state.result = { status: known.includes(error?.message) ? error.message : 'request_failed' };
      } finally { state.busy = false; }
    })();
  }
  if (state.result.status === 'ready') state.result.snapshot.reset_credits = resetCredits();
  return JSON.stringify(state.result);
})()
