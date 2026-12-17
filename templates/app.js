function openDialog(id) {
  const dialog = document.getElementById(id);
  if (dialog) dialog.showModal();
}

function closeDialog(button) {
  const dialog = button.closest('dialog');
  if (dialog) dialog.close();
}

function choiceLabel(checked) {
  if (!checked || !checked.value) return 'No folder (top level)';
  return checked.dataset.path || checked.parentElement.textContent.trim().replace(/\/$/, '');
}

function updatePickerSelection(dialog, display) {
  const checked = dialog.querySelector('input[name="folder-choice"]:checked');
  const target = dialog.querySelector('[data-picker-selection]');
  const label = choiceLabel(checked);
  if (target) target.textContent = label;
  if (display) display.value = label;
}

function filterTree(tree, query) {
  const q = query.trim().toLowerCase();
  if (!tree) return;
  const visit = (li, ancestorMatches) => {
    const folder = li.classList.contains('tree-folder');
    if (folder) {
      const summary = li.querySelector(':scope > details > summary');
      const own = summary ? summary.textContent.toLowerCase().includes(q) : false;
      if (q && (own || ancestorMatches)) {
        const details = li.querySelector(':scope > details');
        if (details) details.open = true;
      }
      const children = li.querySelectorAll(':scope > details > ul > li');
      let any = false;
      for (const child of children) {
        if (visit(child, ancestorMatches || own)) any = true;
      }
      li.hidden = Boolean(q) && !(ancestorMatches || own || any);
      return !li.hidden;
    }
    const text = li.textContent.toLowerCase();
    const visible = !q || ancestorMatches || text.includes(q);
    li.hidden = !visible;
    return visible;
  };
  const tops = tree.querySelectorAll(':scope > .tree > ul > li, :scope > ul > li');
  for (const li of tops) visit(li, false);
}

function filterPicker(tree, query) {
  const q = query.trim().toLowerCase();
  if (!tree) return;
  const visit = (li, ancestorMatches) => {
    if (!li.classList.contains('picker-folder')) {
      li.hidden = Boolean(q);
      return false;
    }
    const label = li.querySelector(':scope > label');
    const own = label ? label.textContent.toLowerCase().includes(q) : false;
    if (q && (own || ancestorMatches)) {
      const details = li.querySelector(':scope > details');
      if (details) details.open = true;
    }
    const children = li.querySelectorAll(':scope > details > ul > li');
    let any = false;
    for (const child of children) {
      if (visit(child, ancestorMatches || own)) any = true;
    }
    li.hidden = Boolean(q) && !(ancestorMatches || own || any);
    return !li.hidden;
  };
  const tops = tree.querySelectorAll(':scope > ul > li');
  for (const li of tops) visit(li, false);
}

document.addEventListener('click', event => {
  const open = event.target.closest('[data-open-dialog]');
  if (open) {
    const id = open.dataset.openDialog;
    const dialog = document.getElementById(id);
    if (id === 'folder-picker' && dialog) {
      const hidden = document.getElementById('folder_id');
      const value = hidden ? hidden.value : '';
      for (const radio of dialog.querySelectorAll('input[name="folder-choice"]')) {
        radio.checked = radio.value === value;
      }
      const display = hidden ? hidden.closest('.field').querySelector('input[readonly]') : null;
      updatePickerSelection(dialog, display);
    }
    openDialog(id);
    return;
  }
  const close = event.target.closest('[data-close-dialog]');
  if (close) {
    closeDialog(close);
    return;
  }
  const confirm = event.target.closest('[data-picker-confirm]');
  if (confirm) {
    const dialog = confirm.closest('dialog');
    const checked = dialog.querySelector('input[name="folder-choice"]:checked');
    const hidden = document.getElementById('folder_id');
    if (hidden) {
      hidden.value = checked ? checked.value : '';
      const display = hidden.closest('.field').querySelector('input[readonly]');
      if (display) display.value = choiceLabel(checked);
    }
    dialog.close();
  }
});

document.addEventListener('change', event => {
  if (event.target.matches('input[name="folder-choice"]')) {
    const dialog = event.target.closest('dialog');
    const hidden = document.getElementById('folder_id');
    const display = hidden ? hidden.closest('.field').querySelector('input[readonly]') : null;
    updatePickerSelection(dialog, display);
  }
});

document.addEventListener('input', event => {
  const search = event.target.closest('[data-tree-search]');
  if (search) {
    filterTree(document.getElementById(search.dataset.treeSearch), search.value);
    return;
  }
  if (event.target.matches('[data-picker-search]')) {
    const dialog = event.target.closest('dialog');
    filterPicker(dialog.querySelector('[data-picker-tree]'), event.target.value);
  }
});

for (const input of document.querySelectorAll('[data-tree-search]')) {
  filterTree(document.getElementById(input.dataset.treeSearch), input.value);
}

function formatDuration(total) {
  const secs = Math.max(0, Math.floor(total));
  if (secs < 60) return secs + 's';
  if (secs < 3600) {
    const m = Math.floor(secs / 60);
    const s = secs % 60;
    return s ? m + 'm ' + s + 's' : m + 'm';
  }
  if (secs < 86400) {
    const h = Math.floor(secs / 3600);
    const m = Math.floor(secs % 3600 / 60);
    return m ? h + 'h ' + m + 'm' : h + 'h';
  }
  return Math.floor(secs / 86400) + 'd ' + Math.floor(secs % 86400 / 3600) + 'h';
}

function tickElapsed() {
  const now = Math.floor(Date.now() / 1000);
  for (const el of document.querySelectorAll('[data-since]')) {
    const since = Number(el.dataset.since);
    if (!Number.isFinite(since)) continue;
    el.textContent = formatDuration(now - since);
  }
}

if (document.querySelector('[data-since]')) {
  tickElapsed();
  setInterval(tickElapsed, 1000);
}

document.addEventListener('click', async event => {
  const button = event.target.closest('[data-copy-target]');
  if (!button) return;
  const input = document.getElementById(button.dataset.copyTarget);
  if (!input) return;
  try {
    await navigator.clipboard.writeText(input.value);
    const old = button.textContent;
    button.textContent = 'Copied';
    setTimeout(() => { button.textContent = old; }, 1200);
  } catch (_) {
    input.select();
  }
});

