'use strict';

// 浏览器的目录上传控件拿不到服务端绝对路径。这里仅请求一级目录名，不传文件。
function chooseFolder(start, accept) {
  const picker = byId('folderPicker'), rows = byId('folderRows'), trail = byId('folderTrail');
  const query = byId('folderQuery'), up = byId('folderUp'), pick = byId('pickFolder');
  const basename = path => path.split('/').at(-1);
  let current = '', request, timer;

  function locationName(path) {
    if (path === '/tmp') return '临时目录';
    if (path === '/mnt/c/Users') return 'Windows 用户';
    if (/^\/mnt\/[a-z]$/i.test(path)) return '本地磁盘 (' + basename(path).toUpperCase() + ':)';
    return '主目录';
  }

  function breadcrumb(path, root) {
    trail.replaceChildren();
    const links = [['本机', '']];
    if (root) {
      links.push([locationName(root), root]);
      for (const segment of path.slice(root.length).split('/').filter(Boolean)) {
        links.push([segment, links.at(-1)[1] + '/' + segment]);
      }
    }
    for (const [label, target] of links) {
      if (target) icon(trail, 'chevron');
      const crumb = rowButton(trail, label, () => navigate(target));
      crumb.title = target || '本机';
      if (target === path) crumb.setAttribute('aria-current', 'location');
    }
    trail.scrollLeft = trail.scrollWidth;
    up.disabled = !path;
    up.onclick = () => navigate(links.at(-2)?.[1] || '');
  }

  function folder(name, path, description) {
    const row = rowButton(rows, name, () => navigate(path), 'folder');
    row.className = 'folderEntry';row.title = path;
    if (description) append(row.querySelector('span'), 'small', description);
    icon(row, 'chevron');
  }

  function locations(paths) {
    for (const path of paths) folder(locationName(path), path, path);
    const saved = [...new Set(snapshot.profiles.map(p => p.workspace))].filter(p => p && !paths.includes(p));
    if (saved.length) append(rows, 'h3', '启动时配置的目录');
    for (const path of saved) folder(basename(path), path, path);
  }

  function cancelPending() {
    clearTimeout(timer);
    request?.abort();
  }

  function navigate(path) {
    current = path;
    query.value = '';
    byId('folderFilter').hidden = !path;
    set('folderPath', path);
    breadcrumb(path, ''); // 加载或失败时仍可返回本机。
    rows.focus({preventScroll:true});
    load();
  }

  async function load(after = '') {
    cancelPending();
    request = new AbortController();
    const {signal} = request;
    const filter = query.value.trim();
    if (!after) { rows.replaceChildren(); rows.scrollTop = 0; }
    pick.disabled = true;
    rows.setAttribute('aria-busy', 'true');
    set('folderStatus', '正在读取文件夹…');
    try {
      const page = JSON.parse(await post('folders', {path:current, filter, after}, signal));
      if (signal.aborted || !picker.open) return;
      if (!after) breadcrumb(page.path, page.root);
      const firstNew = rows.children.length;
      if (!current) locations(page.folders);
      else {
        for (const name of page.folders) folder(name, current + '/' + name);
        if (!rows.children.length) {
          append(rows, 'p', filter ? '当前目录没有匹配的文件夹' : '这里没有可浏览的子文件夹');
        }
        if (page.more) {
          const more = rowButton(rows, '显示更多文件夹', () => {
            more.remove();rows.focus({preventScroll:true});load(page.folders.at(-1));
          });
          more.className = 'folderMore';
        }
      }
      pick.disabled = !page.selectable;
      set('folderStatus', current && !page.selectable ? '当前位置仅可浏览，请进入可单独授权的子文件夹。' : '');
      if (document.activeElement === rows) rows.children[firstNew]?.focus();
    } catch (error) {
      if (signal.aborted || !picker.open) return;
      set('folderStatus', error instanceof TypeError ? '连接失败，请检查本机服务。' : error.message);
      const retry = rowButton(rows, '重新加载', () => { retry.remove();load(after); });
      retry.className = 'folderMore';
    } finally {
      if (!signal.aborted) rows.removeAttribute('aria-busy');
    }
  }

  query.oninput = () => {
    cancelPending();rows.replaceChildren();pick.disabled = true;
    timer = setTimeout(() => load(), 140);
  };
  picker.onkeydown = event => {
    if (event.isComposing) return;
    if (event.altKey && event.key === 'ArrowUp') { event.preventDefault();up.click();return; }
    if (event.target !== query && !rows.contains(event.target)) return;
    if (!['ArrowDown','ArrowUp'].includes(event.key)) return;
    event.preventDefault();
    const items = [...rows.querySelectorAll('button')];
    const next = items.indexOf(event.target) + (event.key === 'ArrowDown' ? 1 : -1);
    if (next < 0 && current) query.focus();
    else items[next]?.focus();
  };
  // 关闭时立即停止请求，避免上次浏览的结果出现在下一次打开的弹窗中。
  function dismiss() {
    cancelPending();
    picker.close();
    rows.removeAttribute('aria-busy');
    rows.replaceChildren();trail.replaceChildren();query.value = '';
    set('folderPath', '');set('folderStatus', '');
  }
  for (const button of picker.querySelectorAll('[data-close]')) button.onclick = dismiss;
  picker.oncancel = dismiss;
  pick.onclick = () => { dismiss();accept(current); };
  byId('manualPath').onclick = () => { dismiss();accept(''); };
  picker.showModal();
  navigate(start);
}
