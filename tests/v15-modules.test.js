'use strict';
/* Tests for the v1.5 modules: relay validation, hub client, memcap redaction,
 * limitwatch detector and filecmd block parsing. */
const test = require('node:test');
const assert = require('node:assert/strict');

const relay = require('../extension/background/relay-bg.js');
const hub = require('../extension/background/hub-bg.js');
const memcap = require('../extension/content/memcap.js');
const limitwatch = require('../extension/content/limitwatch.js');
const filecmd = require('../extension/content/filecmd.js');

/* ---------- relay ---------- */

test('relay: run payloads validate and clamp', () => {
  const ok = relay.validatePayload({ t: 'run', body: 'ls -la', timeout: '9999', mode: 'script' });
  assert.equal(ok.ok, true);
  assert.equal(ok.clean.timeout, 900);
  assert.equal(ok.clean.mode, 'script');
  assert.equal(relay.validatePayload({ t: 'run', body: '   ' }).ok, false);
  assert.equal(relay.validatePayload({ t: 'run', body: 'ls', mode: 'weird' }).clean.mode, 'lines');
});

test('relay: chat payloads validate (v1.0 terminal chat)', () => {
  const ok = relay.validatePayload({ t: 'chat', text: 'hello from the terminal' });
  assert.equal(ok.ok, true);
  assert.equal(ok.clean.t, 'chat');
  assert.equal(ok.clean.text, 'hello from the terminal');
  assert.equal(relay.validatePayload({ t: 'chat', text: '' }).ok, false);
  assert.equal(relay.validatePayload({ t: 'chat' }).ok, false);
  // 4000-char cap, tab id clamp, reply:false passes through
  const long = relay.validatePayload({ t: 'chat', text: 'x'.repeat(5000), tab: 7.5, reply: false });
  assert.equal(long.clean.text.length, relay.MAX_CHAT_TEXT);
  assert.equal(long.clean.tab, 7);
  assert.equal(long.clean.reply, false);
  assert.equal(relay.validatePayload({ t: 'chat', text: 'hi', tab: 'abc' }).ok, false);
});

test('relay: prompt, open and note payloads', () => {
  assert.equal(relay.validatePayload({ t: 'prompt', text: 'hello' }).ok, true);
  assert.equal(relay.validatePayload({ t: 'prompt', text: '' }).ok, false);
  assert.equal(relay.validatePayload({ t: 'open', url: 'https://claude.ai/chat' }).ok, true);
  assert.equal(relay.validatePayload({ t: 'open', url: 'https://evil.example/' }).ok, false);
  assert.equal(relay.validatePayload({ t: 'note', text: 'hi' }).ok, true);
  assert.equal(relay.validatePayload({ t: 'nope' }).ok, false);
  assert.equal(relay.validatePayload(null).ok, false);
});

test('relay: ids and origins', () => {
  assert.equal(relay.runId('18'), 'hub:18');
  assert.equal(relay.isHubId('hub:18'), true);
  assert.equal(relay.isHubId('18'), false);
  assert.equal(relay.stripHubId('hub:18'), '18');
  assert.equal(relay.replyOrigin(42), 'r:hub:42');
  assert.equal(relay.who(7, 'claude'), 'claude');
  assert.equal(relay.who('agent4', 'claude'), 'claude@agent4');
});

/* ---------- hub client ---------- */

function fakeSocket() {
  const sock = { sent: [], listeners: {}, open: false };
  sock.addEventListener = undefined;
  Object.defineProperty(sock, 'onopen', { set(fn) { sock._open = fn; }, get() { return sock._open; } });
  Object.defineProperty(sock, 'onmessage', { set(fn) { sock._msg = fn; }, get() { return sock._msg; } });
  Object.defineProperty(sock, 'onclose', { set(fn) { sock._close = fn; }, get() { return sock._close; } });
  Object.defineProperty(sock, 'onerror', { set(fn) { sock._err = fn; }, get() { return sock._err; } });
  sock.send = (t) => sock.sent.push(t);
  sock.close = () => { sock.open = false; if (sock._close) sock._close(); };
  sock.serverSend = (obj) => sock._msg({ data: JSON.stringify(obj) });
  sock.serverOpen = () => { sock.open = true; if (sock._open) sock._open(); };
  return sock;
}

