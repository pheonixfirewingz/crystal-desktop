/* ============================================================
   CRYSTAL DESKTOP — Interactive Demo Engine
   ============================================================ */

'use strict';

/* ────────────────────────────────────────────────────────────
   APP REGISTRY
   ────────────────────────────────────────────────────────────*/
const APPS = [
  { id: 'term', name: 'Onyx', icon: '⬛', bg: 'linear-gradient(135deg,#0d1117,#161b22)', pinned: true },
  { id: 'files', name: 'Lattice', icon: '📁', bg: 'linear-gradient(135deg,#1a3a4a,#0d2233)', pinned: true },
  { id: 'settings', name: 'Refract', icon: '⚙', bg: 'linear-gradient(135deg,#2a1a2a,#1a0d1f)', pinned: true },
  { id: 'editor', name: 'Beryl', icon: '📝', bg: 'linear-gradient(135deg,#1a0d2a,#0d0019)', pinned: false },
  { id: 'calc', name: 'Calcite', icon: '🔢', bg: 'linear-gradient(135deg,#1a2a2a,#0d1f1f)', pinned: false },
];

/* ────────────────────────────────────────────────────────────
   NOTIFICATION TEMPLATES
   ────────────────────────────────────────────────────────────*/
const NOTIFICATIONS = [
  { icon: '⬡', iconBg: 'rgba(0,212,255,0.15)', title: 'Crystal Desktop', body: 'System ready. Welcome back.' },
  { icon: '⚙', iconBg: 'rgba(255,171,0,0.15)', title: 'Refract', body: 'DRM backend initialized successfully.' },
  { icon: '📡', iconBg: 'rgba(0,230,118,0.15)', title: 'Network', body: 'Connected to crystal-home — 1Gbps' },
  { icon: '📁', iconBg: 'rgba(0,230,118,0.15)', title: 'Lattice', body: 'Indexing complete — 12,847 files' },
  { icon: '⬛', iconBg: 'rgba(0,212,255,0.1)', title: 'Onyx', body: 'Build succeeded in 2.3s' },
  { icon: '🔋', iconBg: 'rgba(0,230,118,0.15)', title: 'Power', body: 'Battery fully charged' },
];

/* ────────────────────────────────────────────────────────────
   STATE
   ────────────────────────────────────────────────────────────*/
const state = {
  windows: [],
  focusedWindow: null,
  nextWindowId: 1,
  nextZIndex: 10,
  launcherOpen: false,
  animationsEnabled: true,
  notifIndex: 0,
  activeWorkspace: 0,
  openApps: new Set(),
};

/* ────────────────────────────────────────────────────────────
   DOM REFS
   ────────────────────────────────────────────────────────────*/
const $ = id => document.getElementById(id);
const desktop = $('crystal-desktop');
const windowsLayer = $('windows-layer');
const launcher = $('launcher');
const launcherBtn = $('launcher-btn');
const launcherInput = $('launcher-input');
const launcherGrid = $('launcher-grid');
const contextMenu = $('context-menu');
const termContextMenu = $('term-context-menu');
const fileContextMenu = $('file-context-menu');
const latticeContextMenu = $('lattice-context-menu');
const notifZone = $('notification-zone');
const clockTime = $('clock-time');
const clockDate = $('clock-date');

let activeFileItem = null;
const dock = $('dock');
const blurSlider = $('blur-slider');
const animBtn = $('anim-btn');
const themeBtn = $('theme-btn');

const trayIcons = {
  vol: { icon: $('tray-vol'), popup: $('popup-vol') },
  net: { icon: $('tray-net'), popup: $('popup-net') },
  bat: { icon: $('tray-bat'), popup: $('popup-bat') }
};

/* ────────────────────────────────────────────────────────────
   CLOCK
   ────────────────────────────────────────────────────────────*/
function updateClock() {
  const now = new Date();
  const h = now.getHours().toString().padStart(2, '0');
  const m = now.getMinutes().toString().padStart(2, '0');
  const days = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  clockTime.textContent = `${h}:${m}`;
  clockDate.textContent = `${days[now.getDay()]} ${now.getDate()} ${months[now.getMonth()]}`;
}
updateClock();
setInterval(updateClock, 1000);

/* ────────────────────────────────────────────────────────────
   DOCK BUILDER
   ────────────────────────────────────────────────────────────*/
function buildDock() {
  dock.querySelectorAll('.dock-icon').forEach(el => el.remove());
  const pinned = APPS.filter(a => a.pinned);
  pinned.forEach(app => {
    const btn = document.createElement('div');
    btn.className = 'dock-icon';
    btn.setAttribute('role', 'button');
    btn.setAttribute('aria-label', app.name);
    btn.setAttribute('tabindex', '0');
    btn.setAttribute('data-app', app.id);
    btn.setAttribute('title', app.name);
    btn.textContent = app.icon;
    if (state.openApps.has(app.id)) btn.classList.add('open');
    if (state.focusedWindow && state.focusedWindow.appId === app.id) btn.classList.add('active');
    btn.addEventListener('click', () => openOrFocusApp(app.id));
    btn.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') openOrFocusApp(app.id); });
    dock.appendChild(btn);
  });
}
buildDock();

/* ────────────────────────────────────────────────────────────
   LAUNCHER BUILDER
   ────────────────────────────────────────────────────────────*/
