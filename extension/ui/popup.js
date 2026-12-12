/* Chhmounh_V1 popup controller — v1.1 HUD redesign.
 * Zero-config: no token field, no port field in the default view. The
 * worker's state now carries `hubInfo` (agents/mesh/traffic from the
 * native host's hello-ok frame); this controller renders it into the
 * hero, the chips and the peer list, and drives a stateful updater card
 * (check → available → applying → done) instead of raw report text. */
(function () {
  'use strict';
  var B = globalThis.BB.browser;
  var $ = function (id) { return document.getElementById(id); };
  var el = {
    ask: $('ask'), auto: $('auto'),
    linkDot: $('link-dot'), linkTitle: $('link-title'), linkSub: $('link-sub'), reconnect: $('reconnect'),
    agents: $('stat-agents'), msgs: $('stat-msgs'), mesh: $('stat-mesh'),
    pendingCard: $('pending-card'), pendingEmpty: $('pending-empty'), pendingCount: $('pending-count'),
    command: $('command'), reason: $('reason'), run: $('run'), skip: $('skip'),
    running: $('running'), runDot: $('run-dot'), hubBadge: $('hub-badge'),
    peerList: $('peer-list'), peerEmpty: $('peer-empty'),
    files: $('files'), offerList: $('offer-list'),
    key: $('key'), show: $('show'), copy: $('copy'),
    updVersion: $('upd-version'), updCheck: $('upd-check'), updApply: $('upd-apply'),
    updHelp: $('upd-help'), updIcon: $('upd-icon'), updNote: $('upd-note'),
    updStatusRow: $('upd-status-row'), updProgress: $('upd-progress'),
    stop: $('stop'), status: $('status')
  };
  var state = { key: '', visible: false, data: null, info: null };

  /* ---------- status toast ---------- */
  var toastTimer = null;
  function setStatus(text, kind) {
    el.status.textContent = text || '';
    el.status.className = 'status' + (kind ? ' ' + kind : '');
    if (toastTimer) clearTimeout(toastTimer);
    if (text) toastTimer = setTimeout(function () {
      el.status.textContent = '';
    }, 4000);
  }

  function send(message) { return B.runtime.sendMessage(message); }
  function firstPending(snapshot) {
    return snapshot && Array.isArray(snapshot.pending) && snapshot.pending.length ? snapshot.pending[0] : null;
  }

  /* ---------- hero + chips ---------- */
  function renderHub(snapshot) {
    var hub = snapshot && snapshot.hub || {};
    var info = state.info || (snapshot && snapshot.hubInfo);
    var connected = hub.connected === true;
    var installed = !info || info.installed !== false;

    el.linkDot.className = 'dot ' + (connected ? 'on' : 'half');
    el.linkTitle.textContent = connected ? ('Link online') : (installed ? 'Link offline' : 'Installer needed');
    el.linkSub.textContent = connected
      ? ((hub.name || 'agent1') + ' @ ws://127.0.0.1:' + (hub.port || 8788))
      : (installed ? (hub.lastError ? String(hub.lastError) : 'relinking…') : 'run scripts/install.sh (or install.cmd) first');
    el.hubBadge.textContent = connected ? 'online' : 'offline';
    el.hubBadge.className = 'badge ' + (connected ? 'ok' : (installed ? '' : 'warn'));

    var agents = (info && info.agents) || [];
    var traffic = (info && info.traffic) || {};
    var mesh = (info && info.mesh) || {};
    var peers = (mesh.peers || []).filter(function (p) { return p.linked !== false; });
    el.agents.textContent = String(agents.length || (connected ? 1 : 0));
    el.msgs.textContent = String(((traffic.in || 0) + (traffic.out || 0)));
    el.mesh.textContent = String(peers.length);
    renderPeers(mesh, agents, peers);
  }

  function renderPeers(mesh, agents, peers) {
    el.peerList.textContent = '';
    var rows = [];
    (agents || []).forEach(function (name) {
      rows.push('<div class="peer-row"><span class="mini-dot on"></span>' +
        '<span class="who">' + esc(name) + '<small>local agent</small></span>' +
        '<span class="badge ok">on</span></div>');
    });
    (peers || []).forEach(function (p) {
      rows.push('<div class="peer-row"><span class="mini-dot ' + (p.linked ? 'on' : 'half') + '"></span>' +
        '<span class="who">' + esc(p.name || p.id || 'hub') + '<small>' + esc(p.addr || 'LAN') + '</small></span>' +
        '<span class="badge ' + (p.linked ? 'ok' : 'warn') + '">' + (p.linked ? 'linked' : 'seen') + '</span></div>');
    });
    ((mesh && mesh.agents) || []).forEach(function (name) {
      rows.push('<div class="peer-row"><span class="mini-dot"></span>' +
        '<span class="who">' + esc(name) + '<small>via mesh</small></span>' +
        '<span class="badge">remote</span></div>');
    });
    if (!rows.length) {
      rows.push('<div class="peer-row muted-row" id="peer-empty">' +
        '<span class="mini-dot"></span><span class="who muted">Scanning the LAN for other hubs…' +
        '<small>hubs find each other automatically (UDP 48443)</small></span></div>');
    }
    el.peerList.innerHTML = rows.join('');
  }

  function esc(s) {
    return String(s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }

  /* ---------- files ---------- */
  function renderOffers(snapshot) {
    var offers = snapshot && snapshot.files && snapshot.files.offers || [];
    el.files.hidden = !offers.length;
    el.offerList.textContent = '';
    offers.forEach(function (offer) {
      var row = document.createElement('div');
      row.className = 'peer-row';
      var who = document.createElement('span');
      who.className = 'who';
      who.textContent = offer.path;
      var small = document.createElement('small');
      small.textContent = offer.error ? String(offer.error) : (offer.bytes + ' B');
      who.appendChild(document.createElement('br'));
      who.appendChild(small);
      var btn = document.createElement('button');
      btn.className = 'mini';
      btn.textContent = 'Save';
      btn.disabled = !!offer.error;
      btn.addEventListener('click', function () { saveOffer(offer); });
      row.appendChild(who);
      row.appendChild(btn);
      el.offerList.appendChild(row);
    });
  }

  function saveOffer(offer) {
    if (!offer || !offer.ref) return;
    send({ type: 'bb:file-save', offer: offer }).then(function (reply) {
      if (reply && reply.ok === false) setStatus(reply.error || 'save failed', 'err');
      else setStatus('Saving ' + offer.path + '…', 'ok');
    }).catch(function (error) { setStatus(error.message || String(error), 'err'); });
  }

  /* ---------- main render ---------- */
  function render(snapshot) {
    if (!snapshot) return;
    state.data = snapshot;
    if (snapshot.hubInfo) state.info = snapshot.hubInfo;
    if (snapshot.key) state.key = snapshot.key;
    el.key.textContent = state.visible ? state.key.replace(/(.{8})/g, '$1 ').trim() : '••••••••••••••••••••••••';

    var auto = snapshot.mode === 'auto';
    el.ask.classList.toggle('selected', !auto);
    el.auto.classList.toggle('selected', auto);

    var item = firstPending(snapshot);
    el.pendingCard.hidden = !item;
    el.pendingEmpty.hidden = !!item;
    el.run.disabled = !item;
    el.skip.disabled = !item;
    var count = (snapshot.pending || []).length;
    el.pendingCount.hidden = !count;
    el.pendingCount.textContent = count > 1 ? ('+' + (count - 1) + ' more') : '';
    if (item) {
      el.command.textContent = item.body || '(empty command)';
      el.reason.textContent = item.reason || 'Ask mode: click Run or Skip.';
    }
    el.running.textContent = snapshot.current ? (snapshot.current.body || 'Running…') : 'Idle.';
    el.runDot.className = 'dot run' + (snapshot.current ? '' : ' dim');
    renderHub(snapshot);
    renderOffers(snapshot);
    /* version badge from the host-reported version (hello-ok) */
    var ver = state.info && state.info.version;
    if (ver && el.updVersion.textContent === 'v?') el.updVersion.textContent = 'v' + ver;
  }

  function refresh() {
    return send({ type: 'bb:get-state' }).then(function (reply) {
      if (!reply) { setStatus('Service worker not responding.', 'err'); return; }
      render(reply.state);
    }).catch(function (error) {
      setStatus(error.message || 'Could not reach service worker.', 'err');
    });
  }

  function refreshInfo() {
    /* fresh agents/mesh/traffic snapshot from the native host */
    send({ type: 'bb:hub-info' }).then(function (reply) {
      if (reply && reply.info) { state.info = reply.info; render(state.data); }
    }).catch(function () {});
  }

  /* ---------- updater (friendly flow) ---------- */

  function setUpd(kind, text, note, showApply) {
    var icons = { idle: '⟳', checking: '⟳', ok: '✓', warn: '★', err: '✕', done: '✓', apply: '⇪' };
    var icon = document.getElementById('upd-icon');
    if (!icon) {
      icon = document.createElement('span');
      icon.id = 'upd-icon';
      icon.className = 'upd-icon';
      el.updStatusRow.insertBefore(icon, el.updStatusRow.firstChild);
    }
    icon.className = 'upd-icon ' + (kind === 'ok' || kind === 'done' ? 'ok' : kind === 'warn' ? 'warn' : kind === 'err' ? 'err' : '');
    icon.textContent = icons[kind] || '⟳';
    el.updHelp.textContent = text;
    var noteEl = document.getElementById('upd-note');
    if (note) {
      if (!noteEl) {
        noteEl = document.createElement('p');
        noteEl.id = 'upd-note';
        noteEl.className = 'upd-note';
        el.updStatusRow.parentNode.appendChild(noteEl);
      }
      noteEl.textContent = note;
    } else if (noteEl) {
      noteEl.remove();
    }
    el.updApply.hidden = !showApply;
  }

  function runUpdate(type) {
    if (type === 'bb:update-apply') {
      el.updApply.disabled = true;
      el.updApply.hidden = true;
      el.updProgress.hidden = false;
      setUpd('apply', 'Downloading and swapping binaries…');
    } else {
      el.updCheck.disabled = true;
      setUpd('checking', 'Contacting GitHub releases…');
    }
    send({ type: type }).then(function (reply) {
      el.updCheck.disabled = false;
      el.updProgress.hidden = true;
      var r = reply && reply.report;
      if (!r) { setUpd('err', reply && reply.error || 'No report from the updater.'); return; }
      if (r.status === 'update-available') {
        setUpd('warn', 'v' + (r.latest || '?') + ' is available (you are on v' + (r.current || '?') + ')',
          (r.notes || '') + ' — published ' + (r.published || '?'), true);
      } else if (r.status === 'up-to-date') {
        setUpd('ok', 'You are up to date — v' + (r.current || '?') + '.');
      } else if (r.status === 'updated') {
        setUpd('done', 'Updated to v' + (r.latest || '?') + '. Restart chh-hub and reload this extension to finish the switch.');
      } else if (r.status === 'confirmation-needed') {
        setUpd('warn', 'v' + (r.latest || '?') + ' is downloaded and ready.', (r.notes || ''), true);
      } else {
        setUpd('err', (r.error || 'Updater error') + '');
      }
    }).catch(function (error) {
      el.updCheck.disabled = false;
      el.updProgress.hidden = true;
      setUpd('err', error.message || String(error));
    });
  }

  el.updCheck.addEventListener('click', function () { runUpdate('bb:update-check'); });
  el.updApply.addEventListener('click', function () { runUpdate('bb:update-apply'); });

  /* ---------- actions ---------- */
  function action(type, fields) {
    return send(Object.assign({ type: type }, fields || {})).then(function (reply) {
      if (!reply) throw new Error('no response from service worker');
      if (reply.ok === false) throw new Error(reply.error || 'request failed');
      render(reply.state);
      return reply;
    }).catch(function (error) { setStatus(error.message || String(error), 'err'); });
  }

  el.ask.addEventListener('click', function () { action('bb:set-mode', { mode: 'ask' }); });
  el.auto.addEventListener('click', function () { action('bb:set-mode', { mode: 'auto' }); });
  el.run.addEventListener('click', function () { var item = firstPending(state.data); if (item) action('bb:approve', { id: item.id }); });
  el.skip.addEventListener('click', function () { var item = firstPending(state.data); if (item) action('bb:skip', { id: item.id }); });
  el.stop.addEventListener('click', function () { action('bb:stop'); });
  el.reconnect.addEventListener('click', function () { action('bb:hub-reconnect').then(function () { setStatus('Relinking…', 'ok'); }); });

  el.show.addEventListener('click', function () {
    state.visible = !state.visible;
    el.show.textContent = state.visible ? 'Hide' : 'Show';
    render(state.data);
  });
  el.copy.addEventListener('click', function () {
    if (!state.key) return;
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(state.key).then(function () { setStatus('Session key copied.', 'ok'); }, function () { setStatus('Copy failed; use Show.', 'err'); });
    } else setStatus('Clipboard unavailable; use Show.', 'err');
  });

  /* advanced override (collapsed by default) */
  $('hub-save').addEventListener('click', function () {
    var token = $('hub-token').value;
    var config = {
      name: $('hub-name').value.trim() || undefined,
      port: Number($('hub-port').value) || 8788,
      auto: true
    };
    if (token) config.token = token;
    action('bb:hub-config', { config: config }).then(function (r) { if (r) setStatus('Override saved. Relinking…', 'ok'); });
  });

  /*A3-SAVE*/ try { chrome.storage.local.get(['bb.hubName','bb.hubPort','bb.hubToken'], function (s) { s = s || {}; if (s['bb.hubName']) $('hub-name').value = s['bb.hubName']; if (s['bb.hubPort']) $('hub-port').value = s['bb.hubPort']; if (s['bb.hubToken']) $('hub-token').placeholder = 'saved, leave empty to keep'; }); } catch (e) {}
  /* ---------- live updates ---------- */
  B.runtime.onMessage(function (message) {
    if (!message || typeof message.type !== 'string') return false;
    if (message.type === 'bb:state') render(message.state);
    if (message.type === 'bb:hub-info' && message.info) {
      state.info = message.info;
      render(state.data);
    }
    if (message.type === 'bb:update-report') {
      var r = message.report || {};
      if (r.status === 'update-available') {
        setUpd('warn', 'v' + (r.latest || '?') + ' is available.', (r.notes || '') + ' — published ' + (r.published || '?'), true);
      }
      return;
    }
    if (message.type === 'bb:needs-user') refresh();
    if (message.type === 'bb:file-result') {
      var fr = message.result || {};
      setStatus(fr.type === 'saved' ? ('Saved ' + (fr.path || 'file') + '.') : ('Save refused: ' + (fr.error || 'unknown')), fr.type === 'saved' ? 'ok' : 'err');
      refresh();
    }
    return false;
  });

  refresh();
  refreshInfo();
  setInterval(refresh, 5000);       /* live state */
  setInterval(refreshInfo, 15000);  /* live agents/mesh/traffic */
})();
// END-OF-FILE extension/ui/popup.js
