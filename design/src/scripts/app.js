// Current app mock (ui/app.slint, ui/sidebar.slint, ui/chat.slint, ui/chat_transcript.slint, ui/chat.slint composer).
// Covers: thread selection, right panel tabs (Git Manager switch), Changes/History views, transcript
// selection and copy, dictation with its error banner, and the usage counter.
(() => {
  const AK = window.AK;
  if (!AK) return;

  function setDiffExpanded(file, open) {
    file.classList.toggle('is-open', open);
    file.querySelector('[data-expand]').setAttribute('aria-expanded', String(open));
  }

  function syncDiffTree(pane) {
    const tree = pane.querySelector('[data-diff-tree]').checked;
    const all = pane.querySelector('[data-diff-all]').checked;
    const folder = pane.querySelector('[data-preview-folder]');
    const expanded = folder.querySelector('button').getAttribute('aria-expanded') === 'true';
    const nested = pane.querySelector('[data-preview-nested]');
    folder.hidden = !tree;
    nested.hidden = tree && !expanded;
    nested.classList.toggle('is-nested', tree);
    const hidden = pane.querySelector('[data-diff-hidden]');
    hidden.disabled = !all;
    pane.querySelectorAll('[data-diff-unchanged]').forEach((file) => {
      file.hidden = !all || (file.hasAttribute('data-hidden-file') && !hidden.checked);
    });
    pane.classList.toggle('is-showing-all', all);
  }

  function initFileContext(pane) {
    const menu = pane.querySelector('[data-file-context-menu]');
    const entries = Array.from(menu.querySelectorAll('[data-file-context-action]'));
    let activeHeader;
    let activeActions = [];

    function close(restoreFocus = false) {
      if (!activeHeader) return;
      menu.hidden = true;
      activeHeader.classList.remove('is-context-target');
      if (restoreFocus) activeHeader.focus();
      activeHeader = undefined;
    }

    function open(event, header, x, y) {
      event.preventDefault();
      close();
      activeHeader = header;
      header.classList.add('is-context-target');
      const { fileContextTarget } = header.dataset;
      const directory = fileContextTarget === 'directory';
      menu.setAttribute('aria-label', directory ? 'Folder actions' : 'File actions');
      for (const entry of entries) {
        const type = entry.dataset.fileContextAction;
        entry.hidden = directory ? type !== 'directory' : type !== 'file' && !(fileContextTarget === 'runnable' && type === 'run');
      }
      activeActions = Array.from(menu.querySelectorAll('button:not([hidden])'));
      menu.hidden = false;
      menu.style.left = `${Math.max(4, Math.min(x, innerWidth - menu.offsetWidth - 4))}px`;
      menu.style.top = `${Math.max(4, Math.min(y, innerHeight - menu.offsetHeight - 4))}px`;
      activeActions[0].focus();
    }

    pane.addEventListener('contextmenu', event => {
      const header = event.target.closest('[data-file-context-target]');
      if (header) open(event, header, event.clientX, event.clientY);
    });
    pane.addEventListener('keydown', event => {
      const header = event.target.closest('[data-file-context-target]');
      if (!header || (event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10'))) return;
      const rect = header.getBoundingClientRect();
      open(event, header, rect.left + 12, rect.bottom);
    });
    menu.addEventListener('keydown', event => {
      if (event.key === 'Escape' || event.key === 'Tab') {
        if (event.key === 'Escape') event.preventDefault();
        close(true);
      } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        const index = activeActions.indexOf(document.activeElement);
        const step = event.key === 'ArrowDown' ? 1 : -1;
        activeActions[(index + step + activeActions.length) % activeActions.length].focus();
      }
    });
    menu.querySelectorAll('button').forEach(button => button.addEventListener('click', () => close(true)));
    document.addEventListener('pointerdown', event => { if (!menu.contains(event.target)) close(); });
    window.addEventListener('resize', () => close());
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
    const expand = e.target.closest('[data-diff-expand]');
    if (expand) {
      const open = expand.dataset.diffExpand === 'true';
      const pane = expand.closest('.diff-pane');
      pane.querySelector('[data-toggle-folder]').setAttribute('aria-expanded', String(open));
      pane.querySelectorAll('.diff-file').forEach((file) => setDiffExpanded(file, open));
      syncDiffTree(pane);
    }
    const folder = e.target.closest('[data-toggle-folder]');
    if (folder) {
      folder.setAttribute('aria-expanded', String(folder.getAttribute('aria-expanded') !== 'true'));
      syncDiffTree(folder.closest('.diff-pane'));
    }
    const link = e.target.closest('[data-preview-file-link]');
    if (link) {
      e.preventDefault();
      const app = link.closest('.app');
      app.classList.remove('is-right-hidden');
      app.querySelector('[data-tab="diff"]').click();
      const target = document.querySelector(link.hash);
      const pane = target.closest('.diff-pane');
      pane.querySelector('[data-toggle-folder]').setAttribute('aria-expanded', 'true');
      syncDiffTree(pane);
      setDiffExpanded(target.closest('.diff-file'), true);
      target.classList.add('is-linked-line');
      target.scrollIntoView?.({ block: 'center' });
    }
    const view = e.target.closest('[data-view-tabs] [data-view]');
    if (view) setView(view.closest('[data-view-tabs]').parentElement, view.dataset.view);
  });

  document.addEventListener('change', (event) => {
    if (event.target.matches('[data-diff-tree], [data-diff-all], [data-diff-hidden]')) syncDiffTree(event.target.closest('.diff-pane'));
  });

  document.addEventListener('input', (event) => {
    if (!event.target.matches('[data-composer-draft]')) return;
    const action = event.target.closest('.composer').querySelector('[data-composer-action]');
    const hasDraft = event.target.value.length > 0;
    action.querySelector('[data-composer-stop]').hidden = hasDraft;
    action.querySelector('[data-composer-queue]').hidden = !hasDraft;
    action.setAttribute('aria-label', hasDraft ? 'Queue message' : 'Stop current chat');
  });

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-view-tabs]').forEach((tabs) => setView(tabs.parentElement, 'changes'));
    document.querySelectorAll('[data-transcript]').forEach(initTranscript);
    document.querySelectorAll('.composer-area').forEach(initDictation);
    document.querySelectorAll('[data-file-context]').forEach(initFileContext);
  });
})();
