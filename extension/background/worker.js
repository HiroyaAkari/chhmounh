/* Chhmounh_V1 MV3 background (classic script; all decisions are in router.js).
 * v1.0: adds the terminal-chat relay (chat / chat-delta / chat-reply frames
 * between `chh chat` and the AI pages), the native-host updater frames
 * (update-check / update-run powering the popup button), and runs on Firefox
 * event pages as well as Chromium service workers. Hub-originated runs still
 * re-enter the same approval-gated router — the hub cannot bypass approval. */
'use strict';

/* Core scripts — these MUST load or the extension cannot function. On a
   Chromium service worker importScripts loads them; on a Firefox MV3 event
   page manifest.background.scripts has already loaded the same files (see
   manifest.firefox.json), so the guard below is a no-op there.
   v1.1 fix: paths are resolved RELATIVE TO THIS FILE (background/), so a
   script living at the extension root must be referenced as '../name.js' —
   the old 'compat.js' resolved to background/compat.js, which does not
   exist, and killed the service worker (Status code: 15). */
if (typeof importScripts === 'function') {
  importScripts('../compat.js', 'browser.js', 'router.js', 'hub-bg.js', 'relay-bg.js');
  try {
    importScripts('../guard/guard.js');
  } catch (error) {
    console.warn('[chhmounh] optional guard load failed', error && error.message);
  }
}

