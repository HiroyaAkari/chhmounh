/*
 * memcap.js — chat capture for the hub memory pipeline (CONTRACT v1.5).
 * Runs only on claude.ai. Polls the DOM every 3s over the newest 30 message
 * elements, never backfills history present at load, redacts session keys and
 * long hex strings, replaces fenced code with a short marker, dedupes identical
 * consecutive captures, and sends {type:'bb:mem'} fire-and-forget to the
 * worker (which forwards it to the hub as a to:"hub" message). The hub's
 * memd layer redacts again before anything is stored. Silent failure: without
 * BB.adapters.claude or the selectors it does nothing.
 */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.BB = root.BB || {};
  root.BB.memcap = api;
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  var POLL_MS = 3000;
  var WINDOW = 30;
  var MAX_TEXT = 1500;
  var USER_SEL = "[data-testid='user-message'],div.font-user-message";

  function redactText(text) {
    var s = String(text === undefined || text === null ? '' : text);
    s = s.replace(/(?:```|~~~)[a-z0-9_-]*\r?\n[\s\S]*?(?:```|~~~)/gi, '[code block omitted]');
    s = s.replace(/\bkey\s*=\s*[^\s]+/gi, 'key=[REDACTED]');
    s = s.replace(/\b[0-9a-f]{32,}\b/gi, '[REDACTED]');
    return s.slice(0, MAX_TEXT);
  }

  /* Ordered newest-window list of message elements: [{el, role}] where role is
   * 'user' or 'assistant'. */
  function messageElements(doc, selectors) {
    doc = doc || document;
    var assistant = (selectors && selectors.assistant) || ['div.font-claude-message', "[data-testid='assistant-message']"];
    var sel = USER_SEL + ',' + assistant.join(',');
    var nodes = doc.querySelectorAll(sel);
    var out = [];
    var seen = new Set();
    for (var i = 0; i < nodes.length && out.length < WINDOW * 4; i++) {
      var el = nodes[i];
      if (seen.has(el)) continue;
      seen.add(el);
      var role = 'assistant';
      try { if (el.matches(USER_SEL)) role = 'user'; } catch (e) { /* keep assistant */ }
      out.push({ el: el, role: role });
    }
    return out.slice(-WINDOW);
  }

  function extract(entry) {
    var el = entry && entry.el;
    if (!el) return null;
    var text = '';
    try { text = String(el.textContent || ''); } catch (e) { return null; }
    text = text.replace(/\s+\n/g, '\n').trim();
    if (!text) return null;
    return { role: entry.role, text: text };
  }

  /* Stable-enough identity for a message element: explicit id attr first,
   * then a djb2 hash of its fenced text at its index. */
  function elementId(entry, index) {
    var el = entry.el;
    var attrs = ['data-message-id', 'data-id', 'id'];
    for (var i = 0; i < attrs.length; i++) {
      var value = el.getAttribute && el.getAttribute(attrs[i]);
      if (value) return attrs[i] + ':' + value;
    }
    var h = 5381;
    var text = String(el.textContent || '');
    for (var n = 0; n < text.length; n++) h = ((h * 33) ^ text.charCodeAt(n)) >>> 0;
    return 'cap:' + index + ':' + h.toString(16);
  }

  function start(options) {
    var o = options || {};
    var doc = o.doc || document;
    var selectors = o.selectors || (root.BB && root.BB.selectors && root.BB.selectors.claude);
    var sendMessage = o.sendMessage || function (message, cb) {
      try { chrome.runtime.sendMessage(message, function () { void chrome.runtime.lastError; if (cb) cb(); }); } catch (e) { if (cb) cb(); }
    };
    var setIntervalFn = o.setInterval || function (fn, ms) { return setInterval(fn, ms); };
    if (!selectors) return false;

    var seen = Object.create(null); /* no history backfill: everything on the page at load is baseline */
    var lastSent = '';

    function poll(silent) {
      try {
        var entries = messageElements(doc, selectors);
        var lastText = '';
        for (var i = 0; i < entries.length; i++) {
          var id = elementId(entries[i], i);
          if (seen[id]) continue;
          seen[id] = true;
          if (silent) continue; /* baseline: mark, never send */
          var m = extract(entries[i]);
          if (!m) continue;
          var text = redactText('[' + m.role + '] ' + m.text);
          if (text === lastSent) continue; /* identical consecutive messages collapse to one */
          lastSent = text;
          sendMessage({ type: 'bb:mem', text: text });
        }
        if (Object.keys(seen).length > 500) seen = Object.create(null); /* keep the map bounded */
      } catch (e) { /* capture must never break the page */ }
    }

    poll(true); /* baseline pass: marks existing messages seen, sends nothing */
    setIntervalFn(function () {
      /* v1.0 CPU: hidden tabs are not captured; visible again -> immediate
         poll so nothing is delayed. */
      if (typeof document !== 'undefined' && document.hidden) return;
      poll(false);
    }, o.pollMs || POLL_MS);
    return true;
  }

  return { redactText: redactText, messageElements: messageElements, extract: extract, elementId: elementId, start: start, POLL_MS: POLL_MS, WINDOW: WINDOW, MAX_TEXT: MAX_TEXT, USER_SEL: USER_SEL };
});

/* Runner: only inside a real page with the claude adapter loaded. */
(function (root) {
  'use strict';
  try {
    var G = typeof globalThis !== 'undefined' ? globalThis : root;
    var BB = G.BB;
    if (!BB || !BB.memcap || !BB.adapters || typeof BB.adapters.claude !== 'function' || !BB.selectors || !BB.selectors.claude) return;
    if (!/(^|\.)claude\.ai$/.test(String(location.hostname || ''))) return;
    BB.memcap.start({ doc: document, selectors: BB.selectors.claude });
  } catch (e) {}
})(this);
// END-OF-FILE extension/content/memcap.js