function makeHub(sock) {
  return hub.createHub({
    name: 'agent4', token: 'tok', port: 8788,
    WebSocket: function () { return sock; }
  });
}

test('hub: login on open, ready after login-ok, queued frames flush newest-first', () => {
  const sock = fakeSocket();
  const h = makeHub(sock);
  assert.equal(h.isConnected(), false);
  h.send({ kind: 'status', state: 'warn', note: 'n' });   // queued while offline
  h.connect();
  sock.serverOpen();
  assert.deepEqual(JSON.parse(sock.sent[0]), { kind: 'login', name: 'agent4', token: 'tok' });
  sock.serverSend({ kind: 'login-ok' });
  assert.equal(h.isConnected(), true);
  assert.deepEqual(JSON.parse(sock.sent[1]), { kind: 'status', state: 'warn', note: 'n' });
  h.stop();
});

test('hub: queue is bounded and hub errors surface', () => {
  const sock = fakeSocket();
  const h = makeHub(sock);
  for (let i = 0; i < hub.MAX_QUEUE + 5; i++) h.send({ i });
  const d = h.describe();
  assert.equal(d.queued, hub.MAX_QUEUE);
  const errors = [];
  h.onMessage((m) => { if (m.kind === 'hub-error') errors.push(m.error); });
  h.connect();
  sock.serverOpen();
  sock.serverSend({ kind: 'error', error: 'hub rejected the login' });
  assert.deepEqual(errors, ['hub rejected the login']);
  assert.equal(h.isConnected(), false);
  h.stop();
});

test('hub: dispatches send frames to handlers', () => {
  const sock = fakeSocket();
  const h = makeHub(sock);
  const seen = [];
  h.onMessage((m) => seen.push(m));
  h.connect();
  sock.serverOpen();
  sock.serverSend({ kind: 'login-ok' });
  sock.serverSend({ kind: 'send', id: '18', from: 'agent1', payload: { t: 'note', text: 'hi' } });
  assert.equal(seen.length, 1);
  assert.equal(seen[0].payload.t, 'note');
  h.stop();
});

/* ---------- memcap ---------- */

test('memcap: redacts keys, long hex and code blocks', () => {
  const r = memcap.redactText('@@RUN key=abcdef123 id=4 mode=ask\npwd\n@@END');
  assert.match(r, /key=\[REDACTED\]/);
  assert.doesNotMatch(r, /abcdef123/);
  const hex = memcap.redactText('token deadbeefdeadbeefdeadbeefdeadbeef end');
  assert.doesNotMatch(hex, /deadbeef/);
  assert.match(hex, /\[REDACTED\]/);
  const code = memcap.redactText('before\n```sh\nSECRET=true\nls\n```\nafter');
  assert.match(code, /\[code block omitted\]/);
  assert.doesNotMatch(code, /SECRET/);
  const long = memcap.redactText('x'.repeat(3000));
  assert.equal(long.length, memcap.MAX_TEXT);
});

function fakeDom() {
  const mk = (text, cls) => ({ textContent: text, matches: (sel) => sel.includes(cls) });
  return {
    _els: [mk('u1', 'user-message'), mk('a1', 'font-claude-message')],
    querySelectorAll: function () { return this._els; }
  };
}

test('memcap: window caps and roles detected', () => {
  const els = memcap.messageElements(fakeDom(), { assistant: ['div.font-claude-message'] });
  assert.equal(els.length, 2);
  assert.equal(els[0].role, 'user');
  assert.equal(els[1].role, 'assistant');
  const m = memcap.extract(els[0]);
  assert.equal(m.text, 'u1');
});