function buildLauncher(query = '') {
  launcherGrid.innerHTML = '';
  const filtered = APPS.filter(a =>
    a.name.toLowerCase().includes(query.toLowerCase()) ||
    a.id.toLowerCase().includes(query.toLowerCase())
  );
  filtered.forEach((app, i) => {
    const item = document.createElement('div');
    item.className = 'launcher-app';
    item.setAttribute('role', 'listitem');
    item.setAttribute('tabindex', '0');
    item.style.animationDelay = `${i * 18}ms`;
    item.innerHTML = `
      <div class="launcher-app-icon" style="background:${app.bg};">${app.icon}</div>
      <div class="launcher-app-name">${app.name}</div>`;
    item.addEventListener('click', () => {
      closeLauncher();
      setTimeout(() => openOrFocusApp(app.id), 150);
    });
    item.addEventListener('keydown', e => {
      if (e.key === 'Enter') {
        closeLauncher();
        setTimeout(() => openOrFocusApp(app.id), 150);
      }
    });
    launcherGrid.appendChild(item);
  });
}
buildLauncher();

/* ────────────────────────────────────────────────────────────
   LAUNCHER OPEN / CLOSE
   ────────────────────────────────────────────────────────────*/
function openLauncher() {
  if (state.launcherOpen) return;
  state.launcherOpen = true;
  launcher.classList.remove('hidden', 'closing');
  launcherBtn.classList.add('active');
  buildLauncher();
  setTimeout(() => launcherInput.focus(), 50);
  hideContextMenu();
}

function closeLauncher() {
  if (!state.launcherOpen) return;
  state.launcherOpen = false;
  launcherBtn.classList.remove('active');
  if (state.animationsEnabled) {
    launcher.classList.add('closing');
    launcher.addEventListener('animationend', () => {
      launcher.classList.add('hidden');
      launcher.classList.remove('closing');
      launcherInput.value = '';
    }, { once: true });
  } else {
    launcher.classList.add('hidden');
    launcherInput.value = '';
  }
}

function toggleLauncher() {
  state.launcherOpen ? closeLauncher() : openLauncher();
}

launcherBtn.addEventListener('click', toggleLauncher);
launcherInput.addEventListener('input', e => buildLauncher(e.target.value));
launcherInput.addEventListener('keydown', e => { if (e.key === 'Escape') closeLauncher(); });

/* ────────────────────────────────────────────────────────────
   KEYBOARD SHORTCUTS
   ────────────────────────────────────────────────────────────*/
document.addEventListener('keydown', e => {
  if (e.key === 'Super' || (e.metaKey && !e.ctrlKey)) {
    e.preventDefault();
    toggleLauncher();
  }
  if (e.key === 'Escape') {
    closeLauncher();
    hideContextMenu();
  }
});

/* ────────────────────────────────────────────────────────────
   CONTEXT MENU
   ────────────────────────────────────────────────────────────*/
function showContextMenu(x, y) {
  const dRect = desktop.getBoundingClientRect();
  const relX = x - dRect.left;
  const relY = y - dRect.top;
  contextMenu.style.display = 'block';
  const cmW = 200, cmH = 160;
  contextMenu.style.left = Math.min(relX, dRect.width - cmW - 8) + 'px';
  contextMenu.style.top = Math.min(relY, dRect.height - cmH - 8) + 'px';
}

function hideContextMenu() {
  contextMenu.style.display = 'none';
  if (termContextMenu) termContextMenu.style.display = 'none';
  if (fileContextMenu) fileContextMenu.style.display = 'none';
  if (latticeContextMenu) latticeContextMenu.style.display = 'none';
}

desktop.addEventListener('contextmenu', e => {
  if (e.target === desktop ||
    e.target.classList.contains('desktop-wallpaper')) {
    e.preventDefault();
    hideContextMenu();
    closeLauncher();
    showContextMenu(e.clientX, e.clientY);
  }
});

contextMenu.querySelectorAll('.ctx-item').forEach(item => {
  item.addEventListener('click', () => {
    const action = item.dataset.action;
    hideContextMenu();
    if (action === 'launcher') openLauncher();
    if (action === 'settings') openOrFocusApp('settings');
    if (action === 'wallpaper') showNotification({
      icon: '🖼', iconBg: 'rgba(0,212,255,0.15)',
      title: 'Wallpaper', body: 'Wallpaper picker — coming in Phase 9'
    });
  });
});

function hideAllTrayPopups() {
  Object.values(trayIcons).forEach(t => {
    if (t.popup) t.popup.classList.add('hidden');
  });
}

Object.values(trayIcons).forEach(t => {
  if (t.icon && t.popup) {
    t.icon.addEventListener('click', e => {
      e.stopPropagation();
      const isHidden = t.popup.classList.contains('hidden');
      hideAllTrayPopups();
      if (isHidden) t.popup.classList.remove('hidden');
    });
    t.popup.addEventListener('click', e => e.stopPropagation());
  }
});

desktop.addEventListener('click', e => {
  if (!contextMenu.contains(e.target) &&
    !(termContextMenu && termContextMenu.contains(e.target)) &&
    !(fileContextMenu && fileContextMenu.contains(e.target)) &&
    !(latticeContextMenu && latticeContextMenu.contains(e.target))) {
    hideContextMenu();
  }
  if (!launcher.contains(e.target) && !launcherBtn.contains(e.target))
    closeLauncher();

  hideAllTrayPopups();

  // Deselect desktop icons if clicking background
  if (!e.target.closest('.file-item') && !e.target.closest('.lattice-file')) {
    document.querySelectorAll('.desktop-icons .file-item, .lattice-file').forEach(el => el.classList.remove('selected'));
  }
});

