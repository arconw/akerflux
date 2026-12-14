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
