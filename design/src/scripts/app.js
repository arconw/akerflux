// Current app mock (ui/app.slint, ui/sidebar.slint, ui/chat.slint, ui/chat_transcript.slint, ui/chat.slint composer).
// Covers: thread selection, right panel tabs (Git Manager switch), Changes/History views, transcript
// selection and copy, dictation with its error banner, and the usage counter.
(() => {
  const AK = window.AK;
  if (!AK) return;

  const gitOn = () => AK.store.get('git-manager', true);

  // Git Manager on: Git tab with the Git pane. Off: the tab reads File Diff and shows the diff pane.
  function syncRight(app) {
    const off = !gitOn();
    app.querySelectorAll('[data-git-tab]').forEach((t) => { t.textContent = off ? 'File Diff' : 'Git 110'; });
    app.querySelectorAll('.js-git').forEach((el) => { el.hidden = off; });
    app.querySelectorAll('.js-diff').forEach((el) => { el.hidden = !off; });
  }

  function selectThread(row) {
    const app = row.closest('.app');
    if (!app) return;
    app.querySelectorAll('.sb-row').forEach((r) => r.classList.toggle('is-selected', r === row));
    const head = app.querySelector('.chat-head');
    head.querySelector('.chat-head__title').textContent = row.dataset.title;
    head.querySelector('.chat-head__path span').textContent = row.dataset.path;
    const badge = head.querySelector('[data-agent-badge]');
    badge.textContent = row.dataset.agent;
    badge.style.setProperty('--c', row.dataset.color);
  }

  // Git pane: Changes | History.
  function setView(root, view) {
    root.querySelectorAll('[data-view]').forEach((b) => b.classList.toggle('is-active', b.dataset.view === view));
    root.querySelectorAll('[data-view-pane]').forEach((p) => { p.hidden = p.dataset.viewPane !== view; });
    const label = root.querySelector('[data-view-label]');
    if (label) label.textContent = view === 'history' ? 'Commit graph' : 'Working tree';
  }

  // Transcript selection (ui/chat.slint select-controls, ui/chat_transcript.slint per-message Check).
  function initTranscript(wrap) {
    const pickedCount = () => wrap.querySelectorAll('.msg-check[aria-checked="true"]').length;
    const sync = () => {
      const n = pickedCount();
      wrap.classList.toggle('has-picked', n > 0);
      wrap.querySelectorAll('.msg-row').forEach((row) => {
        row.classList.toggle('is-picked', row.querySelector('.msg-check').getAttribute('aria-checked') === 'true');
      });
    };
    const setMode = (on) => {
      wrap.classList.toggle('is-select', on);
      if (!on) {
        wrap.querySelectorAll('.msg-check').forEach((c) => c.setAttribute('aria-checked', 'false'));
      }
      sync();
    };
    const confirm = (btn, text) => {
      const label = btn.getAttribute('aria-label');
      btn.classList.add('is-confirm');
      btn.setAttribute('aria-label', text);
      btn.dataset.tipKept = btn.getAttribute('data-tip');
      btn.setAttribute('data-tip', text);
      setTimeout(() => {
        btn.classList.remove('is-confirm');
        btn.setAttribute('aria-label', label);
        btn.setAttribute('data-tip', btn.dataset.tipKept);
      }, 1200);
    };
    wrap.querySelector('[data-sel-start]').addEventListener('click', () => setMode(true));
    wrap.querySelector('[data-sel-cancel]').addEventListener('click', () => setMode(false));
    wrap.querySelector('[data-sel-copy-chat]').addEventListener('click', (e) => confirm(e.currentTarget, 'Copied'));
    wrap.querySelector('[data-sel-copy]').addEventListener('click', (e) => confirm(e.currentTarget, 'Copied'));
    wrap.querySelector('[data-sel-quote]').addEventListener('click', () => setMode(false));
    wrap.querySelectorAll('.msg-check').forEach((box) => box.addEventListener('click', () => {
      box.setAttribute('aria-checked', String(box.getAttribute('aria-checked') !== 'true'));
      sync();
    }));
    wrap.querySelector('[data-scroll-bottom]').addEventListener('click', () => {
      const scroller = wrap.querySelector('[data-scroll]');
      scroller.scrollTop = scroller.scrollHeight;
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && wrap.classList.contains('is-select')) setMode(false);
    });
  }

  // Dictation (ui/chat.slint voice-state): mic -> recording pill with elapsed time -> stop.
  // Stop with no speech shows the composer error banner, as in the app.
  function initDictation(composer) {
    const mic = composer.querySelector('[data-mic]');
    const rec = composer.querySelector('[data-rec]');
    const time = composer.querySelector('[data-rec-time]');
    const error = composer.querySelector('[data-voice-error]');
    let timer = null;
    let seconds = 0;
    const fmt = (s) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
    const stop = (fail) => {
      clearInterval(timer);
      timer = null;
      rec.hidden = true;
      mic.hidden = false;
      if (fail) error.hidden = false;
    };
    mic.addEventListener('click', () => {
      error.hidden = true;
      seconds = 0;
      time.textContent = fmt(seconds);
      rec.hidden = false;
      mic.hidden = true;
      timer = setInterval(() => { seconds += 1; time.textContent = fmt(seconds); }, 1000);
    });
    rec.addEventListener('click', () => stop(true));
    error.addEventListener('click', () => { error.hidden = true; });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && timer) stop(false);
    });
  }

  document.addEventListener('click', (e) => {
    const row = e.target.closest('.sb-row[data-thread]');
    if (row && !e.target.closest('.sb-actions')) selectThread(row);
    const toggle = e.target.closest('[data-panel-toggle]');
    if (toggle) {
      const app = toggle.closest('.app');
      app.classList.toggle('is-right-hidden');
      toggle.classList.toggle('is-active', !app.classList.contains('is-right-hidden'));
    }
    const view = e.target.closest('[data-view-tabs] [data-view]');
    if (view) setView(view.closest('[data-view-tabs]').parentElement, view.dataset.view);
  });

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('.app').forEach(syncRight);
    document.querySelectorAll('[data-view-tabs]').forEach((tabs) => setView(tabs.parentElement, 'changes'));
    document.querySelectorAll('[data-transcript]').forEach(initTranscript);
    document.querySelectorAll('.composer-area').forEach(initDictation);
  });
})();