// Desktop icons selection (static)
document.querySelectorAll('.desktop-icons .file-item').forEach(item => {
  item.addEventListener('click', e => {
    e.stopPropagation();
    document.querySelectorAll('.desktop-icons .file-item, .lattice-file').forEach(el => el.classList.remove('selected'));
    item.classList.add('selected');
  });

  // Double click to open
  item.addEventListener('dblclick', e => {
    e.stopPropagation();
    if (item.querySelector('.file-name').textContent.includes('Trash')) {
      openOrFocusApp('files');
    } else {
      openOrFocusApp('term');
    }
  });
});

// Windows Layer event delegation for dynamic lattice files
windowsLayer.addEventListener('click', e => {
  const lf = e.target.closest('.lattice-file');
  if (lf) {
    e.stopPropagation();
    document.querySelectorAll('.file-item, .lattice-file').forEach(el => el.classList.remove('selected'));
    lf.classList.add('selected');
  }
});

windowsLayer.addEventListener('dblclick', e => {
  const lf = e.target.closest('.lattice-file');
  if (lf) {
    e.stopPropagation();
    const text = lf.textContent || '';
    if (text.includes('📁') || text.includes('🗑️')) {
      openOrFocusApp('files');
    } else {
      openOrFocusApp('term');
    }
  }
});

// Terminal Context Menu logic
if (termContextMenu) {
  termContextMenu.querySelectorAll('.ctx-item').forEach(item => {
    item.addEventListener('click', () => {
      const action = item.dataset.action;
      hideContextMenu();
      if (action === 'new-tab') {
        const tabs = document.querySelector('.terminal-tabs');
        if (tabs) tabs.style.display = 'flex';
      }
    });
  });
}

// File Context Menu logic
if (fileContextMenu) {
  fileContextMenu.querySelectorAll('.ctx-item').forEach(item => {
    item.addEventListener('click', () => {
      const action = item.dataset.action;
      hideContextMenu();
      if (action === 'new-tab') {
        const tabs = document.querySelector('.lattice-tabs');
        if (tabs) tabs.style.display = 'flex';
      }
      if (action === 'open' && activeFileItem) {
        const text = activeFileItem.textContent || '';
        const isFolder = text.includes('📁') || text.includes('🗑️');
        if (isFolder) {
          openOrFocusApp('files');
        } else {
          openOrFocusApp('term');
        }
      }
    });
  });
}

// Global contextmenu listener on windows layer for app-specific menus
windowsLayer.addEventListener('contextmenu', e => {
  const termContent = e.target.closest('.terminal-content');
  const fileItem = e.target.closest('.file-item') || e.target.closest('.lattice-file');
  const latticeBg = e.target.closest('.lattice-grid') || e.target.closest('.lattice-sidebar');

  if (fileItem) {
    e.preventDefault();
    e.stopPropagation();
    hideContextMenu();
    closeLauncher();
    // Select the file
    document.querySelectorAll('.file-item, .lattice-file').forEach(el => el.classList.remove('selected'));
    fileItem.classList.add('selected');
    activeFileItem = fileItem;

    // Conditionally show 'Open in New Tab'
    const text = fileItem.textContent || '';
    const isFolder = text.includes('📁') || text.includes('🗑️');
    const newTabOpt = fileContextMenu.querySelector('[data-action="new-tab"]');
    if (newTabOpt) {
      newTabOpt.style.display = isFolder ? 'flex' : 'none';
    }

    const dRect = desktop.getBoundingClientRect();
    const relX = e.clientX - dRect.left;
    const relY = e.clientY - dRect.top;
    fileContextMenu.style.display = 'block';
    const cmW = 200, cmH = 160;
    fileContextMenu.style.left = Math.min(relX, dRect.width - cmW - 8) + 'px';
    fileContextMenu.style.top = Math.min(relY, dRect.height - cmH - 8) + 'px';
  } else if (latticeBg) {
    e.preventDefault();
    e.stopPropagation();
    hideContextMenu();
    closeLauncher();
    document.querySelectorAll('.file-item, .lattice-file').forEach(el => el.classList.remove('selected'));

    const dRect = desktop.getBoundingClientRect();
    const relX = e.clientX - dRect.left;
    const relY = e.clientY - dRect.top;
    latticeContextMenu.style.display = 'block';
    const cmW = 200, cmH = 160;
    latticeContextMenu.style.left = Math.min(relX, dRect.width - cmW - 8) + 'px';
    latticeContextMenu.style.top = Math.min(relY, dRect.height - cmH - 8) + 'px';
  } else if (termContent) {
    e.preventDefault();
    e.stopPropagation();
    hideContextMenu();
    closeLauncher();
    const dRect = desktop.getBoundingClientRect();
    const relX = e.clientX - dRect.left;
    const relY = e.clientY - dRect.top;
    termContextMenu.style.display = 'block';
    const cmW = 200, cmH = 160;
    termContextMenu.style.left = Math.min(relX, dRect.width - cmW - 8) + 'px';
    termContextMenu.style.top = Math.min(relY, dRect.height - cmH - 8) + 'px';
  }
});

// Desktop icons context menu
desktop.addEventListener('contextmenu', e => {
  const fileItem = e.target.closest('.file-item');
  if (fileItem && fileItem.closest('.desktop-icons')) {
    e.preventDefault();
    e.stopPropagation();
    hideContextMenu();
    closeLauncher();
    document.querySelectorAll('.file-item, .lattice-file').forEach(el => el.classList.remove('selected'));
    fileItem.classList.add('selected');
    activeFileItem = fileItem;

    // Conditionally show 'Open in New Tab'
    const text = fileItem.textContent || '';
    const isFolder = text.includes('📁') || text.includes('🗑️');
    const newTabOpt = fileContextMenu.querySelector('[data-action="new-tab"]');
    if (newTabOpt) {
      newTabOpt.style.display = isFolder ? 'flex' : 'none';
    }

    const dRect = desktop.getBoundingClientRect();
    fileContextMenu.style.display = 'block';
    fileContextMenu.style.left = Math.min(e.clientX - dRect.left, dRect.width - 200 - 8) + 'px';
    fileContextMenu.style.top = Math.min(e.clientY - dRect.top, dRect.height - 160 - 8) + 'px';
  } else if (e.target === desktop || e.target.classList.contains('desktop-wallpaper') || e.target.closest('.desktop-icons')) {
    e.preventDefault();
    hideContextMenu();
    closeLauncher();
    showContextMenu(e.clientX, e.clientY);
  }
});