(function () {
  var B = self.BB && self.BB.browser;
  var R = self.BB && self.BB.relay;
  var router = null;
  var native = null;
  var hub = null;
  var initialized = null;
  var saveSeq = 0;
  var pendingSaves = Object.create(null); /* save id -> tabId */
  var fileOffers = [];                    /* bounded offer list for the popup */
  var updateSeq = 0;
  var updateResponders = Object.create(null); /* update-check id -> popup sendResponse */
  /* v1.1 zero-config: the native host answers `hello` with the hub
     token/port (from ~/.chhmounh written by the installer) plus a live
     agents/mesh/traffic snapshot. No user-entered values anywhere. */
  var hubInfo = null;
  var helloSeq = 0;

  function publicHubInfo() {
    if (!hubInfo) return null;
    var h = hubInfo.hub || {};
    return {
      installed: h.installed !== false,
      port: h.port || 8788,
      dir: h.dir || '',
      agents: hubInfo.agents || [],
      mesh: hubInfo.mesh || { enabled: false, peers: [], agents: [] },
      traffic: hubInfo.traffic || {},
      version: hubInfo.version || ''
    };
  }

  function sendHello() {
    if (!native) return;
    helloSeq += 1;
    native.send({ type: 'hello', id: 'hello-' + helloSeq });
  }

  function init() {
    if (initialized) return initialized;
    initialized = B.ready().then(function (session) {
      native = B.createNative({
        onMessage: function (message) {
          if (!message || typeof message !== 'object') return;
          if (message.type === 'hello-ok') {
            /* v1.1 zero-config: remember the hub info (token stays inside
               the worker; the popup only ever sees the public view) and
               (re)link the hub connection if we are not connected yet. */
            hubInfo = message;
            B.broadcastPopup({ type: 'bb:hub-info', info: publicHubInfo() });
            connectHub();
            return;
          }
          if (message.type === 'saved' || message.type === 'save-error') {
            var tabId = pendingSaves[String(message.id)];
            delete pendingSaves[String(message.id)];
            if (tabId !== undefined) B.sendToTab(tabId, { type: 'bb:file-result', result: message });
            B.broadcastPopup({ type: 'bb:file-result', result: message });
            return;
          }
          if (message.type === 'update-report') {
            /* Host-side `chh update` finished: hand the report to the popup
               that asked (if still open) and tell everyone else too. */
            var rid = String(message.id === undefined ? '' : message.id);
            var respond = updateResponders[rid];
            delete updateResponders[rid];
            if (respond) { try { respond({ ok: true, report: message }); } catch (e) {} }
            B.broadcastPopup({ type: 'bb:update-report', report: message });
            return;
          }
          if (router) router.onNative(message);
        },
        onDisconnect: function (detail) {
          console.warn('[browser-bridge] native disconnected:', detail);
          if (router) {
            var st = router.getState();
            if (st.current) {
              router.onNative({ type: 'error', id: st.current.id, error: 'Native host disconnected: ' + detail });
            } else {
              B.broadcastState(freshState());
            }
          }
        }
      });
      /* v1.1: ask the host for the hub token/port right away. The answer
         arrives asynchronously and triggers connectHub() above. */
      sendHello();
      var guard = self.BB && self.BB.guard && typeof self.BB.guard.check === 'function'
        ? self.BB.guard
        : { check: function () { return { hardStop: true, reason: 'guard-unavailable' }; } };
      router = self.BB.router.createRouter({
        sid: session.sid,
        mode: session.mode,
        native: native,
        guard: guard,
        reply: function (tabId, result) {
          if (R.isHubId(result.id)) {
            /* Hub-originated run: the result goes back to the hub, tagged with
               the reply origin the live hub expects (r:hub:<tab>). */
            hub.msg('hub', R.stripHubId(result.id), R.replyOrigin(tabId), { t: 'run-result', result: result });
          } else {
            B.sendToTab(tabId, { type: 'bb:result', result: result });
          }
        },
        notify: B.notify,
        onEvent: function (event) { if (event.type === 'state') B.broadcastState(freshState(event.state)); }
      });
      connectHub();
      B.broadcastState(freshState());
      return session;
    });
    return initialized;
  }

  function connectHub() {
    if (!self.BB.hub) return;
    B.hubConfig().then(function (cfg) {
      if (hub) hub.stop();
      /* v1.1 zero-config: stored config (Advanced panel) overrides, the
         host-reported values fill every gap, defaults are the last resort. */
      var h = (hubInfo && hubInfo.hub) || {};
      hub = self.BB.hub.createHub({
        name: cfg.name || 'agent1',
        token: cfg.token || h.token || '',
        port: cfg.port || h.port || self.BB.hub.DEFAULT_PORT,
        WebSocket: self.WebSocket
      });
      hub.onMessage(handleHubMessage);
      hub.onState(function () { B.broadcastState(freshState()); });
      if (cfg.auto !== false) hub.connect();
    }).catch(function (error) { console.warn('[browser-bridge] hub config failed', error && error.message); });
  }

  /* Hub → worker. Only validated payloads pass; runs are approval-gated. */
  function handleHubMessage(message) {
    if (!message || message.kind !== 'send' || !message.payload) return;
    var verdict = R.validatePayload(message.payload);
    var hubId = message.id === undefined || message.id === null ? '' : String(message.id);
    if (!verdict.ok) {
      if (hub) hub.msg('hub', hubId, R.replyOrigin(-1), { t: 'error', error: verdict.reason });
      return;
    }
    var p = verdict.clean;
    if (p.t === 'run') {
      var target = p.tab === undefined ? null : p.tab; /* null: result goes to hub, not a chat tab */
      router.request({ tabId: target, id: R.runId(hubId), body: p.body, timeout: p.timeout, mode: p.mode === 'script' ? 'script' : 'ask' })
        .then(function (outcome) {
          if (!outcome || outcome.ok === false) {
            hub.msg('hub', hubId, R.replyOrigin(target), { t: 'run-refused', reason: outcome && outcome.reason || 'refused' });
          }
        }).catch(function () {});
      return;
    }
    if (p.t === 'prompt') {
      if (p.tab !== undefined && p.tab !== null) { B.sendToTab(p.tab, { type: 'bb:hub-prompt', id: hubId, from: message.from || '', text: p.text }); return; }
      B.firstAllowedTab().then(function (found) { if (found !== null) B.sendToTab(found, { type: 'bb:hub-prompt', id: hubId, from: message.from || '', text: p.text }); });
      return;
    }
    if (p.t === 'chat') {
      /* v1.0: a terminal chat line from `chh chat`. Delivery mirrors the
         prompt flow (explicit tab or first allowed tab); the content script
         answers with bb:chat-reply, which the worker routes back to the
         sender with the same hub id. */
      var deliver = function (tab) {
        if (tab === null || tab === undefined) {
          hub.msg('hub', hubId, R.replyOrigin(-1), { t: 'error', error: 'no allowed chat page is open' });
          return;
        }
        B.sendToTab(tab, { type: 'bb:chat-send', id: hubId, from: message.from || '', text: p.text, reply: p.reply !== false });
      };
      if (p.tab !== undefined && p.tab !== null) deliver(p.tab);
      else B.firstAllowedTab().then(deliver);
      return;
    }
    if (p.t === 'open') { B.openTab(p.url); return; }
    if (p.t === 'note') { B.notifyTabs({ type: 'bb:hub-note', text: p.text }); }
  }

  function freshState(raw) {
    var state = raw || (router ? router.getState() : {});
    state = Object.assign({}, state, {
      key: B.getKey(), sid: B.getSid(), bridgeConnected: native ? native.connected : false,
      hub: hub ? hub.describe() : { connected: false, name: '', port: 0, queued: 0, lastError: 'hub not started' },
      hubInfo: publicHubInfo(),
      files: { offers: fileOffers.slice(-10) }
    });
    return state;
  }
  function pageSender(sender) {
    var url = sender && (sender.url || sender.tab && sender.tab.url);
    return B.isAllowedUrl(url);
  }
  function popupSender(sender) {
    return !!(sender && typeof sender.url === 'string' && sender.url.indexOf(B.runtime.getURL('ui/')) === 0);
  }
  function asyncReply(sendResponse, work) {
    Promise.resolve().then(work).then(function (value) { sendResponse(value); }, function (error) { sendResponse({ ok: false, error: String(error && error.message || error) }); });
    return true;
  }

  B.runtime.onMessage(function (message, sender, sendResponse) {
    if (!message || typeof message.type !== 'string') return false;
    if (popupSender(sender)) {
      return asyncReply(sendResponse, function () { return init().then(function () {
        if (message.type === 'bb:get-state') return { ok: true, state: freshState() };
        if (message.type === 'bb:set-mode') {
          var change = router.setMode(message.mode);
          if (!change.ok) return { ok: false, error: change.reason };
          return B.setMode(change.mode).then(function () { return B.broadcastSession(B.getKey(), change.mode); }).then(function () { return { ok: true, state: freshState(), result: change }; });
        }
        if (message.type === 'bb:approve') return { ok: true, result: router.approve(message.id), state: freshState() };
        if (message.type === 'bb:skip') return { ok: true, result: router.skip(message.id), state: freshState() };
        if (message.type === 'bb:stop') return { ok: true, result: router.stop(), state: freshState() };
        if (message.type === 'bb:hub-config') {
          return B.setHubConfig(message.config || {}).then(function () { connectHub(); return { ok: true, state: freshState() }; });
        }
        if (message.type === 'bb:hub-reconnect') { sendHello(); connectHub(); return { ok: true, state: freshState() }; }
        if (message.type === 'bb:hub-info') {
          /* Popup wants a fresh snapshot: ask the host; the async reply is
             broadcast as bb:hub-info to every open popup. */
          sendHello();
          return { ok: true, info: publicHubInfo(), state: freshState() };
        }
        if (message.type === 'bb:update-check' || message.type === 'bb:update-apply') {
          /* The popup button pressed: ask the native host (which runs
             `chh update --check|apply --json` with a bounded timeout) and
             answer asynchronously with its report. */
          updateSeq += 1;
          var uid = 'upd-' + updateSeq;
          return new Promise(function (resolve) {
            updateResponders[uid] = resolve;
            /* Fallback: if the host dies mid-update, still answer. */
            var timer = setTimeout(function () {
              if (updateResponders[uid]) {
                delete updateResponders[uid];
                resolve({ ok: false, error: 'updater did not answer (host offline?)' });
              }
            }, 120000);
            var oldResolve = resolve;
            updateResponders[uid] = function (value) {
              clearTimeout(timer);
              updateResponders[uid] = null;
              delete updateResponders[uid];
              oldResolve(value);
            };
            native.send({ type: message.type === 'bb:update-check' ? 'update-check' : 'update-run', id: uid });
          });
        }
        if (message.type === 'bb:file-save') {
          var offer = message.offer || {};
          /* Popups have no tab sender: resolve the offer's origin tab from
             the recorded offer list, then fetch the content from there. */
          var originTab = null;
          for (var fi = 0; fi < fileOffers.length; fi++) {
            if (fileOffers[fi].ref === offer.ref) { originTab = fileOffers[fi].tabId; break; }
          }
          if (originTab === null || originTab === undefined) return { ok: false, error: 'unknown offer ref' };
          saveSeq += 1;
          var fetchId = 'fetch-' + saveSeq;
          return B.sendToTab(originTab, { type: 'bb:file-fetch', ref: offer.ref, saveId: fetchId }).then(function (ok) {
            if (!ok) return { ok: false, error: 'could not reach the offer tab' };
            return { ok: true, fetchId: fetchId };
          });
        }
        return { ok: false, error: 'unknown popup message: ' + message.type };
      }); });
    }
    if (!pageSender(sender)) { sendResponse({ ok: false, error: 'sender not allowed' }); return false; }
    return asyncReply(sendResponse, function () { return init().then(function () {
      if (message.type === 'bb:hello') {
        var hello = { ok: true, key: B.getKey(), mode: router.getMode() };
        if (sender.tab && sender.tab.id !== undefined) B.sendToTab(sender.tab.id, { type: 'bb:session', key: hello.key, mode: hello.mode });
        return hello;
      }
      if (message.type === 'bb:run-request') {
        return router.request({ tabId: sender.tab && sender.tab.id, id: message.id, body: message.body, timeout: message.timeout, mode: message.mode })
          .then(function (result) { return { ok: true, result: result, state: freshState() }; });
      }
      if (message.type === 'bb:stop') return { ok: true, result: router.stop(), state: freshState() };
      if (message.type === 'bb:mem') {
        /* memcap.js already redacted; the hub's memd layer redacts again. */
        var site = 'claude';
        var url = sender && (sender.url || sender.tab && sender.tab.url);
        var m = /https:\/\/([a-z0-9.]+)\//.exec(String(url || ''));
        if (m) site = m[1];
        if (hub) hub.mem(site, String(message.text || '').slice(0, 1500));
        return { ok: true };
      }
      if (message.type === 'bb:limit') {
        if (hub) hub.status(String(message.state || 'ok'), String(message.note || ''));
        return { ok: true };
      }
      if (message.type === 'bb:file-offer') {
        var offer = message.offer || {};
        offer.tabId = sender.tab && sender.tab.id;
        fileOffers.push(offer);
        if (fileOffers.length > 20) fileOffers.splice(0, fileOffers.length - 20);
        B.broadcastState(freshState());
        return { ok: true };
      }
      if (message.type === 'bb:chat-reply') {
        /* The page finished (or streamed) a chat answer for a hub id. */
        if (!hub) return { ok: false, error: 'hub not connected' };
        var cid = String(message.id === undefined ? '' : message.id);
        var payload = { t: message.delta ? 'chat-delta' : 'chat-reply', text: String(message.text || '').slice(0, 4000) };
        hub.msg(message.from || 'hub', cid, R.replyOrigin(sender.tab && sender.tab.id), payload);
        return { ok: true };
      }
      if (message.type === 'bb:file-content') {
        /* The tab answered a bb:file-fetch: content is here, save it now. */
        saveSeq += 1;
        var saveId = 'f' + saveSeq;
        pendingSaves[saveId] = sender.tab && sender.tab.id;
        native.send({
          v: 1, type: 'save', id: saveId,
          site: 'claude',
          path: message.path,
          content: message.content,
          sha256: message.sha256 === undefined ? undefined : message.sha256
        });
        return { ok: true, id: saveId };
      }
      return { ok: false, error: 'unknown page message: ' + message.type };
    }); });
  });

  B.runtime.onInstalled(function () { init().then(function () { B.clearBadge(); return B.broadcastSession(B.getKey(), B.getMode()); }); });
  B.runtime.onStartup(function () { init().then(function () { return B.broadcastSession(B.getKey(), B.getMode()); }); });
  B.tabs.onUpdated(function (tabId, change, tab) {
    if (change.status === 'complete' && B.isAllowedUrl(tab && tab.url)) init().then(function () { return B.sendToTab(tabId, { type: 'bb:session', key: B.getKey(), mode: B.getMode() }); });
  });
  B.runtime.onSuspend(function () { if (native) native.disconnect(); if (hub) hub.stop(); });
  init().catch(function (error) { console.error('[browser-bridge] initialization failed', error); });
})();
// END-OF-FILE extension/background/worker.js
