/*
 * filecmd.js — @@FILE block offers (CONTRACT v1.5).
 * Page content can never trigger a write by itself: an assistant message may
 * contain a fenced @@FILE block; filecmd reports the offer to the worker and
 * the popup shows it. A save happens only when the user clicks Save, and even
 * then the native host's savefile layer re-validates path, size, site
 * allow-list and sha256 before anything touches disk.
 *
 * Block grammar inside one fenced code block:
 *   @@FILE path=<relative/name.txt>[ sha256=<64 hex>]
 *   <text content, verbatim>
 *   @@END
 */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.BB = root.BB || {};
  root.BB.filecmd = api;
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  var MAX_BLOCKS = 10;
  var MAX_CONTENT = 512 * 1024;
  var MAX_PATH = 200;
  var PATH_RE = /^[A-Za-z0-9][A-Za-z0-9._-]*(?:\/[A-Za-z0-9][A-Za-z0-9._-]*)*$/;

  /* Parse every complete @@FILE block in one pre's text. */
  function parseFileBlocks(text) {
    var out = [];
    var s = String(text === undefined || text === null ? '' : text);
    if (!s) return out;
    var lines = s.split(/\r?\n/);
    for (var i = 0; i < lines.length && out.length < MAX_BLOCKS; i++) {
      var head = /^@@FILE\s+path=(\S+)(?:\s+sha256=([0-9a-fA-F]{64}))?\s*$/.exec(lines[i]);
      if (!head) continue;
      var end = -1;
      for (var k = i + 1; k < lines.length; k++) {
        if (/^@@END\s*$/.test(lines[k])) { end = k; break; }
      }
      if (end < 0) continue;
      var path = head[1];
      var content = lines.slice(i + 1, end).join('\n');
      var problem = null;
      if (path.length > MAX_PATH) problem = 'path too long';
      else if (!PATH_RE.test(path)) problem = 'bad path';
      else if (content.length > MAX_CONTENT) problem = 'file too big';
      out.push({
        ref: 'f' + i + '-' + path.replace(/[^A-Za-z0-9._-]/g, '_'),
        path: path,
        sha256: head[2] || null,
        bytes: content.length,
        content: content,
        error: problem
      });
      i = end;
    }
    return out;
  }

  /* Scan a document for offers in assistant <pre> blocks. */
  function findOffers(doc) {
    doc = doc || document;
    var pres = doc.querySelectorAll('pre');
    var offers = [];
    for (var i = 0; i < pres.length && offers.length < MAX_BLOCKS; i++) {
      var blocks = parseFileBlocks(pres[i].textContent || '');
      for (var b = 0; b < blocks.length; b++) {
        blocks[b].preIndex = i;
        offers.push(blocks[b]);
      }
    }
    return offers;
  }

  function start(options) {
    var o = options || {};
    var doc = o.doc || document;
    var sendMessage = o.sendMessage || function (message, cb) {
      try { chrome.runtime.sendMessage(message, cb || function () { void chrome.runtime.lastError; }); } catch (e) {}
    };
    var observe = o.observe || function (fn) {
      new MutationObserver(fn).observe(document.documentElement, { childList: true, subtree: true });
    };

    var offered = Object.create(null);

    function scan() {
      try {
        var offers = findOffers(doc);
        for (var i = 0; i < offers.length; i++) {
          var offer = offers[i];
          if (offered[offer.ref]) continue;
          offered[offer.ref] = true;
          sendMessage({ type: 'bb:file-offer', offer: { ref: offer.ref, path: offer.path, sha256: offer.sha256, bytes: offer.bytes, error: offer.error } });
        }
        if (Object.keys(offered).length > 200) offered = Object.create(null);
      } catch (e) { /* never break the page */ }
    }

    scan();
    observe(scan);

    /* The worker asks for the content only after the user clicks Save. */
    chrome.runtime.onMessage.addListener(function (message, sender, reply) {
      try {
        if (!message || message.type !== 'bb:file-fetch' || !message.ref) return false;
        var offers = findOffers(doc);
        for (var i = 0; i < offers.length; i++) {
          if (offers[i].ref === message.ref) {
            reply({ type: 'bb:file-content', ref: offers[i].ref, path: offers[i].path, sha256: offers[i].sha256, content: offers[i].content, error: offers[i].error });
            return true;
          }
        }
        reply({ type: 'bb:file-content', ref: message.ref, error: 'block no longer on page' });
        return true;
      } catch (e) {
        return false;
      }
    });
    return true;
  }

  return { parseFileBlocks: parseFileBlocks, findOffers: findOffers, start: start, MAX_CONTENT: MAX_CONTENT, MAX_PATH: MAX_PATH, PATH_RE: PATH_RE };
});

/* Runner. */
(function (root) {
  'use strict';
  try {
    var G = typeof globalThis !== 'undefined' ? globalThis : root;
    var BB = G.BB;
    if (!BB || !BB.filecmd) return;
    if (!/(^|\.)(claude\.ai|chatgpt\.com|gemini\.google\.com|lmarena\.ai)$/.test(String(location.hostname || ''))) return;
    BB.filecmd.start({ doc: document });
  } catch (e) {}
})(this);
// END-OF-FILE extension/content/filecmd.js