test('memcap: start marks baseline without sending, then sends new messages once', () => {
  const dom = fakeDom();
  const sent = [];
  let ticks = 0;
  const timers = [];
  const ok = memcap.start({
    doc: dom,
    selectors: { assistant: ['div.font-claude-message'] },
    sendMessage: (m) => sent.push(m),
    setInterval: (fn, ms) => { timers.push(fn); return ++ticks; }
  });
  assert.equal(ok, true);
  assert.equal(sent.length, 0);          // no backfill
  dom._els.push({ textContent: 'new message', matches: (s) => s.includes('user-message') });
  timers[0]();
  assert.equal(sent.length, 1);
  assert.equal(sent[0].type, 'bb:mem');
  assert.match(sent[0].text, /\[user\] new message/);
  timers[0]();
  assert.equal(sent.length, 1);          // not re-sent
});

/* ---------- limitwatch ---------- */

test('limitwatch: classify by percent and hard phrases', () => {
  assert.equal(limitwatch.classify('You have used 55% of your limit used'), 'ok');
  assert.equal(limitwatch.classify('92 percent of your plan limit used'), 'warn');
  assert.equal(limitwatch.classify('100% of your limit used'), 'limit');
  assert.equal(limitwatch.classify('Usage limit reached'), 'limit');
  assert.equal(limitwatch.classify('you\u2019ve hit your usage limit'), 'limit');
});

test('limitwatch: 2-scan confirm, 3-scan clear, 60s repeat', () => {
  const d = limitwatch.createDetector({ now: () => 0 });
  assert.equal(d.tick({ state: 'limit', note: 'reached' }, 10), null);   // 1st
  const msg = d.tick({ state: 'limit', note: 'reached' }, 20);          // 2nd confirms
  assert.equal(msg.state, 'limit');
  assert.equal(d.tick({ state: 'limit', note: 'reached' }, 30), null);  // already accepted
  assert.equal(d.tick({ state: 'ok', note: '' }, 40), null);            // clear 1
  assert.equal(d.tick({ state: 'ok', note: '' }, 50), null);            // clear 2
  const cleared = d.tick({ state: 'ok', note: '' }, 60);                // clear 3
  assert.equal(cleared.state, 'ok');
  // repeat: accepted ok re-sent after REPEAT_MS of silence
  const again = d.tick({ state: 'ok', note: '' }, 60 + limitwatch.REPEAT_MS + 1);
  assert.equal(again.state, 'ok');
});

/* ---------- filecmd ---------- */

test('filecmd: parses complete @@FILE blocks only', () => {
  const text = 'intro\n```\n@@FILE path=notes/todo.txt sha256=' + 'a'.repeat(64) + '\nline one\nline two\n@@END\n```\n';
  const blocks = filecmd.parseFileBlocks(text);
  assert.equal(blocks.length, 1);
  assert.equal(blocks[0].path, 'notes/todo.txt');
  assert.equal(blocks[0].content, 'line one\nline two');
  assert.equal(blocks[0].sha256, 'a'.repeat(64));
  assert.equal(blocks[0].error, null);
  assert.equal(filecmd.parseFileBlocks('@@FILE path=x.txt\nno end marker').length, 0);
  assert.equal(filecmd.parseFileBlocks('@@FILE path=/etc/passwd\nx\n@@END')[0].error, 'bad path');
  assert.equal(filecmd.parseFileBlocks('@@FILE path=../escape\nx\n@@END')[0].error, 'bad path');
});

test('filecmd: content over the cap is refused', () => {
  const big = '@@FILE path=big.txt\n' + 'x'.repeat(filecmd.MAX_CONTENT + 1) + '\n@@END';
  assert.equal(filecmd.parseFileBlocks(big)[0].error, 'file too big');
});