/* ────────────────────────────────────────────────────────────
   WINDOW MANAGEMENT
   ────────────────────────────────────────────────────────────*/
function openOrFocusApp(appId) {
  const existing = state.windows.find(w => w.appId === appId);
  if (existing) {
    focusWindow(existing.el);
    return;
  }
  createWindow(appId);
}

function createWindow(appId) {
  const app = APPS.find(a => a.id === appId);
  if (!app) return;

  const id = state.nextWindowId++;
  const el = document.createElement('div');
  el.className = 'crystal-window focused';
  el.setAttribute('role', 'dialog');
  el.setAttribute('aria-label', `${app.name} window`);
  el.id = `window-${id}`;

  // Position: stagger nicely
  const offset = (state.windows.length % 6) * 24;
  const dRect = desktop.getBoundingClientRect();
  const w = Math.min(500, dRect.width * 0.55);
  const h = Math.min(360, dRect.height * 0.60);
  const x = 40 + offset;
  const y = 30 + offset;

  el.style.cssText = `
    left: ${x}px; top: ${y}px;
    width: ${w}px; height: ${h}px;
    z-index: ${++state.nextZIndex};
  `;

  el.innerHTML = `
    <div class="window-titlebar" id="titlebar-${id}">
      <div class="window-app-icon" style="background:${app.bg};">${app.icon}</div>
      <div class="window-title">${app.name}</div>
      <div class="window-controls">
        <button class="wc-btn minimize" title="Minimize">–</button>
        <button class="wc-btn maximize" title="Maximize">□</button>
        <button class="wc-btn close"    title="Close">×</button>
      </div>
    </div>
    <div class="window-body ${['term', 'files', 'settings'].includes(appId) ? 'no-padding' : ''}" id="body-${id}">
      ${buildWindowContent(appId, app)}
    </div>
    <div class="window-resize" title="Resize"></div>
  `;

  windowsLayer.appendChild(el);

  // Unfocus all others
  unfocusAll();
  el.classList.add('focused');

  // Register
  const winState = { id, appId, el, minimized: false };
  state.windows.push(winState);
  state.focusedWindow = winState;
  state.openApps.add(appId);
  buildDock();

  // Event: focus on click
  el.addEventListener('mousedown', () => focusWindow(el));

  // Event: drag
  makeDraggable(el, el.querySelector(`#titlebar-${id}`));

  // Event: resize
  makeResizable(el, el.querySelector('.window-resize'));

  // Event: controls
  el.querySelector('.wc-btn.close').addEventListener('click', e => {
    e.stopPropagation();
    closeWindow(id);
  });
  el.querySelector('.wc-btn.minimize').addEventListener('click', e => {
    e.stopPropagation();
    minimizeWindow(id);
  });
  el.querySelector('.wc-btn.maximize').addEventListener('click', e => {
    e.stopPropagation();
    maximizeWindow(id);
  });

  return winState;
}

function buildWindowContent(appId, app) {
  switch (appId) {
    case 'term': return buildTerminalContent();
    case 'files': return buildFilesContent();
    case 'about': return buildAboutContent();
    case 'browser': return buildBrowserContent();
    case 'settings': return buildSettingsContent();
    default: return `
      <div style="display:flex;flex-direction:column;align-items:center;justify-content:center;height:100%;gap:16px;">
        <div style="font-size:48px;">${app.icon}</div>
        <div style="color:var(--text-secondary);font-size:var(--text-sm);">${app.name}</div>
        <div style="color:var(--text-disabled);font-size:var(--text-xs);">Coming in a future phase</div>
      </div>`;
  }
}

function buildTerminalContent() {
  return `<div class="terminal-body" style="display:flex;flex-direction:column;">
    <div class="terminal-tabs" style="display:none;">
      <div class="term-tab active">
        <span class="term-tab-label">~</span>
        <button class="term-tab-close">×</button>
      </div>
      <div class="term-tab">
        <span class="term-tab-label">htop</span>
        <button class="term-tab-close">×</button>
      </div>
      <button class="term-tab-add">+</button>
    </div>
    <div class="terminal-content" style="flex:1;overflow-y:auto;padding:var(--s3) 0 0 var(--s2);">
<span class="term-dir">crystal</span><span class="term-prompt">@</span><span class="term-dir">arch</span><span class="term-prompt">:~/projects/crystal-desktop $</span> <span class="term-cmd">zig build run -- --backend nested</span>
<span class="term-out">info: Vulkan instance created (1.3.261)</span>
<span class="term-out">info: Physical device: NVIDIA GeForce RTX 4070</span>
<span class="term-out">info: Wayland socket: /run/user/1000/wayland-crystal-0</span>
<span class="term-out">info: DMA-BUF extension available</span>
<span class="term-out">info: Nested backend initialized</span>
<span class="term-out">info: Compositor ready. Waiting for clients...</span>

<span class="term-dir">crystal</span><span class="term-prompt">@</span><span class="term-dir">arch</span><span class="term-prompt">:~/projects/crystal-desktop $</span> <span class="term-cmd">WAYLAND_DISPLAY=wayland-crystal-0 foot</span>
<span class="term-out">info: xdg_wm_base: ping received</span>
<span class="term-out">info: client connected [pid=8432]</span>
<span class="term-out">info: xdg_toplevel created, id=5</span>
<span class="term-out">info: dmabuf: fd=7, format=DRM_FORMAT_XRGB8888</span>
<span class="term-out">info: frame committed, damage=(0,0,800,600)</span>

<span class="term-dir">crystal</span><span class="term-prompt">@</span><span class="term-dir">arch</span><span class="term-prompt">:~/projects/crystal-desktop $</span> <span class="term-cursor"></span>
    </div>
  </div>`;
}

