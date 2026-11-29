// Cross-origin iframe support.
//
// A script-injected <iframe src="https://other-origin/…"> must actually LOAD:
// fetch its document, run its scripts in a child realm, fire `load`, and route
// `postMessage` (including transferred MessagePorts) in both directions. Before
// this module such a frame only got a SecurityError Proxy with no document, so
// any widget that lives in a cross-origin frame — reCAPTCHA v3's anchor frame
// is the canonical one — never started, and the parent fell back to an error
// token.
//
// Runs after dom_bootstrap (which installs the lazy `contentWindow` getter) and
// after window_bootstrap (whose MessagePort/postMessage this relies on).
//
// Debug: set BROWSER_OXIDE_DEBUG_IFRAME=1 to collect a trace in
// `globalThis.__iflog`.
((globalThis) => {
  // Opt-in: materializing every cross-origin frame means fetching its document
  // and running its scripts in a child realm, which is expensive during
  // navigation and still incomplete (nested frames, per-frame DOM). Enabled by
  // BROWSER_OXIDE_CROSS_ORIGIN_IFRAMES=1 until that work lands.
  if (globalThis.__bo_cross_origin_iframes === false) return;

  const core = Deno.core;
  const ops = core.ops;
  // Node wrapping + per-document helpers from dom_bootstrap.js. Captured here
  // because cleanup_bootstrap.js removes the global right after bootstrap.
  const BO = globalThis.__bo_iframe || {};
  const LOG = (globalThis.__iflog = globalThis.__iflog || []);
  const _debug = globalThis.__bo_iframe_debug === true;
  const log = (s) => { if (!_debug) return; try { LOG.push(String(s).slice(0, 400)); } catch (_) {} };

  const NATIVE = Symbol.for('__browser_oxide_native__');
  const STATES = new WeakMap();
  let nextRealmId = 900000;

  const abs = (u) => { try { return new URL(u, location.href).href; } catch (_) { return u; } };
  const org = (u) => { try { return new URL(u, location.href).origin; } catch (_) { return ''; } };
  const parentOrigin = () => (location && location.origin) || '';

  function mkNative(name, fn) {
    try {
      Object.defineProperty(fn, 'name', { value: name, configurable: true });
      Object.defineProperty(fn, NATIVE, { value: name, configurable: true });
    } catch (_) {}
    return fn;
  }

  // --- child-realm bootstrap -------------------------------------------------
  // Runs INSIDE the child realm: EventTarget, __deliverMessage, postMessage to
  // parent, console passthrough.
  const CHILD_BOOT = `
(function(){
  var NT = Symbol.for('__browser_oxide_native__');
  var L = Object.create(null);
  function n(fn, nm){try{Object.defineProperty(fn,'name',{value:nm,configurable:true});
    Object.defineProperty(fn,NT,{value:nm,configurable:true});}catch(_){}return fn;}
  function ael(t, fn){ if(!(typeof fn==='function'||(fn&&typeof fn.handleEvent==='function')))return;
    t=String(t); (L[t]||(L[t]=[])).push(fn); }
  function rel(t, fn){ var a=L[String(t)]; if(a){var i=a.indexOf(fn); if(i>=0)a.splice(i,1);} }
  function de(ev){ try{ var t=ev&&ev.type, a=L[t];
    if(a)a.slice().forEach(function(h){try{(typeof h==='function'?h:h.handleEvent).call(globalThis,ev);}catch(_){}});
    var on=globalThis['on'+t]; if(typeof on==='function'){try{on.call(globalThis,ev);}catch(_){}} }catch(_){} return true; }
  Object.defineProperty(globalThis,'addEventListener',{value:n(ael,'addEventListener'),writable:true,configurable:true});
  Object.defineProperty(globalThis,'removeEventListener',{value:n(rel,'removeEventListener'),writable:true,configurable:true});
  Object.defineProperty(globalThis,'dispatchEvent',{value:n(de,'dispatchEvent'),writable:true,configurable:true});
  Object.defineProperty(globalThis,'__deliverMessage',{configurable:true,value:function(data,origin,source,ports){
    Promise.resolve().then(function(){try{de(new MessageEvent('message',{data:data,origin:origin||'',source:source||null,ports:ports||[]}));}catch(_){}});
  }});
  // Outgoing messages from the framed document are visible to the harness.
  var _pm = globalThis.postMessage;
  Object.defineProperty(globalThis,'postMessage',{configurable:true,writable:true,value:n(function(a,b,c){
    try{ globalThis.__childLog('post', 'to-parent ' + String(typeof a) + ' ' + (function(){try{return JSON.stringify(a).slice(0,160);}catch(_){return '?';}})() + ' ports=' + (Array.isArray(c)?c.length:(b&&b.transfer?b.transfer.length:0))); }catch(_){}
    return _pm.apply(globalThis, arguments);
  },'postMessage')});
  // console -> parent log
  var c={}; ['log','warn','error','info','debug'].forEach(function(k){
    c[k]=n(function(){try{globalThis.__childLog&&globalThis.__childLog(k,Array.prototype.map.call(arguments,function(a){
      try{return (a&&a.stack)?a.stack:String(a);}catch(_){return '?';}}).join(' '));}catch(_){}},k);
  });
  Object.defineProperty(globalThis,'console',{value:c,writable:true,configurable:true});
  // Mark channels created inside this frame so port traffic can be attributed.
  try{
    var _MC = globalThis.MessageChannel;
    if (_MC) {
      var T = class MessageChannel extends _MC {
        constructor(){ super();
          try{ this.port1.__realm='child'; this.port2.__realm='child'; }catch(_){}
          try{ globalThis.__childLog('mc','new child channel #' + this.port1.__pid + '/#' + this.port2.__pid); }catch(_){}
        }
      };
      Object.defineProperty(globalThis,'MessageChannel',{value:T,writable:true,configurable:true});
    }
  }catch(_){}
})();
`;

  // --- a self-contained document for the framed page -------------------------
  // NOT delegated to the parent's DOM. `parentDoc.createElement` allocates in
  // the parent's Rust DOM, so an element the frame builds belongs to the wrong
  // document, and a `<script>` it inserts runs through the parent's insertion
  // hook — i.e. in the PARENT realm. A framed widget that builds its own UI
  // (reCAPTCHA's anchor creates the badge and its bframe iframe) then silently
  // never completes. This is a small but real DOM: a tree, attributes,
  // queries, and the two insertion side effects that matter (script execution
  // and iframe loading) in the CHILD realm.
  function runScriptEl(el, srcUrl) {
    try {
      const type = String((el.getAttribute && el.getAttribute('type')) || '').toLowerCase();
      if (type && type !== 'text/javascript' && type !== 'application/javascript' && type !== 'module') return;
      const src = el.getAttribute && el.getAttribute('src');
      if (src) {
        let abs = String(src);
        if (abs.startsWith('//')) abs = 'https:' + abs;
        try { abs = new URL(abs, srcUrl).href; } catch (_) {}
        const code = ops.op_net_fetch_sync(abs, srcUrl);
        log('child-script external ' + abs.slice(-40) + ' (' + (code ? code.length : 0) + 'B)');
        if (code && typeof code === 'string' && typeof el.__evalInRealm === 'function') el.__evalInRealm(code);
      } else {
        const inline = el.textContent || '';
        if (inline.trim() && typeof el.__evalInRealm === 'function') {
          log('child-script inline (' + inline.length + 'B)');
          el.__evalInRealm(inline);
        }
      }
    } catch (e) { log('run-script-err ' + e); }
  }

  function materialize(el, srcUrl) {
    const realmId = nextRealmId++;
    let cw = null;
    try {
      const got = ops.op_create_child_realm(realmId);
      if (got && typeof got === 'object') cw = got;
    } catch (e) { log('realm-err ' + e); }
    if (!cw) return null;

    const sp = (k, v) => { try { ops.op_set_child_realm_prop(realmId, k, v); } catch (_) {} };
    // Some window properties are ACCESSORS inherited from `Window.prototype`
    // (`location` is the dangerous one: its setter navigates). Writing them with
    // `sp` invokes that setter inside the parent's closure and navigates the
    // TOP document to the frame URL. Define them as own data properties from
    // inside the realm instead, which shadows the accessor.
    const _deferred = Object.create(null);
    const spDef = (k, v) => {
      try {
        _deferred[k] = v;
        ops.op_set_child_realm_prop(realmId, '__bo_pending', _deferred);
      } catch (_) {}
    };
    const flushDefs = () => {
      try {
        ops.op_eval_in_child_realm(realmId, [
          '(function(){',
          '  var P = globalThis.__bo_pending || {};',
          '  Object.keys(P).forEach(function(k){',
          '    try { Object.defineProperty(globalThis, k, { value: P[k], writable: true, enumerable: true, configurable: true }); } catch (_) {}',
          '  });',
          '  try { delete globalThis.__bo_pending; } catch (_) {}',
          '})();',
        ].join('\n'));
      } catch (e) { log('flush-defs-err ' + e); }
    };
    const evalIn = (code) => { try { ops.op_eval_in_child_realm(realmId, code); } catch (e) { log('eval-err ' + e); } };
    const dispatchInRealm = (code) => { try { ops.op_eval_in_child_realm(realmId, 'try{' + code + '}catch(_){}'); } catch (e) { log('dispatch-err ' + e); } };

    // location
    let U = null;
    try { U = new URL(srcUrl); } catch (_) {}
    const loc = {
      href: srcUrl,
      origin: U ? U.origin : '',
      pathname: U ? U.pathname : '/',
      search: U ? U.search : '',
      hash: U ? U.hash : '',
      host: U ? U.host : '',
      hostname: U ? U.hostname : '',
      port: U ? U.port : '',
      protocol: U ? U.protocol : 'https:',
      ancestorOrigins: [],
      assign() {}, replace() {}, reload() {},
      toString() { return srcUrl; },
    };

    const state = { contentWindow: null, contentDocument: null, realmId, srcUrl, processed: false, el };

    // child -> parent postMessage.
    // The framed widget hands its control port to the parent this way
    // (`postMessage(payload, [port])`), so the transfer list has to survive the
    // hop: both realms share one isolate, so the real MessagePort objects are
    // forwarded by reference (a browser transfers them; observably identical).
    const childPostToParent = function postMessage(msg, origin, transfer) {
      // Overloads: (msg, transfer) | (msg, origin, transfer) | (msg, options)
      // MessageEvent.origin is the SENDER's origin (this frame's), never the
      // requested targetOrigin.
      let o = loc.origin;
      let xfer = null;
      if (arguments.length >= 3) {
        xfer = transfer;
      } else if (Array.isArray(origin)) {
        xfer = origin;
      } else if (origin && typeof origin === 'object') {
        xfer = origin.transfer;
      }
      let ports = [];
      if (Array.isArray(xfer)) ports = xfer.slice();
      log('c2p ports=' + ports.length + (ports.length ? ' [' + ports.map((x) => '#' + (x && x.__pid)).join(',') + ']' : ''));
      Promise.resolve().then(() => {
        try {
          globalThis.dispatchEvent(new MessageEvent('message', {
            data: msg, origin: o,
            // `event.source` must be the SAME WindowProxy the parent reads as
            // `iframe.contentWindow`; widgets compare the two identities
            // before trusting a transferred port.
            source: (state && state.contentWindow) || cw,
            ports: ports,
          }));
        } catch (e) { log('c2p-err ' + e); }
      });
    };

    // Placeholder until the framed markup is parsed into the shared arena
    // below. The frame's real `Document` replaces it there; if the fetch or
    // parse fails the frame simply has no document, exactly like a failed
    // navigation.
    const doc = null;

    // Copy the parent's globals so the framed document sees a full window
    // (Worker, Blob, crypto, WebAssembly, IDBFactory, …). reCAPTCHA's anchor
    // frame hard-requires Worker, so a hand-picked list is never enough.
    // Frame-specific bindings are written AFTER this and win.
    // `Object.keys` (enumerable own props only) — NOT `getOwnPropertyNames`.
    // The latter also lists the isolate's non-enumerable intrinsics
    // (Object/Array/Function/Promise/Error/Uint8Array…), which would replace
    // the child context's own genuine intrinsics with the parent's. A child
    // realm must keep its own.
    //
    // Network + event primitives are excluded from the copy as well: the
    // parent's `fetch`/`XMLHttpRequest` closures captured the PARENT's
    // location, so a relative URL inside the frame resolved against the top
    // document and sent the wrong Origin header. The child gets its own
    // wrappers below.
    const SKIP = new Set([
      'document', 'location', 'parent', 'top', 'self', 'window', 'frames',
      'globalThis', 'postMessage', 'navigator', 'history', 'localStorage',
      'sessionStorage', 'screen', 'name', 'closed', 'frameElement',
      'innerWidth', 'innerHeight', 'outerWidth', 'outerHeight', 'length',
      'devicePixelRatio', 'origin', 'opener', 'onmessage',
      'fetch', 'XMLHttpRequest', 'Request', 'Response', 'Headers',
    ]);
    // NOTE: Event/CustomEvent/MessageEvent/EventTarget/MessageChannel/
    // MessagePort are deliberately NOT skipped. A fresh v8::Context has the
    // V8 intrinsics but none of the DOM event classes, and the ports handed to
    // this frame were created by the parent's MessagePort class — the child
    // must use that same class or the pairing registry and `instanceof` differ.
    try {
      // Batch: build ONE plain object and hand it over in a single op call,
      // then copy it inside the realm. Per-property `op_set_child_realm_prop`
      // cost a ContextScope switch each — several hundred of them, which was
      // a large part of the frame's start-up.
      const _bundle = Object.create(null);
      for (const k of Object.getOwnPropertyNames(globalThis)) {
        if (SKIP.has(k)) continue;
        if (k.startsWith('__')) continue;
        if (/^\d+$/.test(k)) continue;
        let v;
        try { v = globalThis[k]; } catch (_) { continue; }
        if (v === undefined) continue;
        _bundle[k] = v;
      }
      sp('__bo_bundle', _bundle);
      ops.op_eval_in_child_realm(realmId, [
        '(function(){',
        '  var B = globalThis.__bo_bundle;',
        '  if (!B) return;',
        '  var ks = Object.keys(B);',
        '  for (var i = 0; i < ks.length; i++) {',
        '    var k = ks[i];',
        '    try { Object.defineProperty(globalThis, k, { value: B[k], writable: true, enumerable: true, configurable: true }); } catch (_) {}',
        '  }',
        '  try { delete globalThis.__bo_bundle; } catch (_) {}',
        '})();',
      ].join('\n'));
    } catch (e) { log('globals-copy-err ' + e); }

    spDef('document', doc);
    spDef('location', loc);
    spDef('origin', loc.origin);
    spDef('name', '');
    spDef('closed', false);
    spDef('frameElement', null);
    sp('devicePixelRatio', globalThis.devicePixelRatio || 1);
    sp('innerWidth', el.clientWidth || 320);
    sp('innerHeight', el.clientHeight || 60);
    sp('outerWidth', globalThis.outerWidth || 1512);
    sp('outerHeight', globalThis.outerHeight || 982);
    spDef('screen', globalThis.screen);
    // Child-scoped `fetch`/`XMLHttpRequest`. The parent's closures captured the
    // TOP window's location, so a relative URL inside the frame resolved
    // against the parent document and carried the parent's Origin. Resolve
    // against this frame's URL and stamp this frame's origin explicitly.
    try {
      const _parentFetch = globalThis.fetch;
      const childFetch = function fetch(input, init) {
        let url = (input && input.url) || String(input);
        try { url = new URL(url, loc.href).href; } catch (_) {}
        const opts = Object.assign({}, init || {});
        const h = Object.assign({}, (opts && opts.headers) || {});
        try { h['x-browser-oxide-origin'] = loc.origin; } catch (_) {}
        opts.headers = h;
        log('child-fetch ' + String(opts.method || 'GET') + ' ' + url.slice(0, 130));
        return _parentFetch.call(globalThis, url, opts);
      };
      sp('fetch', childFetch);
    } catch (e) { log('child-fetch-err ' + e); }

    // The parent's XMLHttpRequest/Headers/Request/Response were skipped above
    // (their closures captured the TOP window), so the child must get its own.
    // reCAPTCHA talks to `api2/reload` over XHR; with the global missing the
    // request is silently skipped and the widget never gets a token.
    try {
      const _P = globalThis;
      const resolveUrl = (u) => {
        let s = String(u);
        try { s = new URL(s, loc.href).href; } catch (_) {}
        return s;
      };

      // Headers — minimal but spec-shaped.
      const ChildHeaders = class Headers {
        constructor(init) {
          this._h = Object.create(null);
          if (init) {
            if (Array.isArray(init)) init.forEach(([k, v]) => this.append(k, v));
            else if (init instanceof ChildHeaders) init.forEach((v, k) => this.append(k, v));
            else if (typeof init.forEach === 'function') init.forEach((v, k) => this.append(k, v));
            else Object.keys(init).forEach((k) => this.append(k, init[k]));
          }
        }
        append(k, v) { this._h[String(k).toLowerCase()] = String(v); }
        set(k, v) { this._h[String(k).toLowerCase()] = String(v); }
        get(k) { const v = this._h[String(k).toLowerCase()]; return v === undefined ? null : v; }
        has(k) { return Object.prototype.hasOwnProperty.call(this._h, String(k).toLowerCase()); }
        delete(k) { delete this._h[String(k).toLowerCase()]; }
        forEach(fn, thisArg) { Object.keys(this._h).forEach((k) => fn.call(thisArg, this._h[k], k, this)); }
        keys() { return Object.keys(this._h)[Symbol.iterator](); }
        values() { return Object.keys(this._h).map((k) => this._h[k])[Symbol.iterator](); }
        entries() { return Object.keys(this._h).map((k) => [k, this._h[k]])[Symbol.iterator](); }
        [Symbol.iterator]() { return this.entries(); }
      };
      sp('Headers', ChildHeaders);

      // Request / Response — thin wrappers so feature detection passes.
      const ChildRequest = class Request {
        constructor(input, init) {
          init = init || {};
          this.url = resolveUrl((input && input.url) || input);
          this.method = String(init.method || (input && input.method) || 'GET').toUpperCase();
          this.headers = new ChildHeaders(init.headers || (input && input.headers));
          this.body = init.body === undefined ? (input && input.body) : init.body;
          this.credentials = init.credentials || 'same-origin';
          this.mode = init.mode || 'cors';
          this.cache = init.cache || 'default';
          this.redirect = init.redirect || 'follow';
          this.referrer = init.referrer || 'about:client';
          this.signal = init.signal || null;
        }
        clone() { return new ChildRequest(this.url, { method: this.method, headers: this.headers, body: this.body }); }
        text() { return Promise.resolve(String(this.body === undefined || this.body === null ? '' : this.body)); }
        json() { return this.text().then((t) => JSON.parse(t)); }
      };
      sp('Request', ChildRequest);

      const ChildResponse = class Response {
        constructor(body, init) {
          init = init || {};
          this._body = body === undefined || body === null ? '' : String(body);
          this.status = init.status === undefined ? 200 : init.status;
          this.ok = this.status >= 200 && this.status < 300;
          this.statusText = init.statusText || '';
          this.headers = new ChildHeaders(init.headers);
          this.url = init.url || loc.href;
          this.redirected = false;
          this.type = 'basic';
          this.bodyUsed = false;
        }
        text() { this.bodyUsed = true; return Promise.resolve(this._body); }
        json() { return this.text().then((t) => JSON.parse(t)); }
        clone() { return new ChildResponse(this._body, { status: this.status, headers: this.headers, url: this.url }); }
      };
      sp('Response', ChildResponse);

      // XMLHttpRequest over the parent's, with the frame's URL/origin.
      const ParentXHR = _P.XMLHttpRequest;
      if (ParentXHR) {
        const ChildXHR = class XMLHttpRequest extends _P.EventTarget {
          constructor() {
            super();
            this._x = new ParentXHR();
            this.readyState = 0;
            this.status = 0;
            this.statusText = '';
            this.response = null;
            this.responseText = '';
            this.responseType = '';
            this.responseURL = '';
            this.withCredentials = false;
            this.timeout = 0;
            this.upload = { addEventListener() {}, removeEventListener() {} };
            const self = this;
            const mirror = (ev) => {
              self.readyState = self._x.readyState;
              self.status = self._x.status;
              self.statusText = self._x.statusText;
              self.response = self._x.response;
              self.responseText = self._x.responseText;
              self.responseURL = self._x.responseURL;
              try { self.dispatchEvent(new MessageEvent(ev.type, {})); } catch (_) {}
              try { self.dispatchEvent(new Event(ev.type)); } catch (_) {}
              const h = self['on' + ev.type];
              if (typeof h === 'function') { try { h.call(self, ev); } catch (_) {} }
            };
            ['readystatechange', 'load', 'loadend', 'error', 'abort', 'timeout', 'progress']
              .forEach((t) => { try { this._x.addEventListener(t, mirror); } catch (_) {} });
            try {
              this._x.addEventListener('loadend', () => {
                const dt = (self._t0 && typeof performance !== 'undefined' && performance.now)
                  ? Math.round(performance.now() - self._t0) : -1;
                log('child-xhr done ' + dt + 'ms ' + String(self._url || '').slice(-50));
              });
            } catch (_) {}
          }
          open(method, url, async, user, password) {
            const abs = resolveUrl(url);
            this._url = abs;
            this._t0 = (typeof performance !== 'undefined' && performance.now) ? performance.now() : 0;
            log('child-xhr ' + String(method).toUpperCase() + ' ' + abs.slice(0, 130));
            this._x.open(method, abs, async === undefined ? true : async, user, password);
            this.readyState = this._x.readyState;
          }
          setRequestHeader(k, v) {
            try { this._x.setRequestHeader('x-browser-oxide-origin', loc.origin); } catch (_) {}
            this._x.setRequestHeader(k, v);
          }
          getResponseHeader(k) { return this._x.getResponseHeader(k); }
          getAllResponseHeaders() { return this._x.getAllResponseHeaders(); }
          send(body) { this._x.send(body); }
          abort() { this._x.abort(); }
        };
        Object.defineProperty(ChildXHR, 'UNSENT', { value: 0 });
        Object.defineProperty(ChildXHR, 'OPENED', { value: 1 });
        Object.defineProperty(ChildXHR, 'HEADERS_RECEIVED', { value: 2 });
        Object.defineProperty(ChildXHR, 'LOADING', { value: 3 });
        Object.defineProperty(ChildXHR, 'DONE', { value: 4 });
        sp('XMLHttpRequest', ChildXHR);
      }
    } catch (e) { log('child-net-err ' + e); }

    spDef('navigator', globalThis.navigator);
    spDef('history', { length: 1, state: null, pushState() {}, replaceState() {}, back() {}, forward() {}, go() {} });
    spDef('localStorage', { getItem() { return null; }, setItem() {}, removeItem() {}, clear() {}, key() { return null; }, get length() { return 0; } });
    spDef('sessionStorage', { getItem() { return null; }, setItem() {}, removeItem() {}, clear() {}, key() { return null; }, get length() { return 0; } });
    // `parent`/`top` from a cross-origin frame are WindowProxies with Chrome's
    // cross-origin restrictions: `postMessage` works, everything else throws
    // SecurityError. The SAME object is handed to the child as
    // `__msgSource`/`event.source`, so `event.source === window.parent` holds
    // inside the frame — widgets compare those identities.
    const crossOriginParent = new Proxy({}, {
      get(_t, p) {
        if (typeof p === 'symbol') {
          // `Symbol.toStringTag` is readable cross-origin in Chrome.
          if (p === Symbol.toStringTag) return 'Window';
          return undefined;
        }
        if (p === 'postMessage') return childPostToParent;
        if (p === 'closed') return false;
        if (p === 'length' || p === 'frames') return 0;
        if (p === 'top' || p === 'parent' || p === 'self' || p === 'window') return crossOriginParent;
        // `then` MUST be undefined: `await parent` / `Promise.resolve(parent)`
        // probes it, and throwing there aborts the caller's promise chain.
        if (p === 'then') return undefined;
        if (p === 'opener') return null;
        if (p === 'blur' || p === 'focus' || p === 'close') return () => {};
        throw new DOMException(
          'Blocked a frame with origin "' + loc.origin + '" from accessing a cross-origin frame.',
          'SecurityError'
        );
      },
      set(_t, p) {
        throw new DOMException(
          'Blocked a frame with origin "' + loc.origin + '" from accessing a cross-origin frame.',
          'SecurityError'
        );
      },
      has(_t, p) { return p === 'postMessage'; },
      ownKeys() { return []; },
      getOwnPropertyDescriptor() { return undefined; },
    });
    spDef('parent', crossOriginParent);
    spDef('top', crossOriginParent);
    sp('__msgSource', crossOriginParent);
    spDef('self', cw);
    spDef('window', cw);
    spDef('frames', cw);
    spDef('length', 0);
    spDef('postMessage', childPostToParent);
    sp('__childLog', (kind, msg) => log('child.' + kind + ': ' + msg));

    flushDefs();
    evalIn(CHILD_BOOT);
    // Debug-only: wrap timer callbacks so a throw inside the frame's async work
    // is reported. deno_core dispatches `unhandledrejection` on the MAIN realm
    // only, so a frame's failures are otherwise completely silent.
    if (globalThis.__bo_iframe_debug === true) {
      evalIn([
        '(function(){',
        '  if (!globalThis.__childLog) return;',
        '  var ST = globalThis.setTimeout;',
        '  Object.defineProperty(globalThis, "setTimeout", { configurable: true, writable: true, value: function(fn, ms){',
        '    var a = Array.prototype.slice.call(arguments);',
        '    if (typeof fn === "function") {',
        '      a[0] = function(){',
        '        try { return fn.apply(this, arguments); }',
        '        catch (e) { try { globalThis.__childLog("timer-throw", String((e && (e.stack || e.message)) || e)); } catch(_){} throw e; }',
        '      };',
        '    }',
        '    return ST.apply(globalThis, a);',
        '  }});',
        '})();',
      ].join('\n'));
    }


    // --- fetch the framed document and run it --------------------------------
    let html = '';
    try {
      html = ops.op_net_fetch_sync(srcUrl, (globalThis.location && globalThis.location.href) || '');
    } catch (e) { log('fetch-err ' + e); }
    log('fetched ' + (html ? html.length : 0) + ' bytes from ' + srcUrl);

    if (html && typeof html === 'string') {
      // Parse the framed markup into the SHARED arena as a second `Document`
      // root. This is what makes the frame's document real: real html5ever
      // tree, real attributes, real `querySelector*` via css_selectors, real
      // `createElement`/`appendChild`, real `ownerDocument`. The old pure-JS
      // shim could never satisfy a widget's init.
      let d2 = null;
      try {
        const docNodeId = ops.op_dom_parse_document(html, srcUrl);
          log('parsed frame document node=' + docNodeId);
        d2 = BO.wrapNode ? BO.wrapNode(docNodeId) : null;
        if (d2 && BO.docMeta) {
          BO.docMeta.set(docNodeId, {
            baseUrl: srcUrl,
            realmId,
            window: cw,
            readyState: 'complete',
            location: loc,
            referrer: (globalThis.location && globalThis.location.href) || '',
          });
        }
      } catch (e) { log('parse-document-err ' + e); }

      if (d2) {
        // `Document.prototype.location` has a SETTER that navigates
        // (`globalThis.location.href = val`). Assigning here would stringify
        // our Location object — whose toString() is the frame URL — and send the
        // TOP document to the frame's URL. Define own data properties instead.
        try { Object.defineProperty(d2, 'defaultView', { value: cw, writable: true, enumerable: true, configurable: true }); } catch (_) {}
        try { Object.defineProperty(d2, 'location', { value: loc, writable: true, enumerable: true, configurable: true }); } catch (_) {}
        try { Object.defineProperty(d2, 'referrer', { value: (globalThis.location && globalThis.location.href) || '', writable: true, enumerable: true, configurable: true }); } catch (_) {}
      }
      spDef('document', d2 || doc);
      // The deferred-property buffer was flushed before CHILD_BOOT; flush again
      // so the frame's real document (parsed above) actually lands on the child
      // global instead of the placeholder.
      flushDefs();
      state.contentDocument = null; // cross-origin => null, like Chrome

      // Scripts in document order, executed inside the child realm.
      if (d2) {
        let scripts = [];
        try { scripts = Array.from(d2.getElementsByTagName('script') || []); } catch (_) {}
        let guard = 0;
        for (const el of scripts) {
          if (guard++ > 64) break;
          el.__evalInRealm = evalIn;
          try { runScriptEl(el, srcUrl); } catch (e) { log('child-script-err ' + e); }
        }
      }
      state.processed = true;

      // The framed document runs its OWN lifecycle events: widgets register
      // their RPC handlers on DOMContentLoaded / load, and without them the
      // anchor answers every request with "unhandled".
      try { if (d2) d2.readyState = 'interactive'; } catch (_) {}
      dispatchInRealm('document.dispatchEvent(new Event("DOMContentLoaded"));');
      dispatchInRealm('document.readyState = "complete"; dispatchEvent(new Event("load"));');


      // Post-init diagnostics inside the child realm.
      evalIn([
        "(function(){",
        "var L=globalThis.__childLog||function(){};",
        "try{",
        "  var t=globalThis.document && globalThis.document.getElementById('recaptcha-token');",
        "  L('diag','recaptcha=' + typeof globalThis.recaptcha +",
        "    ' anchor=' + (globalThis.recaptcha && typeof globalThis.recaptcha.anchor) +",
        "    ' token=' + (t ? String(t.value).slice(0,24) : 'MISSING') +",
        "    ' body=' + (globalThis.document && globalThis.document.body ? 'yes' : 'no') +",
        "    ' worker=' + typeof globalThis.Worker);",
        "  try {",
        "    var all = globalThis.document.querySelectorAll ? globalThis.document.querySelectorAll('*') : [];",
        "    L('dom','nodes=' + (all.length) +",
        "      ' inputs=' + (globalThis.document.getElementsByTagName('input')||[]).length +",
        "      ' bodyKids=' + (globalThis.document.body && globalThis.document.body.childNodes ? globalThis.document.body.childNodes.length : -1) +",
        "      ' hasInput=' + !!globalThis.document.querySelector('#recaptcha-token'));",
        "  } catch (e) { L('dom-err', e); }",
        "}catch(e){ L('diag-err', e); }",
        "try{ globalThis.addEventListener('error', function(ev){",
        "  L('child-error', (ev && ev.message) + ' @' + (ev && ev.filename) + ':' + (ev && ev.lineno)); }); }catch(_){}",
        "try{ globalThis.addEventListener('unhandledrejection', function(ev){",
        "  L('child-rej', String((ev.reason && (ev.reason.stack || ev.reason.message)) || ev.reason)); }); }catch(_){}",
        "try{",
        "  var P = globalThis.__msgPorts && globalThis.__msgPorts[0];",
        "  if (P) {",
        "    var oset = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(P), 'onmessage');",
        "    if (oset && oset.set) {",
        "      Object.defineProperty(P, 'onmessage', { configurable: true, get: oset.get, set: function(fn){",
        "        L('port', 'onmessage set');",
        "        if (typeof fn !== 'function') return oset.set.call(this, fn);",
        "        return oset.set.call(this, function(ev){",
        "          L('port', 'msg in');",
        "          try { var r = fn.apply(this, arguments); L('port', 'handler ok'); return r; }",
        "          catch(e){ L('port-handler-err', (e && e.stack) || e); throw e; }",
        "        });",
        "      }});",
        "    }",
        "  }",
        "}catch(e){ L('port-hook-err', e); }",
        "})();",
      ].join('\n'));
    }

    // Chrome fires `load` on the iframe element once the frame document has
    // run. Widgets gate their whole handshake on that event, so without it
    // they sit until the anchor-ms timeout and return an error token.
    if (state.processed) {
      const fire = () => {
        try {
          el.dispatchEvent(new Event('load'));
          const onload = el.onload;
          if (typeof onload === 'function') onload.call(el, new Event('load'));
          log('load fired');
        } catch (e) { log('load-err ' + e); }
      };
      // Deferred by a microtask: a widget that does
      // `parent.appendChild(iframe); iframe.onload = fn;` must not miss the
      // event. Firing it synchronously inside appendChild lost the handler.
      try { Promise.resolve().then(fire); } catch (_) { fire(); }
    }

    // --- WindowProxy: cross-origin restricted, postMessage allowed -----------
    const ALLOW = new Set([
      'postMessage', 'closed', 'frames', 'length', 'top', 'parent', 'self',
      'window', 'location', 'blur', 'focus', 'close',
    ]);
    const proxy = new Proxy({}, {
      get(_t, p) {
        if (typeof p === 'symbol') {
          if (p === Symbol.toStringTag) return 'Window';
          return undefined;
        }
        if (p === 'postMessage') return state.pm;
        if (p === 'closed') return false;
        if (p === 'length' || p === 'frames') return 0;
        if (p === 'top' || p === 'parent' || p === 'self' || p === 'window') return proxy;
        if (p === 'location') return loc;
        if (p === 'then') return undefined;
        if (p === 'opener') return null;
        if (p === 'blur' || p === 'focus' || p === 'close') return () => {};
        if (p === '__boRealmId') return realmId;
        throw new DOMException(
          'Blocked a frame with origin "' + parentOrigin() + '" from accessing a cross-origin frame.',
          'SecurityError'
        );
      },
      set(_t, p) {
        if (p === 'location') return true;
        throw new DOMException('Blocked a frame with origin "' + parentOrigin() + '" from accessing a cross-origin frame.', 'SecurityError');
      },
      has(_t, p) { return ALLOW.has(p); },
      getOwnPropertyDescriptor(_t, p) { return undefined; },
      ownKeys() { return []; },
    });

    // parent -> child. Called by the parent as `iframe.contentWindow.postMessage(…)`.
    state.pm = function postMessage(msg, origin, transfer) {
      // MessageEvent.origin is the SENDER's origin — here the PARENT's, never
      // the frame's own (`loc.origin`) and never the requested targetOrigin.
      const o = parentOrigin();
      // Ports must survive the hop: both realms live in the same V8 isolate,
      // so the actual MessagePort objects are handed over by reference (a
      // browser transfers them; the observable behaviour is the same).
      // Handle all three overloads: (msg, [port]) | (msg, origin, [port]) |
      // (msg, { transfer }).
      let xfer = null;
      if (arguments.length >= 3) xfer = transfer;
      else if (Array.isArray(origin)) xfer = origin;
      else if (origin && typeof origin === 'object') xfer = origin.transfer;
      let ports = [];
      if (Array.isArray(xfer)) ports = xfer.slice();
      Promise.resolve().then(() => {
        try {
          sp('__msgData', msg === undefined ? null : msg);
          sp('__msgPorts', ports);
          sp('__msgOrigin', o);
          ops.op_eval_in_child_realm(realmId,
            'try{globalThis.__deliverMessage(globalThis.__msgData,globalThis.__msgOrigin,(globalThis.__msgSource||null),globalThis.__msgPorts);}catch(_){}');
          log('p2c ports=' + ports.length);
        } catch (e) { log('p2c-err ' + e); }
      });
    };
    state.contentWindow = proxy;

    return state;
  }

  function stateFor(el) {
    if (STATES.has(el)) return STATES.get(el);
    let raw = '';
    try { raw = (el.getAttribute && el.getAttribute('src')) || el.src || ''; } catch (_) {}
    if (!raw || raw === 'about:blank' || /^javascript:/i.test(raw) || /^data:/i.test(raw)) return null;
    const url = abs(raw);
    if (org(url) === parentOrigin()) return null; // same-origin: leave to the engine
    log('materialize ' + url.slice(0, 120));
    let st = null;
    try { st = materialize(el, url); } catch (e) { log('materialize-err ' + e); }
    if (st) STATES.set(el, st);
    return st;
  }

  // --- MessageChannel/port tracing (parent realm; shared with child realms) --
  // Debug only: wrapping MessagePort.prototype / MessageChannel would be both a
  // fingerprint surface and a per-message cost on every page.
  if (_debug) try {
    let pidSeq = 1;
    const MP = globalThis.MessagePort;
    if (MP) {
      const opost = MP.prototype.postMessage;
      MP.prototype.postMessage = function (data, transfer) {
        try {
          const t = Array.isArray(transfer) ? transfer : (transfer && transfer.transfer);
          const _ds = (() => { try { return String(JSON.stringify(data)); } catch (_) { return '?'; } })();
          if (/03AFcWeA|0cAFcWeA/.test(_ds)) log('TOKEN-SHAPED post len=' + _ds.length);
          log('port#' + (this.__pid || '?') + (this.__realm ? '/' + this.__realm : '/parent') + '.post ' + (typeof data) + ':' +
              _ds.slice(0, 50) +
              (t && t.length ? ' XFER[' + t.map((x) => '#' + (x && x.__pid)).join(',') + ']' : '') +
              ' @' + String(new Error().stack).split('\n').slice(2, 4).join(' | '));
        } catch (_) {}
        return opost.apply(this, arguments);
      };
      const oadd = MP.prototype.addEventListener;
      MP.prototype.addEventListener = function (t, fn, o) {
        if (t === 'message' && typeof fn === 'function') {
          const self = this;
          log('port#' + (this.__pid || '?') + (this.__realm ? '/' + this.__realm : '/parent') + '.addListener');
          const wrapped = function (ev) {
            try {
              log('port#' + (self.__pid || '?') + '.recv ' + String(JSON.stringify(ev && ev.data)).slice(0, 60));
            } catch (_) {}
            try {
              const r = fn.apply(this, arguments);
              log('port#' + (self.__pid || '?') + '.handler ok');
              return r;
            } catch (e) {
              log('port#' + (self.__pid || '?') + '.handler THREW ' + ((e && (e.stack || e.message)) || e));
              throw e;
            }
          };
          return oadd.call(this, t, wrapped, o);
        }
        return oadd.apply(this, arguments);
      };
      // Web Crypto usage trace: which subtle methods does the framed widget call?
      try {
        const SP = globalThis.SubtleCrypto && globalThis.SubtleCrypto.prototype;
        if (SP) {
          ['digest', 'importKey', 'sign', 'verify', 'encrypt', 'decrypt',
           'deriveKey', 'deriveBits', 'generateKey', 'exportKey'].forEach((m) => {
            const orig = SP[m];
            if (typeof orig !== 'function') return;
            Object.defineProperty(SP, m, {
              configurable: true,
              writable: true,
              value: function (...args) {
                const alg = args[0];
                const name = (typeof alg === 'string') ? alg : (alg && alg.name) || '?';
                log('subtle.' + m + '(' + name + ')');
                const r = orig.apply(this, args);
                if (r && typeof r.then === 'function') {
                  r.then(
                    () => log('subtle.' + m + ' ok'),
                    (e) => log('subtle.' + m + ' REJECT ' + ((e && e.name) || '') + ' ' + ((e && e.message) || e)),
                  );
                }
                return r;
              },
            });
          });
        }
      } catch (e) { log('subtle-trace-err ' + e); }

      // Definitive delivery trace: _deliver dispatches on the RECEIVING port.
      const odisp = MP.prototype.dispatchEvent;
      MP.prototype.dispatchEvent = function (ev) {
        try {
          log('DELIVER->#' + (this.__pid || '?') + ' ' + String(JSON.stringify(ev && ev.data)).slice(0, 40));
        } catch (_) {}
        return odisp.apply(this, arguments);
      };
      const oclose = MP.prototype.close;
      MP.prototype.close = function () {
        try { log('port#' + (this.__pid || '?') + '.close'); } catch (_) {}
        return oclose.apply(this, arguments);
      };
      const ostart = MP.prototype.start;
      MP.prototype.start = function () {
        try { log('port#' + (this.__pid || '?') + '.start'); } catch (_) {}
        return ostart.apply(this, arguments);
      };

      const oset = Object.getOwnPropertyDescriptor(MP.prototype, 'onmessage');
      if (oset && oset.set) {
        Object.defineProperty(MP.prototype, 'onmessage', {
          configurable: true, get: oset.get,
          set(fn) {
            log('port#' + (this.__pid || '?') + (this.__realm ? '/' + this.__realm : '/parent') + '.onmessage=');
            if (typeof fn === 'function') {
              return oset.set.call(this, function (ev) {
                try { log('port#' + (this.__pid || '?') + (this.__realm ? '/' + this.__realm : '/parent') + '.recv ' + String(JSON.stringify(ev && ev.data)).slice(0, 50)); } catch (_) {}
                return fn.apply(this, arguments);
              });
            }
            return oset.set.call(this, fn);
          },
        });
      }
    }
    const MC = globalThis.MessageChannel;
    if (MC) {
      const Tagged = class MessageChannel extends MC {
        constructor() {
          super();
          try { this.port1.__pid = pidSeq++; this.port2.__pid = pidSeq++; } catch (_) {}
          log('MessageChannel port1=#' + this.port1.__pid + ' port2=#' + this.port2.__pid +
              ' @' + String(new Error().stack).split('\n').slice(2, 4).join(' | '));
        }
      };
      globalThis.MessageChannel = Tagged;
    }
  } catch (e) { log('port-trace-err ' + e); }

  const proto = HTMLIFrameElement.prototype;
  const origCW = Object.getOwnPropertyDescriptor(proto, 'contentWindow');
  const origCD = Object.getOwnPropertyDescriptor(proto, 'contentDocument');

  Object.defineProperty(proto, 'contentWindow', {
    configurable: true,
    enumerable: true,
    get() {
      const st = stateFor(this);
      if (st) { log('cw-access'); return st.contentWindow; }
      return origCW.get.call(this);
    },
  });
  Object.defineProperty(proto, 'contentDocument', {
    configurable: true,
    enumerable: true,
    get() {
      const st = stateFor(this);
      if (st) return st.contentDocument;
      return origCD.get.call(this);
    },
  });

  // ── When frames get started ──────────────────────────────────────────────
  // Starting a cross-origin frame means fetching its document and running its
  // scripts, which is heavy (reCAPTCHA's anchor frame pulls 860 KB of JS and
  // then busy-loops on fingerprint collection). Doing that INSIDE the parent
  // document's own script execution blows the navigation deadline and the
  // parent never finishes rendering.
  //
  // A real browser runs the frame in its own task, so the parent's load event
  // does not wait for it. Mirror that: queue frames on insertion and drain the
  // queue from an explicit step (`__bo_materializeFrames`) that the engine
  // calls once the parent document is complete. Widgets are unaffected — their
  // `execute()` waits on the frame's `load` event, which this still fires.
  const _pending = [];
  let _draining = false;

  const _queue = (el) => {
    try {
      if (!el || el.nodeType !== 1) return;
      if (String(el.tagName).toUpperCase() !== 'IFRAME') return;
      const src = (el.getAttribute && el.getAttribute('src')) || el.src || '';
      if (!src) return;
      if (_pending.indexOf(el) >= 0) return;
      _pending.push(el);
      log('queued ' + String(src).slice(0, 80));
      // Chrome starts a frame in its own task, immediately on insertion. The
      // parent's `load` never waits on it, but a widget that appends its frame
      // and then calls execute() in the same task must find it already
      // starting — otherwise execute() fails fast with an error token.
    } catch (_) {}
  };

  const _scan = (root) => {
    try {
      const list = root && root.querySelectorAll ? root.querySelectorAll('iframe') : [];
      for (const f of list) _queue(f);
    } catch (_) {}
  };

  // Drain the queue. Bounded: each frame is attempted once, and a frame that
  // fails to materialize is dropped rather than retried forever.
  globalThis.__bo_materializeFrames = function __bo_materializeFrames(limit) {
    if (_draining) return 0;
    _draining = true;
    let started = 0;
    const max = typeof limit === 'number' ? limit : 8;
    try {
      const batch = _pending.splice(0, max);
      for (const el of batch) {
        try {
          // Reading contentWindow runs the materializer for cross-origin frames.
          void el.contentWindow;
          started++;
        } catch (e) {
          log('materialize-fail ' + e);
        }
      }
    } finally {
      _draining = false;
    }
    return started;
  };

  // Record insertions (and late `src` assignments) without doing the work.
  try {
    const wrapInsert = (proto, name) => {
      const orig = proto[name];
      if (typeof orig !== 'function') return;
      Object.defineProperty(proto, name, {
        configurable: true,
        writable: true,
        value: function (node) {
          const r = orig.apply(this, arguments);
          _queue(node);
          return r;
        },
      });
    };
    wrapInsert(Node.prototype, 'appendChild');
    wrapInsert(Node.prototype, 'insertBefore');
    wrapInsert(Node.prototype, 'replaceChild');
  } catch (e) { log('insert-hook-err ' + e); }

  try {
    const mo = new MutationObserver((records) => {
      for (const r of records) {
        if (r.type === 'attributes') { _queue(r.target); continue; }
        for (const n of r.addedNodes || []) {
          _queue(n);
          _scan(n);
        }
      }
    });
    mo.observe(document.documentElement, {
      childList: true, subtree: true, attributes: true, attributeFilter: ['src'],
    });
    _scan(document);
  } catch (e) { log('observer-err ' + e); }

  log('cross-origin iframe support installed');
})(globalThis);
