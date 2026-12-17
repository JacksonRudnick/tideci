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
      const search = dialog.querySelector('[data-picker-search]');
      if (search) {
        search.value = '';
        filterPicker(dialog.querySelector('[data-picker-tree]'), '');
      }
    }
    openDialog(id);
    if (id === 'folder-picker' && dialog) {
      const search = dialog.querySelector('[data-picker-search]');
      if (search) requestAnimationFrame(() => search.focus());
    }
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

const runLive = document.getElementById('run-live');
if (runLive && runLive.dataset.active === 'true') {
  const runId = runLive.dataset.runId;
  const logEl = document.getElementById('run-log');
  const emptyEl = document.getElementById('run-log-empty');
  const followNote = document.getElementById('follow-note');
  const resumeButton = document.getElementById('resume-following');
  const statusEl = document.getElementById('run-status');
  const startedEl = document.getElementById('run-started');
  const elapsedEl = document.getElementById('run-elapsed');
  const cancelForm = document.getElementById('run-cancel-form');
  const cancellingEl = document.getElementById('run-cancelling');
  const stepsPanel = document.getElementById('run-steps');
  const stepsEmpty = document.getElementById('run-steps-empty');
  const stepCount = document.getElementById('run-step-count');
  let lastLine = Number(runLive.dataset.lastLine || 0);
  let following = true;
  let ended = false;

  const nearBottom = () =>
    logEl.scrollHeight - logEl.scrollTop - logEl.clientHeight < 12;

  function scrollToBottom() {
    logEl.scrollTop = logEl.scrollHeight;
  }

  function setFollowing(value) {
    following = value;
    if (resumeButton) resumeButton.hidden = value;
    if (followNote) followNote.textContent = value ? 'Following live output' : 'Paused following';
  }

  function appendLine(text) {
    if (emptyEl) emptyEl.hidden = true;
    logEl.append(document.createTextNode(text + '\n'));
    if (following) scrollToBottom();
  }

  logEl.addEventListener('scroll', () => {
    setFollowing(nearBottom());
  });

  if (resumeButton) {
    resumeButton.addEventListener('click', () => {
      setFollowing(true);
      scrollToBottom();
    });
  }

  requestAnimationFrame(scrollToBottom);

  const source = new EventSource(`/runs/${runId}/stream?after=${lastLine}`);
  source.addEventListener('line', event => {
    let item;
    try {
      item = JSON.parse(event.data);
    } catch (_) {
      return;
    }
    if (!item || typeof item.number !== 'number' || item.number <= lastLine) return;
    lastLine = item.number;
    appendLine(item.text);
  });

  function finish() {
    if (ended) return;
    ended = true;
    source.close();
    window.location.reload();
  }
  source.addEventListener('end', finish);

  function renderSteps(steps) {
    if (!stepsPanel || !stepsEmpty || !stepCount) return;
    stepCount.textContent = String(steps.length);
    stepsPanel.replaceChildren();
    for (const step of steps) {
      const row = document.createElement('div');
      row.className = 'step';
      const name = document.createElement('span');
      name.className = 'step-name';
      name.textContent = `${step.index}. ${step.name}`;
      const end = document.createElement('span');
      end.className = 'step-end';
      const duration = document.createElement('span');
      duration.className = 'minor';
      duration.textContent = step.duration;
      const badge = document.createElement('span');
      badge.className = `badge ${step.status_class}`;
      badge.textContent = step.status_label;
      end.append(duration, ' ', badge);
      row.append(name, end);
      stepsPanel.append(row);
    }
    stepsPanel.hidden = steps.length === 0;
    stepsEmpty.hidden = steps.length !== 0;
  }

  async function pollState() {
    if (ended) return;
    try {
      const response = await fetch(`/runs/${runId}/state`, {
        headers: { Accept: 'application/json' },
      });
      if (!response.ok) return;
      const state = await response.json();
      if (ended) return;
      if (statusEl) {
        statusEl.className = `badge ${state.status_class}`;
        statusEl.textContent = state.status_label;
      }
      if (startedEl && state.started) startedEl.textContent = state.started;
      if (elapsedEl) {
        elapsedEl.textContent = state.elapsed;
        if (state.since) {
          elapsedEl.dataset.since = String(state.since);
        } else {
          delete elapsedEl.dataset.since;
        }
      }
      if (cancelForm) cancelForm.hidden = !state.can_cancel;
      if (cancellingEl) cancellingEl.hidden = !state.cancelling;
      renderSteps(state.steps || []);
      if (!state.active) finish();
    } catch (_) {
    }
  }

  const poll = setInterval(pollState, 1000);
  pollState();
  window.addEventListener('beforeunload', () => clearInterval(poll));
}

const scheduleInput = document.querySelector('[data-schedule-preview]');
if (scheduleInput) {
  const list = document.getElementById('schedule-preview');
  const errorEl = document.getElementById('schedule-error');
  let timer;
  let seq = 0;
  const refresh = async () => {
    const value = scheduleInput.value.trim();
    const mine = ++seq;
    try {
      const response = await fetch(`/schedule-preview?schedule=${encodeURIComponent(value)}`, {
        headers: { Accept: 'application/json' },
      });
      const data = await response.json();
      if (mine !== seq) return;
      if (!response.ok) {
        if (list) list.replaceChildren();
        if (errorEl) {
          errorEl.textContent = data.error || 'Invalid schedule.';
          errorEl.hidden = false;
        }
        return;
      }
      if (errorEl) {
        errorEl.textContent = '';
        errorEl.hidden = true;
      }
      if (list) {
        list.replaceChildren(...data.times.map(text => {
          const li = document.createElement('li');
          li.textContent = text;
          return li;
        }));
      }
    } catch (_) {
    }
  };
  scheduleInput.addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(refresh, 250);
  });
}

const importFile = document.querySelector('[data-import-file]');
if (importFile) {
  importFile.addEventListener('change', async () => {
    const file = importFile.files && importFile.files[0];
    const target = document.getElementById('import-content');
    if (!file || !target) return;
    target.value = await file.text();
  });
}