function buildFilesContent() {
  return `<div class="lattice-container" style="flex-direction: column;">
    <div class="lattice-tabs" style="display:none;">
      <div class="lattice-tab active">
        <span class="lattice-tab-icon">📁</span>
        <span class="lattice-tab-label">Projects</span>
        <button class="lattice-tab-close">×</button>
      </div>
      <div class="lattice-tab">
        <span class="lattice-tab-icon">⬇</span>
        <span class="lattice-tab-label">Downloads</span>
        <button class="lattice-tab-close">×</button>
      </div>
      <button class="lattice-tab-add">+</button>
    </div>
    <div class="lattice-topbar">
      <div class="lattice-breadcrumb">
        <span class="bc-item">Home</span>
        <span class="bc-sep">/</span>
        <span class="bc-item">digitech</span>
        <span class="bc-sep">/</span>
        <span class="bc-item active">Projects</span>
      </div>
      <div class="lattice-actions">
        <button class="btn btn-ghost btn-sm" title="Grid View">⊞</button>
        <button class="btn btn-ghost btn-sm" title="New Folder">📁+</button>
        <button class="btn btn-ghost btn-sm" title="Search">🔍</button>
      </div>
    </div>
    
    <div class="lattice-body">
      <div class="lattice-sidebar">
        <div class="ls-section"><span class="ls-chevron">⌄</span> Quick Access</div>
        <div class="ls-item active"><span class="ls-icon">🏠</span> Home</div>
        <div class="ls-item"><span class="ls-icon">📄</span> Documents</div>
        <div class="ls-item"><span class="ls-icon">⬇</span> Downloads</div>
        <div class="ls-item"><span class="ls-icon">🎵</span> Music</div>
        <div class="ls-item"><span class="ls-icon">🖼</span> Pictures</div>
        <div class="ls-item"><span class="ls-icon">🎬</span> Videos</div>
        
        <div class="ls-section" style="margin-top:16px;"><span class="ls-chevron">⌄</span> System</div>
        <div class="ls-item"><span class="ls-icon">🖥</span> Computer</div>
        <div class="ls-item"><span class="ls-icon">💾</span> Data Drive</div>
      </div>
      
      <div class="lattice-grid">
        <div class="lattice-file"><div class="lf-icon">📁</div><div class="lf-name">crystal desktop</div></div>
        <div class="lattice-file"><div class="lf-icon">📁</div><div class="lf-name">docs</div></div>
        <div class="lattice-file selected"><div class="lf-icon">📄</div><div class="lf-name">config.json</div></div>
        <div class="lattice-file"><div class="lf-icon">📝</div><div class="lf-name">README.md</div></div>
        <div class="lattice-file"><div class="lf-icon">🔧</div><div class="lf-name">build.zig</div></div>
        <div class="lattice-file"><div class="lf-icon">📦</div><div class="lf-name">build.zig.zon</div></div>
        <div class="lattice-file"><div class="lf-icon">🖼</div><div class="lf-name">wallpaper.png</div></div>
      </div>
    </div>
  </div>`;
}

function buildAboutContent() {
  return `<div class="about-content">
    <svg class="about-logo" viewBox="0 0 64 64" fill="none">
      <polygon points="32,4 56,18 56,46 32,60 8,46 8,18"
               stroke="#00d4ff" stroke-width="2" fill="rgba(0,212,255,0.08)"/>
      <polygon points="32,16 46,24 46,40 32,48 18,40 18,24"
               stroke="#00d4ff" stroke-width="1" fill="rgba(0,212,255,0.05)" opacity="0.6"/>
      <circle cx="32" cy="32" r="8" fill="#00d4ff" opacity="0.7"/>
      <circle cx="32" cy="32" r="3" fill="#ffffff" opacity="0.9"/>
    </svg>
    <div class="about-name">Crystal Desktop</div>
    <div class="about-version">v0.1.0-alpha</div>
    <div class="about-desc">
      A Linux desktop environment built from scratch in Zig.
      Wayland compositor · Vulkan renderer · Custom GUI framework.
    </div>
    <div style="display:flex;gap:8px;flex-wrap:wrap;justify-content:center;">
      <span class="badge badge-accent">Zig 0.14</span>
      <span class="badge badge-success">Vulkan 1.3</span>
      <span class="badge badge-warning">Alpha</span>
    </div>
    <div style="font-size:var(--text-xs);color:var(--text-disabled);margin-top:8px;">
      Built with ♥ from scratch. Zero framework dependencies.
    </div>
  </div>`;
}

