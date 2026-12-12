/*
 * limitwatch.js — claude.ai usage-limit detector (CONTRACT v1.5).
 * Core logic is a UMD module so node tests can drive the state machine; the
 * runner at the bottom replicates the live tool: scan every 5s, require 2
 * consecutive matching scans to accept a non-ok state, 3 consecutive ok scans
 * to clear, re-send the accepted state every 60s, note capped at 120 chars,
 * message {type:'bb:limit', state, note}.
 */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.BB = root.BB || {};
  root.BB.limitwatch = api;
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  var SCAN_MS = 5000;
  var REPEAT_MS = 60000;
  var RANK = { ok: 0, warn: 1, limit: 2 };

  function excluded(el) {
    try {
      return !!el.closest('pre, code, [role="article"], [data-message-author-role]');
    } catch (e) {
      return true;
    }
  }

  /* Classify one short text node. Returns 'ok' | 'warn' | 'limit'. */
  function classify(text) {
    var state = 'ok';
    var m = /(\d{2,3})\s*(?:%|percent)\s+of your[^.]{0,30}limit used/i.exec(text);
    if (m) {
      var pct = parseInt(m[1], 10);
      if (pct >= 100) state = 'limit';
      else if (pct >= 90) state = 'warn';
    }
    if (state === 'ok' &&
        (/usage limit reached/i.test(text) ||
         /you(?:'|\u2019)ve hit your[^.]{0,20}limit/i.test(text))) {
      state = 'limit';
    }
    return state;
  }

  /* Full document scan: worst state + the longest matching note. */
  function scanDocument(doc) {
    doc = doc || document;
    var worst = 'ok';
    var note = '';
    var nodes = doc.querySelectorAll('div,span,p,section,aside,header');
    for (var i = 0; i < nodes.length; i++) {
      var el = nodes[i];
      var text = (el.textContent || '').trim();
      if (!text || text.length >= 200) continue;
      if (excluded(el)) continue;
      var state = classify(text);
      if (RANK[state] > RANK[worst]) {
        worst = state;
        note = text;
      } else if (state !== 'ok' && state === worst && note.length > text.length) {
        note = text;
      }
    }
    return { state: worst, note: note };
  }

  /* Debounced state machine. tick(scanResult, nowMs) returns the message to
   * send ({state, note}) or null. */
  function createDetector(options) {
    var o = options || {};
    var accepted = 'ok';
    var acceptedNote = '';
    var candidate = 'ok';
    var candidateCount = 0;
    var okCount = 0;
    var lastSent = o.now ? o.now() : 0;

    function tick(result, nowMs) {
      result = result || { state: 'ok', note: '' };
      var out = null;
      if (result.state === 'ok') {
        candidate = 'ok';
        candidateCount = 0;
        okCount++;
        if (accepted !== 'ok' && okCount >= 3) {
          accepted = 'ok';
          acceptedNote = '';
          out = { state: accepted, note: '' };
          lastSent = nowMs;
        }
      } else {
        okCount = 0;
        if (result.state === candidate) candidateCount++;
        else {
          candidate = result.state;
          candidateCount = 1;
        }
        if (candidateCount >= 2 && accepted !== candidate) {
          accepted = candidate;
          acceptedNote = result.note;
          out = { state: accepted, note: String(acceptedNote || '').slice(0, 120) };
          lastSent = nowMs;
        } else if (accepted !== 'ok' && accepted === result.state) {
          acceptedNote = result.note;
        }
      }
      if (!out && nowMs - lastSent >= REPEAT_MS) {
        out = { state: accepted, note: String(acceptedNote || '').slice(0, 120) };
        lastSent = nowMs;
      }
      return out;
    }

    return {
      tick: tick,
      accepted: function () { return accepted; },
      note: function () { return acceptedNote; }
    };
  }

  return { classify: classify, scanDocument: scanDocument, createDetector: createDetector, SCAN_MS: SCAN_MS, REPEAT_MS: REPEAT_MS, RANK: RANK };
});

/* Runner: mirrors the live limitwatch.js. Browser-only — the module above
   stays node-testable, and this guard keeps node --test from keeping the
   event loop (and the test run) alive. */
(function (root) {
  'use strict';
  try {
    var G = typeof globalThis !== 'undefined' ? globalThis : root;
    var BB = G.BB;
    if (!BB || !BB.limitwatch) return;
    if (typeof chrome === 'undefined' || !chrome || !chrome.runtime) return;
    var lastSent = 0;
    function send(state, note) {
      try {
        chrome.runtime.sendMessage(
          { type: 'bb:limit', state: state, note: String(note || '').slice(0, 120) },
          function () { void chrome.runtime.lastError; }
        );
        lastSent = Date.now();
      } catch (e) {}
    }
    var detector = BB.limitwatch.createDetector({ now: function () { return 0; } });
    /* keep the original repeat semantics driven by real time */
    setInterval(function () {
      /* v1.0 CPU: no DOM scans while the tab is hidden. */
      if (typeof document !== 'undefined' && document.hidden) return;
      try {
        var r = BB.limitwatch.scanDocument(document);
        var out = detector.tick(r, Date.now());
        if (out) { send(out.state, out.note); }
      } catch (e) {}
    }, BB.limitwatch.SCAN_MS);
  } catch (e) {}
})(this);
// END-OF-FILE extension/content/limitwatch.js
