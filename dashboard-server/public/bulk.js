(() => {
  const ACTIONS = {
    restart_hoptodesk: { label: 'Restart HopToDesk', perm: 'backstage.write' },
    flush_dns: { label: 'Flush the DNS cache', perm: 'backstage.write' },
    clear_temp_files: { label: 'Clear temporary files', perm: 'backstage.write' },
    run_update_check: { label: 'Check for updates', perm: 'backstage.write' },
    update_client: { label: 'Update HopToDesk', perm: 'backstage.write', strong: true },
    reboot_device: { label: 'Reboot', perm: 'backstage.write', strong: true },
    shutdown_device: { label: 'Shut down', perm: 'backstage.write', strong: true },
    wake: { label: 'Wake', perm: 'devices.wake' },
    remove: { label: 'Remove from dashboard', perm: 'devices.delete', strong: true }
  };
  const sel = document.getElementById('bulkact');
  if (!sel) return;
  for (const [key, a] of Object.entries(ACTIONS)) {
    if (UI.allowed(a.perm)) sel.append(UI.el('option', { value: key, textContent: a.label }));
  }
  if (sel.options.length < 2) sel.hidden = true;

  const nameOf = (id) => {
    const d = devices.find((x) => x.device_id === id);
    return d ? (d.name || d.computer_name || id) : id;
  };
  const list = (ids) => ids.slice(0, 10).map((id) => nameOf(id) + ' (' + id + ')').join('\n') + (ids.length > 10 ? '\nand ' + (ids.length - 10) + ' more' : '');
  const problems = (r) => (r.problems && r.problems.length
    ? ' ' + r.problems.slice(0, 5).map((p) => p.name + ': ' + (p.status || p.error) + (p.error && p.status ? ' (' + p.error + ')' : '')).join('; ') : '');
  const finish = () => { selected.clear(); syncSelection(); load(true); };

  async function removeDevicesUi(ids) {
    if (!ids.length) return;
    let body;
    if (ids.length === 1) {
      const typed = prompt('Remove "' + nameOf(ids[0]) + '" from the dashboard?\n\n' +
        'Its stored password, groups, policy overrides and notes are deleted. An online device is told to unlink. Sessions, tickets and the audit log are kept.\n\n' +
        'Type the device ID (' + ids[0] + ') to confirm.');
      if (typed === null) return;
      if (typed.trim() !== ids[0]) return msg('That is not the device ID. Nothing was removed.', true);
      const r = await api('deleteDevice', { device_id: ids[0], confirm_id: typed.trim() });
      if (!r.success) return msg('Could not remove it: ' + (r.error || r.code), true);
      expanded.delete(ids[0]);
      msg('Device removed.');
      return finish();
    }
    const typed = prompt('Remove these ' + ids.length + ' devices from the dashboard?\n\n' + list(ids) +
      '\n\nTheir stored passwords, groups, policy overrides and notes are deleted, and online devices are told to unlink.\n\nType ' + ids.length + ' to confirm.');
    if (typed === null) return;
    if (typed.trim() !== String(ids.length)) return msg('That is not the number of devices. Nothing was removed.', true);
    body = await api('removeDevices', { device_ids: ids, confirm_count: ids.length });
    if (!body.success) return msg('Could not remove them: ' + (body.error || body.code), true);
    for (const id of ids) expanded.delete(id);
    msg('Removed ' + body.removed + ' of ' + body.requested + ' devices.');
    finish();
  }
  window.removeDevicesUi = removeDevicesUi;

  sel.onchange = async () => {
    const key = sel.value;
    sel.value = '';
    const a = ACTIONS[key];
    const ids = [...selected];
    if (!a || !ids.length) return;
    if (key === 'remove') return removeDevicesUi(ids);
    let count = null;
    if (a.strong) {
      const typed = prompt(a.label + ' on ' + ids.length + ' device(s)?\n\n' + list(ids) + '\n\nOffline devices are skipped. Type ' + ids.length + ' to confirm.');
      if (typed === null) return;
      if (typed.trim() !== String(ids.length)) return msg('That is not the number of devices. Nothing was done.', true);
      count = ids.length;
    } else if (!confirm(a.label + ' on ' + ids.length + ' device(s)?\n\n' + list(ids) + '\n\nOffline devices are skipped.')) {
      return;
    }
    msg(a.label + ': working on ' + ids.length + ' device(s)...');
    const r = key === 'wake'
      ? await api('wakeDevices', { device_ids: ids })
      : await api('backstageMany', { device_ids: ids, operation: key, confirm_count: count });
    if (!r.success) return msg(a.label + ' failed: ' + (r.error || r.code), true);
    if (key === 'wake') msg('Wake sent to ' + r.sent + ' of ' + r.requested + '.' + problems(r), r.sent !== r.requested);
    else msg(a.label + ': ' + r.done + ' done, ' + r.failed + ' failed, ' + r.offline + ' offline.' + problems(r), r.failed > 0);
    load(true);
  };
})();