function buildBrowserContent() {
  return `<div style="height:100%;display:flex;flex-direction:column;gap:0;">
    <div style="display:flex;align-items:center;gap:8px;padding:8px;border-bottom:1px solid var(--border-dim);">
      <button class="btn btn-ghost btn-sm">←</button>
      <button class="btn btn-ghost btn-sm">→</button>
      <button class="btn btn-ghost btn-sm">↻</button>
      <div class="crystal-input" style="flex:1;height:28px;display:flex;align-items:center;font-size:11px;color:var(--text-secondary);">
        🔒 crystal://newtab
      </div>
    </div>
    <div style="flex:1;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:20px;padding:24px;">
      <svg width="40" height="40" viewBox="0 0 64 64" fill="none">
        <polygon points="32,4 56,18 56,46 32,60 8,46 8,18" stroke="#00d4ff" stroke-width="2" fill="rgba(0,212,255,0.08)"/>
        <circle cx="32" cy="32" r="8" fill="#00d4ff" opacity="0.5"/>
      </svg>
      <div style="font-size:var(--text-lg);font-weight:700;color:var(--text-primary);">Good afternoon</div>
      <div style="display:flex;gap:8px;">
        <input class="crystal-input" style="width:300px;" placeholder="Search or enter URL…" />
      </div>
      <div style="display:grid;grid-template-columns:repeat(4,64px);gap:12px;margin-top:8px;">
        ${['🔴', '📰', '🐙', '📺'].map(e => `<div style="display:flex;flex-direction:column;align-items:center;gap:4px;cursor:pointer;padding:8px;border-radius:8px;background:var(--glass)"><span style="font-size:24px">${e}</span><span style="font-size:10px;color:var(--text-disabled)">site</span></div>`).join('')}
      </div>
    </div>
  </div>`;
}

function buildSettingsContent() {
  return `<div style="height:100%;display:flex;gap:0;">
    <div style="width:140px;border-right:1px solid var(--border-dim);padding:8px;flex-shrink:0;">
      ${['⬡ System', '🎨 Appearance', '🖥 Display', '⌨ Input', '🔊 Sound', '🌐 Network', '🔋 Power', '🔒 Privacy'].map((s, i) => `
        <div class="list-item${i === 1 ? ' selected' : ''}" style="padding:6px 8px;font-size:11px;border:none;">${s}</div>`).join('')}
    </div>
    <div style="flex:1;padding:16px;overflow:auto;">
      <div style="font-size:var(--text-md);font-weight:600;color:var(--text-primary);margin-bottom:16px;">Appearance</div>
      <div style="display:flex;flex-direction:column;gap:12px;">
        <div style="display:flex;justify-content:space-between;align-items:center;padding:10px;background:var(--glass);border-radius:var(--r-md);border:1px solid var(--border-dim);">
          <span style="font-size:var(--text-sm);color:var(--text-secondary);">Theme</span>
          <select style="background:var(--surface-2);color:var(--text-primary);border:1px solid var(--border-dim);border-radius:4px;padding:2px 8px;font-family:inherit;font-size:11px;outline:none;">
            <option>Dark</option><option>Light</option>
          </select>
        </div>
        <div style="display:flex;justify-content:space-between;align-items:center;padding:10px;background:var(--glass);border-radius:var(--r-md);border:1px solid var(--border-dim);">
          <span style="font-size:var(--text-sm);color:var(--text-secondary);">Glass Blur</span>
          <input type="range" min="0" max="2" step="0.1" value="1" class="crystal-slider" style="width:80px;" />
        </div>
        <div style="display:flex;justify-content:space-between;align-items:center;padding:10px;background:var(--glass);border-radius:var(--r-md);border:1px solid var(--border-dim);">
          <span style="font-size:var(--text-sm);color:var(--text-secondary);">Animations</span>
          <label class="crystal-toggle" style="margin:0;">
            <div class="toggle-track on"><div class="toggle-thumb"></div></div>
          </label>
        </div>
        <div style="display:flex;justify-content:space-between;align-items:center;padding:10px;background:var(--glass);border-radius:var(--r-md);border:1px solid var(--border-dim);">
          <span style="font-size:var(--text-sm);color:var(--text-secondary);">Font Size</span>
          <input type="range" min="8" max="18" value="13" class="crystal-slider" style="width:80px;" />
        </div>
      </div>
    </div>
  </div>`;
}

/* ────────────────────────────────────────────────────────────
   WINDOW FOCUS
   ────────────────────────────────────────────────────────────*/
function unfocusAll() {
  state.windows.forEach(w => w.el.classList.remove('focused'));
}

function focusWindow(el) {
  unfocusAll();
  el.classList.add('focused');
  el.style.zIndex = ++state.nextZIndex;
  const win = state.windows.find(w => w.el === el);
  if (win) state.focusedWindow = win;
}

/* ────────────────────────────────────────────────────────────
   WINDOW CLOSE / MINIMIZE / MAXIMIZE
   ────────────────────────────────────────────────────────────*/
function closeWindow(id) {
  const idx = state.windows.findIndex(w => w.id === id);
  if (idx === -1) return;
  const win = state.windows[idx];

  if (state.animationsEnabled) {
    win.el.classList.add('minimizing');
    win.el.addEventListener('animationend', () => {
      win.el.remove();
    }, { once: true });
  } else {
    win.el.remove();
  }

  state.windows.splice(idx, 1);
  state.openApps.delete(win.appId);
  buildDock();
}

function minimizeWindow(id) {
  const win = state.windows.find(w => w.id === id);
  if (!win) return;
  if (state.animationsEnabled) {
    win.el.classList.add('minimizing');
    win.el.addEventListener('animationend', () => {
      win.el.style.display = 'none';
    }, { once: true });
  } else {
    win.el.style.display = 'none';
  }
  win.minimized = true;
}

let maximizeState = new Map();

