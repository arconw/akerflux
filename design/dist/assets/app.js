// Shared behavior for every design page: theme, settings values, generic controls,
// palette readout and pixel loaders. Controls are declared in markup with data attributes (see README.md).
(() => {
  const AK = (window.AK = window.AK || {});
  const PREFIX = 'akerflux.design.';

  AK.store = {
    get(name, fallback) {
      try {
        const raw = localStorage.getItem(PREFIX + name);
        return raw === null ? fallback : JSON.parse(raw);
      } catch (_) {
        return fallback;
      }
    },
    set(name, value) {
      try { localStorage.setItem(PREFIX + name, JSON.stringify(value)); } catch (_) { /* storage unavailable */ }
    },
  };

  // Ranges and defaults from Settings (ui/theme.slint) and ui/settings.slint.
  AK.settings = {
    'scale': { min: 75, max: 150, step: 5, def: 100, suffix: '%', css: ['--ui-scale', (v) => String(v / 100)] },
    'chat-font': { min: 10, max: 24, step: 1, def: 13, suffix: ' px', css: ['--font-chat', (v) => v + 'px'] },
    'input-font': { min: 10, max: 24, step: 1, def: 14, suffix: ' px', css: ['--font-input', (v) => v + 'px'] },
    'agent-font': { min: 10, max: 24, step: 1, def: 14, suffix: ' px', css: ['--font-agent', (v) => v + 'px'] },
    'user-font': { min: 10, max: 24, step: 1, def: 14, suffix: ' px', css: ['--font-user', (v) => v + 'px'] },
    'text-spacing': { min: 100, max: 160, step: 5, def: 120, suffix: '%', css: ['--text-spacing', (v) => String(v / 100)] },
    'thinking-lines': { min: 1, max: 20, step: 1, def: 3, suffix: '', css: ['--thinking-lines', (v) => String(v)] },
    'tool-lines': { min: 1, max: 20, step: 1, def: 2, suffix: '', css: ['--tool-lines', (v) => String(v)] },
    'max-subagents': { min: 1, max: 50, step: 1, def: 10, suffix: '' },
  };

  AK.get = (key) => AK.store.get('setting.' + key, AK.settings[key].def);

  function paintStepper(el, value, cfg) {
    el.querySelector('.stepper__value').textContent = value + cfg.suffix;
    el.querySelector('[data-step="-1"]').disabled = value <= cfg.min;
    el.querySelector('[data-step="1"]').disabled = value >= cfg.max;
  }

  AK.set = (key, requested) => {
    const cfg = AK.settings[key];
    const value = Math.min(cfg.max, Math.max(cfg.min, requested));
    AK.store.set('setting.' + key, value);
    if (cfg.css) document.documentElement.style.setProperty(cfg.css[0], cfg.css[1](value));
    document.querySelectorAll(`.stepper[data-setting="${key}"]`).forEach((el) => paintStepper(el, value, cfg));
    document.dispatchEvent(new CustomEvent('ak:setting', { detail: { key, value } }));
    return value;
  };

  AK.themes = ['midnight', 'daylight', 'ember'];
  AK.setTheme = (name) => {
    if (!AK.themes.includes(name)) return;
    document.documentElement.dataset.theme = name;
    AK.store.set('theme', name);
    document.querySelectorAll('[data-store="theme"] button').forEach((b) => b.classList.toggle('is-active', b.dataset.value === name));
  };

  function openPopover(el, open) {
    el.hidden = !open;
    document.querySelectorAll(`[data-toggle="#${el.id}"]`).forEach((t) => t.setAttribute('aria-expanded', String(open)));
  }

  function initUnboundStepper(el) {
    const cfg = { min: +el.dataset.min, max: +el.dataset.max, step: +el.dataset.step || 1, def: +el.dataset.value, suffix: el.dataset.suffix || '' };
    const paint = (v) => { el.dataset.current = String(v); paintStepper(el, v, cfg); };
    paint(cfg.def);
    el.querySelectorAll('button[data-step]').forEach((b) => b.addEventListener('click', () => {
      paint(Math.min(cfg.max, Math.max(cfg.min, +el.dataset.current + cfg.step * +b.dataset.step)));
    }));
  }

  function initSettingStepper(el) {
    const key = el.dataset.setting;
    const cfg = AK.settings[key];
    el.querySelectorAll('button[data-step]').forEach((b) => b.addEventListener('click', () => {
      AK.set(key, AK.get(key) + cfg.step * +b.dataset.step);
    }));
  }

  function restoreStore(store, apply) {
    if (!store || store === 'theme') return;
    const saved = AK.store.get(store, null);
    if (saved !== null) apply(saved);
  }

  function initSegmented(seg) {
    const store = seg.dataset.store;
    const mark = (value) => seg.querySelectorAll('button').forEach((b) => b.classList.toggle('is-active', b.dataset.value === value));
    seg.querySelectorAll('button').forEach((b) => b.addEventListener('click', () => {
      mark(b.dataset.value);
      if (store === 'theme') AK.setTheme(b.dataset.value);
      else if (store) AK.store.set(store, b.dataset.value);
    }));
    restoreStore(store, mark);
  }

  function initToggle(el) {
    const store = el.dataset.store;
    const paint = (on) => el.setAttribute('aria-checked', String(on));
    el.addEventListener('click', () => {
      const on = el.getAttribute('aria-checked') !== 'true';
      paint(on);
      if (store) AK.store.set(store, on);
    });
    restoreStore(store, paint);
  }

  function initDropdown(root) {
    const menu = root.querySelector('.dropdown__menu');
    const label = root.querySelector('.dropdown__btn span');
    const store = root.dataset.store;
    const mark = (value) => menu.querySelectorAll('.dropdown__item').forEach((item) => {
      const on = item.dataset.value === value;
      item.classList.toggle('is-active', on);
      if (on) label.textContent = item.textContent.trim();
    });
    menu.querySelectorAll('.dropdown__item').forEach((item) => item.addEventListener('click', () => {
      mark(item.dataset.value);
      if (store) AK.store.set(store, item.dataset.value);
      openPopover(menu, false);
    }));
    restoreStore(store, mark);
  }

  function initTabs(root) {
    const tabs = root.querySelectorAll('[data-tab]');
    const title = root.querySelector('[data-title]');
    const show = (name) => {
      tabs.forEach((t) => t.classList.toggle('is-active', t.dataset.tab === name));
      root.querySelectorAll('[data-pane]').forEach((p) => { p.hidden = p.dataset.pane !== name; p.classList.toggle('is-active', p.dataset.pane === name); });
      const active = [...tabs].find((t) => t.dataset.tab === name);
      if (title && active) title.textContent = active.textContent.trim();
    };
    tabs.forEach((t) => t.addEventListener('click', () => show(t.dataset.tab)));
    const first = [...tabs].find((t) => t.classList.contains('is-active')) || tabs[0];
    if (first) show(first.dataset.tab);
  }

  AK.init = (root = document) => {
    root.querySelectorAll('.stepper').forEach((el) => (el.dataset.setting ? initSettingStepper(el) : initUnboundStepper(el)));
    root.querySelectorAll('[data-segmented]').forEach(initSegmented);
    root.querySelectorAll('[role="switch"], .check:not(.msg-check)').forEach(initToggle);
    root.querySelectorAll('.dropdown[data-dropdown]').forEach(initDropdown);
    root.querySelectorAll('[data-tabs]').forEach(initTabs);
    root.querySelectorAll('[data-popover]').forEach((el) => { el.hidden = true; });
    Object.keys(AK.settings).forEach((key) => AK.set(key, AK.get(key)));
  };

  AK.applyTheme = () => AK.setTheme(AK.store.get('theme', 'midnight'));

  // Token names from src/styles/_tokens.scss. Values are read back from the compiled CSS.
  const TOKENS = ['bg', 'panel', 'surface', 'elevated', 'border', 'border-strong', 'text', 'muted', 'faint',
    'accent', 'accent-fg', 'accent-soft', 'hover', 'selected', 'selection-bg', 'selection-fg',
    'add-bg', 'add-fg', 'del-bg', 'del-fg', 'hunk-bg', 'success', 'warning', 'danger', 'info', 'scrim'];
  function renderPalettes() {
    document.querySelectorAll('[data-palette]').forEach((el) => {
      const style = getComputedStyle(el);
      el.innerHTML = TOKENS.map((t) => {
        const value = style.getPropertyValue('--c-' + t).trim();
        return `<div class="swatch"><div class="swatch__chip" style="background:var(--c-${t})"></div>` +
          `<div class="swatch__meta"><b>${t}</b><code>${value}</code></div></div>`;
      }).join('');
    });
    document.querySelectorAll('[data-ansi]').forEach((el) => {
      el.innerHTML = Array.from({ length: 16 }, (_, i) => `<span title="ansi-${i}" style="background:var(--ansi-${i})"></span>`).join('');
    });
    document.querySelectorAll('[data-agents]').forEach((el) => {
      const style = getComputedStyle(document.documentElement);
      el.innerHTML = ['claude', 'codex', 'opencode'].map((a) => {
        const value = style.getPropertyValue('--agent-' + a).trim();
        return `<div class="swatch"><div class="swatch__chip" style="background:var(--agent-${a})"></div>` +
          `<div class="swatch__meta"><b>${a}</b><code>${value}</code></div></div>`;
      }).join('');
    });
  }

  // Same stepping as PixelActivity (ui/widgets.slint): the 2x2 head advances every two ticks, clockwise.
  let phase = 0;
  const mod = (a, m) => ((a % m) + m) % m;
  function tickLoaders() {
    phase++;
    const t = phase % 8;
    const step = t < 2 ? 0 : t < 4 ? 1 : t < 6 ? 2 : 3;
    document.querySelectorAll('.dot-loader').forEach((el) => {
      for (let i = 0; i < 4; i++) {
        const pos = i === 2 ? 3 : i === 3 ? 2 : i;
        el.children[i].className = 'lv' + [3, 2, 1, 0][(step - pos + 4) % 4];
      }
    });
    // Orbit (ui/widgets.slint): right column bottom to top, then left column top to bottom.
    document.querySelectorAll('.orbit-loader').forEach((el) => {
      const rows = el.children.length / 2;
      const len = 2 * rows;
      [...el.children].forEach((cell, i) => {
        const r = Math.floor(i / 2);
        const c = i % 2;
        const pos = c === 1 ? rows - 1 - r : rows + r;
        const first = 3 - mod(phase + len - pos, len);
        const second = 3 - mod(phase + rows + len - pos, len);
        cell.className = 'lv' + Math.max(0, first, second);
      });
    });
  }

  document.addEventListener('click', (e) => {
    const trigger = e.target.closest('[data-toggle]');
    if (trigger) {
      const target = document.querySelector(trigger.dataset.toggle);
      if (target) { e.preventDefault(); openPopover(target, target.hidden); }
    }
    document.querySelectorAll('[data-popover]:not([hidden])').forEach((pop) => {
      const owner = trigger && document.querySelector(trigger.dataset.toggle);
      if (owner === pop || pop.contains(e.target)) return;
      openPopover(pop, false);
    });
    const close = e.target.closest('[data-close]');
    if (close) { const pop = close.closest('[data-popover]'); if (pop) openPopover(pop, false); }

    const collapse = e.target.closest('[data-collapse-target]');
    if (collapse) {
      const target = document.querySelector(collapse.dataset.collapseTarget);
      if (target) {
        target.hidden = !target.hidden;
        collapse.setAttribute('aria-expanded', String(!target.hidden));
      }
    }
    const expand = e.target.closest('[data-expand]');
    if (expand) {
      const box = expand.closest('.expandable');
      if (box) {
        const open = !box.classList.contains('is-open');
        box.classList.toggle('is-open', open);
        expand.setAttribute('aria-expanded', String(open));
      }
    }
    if (e.target.closest('[data-reset-settings]')) {
      Object.keys(AK.settings).forEach((key) => AK.set(key, AK.settings[key].def));
    }
  });

  document.addEventListener('DOMContentLoaded', () => {
    AK.applyTheme();
    AK.init();
    renderPalettes();
    if (document.querySelector('.dot-loader, .orbit-loader')) {
      tickLoaders();
      setInterval(tickLoaders, 90);
    }
  });
})();

