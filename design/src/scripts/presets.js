(() => {
  function initPermissionPresets(root) {
    const find = (name) => root.querySelector(`[data-preset-${name}]`);
    const select = find('select');
    const form = find('editor');
    const nameInput = form.querySelector('input');
    const message = find('message');
    const file = find('file');
    const controls = ['apply', 'edit', 'delete'].map(find);
    const states = { default: 'Use chat default', ask: 'Ask', block: 'Blocked' };
    const key = (name) => name.trim().toLowerCase();
    const presets = window.AK.store.get('permission-presets', [
      { name: 'No new subagents', rules: { 'threads.read': 'ask', 'subagents.create': 'block' } },
      { name: 'Ask before acting', rules: {
        'threads.list': 'ask', 'threads.read': 'ask', 'diff.get': 'ask', 'subagents.create': 'ask',
      } },
    ]);
    let activeRules = {};
    let editingIndex = null;
    const rows = [...root.querySelectorAll('[data-preset-rule]')].map((row) => {
      const badge = row.querySelector('.badge');
      const rule = document.createElement('select');
      rule.className = 'input';
      rule.setAttribute('aria-label', row.querySelector('.row-list__main span').textContent);
      for (const [value, label] of Object.entries(states)) rule.add(new Option(label, value));
      rule.hidden = true;
      row.append(rule);
      return { id: row.dataset.presetRule, defaultStatus: row.dataset.defaultStatus, badge, rule };
    });

    function render(selected = '') {
      select.replaceChildren(new Option('Choose a preset', ''));
      presets.forEach(({ name }, index) => select.add(new Option(name, String(index))));
      select.add(new Option('New preset…', 'new'));
      select.value = String(selected);
      controls.forEach((button) => { button.disabled = !select.value || select.value === 'new' || !form.hidden; });
      select.disabled = !form.hidden;
      find('import').disabled = !form.hidden;
      for (const { id, defaultStatus, badge, rule } of rows) {
        const state = activeRules[id] || 'default';
        const label = state === 'default' ? defaultStatus : states[state];
        badge.textContent = label;
        badge.classList.toggle('badge--ok', label === 'Allowed');
        badge.classList.toggle('badge--warn', label === 'Ask');
        badge.classList.toggle('badge--danger', label === 'Blocked');
        badge.hidden = !form.hidden;
        rule.hidden = form.hidden;
      }
    }

    function startEditing(index, rules) {
      editingIndex = index;
      form.hidden = false;
      nameInput.value = presets[index]?.name || '';
      nameInput.setCustomValidity('');
      rows.forEach(({ id, rule }) => { rule.value = rules[id] || 'default'; });
      root.querySelectorAll('details').forEach((section) => { section.open = true; });
      render(select.value);
      nameInput.focus();
    }

    function saveList() {
      window.AK.store.set('permission-presets', presets);
    }

    select.addEventListener('change', () => {
      if (select.value === 'new') startEditing(presets.length, activeRules);
      else render(select.value);
    });
    find('apply').addEventListener('click', () => {
      const chosen = presets[Number(select.value)];
      activeRules = { ...chosen.rules };
      message.textContent = `${chosen.name} applied to App review.`;
      render(select.value);
    });
    find('edit').addEventListener('click', () => {
      const index = Number(select.value);
      startEditing(index, presets[index].rules);
    });
    find('delete').addEventListener('click', () => {
      const index = Number(select.value);
      const { name } = presets[index];
      if (!window.confirm(`Delete “${name}” from the shared presets?`)) return;
      presets.splice(index, 1);
      saveList();
      render();
      message.textContent = `${name} deleted.`;
      select.focus();
    });
    nameInput.addEventListener('input', () => nameInput.setCustomValidity(''));
    form.addEventListener('submit', (event) => {
      event.preventDefault();
      const name = nameInput.value.trim();
      if (!name || presets.some((preset, index) => index !== editingIndex && key(preset.name) === key(name))) {
        nameInput.setCustomValidity(name ? 'A preset with this name already exists.' : 'Enter a preset name.');
        nameInput.reportValidity();
        return;
      }
      const rules = { ...presets[editingIndex]?.rules, ...Object.fromEntries(rows.map(({ id, rule }) => [id, rule.value])) };
      presets[editingIndex] = { name, rules };
      saveList();
      form.hidden = true;
      render(editingIndex);
      message.textContent = `${name} saved.`;
      select.focus();
    });
    find('cancel').addEventListener('click', () => {
      form.hidden = true;
      render(select.value === 'new' ? '' : select.value);
      select.focus();
    });

    find('export').addEventListener('click', () => {
      const blob = new Blob([JSON.stringify({ version: 1, presets }, null, 2) + '\n'], { type: 'application/json' });
      const link = document.createElement('a');
      link.href = URL.createObjectURL(blob);
      link.download = 'permission-presets.json';
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 1000);
    });
    find('import').addEventListener('click', () => file.click());
    file.addEventListener('change', () => {
      const chosen = file.files[0];
      if (!chosen) return;
      file.value = '';
      const reader = new FileReader();
      const showError = () => { message.textContent = 'Could not import presets. Choose a valid permission-presets.json file.'; };
      reader.addEventListener('error', showError);
      reader.addEventListener('load', () => {
        let data;
        try { data = JSON.parse(reader.result); } catch { showError(); return; }
        const valid = ({ name, rules } = {}) => typeof name === 'string' && key(name) && name.length <= 80
          && rules && typeof rules === 'object' && !Array.isArray(rules)
          && Object.entries(rules).every(([op, state]) => /^[a-z][a-z_.]*\.[a-z][a-z_.]*$/.test(op) && Object.hasOwn(states, state));
        if (data?.version !== 1 || !Array.isArray(data.presets)
            || !data.presets.every((item) => item && valid(item))) {
          showError();
          return;
        }
        const names = new Set(presets.map(({ name }) => key(name)));
        let imported = 0;
        for (const { name, rules } of data.presets) {
          if (names.has(key(name))) continue;
          names.add(key(name));
          presets.push({ name: name.trim(), rules });
          imported++;
        }
        saveList();
        render(select.value);
        const skipped = data.presets.length - imported;
        message.textContent = `Imported ${imported}. Skipped ${skipped} with names already in use.`;
      });
      reader.readAsText(chosen);
    });
    render();
  }

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-permission-presets]').forEach(initPermissionPresets);
  });
})();
