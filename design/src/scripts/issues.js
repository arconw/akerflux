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
