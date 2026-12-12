/*
 * Page-side Chhmounh_V1 loop. It never contacts the network. It watches only
 * the most recent assistant response after page-load baseline, parses fenced
 * @@RUN blocks, and sends commands only to the extension worker.
 * v1.0: also powers the terminal chat path — a bb:chat-send message types the
 * user's `chh chat` line into the composer, then the loop streams the
 * assistant answer back as bb:chat-reply (deltas while generating, the final
 * text when done). CPU: the safety-interval scan is halved (900 -> 1800 ms)
 * and skipped entirely while the tab is hidden.
 */
(function (root) {
  'use strict';
  var BB = root.BB = root.BB || {};
  var host = String(location.hostname || '');
  var site = /claude\.ai$/.test(host) ? 'claude'
           : /chatgpt\.com$/.test(host) ? 'chatgpt'
           : /gemini\.google\.com$/.test(host) ? 'gemini'
           : /lmarena\.ai$/.test(host) ? 'arena'
           : null;

  if (!site || !BB.adapters || typeof BB.adapters[site] !== 'function' || !BB.parser || !BB.format) {
    if (site) console.warn('[browser-bridge] missing adapter or library for site:', site);
    return;
  }

  var adapter = BB.adapters[site]();
  var state = {
    key: null, started: false, baseline: Object.create(null), handled: Object.create(null),
    processing: false, scheduled: null,
    /* v1.0 chat capture: id = hub id, from = asking agent, count = assistant
       messages at submit time, deadline in ms, last = text already sent. */
    chat: null
  };

  function messageId(el, index) {
    var attrs = ['data-message-id', 'data-id', 'id'];
    for (var i = 0; i < attrs.length; i++) {
      var value = el.getAttribute && el.getAttribute(attrs[i]);
      if (value) return attrs[i] + ':' + value;
    }
    var text = Array.prototype.map.call(el.querySelectorAll('pre'), function (pre) { return pre.textContent || ''; }).join('\n');
    var h = 5381; for (var n = 0; n < text.length; n++) h = ((h * 33) ^ text.charCodeAt(n)) >>> 0;
    return 'msg:' + index + ':' + h.toString(16);
  }

  function send(message) {
    return new Promise(function (resolve) {
      try {
        chrome.runtime.sendMessage(message, function (response) { void chrome.runtime.lastError; resolve(response || null); });
      } catch (e) { resolve(null); }
    });
  }

  function assistantText(el) {
    return Array.prototype.map.call(el.querySelectorAll('pre'), function (pre) {
      var txt = pre.textContent || '';
      return '```\n' + txt + '\n```';
    });
  }

  function insert(el, value) {
    if (!el) return false;
    el.focus();
    var tag = String(el.tagName || '').toLowerCase();
    if (tag === 'textarea' || tag === 'input') {
      var proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      var setter = Object.getOwnPropertyDescriptor(proto, 'value');
      if (setter && setter.set) setter.set.call(el, value); else el.value = value;
      el.dispatchEvent(new Event('input', { bubbles: true }));
    } else if (el.isContentEditable) {
      document.execCommand('selectAll', false, null);
      document.execCommand('insertText', false, value);
    } else {
      el.textContent = value;
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }
    return true;
  }

  function submit() {
    var button = adapter.send(); if (button && !button.disabled && button.getAttribute('aria-disabled') !== 'true') { button.click(); return true; }
    var box = adapter.input();
    if (box) { box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true })); return true; }
    return false;
  }

  function deliver(result) {
    var box = adapter.input();
    if (!box) return;
    var text = BB.format.formatResult({ id: result.id, status: result.status, exit: result.exit, durationMs: result.time, output: result.output });
    if (insert(box, text)) setTimeout(submit, 60);
  }

  /* ---------- v1.0: terminal chat capture ---------- */

  function messageText(el) {
    /* Plain text of one assistant message (clamped). */
    var text = (el.innerText || el.textContent || '').replace(/\u00a0/g, ' ');
    return String(text).slice(0, 4000);
  }

  function chatTick() {
    var c = state.chat;
    if (!c || !state.started || !state.key) return;
    if (Date.now() > c.deadline) { state.chat = null; return; }
    if (adapter.isGenerating()) {
      /* Live delta while the model types (fire-and-forget, deduped). */
      var messages = adapter.assistantMessages();
      if (messages.length) {
        var text = messageText(messages[messages.length - 1]);
        if (text && text !== c.last) {
          c.last = text;
          send({ type: 'bb:chat-reply', id: c.id, from: c.from, delta: true, text: text });
        }
      }
      return;
    }
    /* Not generating: a NEW assistant message after our submit completes the
       exchange. */
    var messages = adapter.assistantMessages();
    if (messages.length <= c.count) return;
    var newest = messages[messages.length - 1];
    var id = messageId(newest, messages.length - 1);
    if (c.answeredId === id) return;
    c.answeredId = id;
    var text = messageText(newest);
    send({ type: 'bb:chat-reply', id: c.id, from: c.from, text: text });
    state.chat = null;
  }

  function beginChat(message) {
    var box = adapter.input();
    if (!box) {
      send({ type: 'bb:chat-reply', id: message.id, from: message.from, text: '(no chat input found on this page)' });
      return;
    }
    var count = adapter.assistantMessages().length;
    if (insert(box, String(message.text || '').slice(0, 4000))) {
      state.chat = {
        id: String(message.id || ''),
        from: String(message.from || 'hub'),
        count: count,
        deadline: Date.now() + 300000,
        last: '',
        answeredId: null
      };
      setTimeout(submit, 60);
    }
  }

  function scan() {
    state.scheduled = null;
    chatTick();
    if (!state.started || state.processing || !state.key || adapter.isGenerating()) return;
    var messages = adapter.assistantMessages();
    if (!messages.length) return;
    var last = messages[messages.length - 1];
    var id = messageId(last, messages.length - 1);
    if (state.baseline[id] || state.handled[id]) return;
    var parsed = BB.parser.parse(assistantText(last), { key: state.key, role: 'assistant' });
    if (!parsed.ok) { if (parsed.error.code !== 'no-block') state.handled[id] = true; return; }
    state.handled[id] = true; state.processing = true;
    send({ type: 'bb:run-request', id: String(parsed.block.id), body: parsed.block.body, timeout: parsed.block.timeoutSec, mode: parsed.block.mode })
      .then(function () { state.processing = false; }).catch(function () { state.processing = false; });
  }

  function schedule() { if (!state.scheduled) state.scheduled = setTimeout(scan, 180); }

  function begin(key) {
    if (typeof key !== 'string' || !key) return;
    state.key = key;
    if (!state.started) {
      adapter.assistantMessages().forEach(function (el, index) { state.baseline[messageId(el, index)] = true; });
      state.started = true;
      new MutationObserver(schedule).observe(document.documentElement, { childList: true, subtree: true, characterData: true });
      /* v1.0 CPU: the observer drives the loop; the interval is only a
         safety net, so it is slower (1800 ms) and sleeps while hidden. */
      setInterval(function () { if (!document.hidden) scan(); }, 1800);
    }
    schedule();
  }

  chrome.runtime.onMessage.addListener(function (message) {
    if (!message || typeof message.type !== 'string') return;
    if (message.type === 'bb:session') begin(message.key);
    if (message.type === 'bb:result' && message.result) deliver(message.result);
    if (message.type === 'bb:hub-prompt' && typeof message.text === 'string' && message.text) {
      /* Hub "send" payloads: type into the box and submit, like a result
         delivery. The text is capped upstream by relay-bg validation. */
      var box = adapter.input();
      if (box && insert(box, message.text.slice(0, 1500))) setTimeout(submit, 60);
    }
    if (message.type === 'bb:chat-send' && typeof message.text === 'string' && message.text) {
      /* From `chh chat` via the worker: type, submit, capture the answer. */
      beginChat(message);
    }
    if (message.type === 'bb:hub-note') { /* informational; nothing to render */ }
  });

  send({ type: 'bb:hello', site: site }).then(function (reply) { if (reply && reply.ok) begin(reply.key); });
})(typeof globalThis !== 'undefined' ? globalThis : this);