function maximizeWindow(id) {
  const win = state.windows.find(w => w.id === id);
  if (!win) return;
  const el = win.el;

  if (maximizeState.has(id)) {
    const prev = maximizeState.get(id);
    el.style.cssText = prev;
    maximizeState.delete(id);
  } else {
    maximizeState.set(id, el.style.cssText);
    el.style.cssText = `
      left: 0; top: 0;
      width: 100%; height: calc(100% - 56px);
      z-index: ${el.style.zIndex};
      border-radius: 0;
    `;
  }
}

/* ────────────────────────────────────────────────────────────
   DRAG (windows)
   ────────────────────────────────────────────────────────────*/
function makeDraggable(el, handle) {
  let dragging = false, startX, startY, startLeft, startTop;

  handle.addEventListener('mousedown', e => {
    if (e.target.closest('.window-controls')) return;
    dragging = true;
    startX = e.clientX;
    startY = e.clientY;
    startLeft = el.offsetLeft;
    startTop = el.offsetTop;
    focusWindow(el);
    e.preventDefault();
  });

  document.addEventListener('mousemove', e => {
    if (!dragging) return;
    const dRect = desktop.getBoundingClientRect();
    const dx = e.clientX - startX;
    const dy = e.clientY - startY;
    const newLeft = Math.max(0, Math.min(startLeft + dx, dRect.width - el.offsetWidth));
    const newTop = Math.max(0, Math.min(startTop + dy, dRect.height - el.offsetHeight - 56));
    el.style.left = newLeft + 'px';
    el.style.top = newTop + 'px';
  });

  document.addEventListener('mouseup', () => { dragging = false; });
}

/* ────────────────────────────────────────────────────────────
   RESIZE (windows)
   ────────────────────────────────────────────────────────────*/
function makeResizable(el, handle) {
  let resizing = false, startX, startY, startW, startH;

  handle.addEventListener('mousedown', e => {
    resizing = true;
    startX = e.clientX;
    startY = e.clientY;
    startW = el.offsetWidth;
    startH = el.offsetHeight;
    e.preventDefault();
    e.stopPropagation();
  });

  document.addEventListener('mousemove', e => {
    if (!resizing) return;
    const newW = Math.max(280, startW + (e.clientX - startX));
    const newH = Math.max(180, startH + (e.clientY - startY));
    el.style.width = newW + 'px';
    el.style.height = newH + 'px';
  });

  document.addEventListener('mouseup', () => { resizing = false; });
}

/* ────────────────────────────────────────────────────────────
   NOTIFICATIONS
   ────────────────────────────────────────────────────────────*/
function showNotification(data) {
  const el = document.createElement('div');
  el.className = 'crystal-notification';
  el.setAttribute('role', 'alert');
  el.innerHTML = `
    <div class="notif-row">
      <div class="notif-icon" style="background:${data.iconBg}">${data.icon}</div>
      <div class="notif-title">${data.title}</div>
      <div class="notif-time">now</div>
    </div>
    <div class="notif-body">${data.body}</div>
    <div class="notif-progress"></div>`;

  notifZone.appendChild(el);

  // Swipe up to dismiss
  let touchStartY = 0;
  el.addEventListener('touchstart', e => { touchStartY = e.touches[0].clientY; });
  el.addEventListener('touchmove', e => {
    const dy = e.touches[0].clientY - touchStartY;
    if (dy < -20) dismissNotification(el);
  });
  el.addEventListener('click', () => dismissNotification(el));

  const timer = setTimeout(() => dismissNotification(el), 4200);
  el._dismissTimer = timer;
}

function dismissNotification(el) {
  if (el._dismissed) return;
  el._dismissed = true;
  clearTimeout(el._dismissTimer);

  if (state.animationsEnabled) {
    el.classList.add('dismissing');
    el.addEventListener('animationend', () => el.remove(), { once: true });
  } else {
    el.remove();
  }
}

// Auto-fire notifications at intervals
function scheduleNotifications() {
  const delays = [5000, 14000, 24000, 36000, 50000];
  delays.forEach((delay, i) => {
    setTimeout(() => {
      const n = NOTIFICATIONS[i % NOTIFICATIONS.length];
      showNotification(n);
    }, delay);
  });
}
scheduleNotifications();

/* ────────────────────────────────────────────────────────────
   WORKSPACES
   ────────────────────────────────────────────────────────────*/
document.querySelectorAll('.ws-dot').forEach(dot => {
  dot.addEventListener('click', () => {
    document.querySelectorAll('.ws-dot').forEach(d => {
      d.classList.remove('active');
      d.setAttribute('aria-selected', 'false');
    });
    dot.classList.add('active');
    dot.setAttribute('aria-selected', 'true');
    state.activeWorkspace = parseInt(dot.dataset.ws);
  });
});

/* ────────────────────────────────────────────────────────────
   DEMO CONTROLS (nav bar)
   ────────────────────────────────────────────────────────────*/

// Blur slider
blurSlider.addEventListener('input', e => {
  const val = parseFloat(e.target.value);
  document.documentElement.style.setProperty('--blur-scale', val);
});

// Animation toggle
animBtn.addEventListener('click', () => {
  state.animationsEnabled = !state.animationsEnabled;
  document.body.classList.toggle('no-animations', !state.animationsEnabled);
  animBtn.textContent = state.animationsEnabled ? '⚡ Anim' : '⚡ Off';
  animBtn.classList.toggle('active', state.animationsEnabled);
});

// Theme toggle
themeBtn.addEventListener('click', () => {
  const isLight = document.body.classList.toggle('light');
  themeBtn.textContent = isLight ? '🌙 Dark' : '☀ Light';
  themeBtn.classList.toggle('active', isLight);
});

/* ────────────────────────────────────────────────────────────
   COMPONENT GALLERY INTERACTIONS
   ────────────────────────────────────────────────────────────*/