;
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

;
// Settings mocks (ui/settings.slint): voice download, provider add row, plugin install validation.
(() => {
  const AK = window.AK;
  if (!AK) return;

  document.addEventListener('click', (e) => {
    const download = e.target.closest('[data-download]');
    if (download) {
      const card = download.closest('.card');
      const status = card.querySelector('[data-status]');
      download.disabled = true;
      status.className = 'badge badge--warn';
      status.textContent = 'Downloading…';
      setTimeout(() => {
        status.className = 'badge badge--ok';
        status.textContent = 'Ready';
        download.textContent = 'Downloaded';
      }, 1200);
    }
    const save = e.target.closest('[data-save-key]');
    if (save) {
      const note = save.closest('.card').querySelector('[data-key-note]');
      if (note) note.textContent = 'Key saved to the Secret Service.';
    }
    const addProvider = e.target.closest('[data-add-provider]');
    if (addProvider) {
      const row = document.getElementById('add-provider-row');
      const open = row.hidden;
      row.hidden = !open;
      addProvider.lastChild.textContent = open ? addProvider.dataset.labelClose : addProvider.dataset.labelOpen;
    }
    const install = e.target.closest('[data-plugin-install]');
    if (install) {
      const error = install.closest('.settings__page').querySelector('[data-plugin-error]');
      if (error) error.hidden = false;
    }
  });
})();

