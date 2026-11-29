// Generic reCAPTCHA v3 score probe.
//
// Runs in the page realm after navigation and returns a JSON string:
//   { score, result, tokenLen, logs }
//
// The harness injects the target as globals before this runs:
//   __boKey, __boAction
//
// Edit freely — this file is read at runtime, so changes cost no rebuild.
(async () => {
  // Per-site defaults, overridable from the harness.
  const SITES = {
    'cleantalk.org': {
      key: '6LcoeZAsAAAAAPx8q1HUv9W1BFlTwVyKgSOTiI4U',
      action: 'score_test',
      verify: (token, action) => fetch('/api/recaptcha/verify', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest' },
        credentials: 'same-origin',
        body: JSON.stringify({ recaptcha: 'recaptcha-verify-v3', token, action }),
      }),
    },
    'recaptcha-demo.appspot.com': {
      key: '6LdKlZEpAAAAAAOQjzC2v_d36tWxCl6dWsozdSy9',
      action: 'examples/v3scores',
      verify: (token, action) =>
        fetch('/recaptcha-v3-verify.php?action=' + encodeURIComponent(action) + '&token=' + encodeURIComponent(token), { credentials: 'same-origin' }),
    },
  };
  const SITE = SITES[location.hostname] || {};
  const KEY = window.__boKey || SITE.key;
  const ACTION = window.__boAction || SITE.action;
  const t0 = Date.now();
  const since = () => ((Date.now() - t0) / 1000).toFixed(2) + 's';
  const logs = [];
  window.__probeLogs = logs;
  const log = (s) => logs.push(s);

  // Diagnostics that survive an unfinished run.
  try {
    const oe = console.error;
    console.error = function () {
      log('E:' + Array.from(arguments).map((a) => (a && a.stack) ? a.stack : String(a)).join(' '));
      return oe.apply(console, arguments);
    };
    window.addEventListener('error', (e) => log('WERR: ' + e.message + ' @' + e.filename + ':' + e.lineno));
    window.addEventListener('unhandledrejection', (e) =>
      log('REJ: ' + String((e.reason && (e.reason.stack || e.reason.message)) || e.reason)));
  } catch (e) { log('hook-err ' + e.message); }

  // Stage flags the harness polls with its OWN clock: `Date.now()` inside a
  // busy page is not a reliable wall clock in this engine yet.
  window.__stage = 'start';
  await new Promise((r) => setTimeout(r, 50));
  log('frames=' + document.querySelectorAll('iframe').length + '@' + since());

  // Load api.js for the key if the page has not already.
  if (!(window.grecaptcha && typeof grecaptcha.execute === 'function')) {
    try {
      await new Promise((res, rej) => {
        const s = document.createElement('script');
        s.src = 'https://www.google.com/recaptcha/api.js?render=' + KEY;
        s.onload = () => { log('api.loaded@' + since()); res(); };
        s.onerror = () => rej(new Error('api.js load failed'));
        document.head.appendChild(s);
      });
    } catch (e) { log('api-err ' + e.message); }
  }

  let token = '';
  try {
    token = await new Promise((res, rej) => {
      const t = setTimeout(() => rej(new Error('execute timeout 45s')), 45000);
      grecaptcha.ready(() => {
        window.__stage = 'ready';
        log('ready@' + since());
        // Marker for the iframe trace: everything after this line happened
        // because of execute(), so it separates "parent gave up early" from
        // "anchor answered with an error".
        try {
          (globalThis.__iflog || (globalThis.__iflog = [])).push(
            '>>> EXECUTE_START ' + String(KEY).slice(0, 12) + ' action=' + ACTION);
        } catch (_) {}
        Promise.resolve(grecaptcha.execute(KEY, { action: ACTION }))
          .then((v) => { clearTimeout(t); res(v); }, (e) => { clearTimeout(t); rej(e); });
      });
    });
  } catch (e) { log('exec-err ' + ((e && e.message) || e)); }
  window.__stage = token ? 'token' : 'token-failed';
  log('token@' + since() + ' len=' + (token ? token.length : 0));
  const publish = (obj) => {
    const s = JSON.stringify(obj);
    window.__probeResult = s;
    return s;
  };
  if (!token) return publish({ score: null, result: 'NO_TOKEN', tokenLen: 0, logs });

  // Verify server-side through the page's own endpoint when it has one.
  if (!SITE.verify) {
    log('no verify endpoint for ' + location.hostname);
    return publish({ score: null, result: 'TOKEN_ONLY', tokenLen: token.length, logs });
  }
  try {
    const r = await SITE.verify(token, ACTION);
    const text = await r.text();
    window.__stage = 'verified';
    log('verified@' + since());
    let score = null;
    try { score = JSON.parse(text).score; } catch (_) {}
    return publish({
      score: typeof score === 'number' ? score : null,
      result: 'HTTP ' + r.status + ' ' + text.slice(0, 400),
      tokenLen: token.length,
      logs,
    });
  } catch (e) {
    return publish({ score: null, result: 'VERIFY-ERR ' + e.message, tokenLen: token.length, logs });
  }
})()
