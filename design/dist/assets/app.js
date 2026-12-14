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
// Proposal mocks for issues #1, #4, #7, #8, #13, #15, #18 and #19. They show the proposed behavior, not the current app.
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

  // Shared helper for the proposal mocks below: clones an icon from <template data-NAME> (inlined from ui/icons).
  const iconFrom = (name) => {
    const t = document.querySelector(`template[data-${name}]`);
    return t ? t.content.firstElementChild.cloneNode(true) : document.createTextNode('');
  };
  const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  // Issue #19: one request per binding. Approve creates a grant; deny is final; revoke ends the grant;
  // ask again opens a new request. Audit and grant lists and the agent output follow the same state.
  function initApprovalMock(root) {
    const prompt = root.querySelector('[data-prompt]');
    const promptActions = root.querySelector('[data-prompt-actions]');
    const timeline = root.querySelector('[data-timeline]');
    const grants = root.closest('.specimen').querySelector('[data-grants]');
    const audit = root.closest('.specimen').querySelector('[data-audit]');
    const view = root.closest('.specimen').querySelector('[data-agent-view]');
    const status = root.querySelector('[data-status]');
    const toolBadge = root.querySelector('[data-tool-badge]');
    const askAgain = root.closest('.specimen').querySelector('[data-ask-again]');
    const times = ['10:02:14', '10:03:40', '10:04:05', '10:05:31', '10:06:12'];
    const cmd = "$ akerflux call threads.read '{\"thread\":20}'";
    let seq = 0;
    let clock = 0;
    const state = { request: null, grant: null, events: [] };
    const stamp = () => times[Math.min(clock++, times.length - 1)];
    const reqId = () => ['req-7f3a', 'req-9c04', 'req-b218'][Math.min(seq++, 2)];
    const notice = (text) => { const div = document.createElement('div'); div.className = 'msg-notice'; div.textContent = text; timeline.appendChild(div); };
    const event = (kind, actor, grant) => state.events.push({ kind, actor, id: state.request.id, grant: grant || '', time: stamp() });
    const setChat = (text, cls) => { status.className = `badge ${cls}`; status.textContent = text; };
    const setTool = (text, cls) => { toolBadge.className = `badge ${cls}`; toolBadge.textContent = text; };

    function render() {
      const r = state.request;
      const pending = r && r.status === 'pending';
      const revoked = state.grant && state.grant.status === 'revoked';
      prompt.hidden = !pending;
      promptActions.hidden = !pending;
      askAgain.hidden = !(r && (r.status === 'denied' || revoked));
      grants.innerHTML = state.grant
        ? `<div class="row-list__row"><span class="badge ${state.grant.status === 'active' ? 'badge--ok' : 'badge--warn'}">${state.grant.status}</span><div class="row-list__main"><span>threads.read · thread #20</span><code>${state.grant.id} · requester opencode · scope thread</code></div><button class="btn btn--subtle btn--danger" type="button" data-revoke ${state.grant.status === 'active' ? '' : 'disabled'}>Revoke</button></div>`
        : '<div class="row-list__empty">No grants. Approval creates one.</div>';
      audit.innerHTML = state.events.length
        ? state.events.map((e) => {
          const cls = { Requested: '', Approved: 'badge--ok', Denied: 'badge--danger', Revoked: 'badge--warn' }[e.kind] || '';
          return `<div class="row-list__row"><span class="badge ${cls}">${e.kind}</span><div class="row-list__main"><span>${esc(e.actor)}</span><code>threads.read · thread #20 · ${esc(e.id)}${e.grant ? ' · ' + esc(e.grant) : ''}</code></div><span class="row-list__meta">${e.time}</span></div>`;
        }).join('')
        : '<div class="row-list__empty">No events yet.</div>';
      let out;
      if (pending) out = `${cmd}\nerror: approval is pending   exit 4   request_id ${r.id}`;
      else if (r && r.status === 'denied') out = `${cmd}\nerror: approval was denied   exit 4   request_id ${r.id}`;
      else if (revoked) out = `${cmd}\nerror: approval grant was revoked   exit 4   request_id ${r.id}`;
      else if (r && r.status === 'approved') out = `${cmd}\n{ "thread": { "id": 20, "title": "Review", "status": "idle" } }   exit 0`;
      else out = `${cmd}\n(no request yet)`;
      view.textContent = out;
      if (pending) { setChat('● waiting for approval', 'badge--warn'); setTool('waiting', 'badge--warn'); }
    }

    function request() {
      state.request = { id: reqId(), status: 'pending' };
      event('Requested', 'agent:opencode');
    }

    root.addEventListener('click', (e) => {
      if (e.target.closest('[data-approve]') && state.request && state.request.status === 'pending') {
        state.request.status = 'approved';
        state.grant = { id: 'approval-grant-8c21e0', status: 'active' };
        event('Approved', 'user:owner', state.grant.id);
        notice('Approved by owner. Grant active until revoked in Settings.');
        setChat('● running', 'badge--ok'); setTool('done', 'badge--ok');
      } else if (e.target.closest('[data-deny]') && state.request && state.request.status === 'pending') {
        state.request.status = 'denied';
        event('Denied', 'user:owner');
        notice('Denied by owner. The agent was told approval was denied.');
        setChat('● denied', 'badge--danger'); setTool('denied', 'badge--danger');
      }
      render();
    });
    askAgain.addEventListener('click', () => {
      request();
      notice('Agent asked again: a new request.');
      render();
    });
    root.closest('.specimen').addEventListener('click', (e) => {
      if (e.target.closest('[data-revoke]') && state.grant && state.grant.status === 'active') {
        state.grant.status = 'revoked';
        event('Revoked', 'user:owner', state.grant.id);
        notice(`Grant ${state.grant.id} revoked by owner. Next call returns approval grant was revoked.`);
        setChat('grant revoked', 'badge--warn'); setTool('revoked', 'badge--warn');
        render();
      }
      if (e.target.closest('[data-reset]')) reset();
    });

    function reset() {
      seq = 0; clock = 0; state.grant = null; state.events = [];
      timeline.querySelectorAll('.msg-notice').forEach((n) => n.remove());
      setChat('● waiting for approval', 'badge--warn'); setTool('waiting', 'badge--warn');
      request();
      render();
    }
    reset();
  }

  // Issue #13: child chat. Send asks for confirmation; Cancel sends nothing; a turn started by the user
  // notifies the orchestrator after it ends; option changes add one orchestrator line each.
  function initChildMock(root) {
    const badge = root.querySelector('[data-child-badge]');
    const stop = root.querySelector('[data-child-stop]');
    const transcript = root.querySelector('[data-child-transcript]');
    const input = root.querySelector('[data-child-input]');
    const send = root.querySelector('[data-child-send]');
    const queueRow = root.querySelector('[data-queue-row]');
    const log = root.querySelector('[data-orch-log]');
    const confirm = root.querySelector('[data-confirm]');
    const initial = { transcript: transcript.innerHTML, log: log.innerHTML };
    const state = { running: false, queue: [], pending: '' };
    let timer = null;

    const line = (parent, cls, text) => { const el = document.createElement('div'); el.className = cls; el.textContent = text; parent.appendChild(el); };
    const orch = (text) => line(log, 'msg-notice', text);
    const paintQueue = () => {
      queueRow.innerHTML = state.queue.length
        ? `<div class="queue-row" style="margin:0 0 8px"><span>Queued: “${esc(state.queue[0])}”</span><span class="badge">${state.queue.length} queued</span></div>`
        : '';
    };
    const paint = () => {
      badge.className = 'badge ' + (state.running ? 'badge--ok' : 'badge--muted');
      badge.textContent = state.running ? '● running' : 'Stopped by user';
      stop.hidden = !state.running;
      send.disabled = !input.value.trim();
      paintQueue();
    };

    function run(text, byUser) {
      state.running = true;
      line(transcript, 'msg-user', text);
      paint();
      clearTimeout(timer);
      timer = setTimeout(() => {
        state.running = false;
        line(transcript, 'msg-agent', 'Done. Tests pass.');
        if (byUser) orch('Subagent Dev B1 (Luna) finished a turn the user started directly.');
        if (state.queue.length) run(state.queue.shift(), true);
        else paint();
      }, 1400);
    }

    input.addEventListener('input', paint);
    send.addEventListener('click', () => {
      state.pending = input.value.trim();
      if (state.pending) confirm.hidden = false;
    });
    root.querySelector('[data-confirm-cancel]').addEventListener('click', () => {
      confirm.hidden = true;
      state.pending = '';
    });
    root.querySelector('[data-confirm-send]').addEventListener('click', () => {
      confirm.hidden = true;
      const text = state.pending;
      state.pending = '';
      input.value = '';
      if (state.running) state.queue.push(text);
      else run(text, true);
      paint();
    });
    stop.addEventListener('click', () => {
      clearTimeout(timer);
      state.running = false;
      line(transcript, 'msg-notice', 'Stopped by user. The session stays; Send resumes it.');
      orch('Stopped by user. The orchestrator is told to wait for the user’s instructions.');
      paint();
    });
    root.querySelectorAll('[data-option]').forEach((dd) => {
      const current = dd.querySelector('.dropdown__item.is-active');
      dd.dataset.current = current ? current.textContent.trim() : '';
      dd.querySelectorAll('.dropdown__item').forEach((item) => item.addEventListener('click', () => {
        const next = item.textContent.trim();
        const prev = dd.dataset.current;
        if (next === prev) return;
        dd.dataset.current = next;
        orch(`Subagent update: the user changed #12 “Dev B1 (Luna)” options: ${dd.dataset.option} ${prev.toLowerCase()} → ${next.toLowerCase()}.`);
      }));
    });
    root.closest('.specimen').querySelector('[data-child-reset]').addEventListener('click', () => {
      clearTimeout(timer);
      state.running = false; state.queue = []; state.pending = '';
      transcript.innerHTML = initial.transcript;
      log.innerHTML = initial.log;
      input.value = '';
      confirm.hidden = true;
      paint();
    });
    paint();
  }

  // Issue #15: searchable model list. Match: lowercase, letters and digits only, against label, group and ID.
  function initModelMock(root) {
    const models = [
      { group: 'Anthropic', label: 'Opus 5.5', value: 'claude-opus-5-5' },
      { group: 'Anthropic', label: 'Sonnet 5.5', value: 'claude-sonnet-5-5' },
      { group: 'Anthropic', label: 'Fable 5.2', value: 'claude-fable-5-2' },
      { group: 'Anthropic', label: 'Haiku 5.5', value: 'claude-haiku-5-5' },
      { group: 'Anthropic', label: 'Haiku 4.5', value: 'claude-haiku-4-5' },
      { group: 'DeepSeek', label: 'DeepSeek V4.1 Flash', value: 'deepseek/deepseek-v4.1-flash-1017' },
      { group: 'DeepSeek', label: 'DeepSeek V4 Pro', value: 'deepseek/deepseek-v4-pro' },
      { group: 'OpenAI', label: 'GPT-6.2 Sol', value: 'openai/gpt-6.2-sol' },
      { group: 'OpenAI', label: 'GPT-6.2 Mini', value: 'openai/gpt-6.2-mini' },
    ];
    const norm = (s) => s.toLowerCase().replace(/[^a-z0-9]/g, '');
    const trigger = root.querySelector('[data-model-trigger]');
    const label = root.querySelector('[data-model-label]');
    const pop = root.querySelector('[data-model-pop]');
    const filter = root.querySelector('[data-model-filter]');
    const list = root.querySelector('[data-model-list]');
    const state = { current: models.findIndex((m) => m.label === 'Haiku 5.5'), hl: -1, query: '' };

    const visible = () => models.map((m, i) => i).filter((i) => {
      const m = models[i];
      return norm(`${m.label} ${m.group} ${m.value}`).includes(norm(state.query));
    });

    function render() {
      const shown = visible();
      if (!shown.includes(state.hl)) state.hl = shown.length ? shown[0] : -1;
      if (!shown.length) {
        list.innerHTML = `<div class="model-pop__empty">No models match “${esc(state.query.trim())}”.</div>`;
        return;
      }
      const q = state.query.trim().toLowerCase();
      let html = '';
      let group = '';
      shown.forEach((i) => {
        const m = models[i];
        if (m.group !== group) { group = m.group; html += `<div class="model-pop__group">${esc(group)}</div>`; }
        const at = q ? m.label.toLowerCase().indexOf(q) : -1;
        const text = at >= 0 ? `${esc(m.label.slice(0, at))}<mark>${esc(m.label.slice(at, at + q.length))}</mark>${esc(m.label.slice(at + q.length))}` : esc(m.label);
        html += `<button class="model-pop__item${i === state.hl ? ' is-hl' : ''}" type="button" data-idx="${i}"><span class="model-pop__label">${text}</span>${i === state.current ? '<span data-check></span>' : ''}</button>`;
      });
      list.innerHTML = html;
      const slot = list.querySelector('[data-check]');
      if (slot) slot.replaceWith(iconFrom('check-tpl'));
      const hl = list.querySelector('.is-hl');
      if (hl) hl.scrollIntoView({ block: 'nearest' });
    }

    function open(on) {
      pop.hidden = !on;
      trigger.setAttribute('aria-expanded', String(on));
      if (on) {
        state.query = '';
        filter.value = '';
        state.hl = state.current;
        render();
        setTimeout(() => filter.focus(), 0);
      }
    }
    function select(i) {
      state.current = i;
      label.textContent = models[i].label;
      open(false);
      trigger.focus();
    }
    function step(dir) {
      const shown = visible();
      if (!shown.length) return;
      const at = shown.indexOf(state.hl);
      const next = Math.min(shown.length - 1, Math.max(0, (at < 0 ? 0 : at) + dir));
      state.hl = shown[next];
      render();
    }

    trigger.addEventListener('click', () => open(pop.hidden));
    list.addEventListener('click', (e) => {
      const item = e.target.closest('[data-idx]');
      if (item) select(Number(item.dataset.idx));
    });
    filter.addEventListener('input', () => { state.query = filter.value; render(); });
    filter.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowDown') { e.preventDefault(); step(1); }
      else if (e.key === 'ArrowUp') { e.preventDefault(); step(-1); }
      else if (e.key === 'Enter') { e.preventDefault(); if (state.hl >= 0) select(state.hl); }
      else if (e.key === 'Escape') { e.preventDefault(); open(false); trigger.focus(); }
    });
    document.addEventListener('click', (e) => { if (!root.contains(e.target) && !pop.hidden) open(false); });
    label.textContent = models[state.current].label;
  }

  // Issue #1: terminal selection, context menu (proposed) and key pass-through in the workspace layout.
  function initTerminalMock(block) {
    const app = block.querySelector('[data-term-mock]');
    const term = app.querySelector('[data-term-body]');
    const menu = app.querySelector('[data-term-menu]');
    const status = app.querySelector('[data-term-status]');
    const copy = app.querySelector('[data-menu-copy]');
    const hasSel = () => term.querySelectorAll('.sel').length > 0;
    const selText = () => [...term.querySelectorAll('.sel')].map((el) => el.textContent).join(' ');
    const say = (text) => { status.textContent = text; };

    block.querySelectorAll('[data-term-action]').forEach((btn) => btn.addEventListener('click', () => {
      const act = btn.dataset.termAction;
      term.querySelectorAll('.sel').forEach((el) => el.classList.remove('sel'));
      if (act === 'drag') { term.querySelector('[data-seg="drag"]').classList.add('sel'); say('Drag selects across the text; the selection follows the pointer.'); }
      else if (act === 'word') { term.querySelector('[data-seg="word"]').classList.add('sel'); say('Double-click selected one word.'); }
      else if (act === 'line') { term.querySelector('[data-row="5"]').classList.add('sel'); say('Triple-click selected the whole line.'); }
      else if (act === 'type') say('Typing clears the selection. Keys that make pty bytes go to the shell.');
      else say('Selection cleared.');
    }));
    term.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      const pane = term.closest('.right-pane');
      const r = pane.getBoundingClientRect();
      menu.style.left = `${Math.max(8, e.clientX - r.left)}px`;
      menu.style.top = `${Math.max(8, e.clientY - r.top)}px`;
      copy.disabled = !hasSel();
      menu.hidden = false;
    });
    copy.addEventListener('click', () => {
      if (hasSel()) say(`Copied ${selText().length} characters (mock: nothing leaves the page).`);
      menu.hidden = true;
    });
    app.querySelector('[data-menu-paste]').addEventListener('click', () => {
      say('Paste sends the clipboard text, wrapped in bracketed-paste markers when the app asks for them.');
      menu.hidden = true;
    });
    document.addEventListener('click', (e) => { if (!menu.hidden && !menu.contains(e.target)) menu.hidden = true; });
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape') menu.hidden = true; });
  }

  // Issue #1: repaint rule from docs/terminal.md. Damaged rows and rows whose selection or cursor changed are rebuilt.
  function initRepaintMock(block) {
    const rows = block.querySelector('[data-repaint-rows]');
    const samples = ['~/dev/akerflux (main)', '$ cargo test queue', '   Compiling akerflux v0.9.2', 'test queue::tests::empty_is_idle ... ok',
      'test queue::tests::drain_once ... ok', 'test result: ok. 412 passed', 'warning: unused variable `x`', '$ '];
    const paintRows = (fn) => {
      rows.innerHTML = samples.map((text, i) => {
        const [state, rebuilt] = fn(i);
        return `<div class="dmg-row${rebuilt ? ' is-rebuilt' : ''}"><span>${esc(text)}</span><span class="dmg-row__state">${state}</span></div>`;
      }).join('');
    };
    const clean = () => paintRows(() => ['clean (cached)', false]);
    block.querySelectorAll('[data-repaint]').forEach((btn) => btn.addEventListener('click', () => {
      const act = btn.dataset.repaint;
      if (act === 'output') paintRows((i) => i === 6 ? ['rebuilt: damaged', true] : i === 7 ? ['rebuilt: cursor moved', true] : ['clean (cached)', false]);
      else if (act === 'select') paintRows((i) => i === 3 || i === 4 ? ['rebuilt: selection changed', true] : ['clean (cached)', false]);
      else if (act === 'scale') paintRows(() => ['rebuilt: full repaint', true]);
      else clean();
    }));
    clean();
  }

  // Issue #7: peer send. One scenario drives the sender result and the recipient transcript.
  function initPeerMock(root) {
    const sc = {
      started: { chip: ['started', 'badge--ok'], result: '{"status":"started","queue_entry":null}', peer: ['Turn started', 'badge--ok'], queue: '', recipient: '● running', row: 'Recipient was idle: the turn started at once.' },
      queued: { chip: ['queued', 'badge--accent'], result: '{"status":"queued","queue_entry":2}', peer: ['queued', 'badge'], queue: 'Check the queue test before the merge.', recipient: '● busy', row: 'Recipient was busy: the message is queue entry 2.' },
      delivered: { chip: ['delivered', 'badge--ok'], result: '{"status":"queued","queue_entry":2,"delivery":"delivered"}', peer: ['delivered', 'badge--ok'], queue: '', recipient: '● running', row: 'The queued entry ran after the active turn ended.' },
      dropped: { chip: ['dropped', 'badge--danger'], result: '{"status":"queued","queue_entry":2,"delivery":"dropped","reason":"queue entry removed"}', notice: '1 peer message from #9 was dropped: the queue entry was removed.', queue: '', recipient: '● busy', row: 'Dropped before delivery. The sender is told why.' },
      limited: { chip: ['rate_limited', 'badge--warn'], result: '{"error":"rate_limited","retry_after_s":42}', notice: 'Peer messages from #9 are limited to 5 per minute. Next one allowed in 42 s.', queue: '', recipient: '● idle', row: 'Nothing was queued.' },
    };
    const recipient = root.querySelector('[data-recipient]');
    const queueRow = root.querySelector('[data-recipient-queue]');
    const queueText = root.querySelector('[data-queue-text]');
    const chip = root.querySelector('[data-sender-chip]');
    const result = root.querySelector('[data-sender-result]');
    const note = root.querySelector('[data-sender-note] p');
    const rstatus = root.querySelector('[data-recipient-status]');
    root.querySelectorAll('[data-scenario]').forEach((btn) => btn.addEventListener('click', () => {
      root.querySelectorAll('[data-scenario]').forEach((b) => b.classList.toggle('is-active', b === btn));
      const s = sc[btn.dataset.scenario];
      chip.className = `badge ${s.chip[1]}`;
      chip.textContent = s.chip[0];
      result.textContent = s.result;
      note.textContent = s.row;
      rstatus.textContent = `Recipient · #14 · ${s.recipient}`;
      const peerItem = s.peer
        ? `<div class="peer-msg" style="--c:var(--agent-claude)"><span class="avatar" style="--c:var(--agent-claude)">C</span><div class="peer-msg__card"><div class="peer-msg__from"><b>Design</b><span class="peer-msg__id">#9</span><span class="badge badge--agent" style="--c:var(--agent-claude)">Peer message</span><span style="flex:1"></span><span class="badge ${s.peer[1]}">${s.peer[0]}</span></div><div>Check the queue test before the merge.</div></div></div>`
        : `<div class="msg-notice">${esc(s.notice)}</div>`;
      recipient.innerHTML = `<div class="msg-notice">Earlier turn finished.</div>${peerItem}`;
      queueRow.hidden = !s.queue;
      queueText.textContent = s.queue ? `Queued from #9: “${s.queue}”` : '';
      root.querySelectorAll('[data-outcome-row]').forEach((tr) => {
        tr.style.background = tr.dataset.outcomeRow === btn.dataset.scenario ? 'var(--c-selected)' : '';
      });
    }));
    root.querySelector('[data-scenario="started"]').click();
  }

  // Issue #8: a targeted read gets the same pending response for an existing and a missing target.
  function initDiscoveryMock(root) {
    const out = root.querySelector('[data-agent-out]');
    const owner = root.querySelector('[data-owner-prompts]');
    const reqs = [];
    let seq = 0x7f3a;
    const showOut = (text) => { out.textContent = text; };
    const line = (id) => `$ akerflux call threads.read '{"thread":${id}}'`;

    root.querySelectorAll('[data-read]').forEach((btn) => btn.addEventListener('click', () => {
      const id = btn.dataset.read;
      const rid = `req-${(seq++).toString(16)}`;
      reqs.push({ id, rid, status: 'pending' });
      showOut(`${line(id)}\nerror: approval is pending   exit 4   request_id ${rid}`);
      const box = document.createElement('div');
      box.className = 'approval-box';
      box.dataset.rid = rid;
      box.innerHTML = `<div class="approval-box__title">Approval request · OpenCode</div>` +
        `<dl class="kv-list"><dt>Capability</dt><dd><code>threads.read</code></dd><dt>Target</dt><dd>Thread #${esc(id)}</dd>` +
        `<dt>Scope</dt><dd><code>thread</code> · this request only</dd><dt>Reason</dt><dd>Read the thread to report its status.</dd></dl>` +
        `<div class="approval-box__actions"><button class="btn" type="button" data-deny>Deny</button><button class="btn btn--primary" type="button" data-approve>Approve</button></div>`;
      owner.querySelector('.row-list__empty')?.remove();
      owner.appendChild(box);
    }));
    owner.addEventListener('click', (e) => {
      const box = e.target.closest('[data-rid]');
      if (!box) return;
      const req = reqs.find((r) => r.rid === box.dataset.rid);
      if (!req || req.status !== 'pending') return;
      if (e.target.closest('[data-deny]')) {
        req.status = 'denied';
        showOut(`${line(req.id)}\nerror: approval was denied   exit 4   request_id ${req.rid}`);
      } else if (e.target.closest('[data-approve]')) {
        req.status = 'approved';
        showOut(req.id === '9999999'
          ? `${line(req.id)}\nerror: thread 9999999 does not exist   exit 5   not_found`
          : `${line(req.id)}\n{ "thread": { "id": ${req.id}, "title": "Review" } }   exit 0`);
      } else return;
      box.classList.add('is-settled');
      box.querySelector('.approval-box__actions').hidden = true;
      box.querySelector('.approval-box__title').textContent = `${req.status === 'denied' ? 'Denied' : 'Approved'} · ${req.rid}`;
    });
    root.querySelector('[data-reset]').addEventListener('click', () => {
      reqs.length = 0; seq = 0x7f3a;
      owner.innerHTML = '<div class="row-list__empty" style="padding:0">No requests.</div>';
      showOut(`${line(20)}\n(no request yet)`);
    });
  }

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-stop-menu]').forEach(initStopMenu);
    document.querySelectorAll('[data-child-stop-mock]').forEach(initChildStop);
    document.querySelectorAll('[data-git-mock]').forEach(initGitMock);
    document.querySelectorAll('[data-scripts-mock]').forEach(initRunPopup);
    document.querySelectorAll('[data-approval-mock]').forEach(initApprovalMock);
    document.querySelectorAll('[data-child-mock]').forEach(initChildMock);
    document.querySelectorAll('[data-model-mock]').forEach(initModelMock);
    document.querySelectorAll('[data-term-mock]').forEach((app) => initTerminalMock(app.closest('.block')));
    document.querySelectorAll('[data-repaint-rows]').forEach((rows) => initRepaintMock(rows.closest('.specimen')));
    document.querySelectorAll('[data-peer-mock]').forEach(initPeerMock);
    document.querySelectorAll('[data-discovery-mock]').forEach(initDiscoveryMock);
  });
})();
