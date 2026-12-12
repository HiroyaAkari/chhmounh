/* Chrome adapter — the only background/UI support module that calls chrome.*.
 * v1.5: adds hub configuration (storage.local), openTab/notifyTabs/
 * firstAllowedTab helpers, and broadcastPopup. Site coverage now includes
 * lmarena.ai (matches browser.js's original second ALLOWED list). */
(function (root) {
  'use strict';
  var BB = root.BB = root.BB || {};
  var HOST = 'com.chhmounh.bridge';
  var ALLOWED = [
    'https://claude.ai/*',
    'https://chatgpt.com/*',
    'https://gemini.google.com/*',
    'https://lmarena.ai/*'
  ];
  var ALLOWED_RE = /^https:\/\/(claude\.ai|chatgpt\.com|gemini\.google\.com|lmarena\.ai)\//;
  var KEYS = { sid: 'bb.sid', key: 'bb.key', mode: 'bb.mode' };
  var HUB_KEYS = { token: 'bb.hubToken', name: 'bb.hubName', port: 'bb.hubPort', auto: 'bb.hubAuto' };
  var cache = { sid: null, key: null, mode: 'ask' };
  var readyPromise = null;

  function bytesHex(n) {
    var a = new Uint8Array(n); crypto.getRandomValues(a);
    return Array.prototype.map.call(a, function (b) { return b.toString(16).padStart(2, '0'); }).join('');
  }
  function session() { return chrome && chrome.storage && chrome.storage.session; }
  function local() { return chrome && chrome.storage && chrome.storage.local; }
  function ready() {
    if (readyPromise) return readyPromise;
    readyPromise = Promise.resolve().then(function () {
      var area = session(); return area ? area.get([KEYS.sid, KEYS.key, KEYS.mode]) : {};
    }).catch(function () { return {}; }).then(function (stored) {
      stored = stored || {}; var patch = {};
      cache.sid = typeof stored[KEYS.sid] === 'string' && stored[KEYS.sid] ? stored[KEYS.sid] : 'sid-' + bytesHex(8);
      cache.key = typeof stored[KEYS.key] === 'string' && stored[KEYS.key] ? stored[KEYS.key] : bytesHex(32);
      cache.mode = stored[KEYS.mode] === 'auto' ? 'auto' : 'ask';
      if (!stored[KEYS.sid]) patch[KEYS.sid] = cache.sid;
      if (!stored[KEYS.key]) patch[KEYS.key] = cache.key;
      if (!stored[KEYS.mode]) patch[KEYS.mode] = cache.mode;
      var area = session(); return Object.keys(patch).length && area ? area.set(patch).then(function () { return cache; }) : cache;
    });
    return readyPromise;
  }
  function setMode(mode) {
    cache.mode = mode === 'auto' ? 'auto' : 'ask';
    var area = session();
    return (area ? area.set({ 'bb.mode': cache.mode }) : Promise.resolve()).then(function () { return cache.mode; });
  }
  function hubConfig() {
    var area = local();
    if (!area) return Promise.resolve({ token: '', name: 'agent1', port: 8788, auto: false });
    return Promise.resolve(area.get([HUB_KEYS.token, HUB_KEYS.name, HUB_KEYS.port, HUB_KEYS.auto]))
      .catch(function () { return {}; })
      .then(function (stored) {
        stored = stored || {};
        return {
          token: typeof stored[HUB_KEYS.token] === 'string' ? stored[HUB_KEYS.token] : '',
          name: typeof stored[HUB_KEYS.name] === 'string' && stored[HUB_KEYS.name] ? stored[HUB_KEYS.name] : 'agent1',
          port: Number(stored[HUB_KEYS.port]) > 0 ? Math.floor(Number(stored[HUB_KEYS.port])) : 8788,
          auto: stored[HUB_KEYS.auto] !== false
        };
      });
  }
  function setHubConfig(patch) {
    patch = patch || {};
    var clean = {};
    if (typeof patch.token === 'string') clean[HUB_KEYS.token] = patch.token.slice(0, 200);
    if (typeof patch.name === 'string' && /^[A-Za-z0-9_-]{1,32}$/.test(patch.name)) clean[HUB_KEYS.name] = patch.name;
    if (Number(patch.port) > 0 && Number(patch.port) <= 65535) clean[HUB_KEYS.port] = Math.floor(Number(patch.port));
    if (typeof patch.auto === 'boolean') clean[HUB_KEYS.auto] = patch.auto;
    var area = local();
    if (!area || !Object.keys(clean).length) return hubConfig();
    return Promise.resolve(area.set(clean)).then(function () { return hubConfig(); });
  }
  function sendToTab(tabId, message) {
    if (tabId === undefined || tabId === null) return Promise.resolve(false);
    return Promise.resolve(chrome.tabs.sendMessage(tabId, message)).then(function () { return true; }, function () { return false; });
  }
  function isAllowedUrl(url) { return typeof url === 'string' && ALLOWED_RE.test(url); }
  function badge(text, color, title) {
    try { chrome.action.setBadgeText({ text: text || '' }); if (color) chrome.action.setBadgeBackgroundColor({ color: color }); if (title) chrome.action.setTitle({ title: title }); } catch (e) { /* shutdown */ }
  }
  function clearBadge() { badge('', null, 'Chhmounh_V1'); }
  function broadcastPopup(message) { try { var p = chrome.runtime.sendMessage(message); if (p && p.catch) p.catch(function () {}); } catch (e) {} }
  function broadcastState(state) {
    broadcastPopup({ type: 'bb:state', state: state });
    if (state && state.pending && state.pending.length) badge(String(state.pending.length), '#b45309', 'Browser Bridge: command needs approval');
    else if (state && state.current) badge('…', '#2563eb', 'Chhmounh_V1: running');
    else if (state && state.hub && state.hub.connected) badge('H', '#2e9e5b', 'Chhmounh_V1: hub connected');
    else clearBadge();
  }
  function notify(event) {
    event = event || {};
    if (event.type === 'needs-user') {
      badge(String(event.count || 1), '#b45309', 'Chhmounh_V1: command needs approval');
      if (event.tabId !== undefined) sendToTab(event.tabId, { type: 'bb:needs-user', id: event.id, reason: event.reason, hardStop: event.hardStop === true });
      broadcastPopup({ type: 'bb:needs-user', payload: event });
    }
  }
  function broadcastSession(key, mode) {
    return Promise.resolve(chrome.tabs.query({ url: ALLOWED })).then(function (tabs) {
      return Promise.all((tabs || []).map(function (tab) { return sendToTab(tab.id, { type: 'bb:session', key: key, mode: mode }); }));
    }).catch(function () { return []; });
  }
  function firstAllowedTab() {
    return Promise.resolve(chrome.tabs.query({ url: ALLOWED })).then(function (tabs) {
      return (tabs || []).length ? tabs[0].id : null;
    }).catch(function () { return null; });
  }
  function openTab(url) {
    try { chrome.tabs.create({ url: url, active: false }); return true; } catch (e) { return false; }
  }
  function notifyTabs(message) {
    return Promise.resolve(chrome.tabs.query({ url: ALLOWED })).then(function (tabs) {
      return Promise.all((tabs || []).map(function (tab) { return sendToTab(tab.id, message); }));
    }).catch(function () { return []; });
  }
  function createNative(options) {
    options = options || {}; var port = null;
    function connect() {
      if (port) return port;
      port = chrome.runtime.connectNative(options.host || HOST);
      port.onMessage.addListener(function (message) { if (typeof options.onMessage === 'function') options.onMessage(message); });
      port.onDisconnect.addListener(function () { var detail = chrome.runtime.lastError && chrome.runtime.lastError.message || 'disconnected'; port = null; if (typeof options.onDisconnect === 'function') options.onDisconnect(detail); });
      return port;
    }
    return {
      send: function (message) { connect().postMessage(message); return true; },
      disconnect: function () { if (port) try { port.disconnect(); } catch (e) {} port = null; },
      get connected() { return !!port; }
    };
  }
  /* Event/message adapters keep chrome.* out of worker.js and popup.js. */
  var runtime = {
    sendMessage: function (message) {
      try { return Promise.resolve(chrome.runtime.sendMessage(message)); }
      catch (error) { return Promise.reject(error); }
    },
    onMessage: function (handler) {
      chrome.runtime.onMessage.addListener(function (message, sender, respond) {
        return handler(message, sender || {}, respond);
      });
    },
    onInstalled: function (handler) { chrome.runtime.onInstalled.addListener(handler); },
    onStartup: function (handler) { chrome.runtime.onStartup.addListener(handler); },
    onSuspend: function (handler) { if (chrome.runtime.onSuspend) chrome.runtime.onSuspend.addListener(handler); },
    getURL: function (path) { return chrome.runtime.getURL(path); }
  };
  var tabs = {
    onUpdated: function (handler) { chrome.tabs.onUpdated.addListener(handler); }
  };

  BB.browser = {
    HOST: HOST, ALLOWED: ALLOWED, ready: ready, setMode: setMode,
    hubConfig: hubConfig, setHubConfig: setHubConfig,
    getSid: function () { return cache.sid; }, getKey: function () { return cache.key; }, getMode: function () { return cache.mode; },
    isAllowedUrl: isAllowedUrl, sendToTab: sendToTab, broadcastSession: broadcastSession,
    firstAllowedTab: firstAllowedTab, openTab: openTab, notifyTabs: notifyTabs,
    broadcastState: broadcastState, broadcastPopup: broadcastPopup, notify: notify, clearBadge: clearBadge, createNative: createNative,
    runtime: runtime, tabs: tabs
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
// END-OF-FILE extension/background/browser.js