;
// Proposal mocks for issues #4 and #18. They show the proposed behavior, not the current app.
(() => {
  const AK = window.AK;
  if (!AK) return;

  // Issue #18: parent stop menu. Stop cancels only the parent turn; Stop all stops running direct children.
  function initStopMenu(root) {
    const state = {
      parent: true,
      children: [
        { name: 'Git Manager (DeepSeek 1…)', running: true },
        { name: 'Architect (Codex 6.2 Sol)', running: true },
        { name: 'Dev B1 (Luna)', running: false },
      ],
    };
    const log = root.querySelector('[data-log]');
    const note = (text) => { const li = document.createElement('li'); li.textContent = text; log.prepend(li); };

    function render() {
      const anyChild = state.children.some((c) => c.running);
      root.querySelector('[data-item="compact"]').disabled = state.parent;
      root.querySelector('[data-item-hint="compact"]').textContent = state.parent
        ? 'Wait for the active turn to finish or stop it before compacting.'
        : 'Compact the conversation context.';
      root.querySelector('[data-running-badge]').hidden = !state.parent;
      root.querySelector('[data-item="stop"]').hidden = !state.parent;
      root.querySelector('[data-item="stop-all"]').disabled = !anyChild;
      root.querySelector('[data-item-hint="stop-all"]').textContent = anyChild
        ? `Ends ${state.children.filter((c) => c.running).length} running direct subagents.`
        : 'No running direct subagents.';
      root.querySelector('[data-sep]').hidden = !state.parent;
      root.querySelector('[data-children]').innerHTML = state.children.map((c) =>
        `<div class="sb-row sb-row--sub"><span class="avatar" style="--c:var(--agent-opencode)">O</span>` +
        `<div class="sb-row__body"><div class="sb-row__title">${c.name}</div>` +
        `<div class="sb-row__meta ${c.running ? 'is-run' : 'is-muted'}">${c.running ? 'Running…' : 'Idle'}</div></div></div>`).join('');
      root.querySelector('[data-parent-status]').textContent = state.parent ? 'Running…' : 'Idle';
    }

    root.addEventListener('click', (e) => {
      const action = e.target.closest('[data-action]')?.dataset.action;
      if (!action) return;
      if (action === 'stop') {
        state.parent = false;
        note('Stop: parent turn cancelled. Children keep running.');
      } else if (action === 'stop-all') {
        const stopped = state.children.filter((c) => c.running);
        stopped.forEach((c) => { c.running = false; });
        note(`Stop all: ${stopped.length} children stopped by user. Parent gets one update each.`);
      } else if (action === 'start-parent') {
        state.parent = true;
        note('Parent turn started.');
      } else if (action === 'start-child') {
        const idle = state.children.find((c) => !c.running);
        if (idle) { idle.running = true; note(`${idle.name} started.`); }
      } else if (action === 'fork') {
        note('Fork: opens the Fork dialog from the current point.');
      } else if (action === 'compact') {
        note('Compact: requested for this chat.');
      } else if (action === 'reset') {
        state.parent = true;
        state.children.forEach((c, i) => { c.running = i < 2; });
        log.innerHTML = '';
        note('Reset.');
      }
      render();
    });
    render();
  }

  // Issue #4: child chat stop. Stop ends only this child's turn and keeps the session; send resumes it.
  function initChildStop(root) {
    const badge = root.querySelector('[data-child-badge]');
    const foot = root.querySelector('[data-child-foot]');
    const stopBtn = root.querySelector('[data-child-stop]');
    const composer = root.querySelector('[data-child-composer]');
    let timer = null;

    function paint(s) {
      root.dataset.state = s;
      const running = s === 'running' || s === 'stopping';
      stopBtn.hidden = !running;
      stopBtn.disabled = s === 'stopping';
      stopBtn.querySelector('span').textContent = s === 'stopping' ? 'Stopping…' : 'Stop';
      badge.className = 'badge ' + (s === 'stopped' ? 'badge--muted' : s === 'stopping' ? 'badge--warn' : 'badge--ok');
      badge.textContent = s === 'stopped' ? 'Stopped by user' : s === 'stopping' ? '● stopping' : '● running';
      foot.innerHTML = s === 'stopped'
        ? ''
        : `<span class="dot-loader" style="--tint:${s === 'stopping' ? 'var(--c-warning)' : 'var(--c-accent)'}">${'<i class="lv0"></i>'.repeat(4)}</span>` +
          `<span>${s === 'stopping' ? 'Stopping…' : 'Working…'}</span>`;
      composer.hidden = s !== 'stopped';
    }

    stopBtn.addEventListener('click', () => {
      paint('stopping');
      clearTimeout(timer);
      timer = setTimeout(() => paint('stopped'), 700);
    });
    const scope = root.closest('.block') || root;
    scope.querySelector('[data-child-send]').addEventListener('click', () => paint('running'));
    scope.querySelector('[data-child-reset]').addEventListener('click', () => paint('running'));
    paint('running');
  }


  // Issue #12: Git tab rows. Checkbox selects only; name click opens File Diff and moves the accent bar.
  function initGitMock(root) {
    const bar = root.querySelector('[data-discard-selected]');
    const status = root.querySelector('[data-git-status]');
    const rows = [...root.querySelectorAll('[data-file]')];
    const sync = () => {
      const picked = rows.filter((r) => r.classList.contains('is-checked')).length;
      bar.disabled = picked === 0;
      status.textContent = picked ? `${picked} selected` : 'No files selected';
    };
    rows.forEach((row) => {
      const box = row.querySelector('.check');
      box.addEventListener('click', () => {
        row.classList.toggle('is-checked');
        box.setAttribute('aria-checked', String(row.classList.contains('is-checked')));
        sync();
      });
      row.querySelector('[data-open]').addEventListener('click', () => {
        rows.forEach((r) => r.classList.remove('is-open'));
        row.classList.add('is-open');
        status.textContent = `Opened ${row.dataset.file} in File Diff.`;
      });
    });
    sync();
  }

  // Issue #16: Run popup. Filter matches name and description, case-insensitive. Esc closes.
  function initRunPopup(root) {
    const popup = root.querySelector('#run-popup');
    const filter = root.querySelector('[data-filter]');
    const items = [...root.querySelectorAll('[data-script]')];
    const empty = root.querySelector('[data-empty]');
    const status = root.querySelector('[data-run-status]');
    const apply = () => {
      const query = filter.value.trim().toLowerCase();
      let shown = 0;
      items.forEach((item) => {
        const hit = !query || item.dataset.search.includes(query);
        item.hidden = !hit;
        if (hit) shown++;
      });
      empty.hidden = shown > 0;
      empty.textContent = `No scripts match “${filter.value.trim()}”.`;
    };
    filter.addEventListener('input', apply);
    root.querySelector('[data-run-btn]').addEventListener('click', () => setTimeout(() => filter.focus(), 0));
    items.forEach((item) => item.addEventListener('click', () => {
      status.textContent = `Running “${item.dataset.name}” in the workspace terminal.`;
      popup.hidden = true;
    }));
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !popup.hidden) popup.hidden = true;
    });
    apply();
  }

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-stop-menu]').forEach(initStopMenu);
    document.querySelectorAll('[data-child-stop-mock]').forEach(initChildStop);
    document.querySelectorAll('[data-git-mock]').forEach(initGitMock);
    document.querySelectorAll('[data-scripts-mock]').forEach(initRunPopup);
  });
})();
