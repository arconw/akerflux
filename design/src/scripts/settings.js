// Settings mocks (ui/settings.slint): voice download and provider add row.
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
  });
})();
