/*
 * Browser Bridge hub relay helpers — CONTRACT v1.5.
 * Pure module: validates hub payloads, builds hub ids and reply origins.
 * All chrome.* wiring stays in worker.js; this file is node-testable.
 */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.BB = root.BB || {};
  root.BB.relay = api;
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  var MAX_TEXT = 1500;
  var MAX_CHAT_TEXT = 4000;
  var MIN_TIMEOUT = 1;
  var MAX_TIMEOUT = 900;
  var SITE_RE = /^https:\/\/(claude\.ai|chatgpt\.com|gemini\.google\.com|lmarena\.ai)\//;
  var RUN_MODES = ['lines', 'script'];
  var PAYLOAD_KINDS = ['prompt', 'run', 'open', 'note', 'chat'];

  function clampTimeout(value) {
    var n = Math.floor(Number(value));
    if (!isFinite(n)) return 120;
    if (n < MIN_TIMEOUT) return MIN_TIMEOUT;
    if (n > MAX_TIMEOUT) return MAX_TIMEOUT;
    return n;
  }

  /* validatePayload(payload) -> { ok: true, clean: {...} } | { ok: false, reason } */
  function validatePayload(payload) {
    if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
      return { ok: false, reason: 'payload must be an object' };
    }
    var t = payload.t;
    if (PAYLOAD_KINDS.indexOf(t) === -1) {
      return { ok: false, reason: 'unknown payload kind: ' + String(t) };
    }
    if (t === 'prompt') {
      if (typeof payload.text !== 'string' || !payload.text.trim()) return { ok: false, reason: 'prompt.text must be a non-empty string' };
      var clean = { t: 'prompt', text: payload.text.slice(0, MAX_TEXT) };
      if (payload.tab !== undefined && payload.tab !== null) {
        if (!isFinite(Number(payload.tab))) return { ok: false, reason: 'prompt.tab must be a tab id' };
        clean.tab = Math.floor(Number(payload.tab));
      }
      return { ok: true, clean: clean };
    }
    if (t === 'run') {
      if (typeof payload.body !== 'string' || !payload.body.trim()) return { ok: false, reason: 'run.body must be a non-empty string' };
      var mode = String(payload.mode || 'ask').toLowerCase();
      var clean = {
        t: 'run',
        body: payload.body.slice(0, MAX_TEXT),
        timeout: clampTimeout(payload.timeout),
        mode: RUN_MODES.indexOf(mode) === -1 ? 'lines' : mode
      };
      if (payload.tab !== undefined && payload.tab !== null) {
        if (!isFinite(Number(payload.tab))) return { ok: false, reason: 'run.tab must be a tab id' };
        clean.tab = Math.floor(Number(payload.tab));
      }
      return { ok: true, clean: clean };
    }
    if (t === 'open') {
      if (typeof payload.url !== 'string' || !SITE_RE.test(payload.url)) return { ok: false, reason: 'open.url is outside the allowed sites' };
      return { ok: true, clean: { t: 'open', url: payload.url } };
    }
    /* chat (v1.0): terminal chat line; text cap is larger because it is the
       primary content channel, and it is capped again by the page input. */
    if (t === 'chat') {
      if (typeof payload.text !== 'string' || !payload.text.trim()) return { ok: false, reason: 'chat.text must be a non-empty string' };
      var chatClean = { t: 'chat', text: payload.text.slice(0, MAX_CHAT_TEXT) };
      if (payload.tab !== undefined && payload.tab !== null) {
        if (!isFinite(Number(payload.tab))) return { ok: false, reason: 'chat.tab must be a tab id' };
        chatClean.tab = Math.floor(Number(payload.tab));
      }
      if (payload.reply === false) chatClean.reply = false;
      return { ok: true, clean: chatClean };
    }
    /* note */
    if (typeof payload.text !== 'string') return { ok: false, reason: 'note.text must be a string' };
    return { ok: true, clean: { t: 'note', text: payload.text.slice(0, MAX_TEXT) } };
  }

  /* Live-hub naming: a numeric origin is a raw tab id; otherwise site@name. */
  function who(origin, site) {
    return typeof origin === 'number' ? site : site + '@' + String(origin === undefined ? '' : origin);
  }

  /* Replies the worker sends back to the hub carry this origin tag; the hub
   * routes anything addressed to:"hub" back to the original asker. */
  function replyOrigin(tabId) {
    return 'r:hub:' + String(tabId === undefined || tabId === null ? -1 : tabId);
  }

  /* Hub run ids live in their own namespace so router dedupe can never
   * collide with page-supplied ids, and so the reply wrapper can tell them
   * apart. */
  function runId(id) { return 'hub:' + String(id === undefined || id === null ? '' : id); }
  function isHubId(id) { return typeof id === 'string' && id.indexOf('hub:') === 0; }
  function stripHubId(id) { return isHubId(id) ? id.slice(4) : String(id === undefined ? '' : id); }

  return {
    validatePayload: validatePayload,
    who: who,
    replyOrigin: replyOrigin,
    runId: runId,
    isHubId: isHubId,
    stripHubId: stripHubId,
    clampTimeout: clampTimeout,
    MAX_TEXT: MAX_TEXT,
    MAX_CHAT_TEXT: MAX_CHAT_TEXT,
    SITE_RE: SITE_RE
  };
});
// END-OF-FILE extension/background/relay-bg.js