// List items
document.querySelectorAll('#demo-list .list-item').forEach(item => {
  item.addEventListener('click', () => {
    document.querySelectorAll('#demo-list .list-item').forEach(i => {
      i.classList.remove('selected');
      i.setAttribute('aria-selected', 'false');
    });
    item.classList.add('selected');
    item.setAttribute('aria-selected', 'true');
  });
});

// Toggles
[1, 2, 3].forEach(n => {
  const toggle = $(`toggle-${n}`);
  const track = $(`toggle-track-${n}`);
  if (!toggle || !track) return;
  toggle.addEventListener('click', () => {
    track.classList.toggle('on');
  });
});

// Progress demo — animate it
let progVal = 72;
setInterval(() => {
  progVal = (progVal + Math.random() * 3 - 1);
  progVal = Math.max(10, Math.min(98, progVal));
  const p = $('demo-progress');
  if (p) p.style.width = progVal + '%';
}, 2000);

/* ────────────────────────────────────────────────────────────
   DESIGN TOKEN TABS
   ────────────────────────────────────────────────────────────*/
const tabPanels = {
  colors: $('tab-panel-colors'),
  typography: $('tab-panel-typography'),
  spacing: $('tab-panel-spacing'),
  radii: $('tab-panel-radii'),
};

document.querySelectorAll('.tab-btn').forEach(btn => {
  btn.addEventListener('click', () => {
    document.querySelectorAll('.tab-btn').forEach(b => b.classList.remove('active'));
    btn.classList.add('active');
    Object.values(tabPanels).forEach(p => { if (p) p.style.display = 'none'; });
    const panel = tabPanels[btn.dataset.tab];
    if (panel) panel.style.display = 'block';
  });
});

/* ────────────────────────────────────────────────────────────
   COLOR SWATCHES
   ────────────────────────────────────────────────────────────*/
const darkColors = [
  { name: 'Base', value: '#0a0b0f' },
  { name: 'Surface', value: '#12141f' },
  { name: 'Surface+1', value: '#1a1d2e' },
  { name: 'Surface+2', value: '#222540' },
  { name: 'Glass', value: 'rgba(255,255,255,0.06)', preview: '#1e2030' },
  { name: 'Border', value: 'rgba(255,255,255,0.15)', preview: '#2a2d3e' },
  { name: 'Accent', value: '#00d4ff' },
  { name: 'Accent Dim', value: '#0099bb' },
  { name: 'Text', value: '#e8eaf0' },
  { name: 'Secondary', value: '#9ba3b5' },
  { name: 'Disabled', value: '#4d5568' },
  { name: 'Success', value: '#00e676' },
  { name: 'Warning', value: '#ffab00' },
  { name: 'Error', value: '#ff5252' },
];

const lightColors = [
  { name: 'Base', value: '#f0f4ff' },
  { name: 'Surface', value: '#ffffff' },
  { name: 'Surface+1', value: '#e8eef8' },
  { name: 'Surface+2', value: '#dde5f5' },
  { name: 'Accent', value: '#00d4ff' },
  { name: 'Text', value: '#1a1d2e' },
  { name: 'Secondary', value: '#4d5568' },
  { name: 'Disabled', value: '#9ba3b5' },
  { name: 'Success', value: '#00e676' },
  { name: 'Warning', value: '#ffab00' },
  { name: 'Error', value: '#ff5252' },
];

function renderColorGrid(gridEl, colors) {
  if (!gridEl) return;
  gridEl.innerHTML = '';
  colors.forEach(c => {
    const swatch = document.createElement('div');
    swatch.className = 'color-swatch';
    swatch.innerHTML = `
      <div class="swatch-preview" style="background:${c.preview || c.value};"></div>
      <div class="swatch-info">
        <div class="swatch-name">${c.name}</div>
        <div class="swatch-value">${c.value.length > 18 ? c.value.substring(0, 16) + '…' : c.value}</div>
      </div>`;
    swatch.title = c.value;
    gridEl.appendChild(swatch);
  });
}

renderColorGrid($('color-grid-dark'), darkColors);
renderColorGrid($('color-grid-light'), lightColors);

/* ────────────────────────────────────────────────────────────
   NAV SCROLL SPY
   ────────────────────────────────────────────────────────────*/
const sections = ['demo', 'components', 'tokens', 'decorations'].map(id => ({
  id,
  el: document.getElementById(id),
  navEl: document.getElementById(`nav-${id}`),
}));

window.addEventListener('scroll', () => {
  const scrollY = window.scrollY + 120;
  sections.forEach(s => {
    if (!s.el || !s.navEl) return;
    const top = s.el.offsetTop;
    const bot = top + s.el.offsetHeight;
    if (scrollY >= top && scrollY < bot) {
      sections.forEach(x => x.navEl && x.navEl.classList.remove('active'));
      s.navEl.classList.add('active');
    }
  });
}, { passive: true });

/* ────────────────────────────────────────────────────────────
   BOOT SEQUENCE — open Terminal on start after a short delay
   ────────────────────────────────────────────────────────────*/
window.addEventListener('load', () => {
  setTimeout(() => {
    createWindow('term');
    setTimeout(() => {
      const w = createWindow('about');
      if (w) {
        w.el.style.left = '320px';
        w.el.style.top = '40px';
        w.el.style.width = '360px';
        w.el.style.height = '340px';
        // un-focus so terminal is focused
        unfocusAll();
        const termWin = state.windows.find(x => x.appId === 'term');
        if (termWin) termWin.el.classList.add('focused');
      }
    }, 120);
  }, 600);
});
