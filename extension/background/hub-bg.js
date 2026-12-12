/*
 * Browser Bridge hub client — CONTRACT v1.5.
 * Classic-script UMD. Connects to the local bb-hub WebSocket
 * (ws://127.0.0.1:<port>), logs in with {name, token} and exchanges JSON
 * frames. While offline, outgoing frames queue (bounded); on reconnect they
 * flush newest-first. The hub never touches the native host directly: run
 * requests re-enter the same approval-gated router as page requests.
 */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.BB = root.BB || {};
  root.BB.hub = api;
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  var DEFAULT_PORT = 8788;
  var MAX_QUEUE = 100;
  var BACKOFF_MIN_MS = 1000;
  var BACKOFF_MAX_MS = 30000;

  function createHub(options) {
    var o = options || {};
    var WS = o.WebSocket || (typeof WebSocket !== 'undefined' ? WebSocket : null);
    if (!WS) throw new Error('createHub: WebSocket constructor is required');
    var name = String(o.name || 'agent1');
    var token = String(o.token || '');
    var port = Number(o.port) > 0 ? Math.floor(Number(o.port)) : DEFAULT_PORT;

    var handlers = [];
    var stateHandlers = [];
    var ws = null;
    var ready = false;
    var closed = false;
    var queue = [];
    var backoff = BACKOFF_MIN_MS;
    var reconnectTimer = null;
    var lastError = '';
    var memSeq = 0;

    function rawSend(text) {
      try { ws.send(text); return true; } catch (e) { return false; }
    }
    function dispatch(message) {
      for (var i = 0; i < handlers.length; i++) {
        try { handlers[i](message); } catch (e) { /* one bad handler must not stop the hub */ }
      }
    }
    function stateChange(update) {
      for (var i = 0; i < stateHandlers.length; i++) {
        try { stateHandlers[i](update); } catch (e) {}
      }
    }
    function scheduleReconnect() {
      if (closed || reconnectTimer) return;
      // v1.0 traffic fix: full-jitter exponential backoff (thundering-herd
      // protection when the hub restarts and many agents reconnect at once).
      var wait = Math.round(backoff * (0.5 + Math.random() * 0.5));
      reconnectTimer = setTimeout(function () { reconnectTimer = null; connect(); }, wait);
      backoff = Math.min(backoff * 2, BACKOFF_MAX_MS);
    }

    function connect() {
      if (closed || ws) return;
      var sock;
      try { sock = new WS('ws://127.0.0.1:' + port); } catch (e) { scheduleReconnect(); return; }
      ws = sock;
      sock.onopen = function () {
        rawSend(JSON.stringify({ kind: 'login', name: name, token: token }));
      };
      sock.onmessage = function (event) {
        var message;
        try { message = JSON.parse(String(event.data)); } catch (e) { return; }
        if (!message || typeof message !== 'object') return;
        if (message.kind === 'login-ok') {
          ready = true;
          backoff = BACKOFF_MIN_MS;
          lastError = '';
          var pending = queue.splice(0, MAX_QUEUE);
          for (var i = 0; i < pending.length; i++) rawSend(pending[i]);
          stateChange({ connected: true });
          return;
        }
        if (message.kind === 'error') {
          lastError = String(message.error || 'hub error');
          dispatch({ kind: 'hub-error', error: lastError });
          try { sock.close(); } catch (e2) { /* onclose follows */ }
          return;
        }
        dispatch(message);
      };
      sock.onclose = function () {
        ws = null;
        ready = false;
        stateChange({ connected: false, error: lastError });
        scheduleReconnect();
      };
      sock.onerror = function () { /* onclose follows */ };
    }

    function send(obj) {
      var text = JSON.stringify(obj);
      if (ready && ws) return rawSend(text);
      queue.push(text);
      if (queue.length > MAX_QUEUE) queue.shift(); /* bounded: drop oldest */
      return false;
    }

    return {
      connect: connect,
      send: send,
      msg: function (to, id, origin, payload) {
        return send({ kind: 'msg', to: String(to || 'hub'), id: String(id === undefined || id === null ? '' : id), origin: String(origin || ''), payload: payload });
      },
      status: function (state, note) {
        return send({ kind: 'status', state: String(state || 'ok'), note: String(note || '').slice(0, 120) });
      },
      mem: function (site, text) {
        memSeq += 1;
        return send({ kind: 'msg', to: 'hub', id: 'mem-' + memSeq, origin: 'mem:' + String(site || ''), payload: { t: 'mem', text: String(text || '').slice(0, 1500) } });
      },
      onMessage: function (fn) { if (typeof fn === 'function') handlers.push(fn); },
      onState: function (fn) { if (typeof fn === 'function') stateHandlers.push(fn); },
      isConnected: function () { return ready && !!ws; },
      stop: function () {
        closed = true;
        if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
        if (ws) { try { ws.close(); } catch (e) {} ws = null; }
        ready = false;
      },
      describe: function () {
        return { name: name, port: port, connected: ready && !!ws, queued: queue.length, lastError: lastError };
      }
    };
  }

  return { createHub: createHub, DEFAULT_PORT: DEFAULT_PORT, MAX_QUEUE: MAX_QUEUE, BACKOFF_MIN_MS: BACKOFF_MIN_MS, BACKOFF_MAX_MS: BACKOFF_MAX_MS };
});
// END-OF-FILE extension/background/hub-bg.js
