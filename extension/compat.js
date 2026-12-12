/*
 * compat.js — cross-browser namespace shim (Chhmounh_V1).
 * Chrome, Edge, Brave and other Chromium browsers expose `chrome`; Firefox
 * primarily exposes the promise-based `browser` namespace (and, for most
 * APIs, a `chrome` alias as well). This shim guarantees `chrome.*` exists
 * wherever the extension code references it, so browser.js / content.js /
 * popup.js work unchanged on every engine. It must be the FIRST script
 * loaded in every context (see manifest.json, manifest.firefox.json and
 * worker.js).
 */
(function () {
  'use strict';
  var G = typeof globalThis !== 'undefined' ? globalThis : window;
  if (typeof G.chrome === 'undefined' && typeof G.browser !== 'undefined') {
    G.chrome = G.browser;
  }
})();
// END-OF-FILE extension/compat.js
