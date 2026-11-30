/* Crystal Desktop design demo.
   Behaviour mirrors plan/ui_design_spec.md. Energy rules are mirrored too:
   no polling, the clock wakes once a minute, banners use one deadline timer,
   and "Show repaints" outlines every region the real compositor would redraw. */
'use strict';

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];
const esc = s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));

/* ───────────── Icons (24px grid, stroked) ───────────── */
const P = {
  search: '<circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/>',
  wifi: '<path d="M2.5 9a14 14 0 0 1 19 0"/><path d="M5.5 12.3a9.5 9.5 0 0 1 13 0"/><path d="M8.6 15.6a5 5 0 0 1 6.8 0"/><circle cx="12" cy="19" r="1" fill="currentColor"/>',
  wifiOff: '<path d="M2.5 9a14 14 0 0 1 19 0" opacity=".35"/><path d="M5.5 12.3a9.5 9.5 0 0 1 13 0" opacity=".35"/><path d="M8.6 15.6a5 5 0 0 1 6.8 0" opacity=".35"/><path d="M4 4l16 16"/>',
  volume: '<path d="M4 9.5h3.5L12 6v12l-4.5-3.5H4z"/><path d="M15.5 9a4 4 0 0 1 0 6"/><path d="M18 6.5a7.5 7.5 0 0 1 0 11"/>',
  mute: '<path d="M4 9.5h3.5L12 6v12l-4.5-3.5H4z"/><path d="M16 10l4 4M20 10l-4 4"/>',
  battery: '<rect x="2.5" y="7.5" width="17" height="9" rx="2.5"/><path d="M21.5 10.5v3"/><rect x="4.6" y="9.6" width="10.5" height="4.8" rx="1" fill="currentColor" stroke="none"/>',
  bt: '<path d="M7 7.5l10 9-5 4.5V3l5 4.5-10 9"/>',
  moon: '<path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z"/>',
  leaf: '<path d="M5 19c0-8 5-13 14-14-1 9-6 14-14 14z"/><path d="M5 19l7-7"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4"/>',
  power: '<path d="M12 3v8"/><path d="M6.4 6.6a8 8 0 1 0 11.2 0"/>',
  gear: '<circle cx="12" cy="12" r="3"/><path d="M12 2.8l1.6 2.3 2.7-.6.6 2.7 2.3 1.6-1.3 2.4 1.3 2.4-2.3 1.6-.6 2.7-2.7-.6L12 21.2l-1.6-2.3-2.7.6-.6-2.7-2.3-1.6L6.1 12 4.8 9.6l2.3-1.6.6-2.7 2.7.6z"/>',
  terminal: '<rect x="3" y="4.5" width="18" height="15" rx="3"/><path d="M7 9.5l3 2.5-3 2.5M12.5 15h4.5"/>',
  folder: '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5h3.6l2 2.2h7.4A2.5 2.5 0 0 1 21 9.7v7.8a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5z"/>',
  file: '<path d="M6.5 3h7.5l4 4v13a1 1 0 0 1-1 1h-10.5a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z"/><path d="M14 3v4h4"/>',
  image: '<rect x="3" y="4" width="18" height="16" rx="3"/><circle cx="9" cy="10" r="1.8"/><path d="M21 16l-5-5-9 9"/>',
  note: '<rect x="5" y="3" width="14" height="18" rx="2.5"/><path d="M8.5 8h7M8.5 12h7M8.5 16h4"/>',
  tiling: '<rect x="3" y="4" width="8" height="16" rx="2"/><rect x="13" y="4" width="8" height="7" rx="2"/><rect x="13" y="13" width="8" height="7" rx="2"/>',
  floating: '<rect x="3" y="8" width="12" height="10" rx="2"/><path d="M9 8V5.5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2V12a2 2 0 0 1-2 2h-4"/>',
  x: '<path d="M6 6l12 12M18 6L6 18"/>',
  min: '<path d="M5 12h14"/>',
  max: '<rect x="5" y="5" width="14" height="14" rx="2"/>',
  bell: '<path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z"/><path d="M10 20.5a2 2 0 0 0 4 0"/>',
  home: '<path d="M4 11l8-7 8 7v9h-5v-6h-6v6H4z"/>',
  download: '<path d="M12 4v11M7 10.5l5 5 5-5M5 20h14"/>',
  trash: '<path d="M4.5 7h15M9.5 7V4.5h5V7M6.5 7l1 13h9l1-13"/>',
  chev: '<path d="M9 6l6 6-6 6"/>',
  back: '<path d="M15 6l-6 6 6 6"/>',
  appearance: '<circle cx="12" cy="12" r="8"/><path d="M12 4a8 8 0 0 1 0 16z" fill="currentColor"/>',
  monitor: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M9 20h6M12 16v4"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/>',
  keyboard: '<rect x="2.5" y="6" width="19" height="12" rx="2.5"/><path d="M6 10h.01M9.5 10h.01M13 10h.01M16.5 10h.01M7 14h10"/>',
  full: '<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
};
/* UI icons use Font Awesome Free (Solid): simple, solid, single-colour glyphs.
   Window controls keep thin Windows-style line glyphs (line()). */
const FA = {
  search: 'fa-magnifying-glass', wifi: 'fa-wifi', wifiOff: 'fa-wifi fa-off', volume: 'fa-volume-high', mute: 'fa-volume-xmark',
  battery: 'fa-battery-three-quarters', bt: 'fa-brands fa-bluetooth-b', moon: 'fa-moon', leaf: 'fa-leaf', sun: 'fa-sun',
  power: 'fa-power-off', gear: 'fa-gear', terminal: 'fa-terminal', folder: 'fa-folder', file: 'fa-file', image: 'fa-image',
  note: 'fa-file-lines', pen: 'fa-pen-to-square', x: 'fa-xmark', bell: 'fa-bell',
  home: 'fa-house', download: 'fa-download', trash: 'fa-trash-can', chev: 'fa-chevron-right', back: 'fa-chevron-left',
  monitor: 'fa-display', info: 'fa-circle-info', keyboard: 'fa-keyboard', full: 'fa-expand', plus: 'fa-plus', copy: 'fa-copy',
  appearance: 'fa-circle-half-stroke', menu: 'fa-bars', check: 'fa-check', cut: 'fa-scissors', rename: 'fa-i-cursor',
  restore: 'fa-rotate-left', zip: 'fa-file-zipper', path: 'fa-link', window: 'fa-window-restore', sort: 'fa-arrow-down-a-z',
  chip: 'fa-microchip', memory: 'fa-memory', view: 'fa-table-cells-large', list: 'fa-list', paste: 'fa-paste', star: 'fa-star', newfile: 'fa-file-circle-plus',
  newfolder: 'fa-folder-plus', eye: 'fa-eye',
  globe: 'fa-globe', access: 'fa-universal-access', drive: 'fa-hard-drive', mouse: 'fa-computer-mouse', users: 'fa-user-group',
  printer: 'fa-print', usb: 'fa-brands fa-usb', server: 'fa-server', eject: 'fa-eject', phone: 'fa-mobile-screen',
  shield: 'fa-shield-halved', clock: 'fa-clock', lang: 'fa-language', grid: 'fa-grip', update: 'fa-arrows-rotate', lock: 'fa-lock',
  headphones: 'fa-headphones', mic: 'fa-microphone', camera: 'fa-camera', location: 'fa-location-dot', volume2: 'fa-volume-low', max: 'fa-up-right-and-down-left-from-center',
};
const line = (n, cls = '') => `<svg class="i ${cls}" viewBox="0 0 24 24" aria-hidden="true">${P[n] || ''}</svg>`;
const svg = (n, cls = '') => {
  const f = FA[n];
  if (!f) return line(n, cls);
  return `<i class="i ${f.includes('fa-brands') ? '' : 'fa-solid '}${f} ${cls}" aria-hidden="true"></i>`;
};

/* ───────────── Apps and data ───────────── */
const APPS = {
  onyx:    { name: 'Onyx',    kind: 'Terminal', icon: 'terminal', c: 'var(--text)', size: [760, 470] },
  lattice: { name: 'Lattice', kind: 'Files',    icon: 'folder',   c: '#3d8bf2', size: [900, 560] },
  refract: { name: 'Refract', kind: 'Settings', icon: 'gear',     c: 'var(--text-2)', size: [880, 620] },
  beryl:   { name: 'Beryl',   kind: 'Notes',    icon: 'pen',      c: '#f0a01c', size: [640, 480] },
};
const SYS = {
  system:  { name: 'Crystal', icon: 'bell',    c: 'var(--accent)' },
  power:   { name: 'Power',   icon: 'battery', c: '#22a85a' },
  network: { name: 'Network', icon: 'wifi',    c: '#2f8ae6' },
};
const PINNED = ['onyx', 'lattice', 'refract', 'beryl'];
const appInfo = id => APPS[id] || SYS[id];
const tile = (id, cls = '') => { const a = appInfo(id); return `<span class="tile ${cls}" style="--c:${a.c}">${svg(a.icon)}</span>`; };

const RES = {
  phone: { w: 390,  h: 844,  phys: [1170, 2532], scale: 3,    label: 'Phone' },
  hd:    { w: 1280, h: 720,  phys: [1280, 720],  scale: 1,    label: '720p' },
  fhd:   { w: 1920, h: 1080, phys: [1920, 1080], scale: 1,    label: '1080p' },
  qhd:   { w: 2048, h: 1152, phys: [2560, 1440], scale: 1.25, label: '1440p' },
  uhd:   { w: 1920, h: 1080, phys: [3840, 2160], scale: 2,    label: '4K' },
};
const mb = bytes => (bytes / 1e6).toFixed(1);
const scanoutBytes = r => r.phys[0] * r.phys[1] * 4 * 2;
const glassCacheBytes = r => r.phys[0] * r.phys[1] * 4 / 16;
/* Memory ceiling: 128 MB for one 1080p screen. Half is fixed, half scales
   with total screen pixels, so bigger and extra screens raise it. */
const PX_1080 = 1920 * 1080;
const ceilingBytes = () => 64e6 + 64e6 * (R().phys[0] * R().phys[1] * S.screens) / PX_1080;
function budget() {
  const r = R(), [pw, ph] = r.phys, px = pw * ph, n = S.screens, sc = r.scale;
  const fixed = [
    ['crystal-comp code, state, damage lists', 7e6],
    ['crystal-shell code and state', 5e6],
    ['Glyph cache (two faces, bounded)', 2e6],
    ['Icon cache (bounded)', 1e6],
    ['Notification history (50, text only)', 0.1e6],
  ];
  const perScreen = [
    ['Scanout buffers (2)', px * 8],
    ['Shadow framebuffer', px * 4],
    ['Wallpaper buffer', px * 4],
    ['Glass cache (¼ scale)', glassCacheBytes(r)],
    ['Shell surfaces (taskbar, one open panel)', (pw * 64 * sc + 600 * sc * 700 * sc) * 8],
  ].map(([k, v]) => [n > 1 ? `${k} × ${n} screens` : k, v * n]);
  const items = [...fixed, ...perScreen];
  return { items, total: items.reduce((t, [, v]) => t + v, 0), ceiling: ceilingBytes() };
}
function updateBudgetReadout() {
  const b = budget();
  $('#ro-budget').textContent = `${Math.round(b.total / 1e6)} / ${Math.round(b.ceiling / 1e6)} MB`;
}

// age: days since the item was last modified.
const FS = {
  Home: [{ n: '.local', d: 1, age: 2 }, { n: 'Documents', d: 1, age: 3 }, { n: 'Downloads', d: 1, age: 0 }, { n: 'Pictures', d: 1, age: 12 }, { n: 'Projects', d: 1, age: 1 }, { n: 'notes.txt', age: 0 }, { n: 'plan.md', age: 4 }],
  '.local': [{ n: 'share', d: 1, age: 2 }], share: [],
  Documents: [{ n: 'letters', d: 1, age: 40 }, { n: 'plan.md', age: 4 }, { n: 'budget.ods', age: 20 }],
  Downloads: [{ n: 'crystal-0.1.iso', age: 0 }, { n: 'geist-font.zip', age: 9 }],
  Pictures: [{ n: 'aurora.png', age: 12 }, { n: 'dusk.png', age: 12 }, { n: 'nebula.png', age: 70 }],
  Projects: [{ n: 'lunaos', d: 1, age: 1 }, { n: 'crystal-desktop', d: 1, age: 0 }],
  letters: [], lunaos: [{ n: 'README.md', age: 30 }], 'crystal-desktop': [{ n: 'README.md', age: 0 }, { n: 'CLAUDE.md', age: 2 }],
  Desktop: [{ n: 'todo.txt', age: 1 }, { n: 'Screenshots', d: 1, age: 6 }],
  Screenshots: [{ n: 'aurora.png', age: 6 }],
  Trash: [],
};
const TEXT = {
  'notes.txt': `Crystal quick keys (Alt works as Super in this demo)

Super            Start
Super+Q          Onyx terminal
Super+E          Lattice files
Super+C          Close window
Super+V          Clipboard history
Super+F          Fullscreen
Super+J          Flip the split
Super+1…9        Go to workspace
Super+Shift+1…9  Send window to workspace
Super+Arrows     Move focus
Super+Shift+Space  Switch tiling ↔ floating
Super+A          Quick settings
Super+N          Notification centre
`,
  'plan.md': `# Crystal priorities

1. Energy. An idle desktop costs zero wakeups.
2. Memory. Every resident buffer must be needed.
3. Looks. Frosted glass, rounded corners, calm motion.

Target: the look of a 2026 desktop on a 2005 machine's budget.
`,
  'README.md': `Crystal Desktop\n\nA frosted-glass Wayland desktop for LunaOS.\n`,
  'CLAUDE.md': `Energy first, memory second, everything else third.\n`,
  'todo.txt': `- Pick a wallpaper\n- Try tiling and floating\n- Long-press a file on the phone screen\n`,
};
const ACTIONS = [
  { label: 'Use tiling layout', sub: 'Windows', icon: 'tiling', desktopOnly: true, kw: 'tiling tile layout hyprland dwindle', run: () => setLayout('tiling') },
  { label: 'Use floating windows', sub: 'Windows', icon: 'floating', desktopOnly: true, kw: 'floating float windows layout overlap', run: () => setLayout('floating') },
  { label: 'Change wallpaper', sub: 'Appearance follows it', icon: 'image', kw: 'wallpaper background dark light theme mode appearance', run: () => openSettings('wallpaper') },
  { label: 'Do not disturb', sub: 'Notifications', icon: 'moon', kw: 'focus dnd notifications quiet silence', run: () => setDnd(!S.dnd) },
  { label: 'Power saver', sub: 'Power', icon: 'leaf', kw: 'battery power saver energy', run: () => setSaver(!S.saver) },
  { label: 'Keyboard shortcuts', sub: 'Help', icon: 'keyboard', kw: 'keys hotkeys shortcuts help keyboard', run: () => openKeys() },
];
const RECENT = [
  { n: 'notes.txt', where: 'Home', icon: 'note', run: () => launch('beryl', { file: 'notes.txt' }) },
  { n: 'Projects', where: 'Home', icon: 'folder', run: () => launch('lattice', { path: ['Home', 'Projects'] }) },
  { n: 'plan.md', where: 'Documents', icon: 'file', run: () => launch('beryl', { file: 'plan.md' }) },
  { n: 'aurora.png', where: 'Pictures', icon: 'image', run: () => launch('lattice', { path: ['Home', 'Pictures'] }) },
];
const DEMO_NOTIFS = [
  ['onyx', 'Build finished', 'cargo test --workspace passed: 214 tests in 38 s'],
  ['power', 'Battery at 20%', 'About 1 h 30 min left. Power saver turns on at 15%.'],
  ['lattice', 'Copy complete', '12 photos copied to Pictures'],
  ['system', 'Update ready', 'Crystal 0.1.1 installs at the next restart'],
  ['beryl', 'Note saved', 'notes.txt saved to Home'],
  ['onyx', 'Process exited', 'crystal-comp --backend nested exited with status 0'],
  ['beryl', 'Beryl quit unexpectedly', 'Click to open it again. A crash report was saved.'],
];

/* ───────────── State ───────────── */
const S = {
  res: 'fhd', layout: 'tiling', glass: true, anim: true, damage: false,
  accent: '', wall: 'aurora', bannerMs: 5000, screens: 1,
  wallShift: 0, side: null, clip: null, places: [], pins: [...PINNED], deskSize: 'md', deskSort: 'name', deskShow: true,
  dnd: false, saver: false, wifi: true, bt: true, bright: 80, vol: 60,
  ws: 1, home: false, switcher: false, wins: [], focus: null, nextId: 1, z: 10, flip: {},
  open: null, notifs: [], unread: 0, nextN: 1, expanded: new Set(), repaints: 0, demoN: 0,
};
// Usage applet figures (sampled on the minute and when its panel opens).
const USE = { cpu: 7, used: 5.7, total: 16 };
const SAVED = ['res', 'screens', 'layout', 'glass', 'anim', 'accent', 'wall', 'bannerMs'];
function load() {
  try { const o = JSON.parse(localStorage.getItem('crystal-demo') || '{}'); for (const k of SAVED) if (k in o) S[k] = o[k]; } catch { /* storage unavailable */ }
  if (!RES[S.res]) S.res = 'fhd';
  if (![1, 2, 3].includes(S.screens)) S.screens = 1;
}
function save() {
  try { const o = {}; for (const k of SAVED) o[k] = S[k]; localStorage.setItem('crystal-demo', JSON.stringify(o)); } catch { /* storage unavailable */ }
}

/* ───────────── Stage, resolution, coordinates ───────────── */
const desk = $('#desk'), frame = $('#desk-frame'), stage = $('#stage');
let fit = 1;
const R = () => RES[S.res];
const compact = () => R().w < 640;

function sizeStage() {
  const r = R(), pad = S.res === 'phone' ? 40 : 20;
  const sw = stage.clientWidth - pad * 2, sh = stage.clientHeight - pad * 2;
  fit = Math.max(0.1, Math.min(sw / r.w, sh / r.h, S.res === 'phone' ? 1.25 : 1.5));
  frame.style.width = r.w * fit + 'px';
  frame.style.height = r.h * fit + 'px';
  desk.style.transform = `scale(${fit})`;
}
new ResizeObserver(sizeStage).observe(stage);

function setRes(v) {
  S.res = v; save();
  const r = R();
  desk.style.width = r.w + 'px'; desk.style.height = r.h + 'px';
  desk.classList.toggle('compact', compact());
  if (!compact()) desk.classList.remove('home');
  closeSwitcher();
  frame.classList.toggle('phone', v === 'phone');
  $('#res-select').value = v;
  updateBudgetReadout();
  sizeStage();
  if (S.open) closePanels();
  for (const w of S.wins) w.applied = null;
  layoutAll();
  renderTaskbar();
  syncControls();
  dmgFull();
}

function local(e) { const b = desk.getBoundingClientRect(); return { x: (e.clientX - b.left) / fit, y: (e.clientY - b.top) / fit }; }
function rectOf(el) {
  const b = desk.getBoundingClientRect(), r = el.getBoundingClientRect();
  return { x: (r.left - b.left) / fit, y: (r.top - b.top) / fit, w: r.width / fit, h: r.height / fit };
}

/* ───────────── Repaint visualiser ───────────── */
const dmgLayer = $('#damage-layer');
const timeStr = (d, sec) => d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', hourCycle: S.cfg && S.cfg.h24 === false ? 'h12' : 'h23', ...(sec ? { second: '2-digit' } : {}) });
function dmg(r) {
  if (!r) return;
  if (r instanceof Element) r = rectOf(r);
  if (r.w <= 0 || r.h <= 0) return;
  S.repaints++;
  $('#ro-repaints').textContent = S.repaints;
  $('#ro-last').textContent = '· last ' + timeStr(new Date(), true);
  if (!S.damage) return;
  const d = document.createElement('div');
  d.className = 'dmg';
  Object.assign(d.style, { left: r.x + 'px', top: r.y + 'px', width: r.w + 'px', height: r.h + 'px' });
  dmgLayer.append(d);
  setTimeout(() => d.remove(), 440);
}
const dmgFull = () => dmg({ x: 0, y: 0, w: R().w, h: R().h });

/* ───────────── Clock: one wakeup per minute ───────────── */
function tick(once) {
  const d = new Date();
  const t = timeStr(d);
  $('#clock-t').textContent = t;
  $('#clock-d').textContent = d.toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short' });
  updateBadge();
  if (S.open === 'nc') renderNCClock();
  dmg(compact() ? $('#ss-left') : $('#clock-btn'));
  if (!once) { sampleUsage(); renderUsageBtn(); if (S.open === 'usage') renderUsage(); }
  if (!once) setTimeout(tick, 60000 - d.getSeconds() * 1000 - d.getMilliseconds() + 20);
}

/* ───────────── Settings ───────────── */
function applyFx() {
  desk.classList.toggle('no-glass', !S.glass || S.saver);
  desk.classList.toggle('no-anim', !S.anim || S.saver);
  adaptGlass();
}

/* Fully adaptive look. Crystal has no light or dark mode: every colour is
   derived from the wallpaper. The compositor measures the mean luminance L
   of the glass cache (the ¼-scale blurred wallpaper) once, when it is
   rebuilt. Bright wallpapers get clear glass and dark text, dark ones get
   smoked glass and light text. Near the middle the glass gains a little
   tint so text keeps its contrast. */
const WALLS = {
  aurora: { name: 'Aurora', L: 0.84, kind: 'Gradient' }, midnight: { name: 'Midnight', L: 0.12, kind: 'Gradient' },
  dusk: { name: 'Dusk', L: 0.86, kind: 'Gradient' }, ember: { name: 'Ember', L: 0.10, kind: 'Gradient' },
  snow: { name: 'Snow', L: 0.90, kind: 'Gradient' }, nebula: { name: 'Nebula', L: 0.06, kind: 'Image' },
};
const SIDE = {
  bright: { '--text': '#15171c', '--text-2': '#4f5462', '--text-3': '#747982', '--hover': 'rgba(20,30,60,0.07)', '--press': 'rgba(20,30,60,0.12)',
    '--edge': 'rgba(20,30,60,0.11)', '--rim': 'rgba(255,255,255,0.95)', '--shade': 'rgba(20,30,60,0.06)', '--shadow': 'rgba(24,32,64,0.18)',
    '--win': '#f6f7fa', '--win-2': '#eceef3', '--accent': '#0a66e8', '--on-accent': '#ffffff', '--ok': '#1f9d55', '--warn': '#d97a00', '--err': '#d93a2f' },
  dim: { '--text': '#f2f3f6', '--text-2': '#b4b8c3', '--text-3': '#80848f', '--hover': 'rgba(255,255,255,0.09)', '--press': 'rgba(255,255,255,0.15)',
    '--edge': 'rgba(255,255,255,0.11)', '--rim': 'rgba(255,255,255,0.22)', '--shade': 'rgba(0,0,0,0.25)', '--shadow': 'rgba(0,0,0,0.45)',
    '--win': '#1c1d23', '--win-2': '#25272f', '--accent': '#4c96ff', '--on-accent': '#06142b', '--ok': '#3ad07a', '--warn': '#ffad33', '--err': '#ff5c50' },
};
const SIDE_THRESHOLD = 0.5, SIDE_HYSTERESIS = 0.05;
const lum = c => (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]) / 255;
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
function wallLuma() {
  const base = (WALLS[S.wall] || WALLS.aurora).L, v = S.wallShift / 100;
  return v < 0 ? base * (1 + v) : base + (1 - base) * v;
}
function adaptGlass() {
  const st = desk.style, L = wallLuma();
  // 1. Side, with hysteresis so the look never flickers near the middle.
  const prev = S.side || (L >= SIDE_THRESHOLD ? 'bright' : 'dim');
  const side = prev === 'bright' ? (L < SIDE_THRESHOLD - SIDE_HYSTERESIS ? 'dim' : 'bright') : (L > SIDE_THRESHOLD + SIDE_HYSTERESIS ? 'bright' : 'dim');
  S.side = side;
  // 2. k: 0 when the wallpaper is far from the middle, 1 at the middle.
  const k = side === 'bright' ? clamp((0.85 - L) / 0.35, 0, 1) : clamp((L - 0.15) / 0.35, 0, 1);
  const mix = (a, b) => a.map((x, i) => Math.round(x + (b[i] - x) * k));
  const rgba = (c, al) => `rgba(${c.join(',')},${al.toFixed(3)})`;
  const g = side === 'bright'
    ? { glass: [mix([255, 255, 255], [236, 241, 250]), 0.46 + 0.14 * k], hi: [[255, 255, 255], 0.72], strong: [[248, 249, 252], 0.86],
        win: [mix([246, 247, 250], [234, 239, 248]), 0.50 + 0.14 * k], page: [mix([250, 251, 253], [236, 241, 250]), 0.15 + 0.12 * k] }
    : { glass: [mix([28, 30, 40], [50, 53, 66]), 0.48 + 0.14 * k], hi: [mix([60, 64, 80], [80, 84, 100]), 0.55], strong: [[30, 32, 42], 0.86],
        win: [mix([26, 27, 34], [46, 48, 58]), 0.52 + 0.14 * k], page: [mix([22, 23, 29], [40, 42, 50]), 0.15 + 0.12 * k] };
  // 3. Backdrop brightness B that text sits on, and cards shaded from it.
  const over = (c, a, under) => a * lum(c) + (1 - a) * under;
  const B = over(g.page[0], g.page[1], over(g.win[0], g.win[1], L));
  const grey = v => { const x = Math.round(v * 255); return [clamp(x - 3, 0, 255), x, clamp(x + 7, 0, 255)]; };
  const cardL = side === 'bright' ? clamp(B + 0.10, 0.80, 0.97) : clamp(B + 0.06, 0.14, 0.36);
  const readL = side === 'bright' ? clamp(B + 0.14, 0.90, 0.98) : clamp(B - 0.02, 0.08, 0.20);
  const solid = !S.glass || S.saver;
  const T = { ...SIDE[side] };
  if (S.accent) { T['--accent'] = S.accent; T['--on-accent'] = '#ffffff'; }
  Object.assign(T, solid ? {
    '--glass': rgba(...g.strong), '--glass-hi': rgba(...g.strong), '--glass-strong': rgba(...g.strong),
    '--win-glass': T['--win'], '--win-read': T['--win'], '--win-page': T['--win'], '--win-panel': T['--win-2'],
  } : {
    '--glass': rgba(...g.glass), '--glass-hi': rgba(...g.hi), '--glass-strong': rgba(...g.strong),
    '--win-glass': rgba(...g.win), '--win-page': rgba(...g.page),
    '--win-panel': rgba(grey(cardL), 0.86), '--win-read': rgba(grey(readL), 0.92),
  });
  for (const [kk, v] of Object.entries(T)) st.setProperty(kk, v);
  st.colorScheme = side === 'bright' ? 'light' : 'dark';
  desk.dataset.side = side;
  desk.dataset.backdrop = B.toFixed(2);
}
function setGlass(v) { S.glass = v; applyFx(); save(); syncControls(); dmgFull(); }
function setAnim(v) { S.anim = v; applyFx(); save(); syncControls(); }
function setSaver(v) { S.saver = v; applyFx(); syncControls(); renderTaskbar(); dmgFull(); showOSD('leaf', v ? 'Power saver on' : 'Power saver off'); }
function setDnd(v) { S.dnd = v; syncControls(); renderTaskbar(); if (S.open === 'nc') renderNC(); showOSD('moon', v ? 'Do not disturb on' : 'Do not disturb off'); }
function setAccent(c) { S.accent = c; adaptGlass(); save(); syncControls(); dmgFull(); }
function setScreens(n) { S.screens = n; $('#screens-select').value = n; save(); updateBudgetReadout(); syncControls(); }
function setWall(v) { if (!WALLS[v]) v = 'aurora'; S.wall = v; desk.dataset.wall = v; $('.wallpaper', desk).className = 'wallpaper wp-' + v; adaptGlass(); save(); syncControls(); dmgFull(); }
function setLayout(m) {
  // Phones show one full-screen app at a time: floating windows are off.
  // The desktop choice is kept and returns when the screen is large enough.
  if (compact()) { syncControls(); showOSD('floating', 'Floating windows are off on phones'); return; }
  if (S.layout === m) { syncControls(); return; }
  if (m === 'floating') {
    // Windows float exactly where they were tiled, so the switch never jumps.
    for (const w of S.wins) if (!w.float && w.rect && !w.fs) { w.gx = w.rect.x; w.gy = w.rect.y; w.gw = w.rect.w; w.gh = w.rect.h; w.max = false; }
  }
  S.layout = m; desk.dataset.layout = m;
  layoutAll(); save(); syncControls(); renderTaskbar();
  showOSD(m, m === 'tiling' ? 'Tiling' : 'Floating windows');
}
const SETTERS = {
  glass: setGlass, anim: setAnim, dnd: setDnd, saver: setSaver,
  wifi: v => { S.wifi = v; if (v) S.cfg.airplane = false; renderTaskbar(); syncControls(); },
  bt: v => { S.bt = v; if (v) S.cfg.airplane = false; renderTaskbar(); syncControls(); },
};

function syncControls() {
  $$('[data-layout-radio]').forEach(i => { i.checked = i.value === S.layout; i.disabled = compact(); });
  $('#opt-glass').checked = S.glass;
  $('#opt-anim').checked = S.anim;
  $('#res-select').value = S.res;
  if (S.open === 'qs') renderQS();
  for (const w of S.wins) if (w.refresh) w.refresh();
}

/* ───────────── Window manager ───────────── */
const layersEl = $('#layers');
const layers = {};
function layer(n) {
  if (!layers[n]) {
    const l = document.createElement('div');
    l.className = 'ws-layer';
    if (n !== S.ws) l.style.display = 'none';
    layersEl.append(l);
    layers[n] = l;
  }
  return layers[n];
}
function area() {
  const r = R(), top = compact() ? 36 : 0, bottom = compact() ? 24 : 64;
  return { x: 0, y: top, w: r.w, h: r.h - top - bottom };
}
const floats = w => S.layout === 'floating' || w.float;
const focused = () => S.wins.find(w => w.id === S.focus) || null;
const visible = n => S.wins.filter(w => w.ws === n && !w.min);
function topWin(n) {
  const f = focused();
  if (f && f.ws === n && !f.min) return f;
  return visible(n).sort((a, b) => b.z - a.z)[0] || null;
}
// Round edges, not sizes, so an odd width never pushes a far edge into a gap.
const rnd = r => {
  const x = Math.round(r.x), y = Math.round(r.y);
  return { x, y, w: Math.max(1, Math.round(r.x + r.w) - x), h: Math.max(1, Math.round(r.y + r.h) - y) };
};

function dwindle(r, list, flip, G, depth) {
  if (!list.length) return;
  if (list.length === 1) { list[0].rect = rnd(r); return; }
  let horiz = r.w >= r.h;
  if (depth === 0 && flip) horiz = !horiz;
  let a, b;
  if (horiz) { const w1 = (r.w - G) / 2; a = { x: r.x, y: r.y, w: w1, h: r.h }; b = { x: r.x + w1 + G, y: r.y, w: r.w - w1 - G, h: r.h }; }
  else { const h1 = (r.h - G) / 2; a = { x: r.x, y: r.y, w: r.w, h: h1 }; b = { x: r.x, y: r.y + h1 + G, w: r.w, h: r.h - h1 - G }; }
  list[0].rect = rnd(a);
  dwindle(b, list.slice(1), flip, G, depth + 1);
}
function clampGeom(w) {
  const A = area();
  w.gw = Math.min(Math.max(w.gw, 320), A.w); w.gh = Math.min(Math.max(w.gh, 200), A.h);
  w.gx = Math.min(Math.max(w.gx, A.x - w.gw + 120), A.x + A.w - 120);
  w.gy = Math.min(Math.max(w.gy, A.y), A.y + A.h - 40);
  return { x: w.gx, y: w.gy, w: w.gw, h: w.gh };
}
function layoutWs(n) {
  const A = area(), r = R(), list = visible(n);
  if (compact()) { layoutCompact(); return; }
  {
    const G = 10;
    const tiled = list.filter(w => !floats(w) && !w.fs);
    dwindle({ x: A.x + G, y: A.y + G, w: A.w - 2 * G, h: A.h - G }, tiled, !!S.flip[n], G, 0);
    for (const w of list) {
      w.el.classList.remove('covered');
      if (w.fs) w.rect = { x: 0, y: 0, w: r.w, h: r.h };
      else if (floats(w)) w.rect = w.max ? { ...A } : clampGeom(w);
    }
  }
  for (const w of list) applyRect(w);
}
function layoutAll() {
  if (compact()) layoutCompact(); else for (const n of new Set(S.wins.map(w => w.ws))) layoutWs(n);
  settleLayers(); updateFsClass();
}
/* Phone: no workspaces. One full-screen app at a time, or the home screen. */
function compactTop() {
  const f = focused();
  if (f && !f.min) return f;
  return S.wins.filter(w => !w.min).sort((a, b) => b.z - a.z)[0] || null;
}
function layoutCompact() {
  const A = area(), r = R(), top = S.home ? null : compactTop();
  if (!top) S.home = true;
  desk.classList.toggle('home', S.home);
  for (const w of S.wins) {
    if (w.min) continue;
    w.rect = w.fs ? { x: 0, y: 0, w: r.w, h: r.h } : { x: 0, y: A.y, w: A.w, h: A.h };
    w.el.classList.toggle('covered', w !== top);
    applyRect(w);
  }
}

/* Resize borders: four edges and four corners (the compositor's border
   also reaches 8px outside the frame). */
const RESIZE_EDGES = ['n', 's', 'w', 'e', 'nw', 'ne', 'sw', 'se'];
function applyRect(w) {
  const r = w.rect, el = w.el;
  el.classList.toggle('flat', !!(w.fs || (w.max && floats(w))));
  el.classList.toggle('fullscreen', !!w.fs);
  el.classList.toggle('is-float', !!w.float);
  el.style.zIndex = w.fs ? 500 : floats(w) ? 20 + (w.z % 400) : 1;
  const old = w.applied;
  if (old && old.x === r.x && old.y === r.y && old.w === r.w && old.h === r.h) return;
  Object.assign(el.style, { left: r.x + 'px', top: r.y + 'px', width: r.w + 'px', height: r.h + 'px' });
  if (w.ws === S.ws) { if (old) dmg(old); dmg(r); }
  w.applied = { ...r };
}
function updateFsClass() { desk.classList.toggle('fs-active', S.wins.some(w => w.fs && w.ws === S.ws && !w.min)); }

function launch(app, opts = {}) {
  const a = APPS[app], A = area();
  const n = S.wins.filter(w => w.ws === S.ws).length;
  const gw = Math.min(a.size[0], A.w - 40), gh = Math.min(a.size[1], A.h - 40);
  const w = {
    id: S.nextId++, app, ws: S.ws, float: false, max: false, min: false, fs: false, z: ++S.z,
    gw, gh, gx: Math.round(A.x + (A.w - gw) / 2 + (n % 5) * 28 - 40), gy: Math.round(A.y + (A.h - gh) / 2 + (n % 5) * 28 - 40),
  };
  buildWin(w, opts);
  S.wins.push(w);
  focus(w.id);
  return w;
}
function buildWin(w, opts) {
  const a = APPS[w.app];
  const el = document.createElement('div');
  el.className = 'win opening app-' + w.app;
  el.innerHTML = `<div class="titlebar">${tile(w.app, 'sm')}<span class="title">${esc(a.name)}</span>
    <div class="wctl">
      <button class="min" type="button" aria-label="Minimize" title="Minimize">${line('min')}</button>
      <button class="max" type="button" aria-label="Maximize" title="Maximize">${line('max')}</button>
      <button class="close" type="button" aria-label="Close" title="Close (Super+C)">${line('x')}</button>
    </div></div><div class="win-body"></div>${RESIZE_EDGES.map(e => `<div class="rs" data-edge="${e}"></div>`).join('')}`;
  w.el = el; w.body = $('.win-body', el); w.titleEl = $('.title', el);
  APP_INIT[w.app](w, opts);
  layer(w.ws).append(el);
  requestAnimationFrame(() => requestAnimationFrame(() => el.classList.remove('opening')));
  el.addEventListener('pointerdown', e => onWinPointer(e, w));
  $('.min', el).onclick = () => minimize(w);
  $('.max', el).onclick = () => toggleMax(w);
  $('.close', el).onclick = () => closeWin(w);
  $('.titlebar', el).addEventListener('dblclick', e => { if (!e.target.closest('.wctl')) toggleMax(w); });
  $('.titlebar', el).addEventListener('contextmenu', e => { e.preventDefault(); e.stopPropagation(); winMenu(e, w); });
}
const setTitle = (w, t) => { w.titleEl.textContent = t; };

function focus(id) {
  const w = S.wins.find(x => x.id === id) || null;
  S.focus = w ? w.id : null;
  if (w) S.home = false;
  if (w) { if (w.min) { w.min = false; w.el.classList.remove('hidden'); } w.z = ++S.z; }
  for (const x of S.wins) x.el.classList.toggle('focused', x.id === S.focus);
  if (w) layoutWs(w.ws); else if (compact()) layoutCompact();
  updateFsClass();
  renderTaskbar();
  if (w && w.focusEl && document.activeElement !== w.focusEl) w.focusEl.focus({ preventScroll: true });
  else if (w && !w.focusEl && document.activeElement?.closest('.win') && !w.el.contains(document.activeElement)) document.activeElement.blur();
}
function focusTop() { const t = compact() ? compactTop() : topWin(S.ws); focus(t ? t.id : null); }
function minimize(w) {
  dmg(w.rect);
  w.min = true; w.el.classList.add('hidden');
  layoutWs(w.ws);
  if (S.focus === w.id) focusTop(); else renderTaskbar();
}
function closeWin(w) {
  const i = S.wins.indexOf(w);
  if (i < 0) return;
  w.onClose?.();
  S.wins.splice(i, 1);
  dmg(w.rect);
  w.el.classList.add('closing');
  setTimeout(() => w.el.remove(), S.anim && !S.saver ? 170 : 0);
  if (compact() && !S.switcher) { S.home = true; S.focus = null; } // iOS: closing an app returns home
  layoutWs(w.ws);
  if (S.focus === w.id) focusTop(); else renderTaskbar();
  updateFsClass();
}
function toggleMax(w) { if (!floats(w) || compact()) return; w.max = !w.max; layoutWs(w.ws); }
function toggleFs(w) { w.fs = !w.fs; layoutWs(w.ws); updateFsClass(); }
function toggleFloat(w) {
  if (S.layout === 'floating' || compact()) return;
  w.float = !w.float;
  if (w.float && w.rect) {
    w.gw = Math.round(Math.min(w.rect.w, area().w * 0.6)); w.gh = Math.round(Math.min(w.rect.h, area().h * 0.7));
    w.gx = Math.round(w.rect.x + (w.rect.w - w.gw) / 2); w.gy = Math.round(w.rect.y + (w.rect.h - w.gh) / 2);
  }
  w.z = ++S.z;
  layoutWs(w.ws);
  showOSD(w.float ? 'floating' : 'tiling', w.float ? 'Window floats' : 'Window tiled');
}
function moveToWs(w, n) {
  if (!w || n === w.ws || compact()) return;
  const from = w.ws;
  dmg(w.rect);
  w.ws = n; w.applied = null;
  layer(n).append(w.el);
  layoutWs(from); layoutWs(n);
  if (S.focus === w.id) focusTop(); else renderTaskbar();
  updateFsClass();
}

/* Pointer: move, resize, swap */
const snapEl = $('#snap-preview');
function showSnap(r) {
  if (!r) { snapEl.classList.remove('on'); return; }
  Object.assign(snapEl.style, { left: r.x + 'px', top: r.y + 'px', width: r.w + 'px', height: r.h + 'px' });
  snapEl.classList.add('on');
}
function snapRect(kind) {
  const A = area(), G = 8, half = (A.w - 3 * G) / 2;
  if (kind === 'max') return { ...A };
  if (kind === 'left') return rnd({ x: A.x + G, y: A.y + G, w: half, h: A.h - G });
  return rnd({ x: A.x + 2 * G + half, y: A.y + G, w: half, h: A.h - G });
}
function onWinPointer(e, w) {
  if (e.button === 1) return;
  if (w.id !== S.focus) focus(w.id);
  if (compact() || w.fs) return;
  const sup = e.altKey || e.metaKey;
  if (sup) superUsed = true;
  const onTitle = e.target.closest('.titlebar') && !e.target.closest('.wctl');
  const rs = e.target.closest('.rs');
  if (rs && floats(w) && !w.max) return startResize(e, w, rs.dataset.edge);
  if (sup && e.button === 2 && floats(w)) return startResize(e, w, 'se');
  if (e.button === 0 && (onTitle || sup)) return floats(w) ? startMove(e, w) : startSwap(e, w);
}
function drag(e, onMove, onUp) {
  e.preventDefault();
  desk.classList.add('dragging');
  const mv = ev => onMove(local(ev));
  const up = ev => {
    removeEventListener('pointermove', mv);
    removeEventListener('pointerup', up);
    desk.classList.remove('dragging');
    onUp(local(ev));
  };
  addEventListener('pointermove', mv);
  addEventListener('pointerup', up);
}
function startMove(e, w) {
  const p0 = local(e), A = area();
  let offX = p0.x - w.rect.x, offY = p0.y - w.rect.y, moved = false, snap = null;
  drag(e, p => {
    if (!moved && Math.hypot(p.x - p0.x, p.y - p0.y) < 4) return;
    if (!moved) {
      moved = true;
      if (w.max) { offX = w.gw * (offX / w.rect.w); offY = 18; w.max = false; }
    }
    w.gx = Math.round(p.x - offX); w.gy = Math.round(Math.max(A.y, p.y - offY));
    w.rect = { x: w.gx, y: w.gy, w: w.gw, h: w.gh };
    applyRect(w);
    snap = p.x <= A.x + 6 ? 'left' : p.x >= A.x + A.w - 6 ? 'right' : p.y <= A.y + 6 ? 'max' : null;
    showSnap(snap && snapRect(snap));
  }, () => {
    showSnap(null);
    if (snap === 'max') w.max = true;
    else if (snap) { const r = snapRect(snap); Object.assign(w, { gx: r.x, gy: r.y, gw: r.w, gh: r.h }); }
    if (moved) layoutWs(w.ws);
  });
}
/* Resize: the edge opposite the dragged one stays put. */
function startResize(e, w, edge) {
  const p0 = local(e), g0 = { x: w.gx, y: w.gy, w: w.gw, h: w.gh };
  drag(e, p => {
    const dx = p.x - p0.x, dy = p.y - p0.y;
    if (edge.includes('e')) w.gw = Math.max(320, Math.round(g0.w + dx));
    if (edge.includes('w')) { w.gw = Math.max(320, Math.round(g0.w - dx)); w.gx = g0.x + g0.w - w.gw; }
    if (edge.includes('s')) w.gh = Math.max(200, Math.round(g0.h + dy));
    if (edge.includes('n')) { w.gh = Math.max(200, Math.round(g0.h - dy)); w.gy = g0.y + g0.h - w.gh; }
    w.rect = { x: w.gx, y: w.gy, w: w.gw, h: w.gh };
    applyRect(w);
  }, () => layoutWs(w.ws));
}
function startSwap(e, w) {
  let target = null;
  drag(e, p => {
    target = visible(S.ws).find(o => o !== w && !floats(o) && !o.fs && p.x >= o.rect.x && p.x <= o.rect.x + o.rect.w && p.y >= o.rect.y && p.y <= o.rect.y + o.rect.h) || null;
    showSnap(target && target.rect);
  }, () => {
    showSnap(null);
    if (target) swap(w, target);
  });
}
function swap(a, b) {
  const i = S.wins.indexOf(a), j = S.wins.indexOf(b);
  [S.wins[i], S.wins[j]] = [S.wins[j], S.wins[i]];
  layoutWs(a.ws);
}
function neighbor(w, dir) {
  const c = { x: w.rect.x + w.rect.w / 2, y: w.rect.y + w.rect.h / 2 };
  let best = null, bd = Infinity;
  for (const o of visible(S.ws)) {
    if (o === w || o.el.classList.contains('covered')) continue;
    const dx = o.rect.x + o.rect.w / 2 - c.x, dy = o.rect.y + o.rect.h / 2 - c.y;
    const hz = dir === 'left' || dir === 'right';
    const ok = dir === 'left' ? dx < -1 : dir === 'right' ? dx > 1 : dir === 'up' ? dy < -1 : dy > 1;
    if (!ok) continue;
    const d = (hz ? Math.abs(dx) : Math.abs(dy)) + 2 * (hz ? Math.abs(dy) : Math.abs(dx));
    if (d < bd) { bd = d; best = o; }
  }
  return best;
}

/* ───────────── Workspaces ───────────── */
const WS_MIN = 5;
let slideTok = 0;
function goWs(n) {
  if (n === S.ws || n < 1 || n > 9 || compact()) return;
  const dir = n > S.ws ? 1 : -1, from = layer(S.ws), to = layer(n);
  S.ws = n;
  layoutWs(n);
  const tok = ++slideTok;
  if (S.anim && !S.saver) {
    for (const l of [from, to]) l.classList.remove('sliding');
    to.style.display = '';
    to.style.transform = `translateX(${dir * 100}%)`;
    void to.offsetWidth;
    for (const l of [from, to]) l.classList.add('sliding');
    to.style.transform = '';
    from.style.transform = `translateX(${-dir * 100}%)`;
    setTimeout(() => { if (tok === slideTok) settleLayers(); }, 260);
  } else settleLayers();
  focusTop();
  updateFsClass();
  const A = area(); dmg(A);
}
function settleLayers() {
  for (const [k, l] of Object.entries(layers)) {
    l.classList.remove('sliding');
    l.style.transform = '';
    l.style.display = compact() || +k === S.ws ? '' : 'none';
  }
}

/* ───────────── Taskbar ───────────── */
const wsEl = $('#ws-switch'), appsEl = $('#tb-apps'), modePill = $('#mode-pill'), trayBtn = $('#tray-btn');
const appBtns = {};
function renderTaskbar() {
  renderUsageBtn();
  const used = new Set(S.wins.map(w => w.ws));
  const count = Math.max(WS_MIN, S.ws, ...used);
  if (wsEl.children.length !== count) {
    wsEl.innerHTML = Array.from({ length: count }, (_, i) => `<button class="ws" type="button" role="tab" data-ws="${i + 1}" title="Workspace ${i + 1} (Super+${i + 1})">${i + 1}</button>`).join('');
  }
  for (const b of wsEl.children) {
    const n = +b.dataset.ws;
    b.classList.toggle('active', n === S.ws);
    b.classList.toggle('occ', used.has(n));
    b.setAttribute('aria-selected', n === S.ws);
  }
  modePill.innerHTML = svg(S.layout);
  modePill.title = S.layout === 'tiling' ? 'Tiling: click for floating (Super+Shift+Space)' : 'Floating: click for tiling (Super+Shift+Space)';

  const f = focused();
  const ids = [...S.pins, ...new Set(S.wins.map(w => w.app).filter(a => !S.pins.includes(a)))];
  for (const id of Object.keys(appBtns)) if (!ids.includes(id)) { appBtns[id].remove(); delete appBtns[id]; }
  for (const id of ids) {
    if (!appBtns[id]) {
      const b = document.createElement('button');
      b.type = 'button'; b.className = 'tb-btn tb-app'; b.dataset.app = id;
      b.title = APPS[id].name; b.setAttribute('aria-label', APPS[id].name);
      b.innerHTML = tile(id);
      appsEl.append(b); appBtns[id] = b;
    }
    appsEl.append(appBtns[id]);
    appBtns[id].classList.toggle('running', S.wins.some(w => w.app === id));
    appBtns[id].classList.toggle('focused', !!f && f.app === id && f.ws === S.ws);
  }
  const tray = `${svg(S.wifi ? 'wifi' : 'wifiOff')}${svg(+S.vol === 0 || S.cfg.mute ? 'mute' : 'volume')}${svg('battery')}`;
  trayBtn.innerHTML = `${S.dnd ? svg('moon', 'dnd-dot') : ''}${tray}<span class="pct">84%</span>`;
  $('#ss-right').innerHTML = `${S.dnd ? svg('moon') : ''}${svg(S.wifi ? 'wifi' : 'wifiOff')}${svg('battery')}`;
  updateBadge();
  dmg($('#taskbar'));
}
function updateBadge() {
  const b = $('#nc-badge');
  b.hidden = !S.unread;
  b.textContent = S.unread;
  $('#ss-time').textContent = $('#clock-t').textContent + (S.unread ? `  •${S.unread}` : '');
}
function appClick(id) {
  if (compact()) {
    const any = S.wins.filter(w => w.app === id).sort((a, b) => b.z - a.z)[0];
    if (any) focus(any.id); else launch(id);
    return;
  }
  const here = S.wins.filter(w => w.app === id && w.ws === S.ws).sort((a, b) => b.z - a.z);
  if (!here.length) {
    const any = S.wins.filter(w => w.app === id).sort((a, b) => b.z - a.z)[0];
    if (any) { goWs(any.ws); focus(any.id); } else launch(id);
    return;
  }
  const f = focused();
  if (f && f.app === id && f.ws === S.ws && !f.min) {
    if (here.length > 1) { focus(here[here.length - 1].id); return; }
    if (floats(f) && !compact()) minimize(f);
    return;
  }
  focus(here[0].id);
}

/* ───────────── Panels: start, quick settings, notification centre ───────────── */
const PANEL_BTN = { start: '#start-btn', qs: '#tray-btn', nc: '#clock-btn', usage: '#usage-btn' };
function openPanel(name) {
  if (S.open === name) { closePanels(); return; }
  closePanels();
  S.open = name;
  if (name === 'start') renderStart();
  if (name === 'qs') renderQS();
  if (name === 'usage') { sampleUsage(); renderUsage(); renderUsageBtn(); }
  if (name === 'nc') { retireBanner(true); renderNC(); S.unread = 0; updateBadge(); $('#nc-scrim').classList.add('open'); }
  const el = $('#' + name);
  el.classList.add('open');
  $(PANEL_BTN[name]).classList.add('on');
  dmg(el);
  if (name === 'start') $('#start-q').focus({ preventScroll: true });
}
function closePanels() {
  hideCtx();
  if (!S.open) return;
  const el = $('#' + S.open);
  dmg(el);
  el.classList.remove('open');
  $(PANEL_BTN[S.open]).classList.remove('on');
  S.open = null;
  $('#nc-scrim').classList.remove('open');
}

/* Start */
const startEl = $('#start');
let startItems = [], startSel = 0;
function renderStart() {
  startEl.innerHTML = `
    <label class="search" for="start-q">${svg('search')}<input id="start-q" placeholder="Search apps, settings and files" autocomplete="off" spellcheck="false" /></label>
    <div id="start-body"></div>
    <div class="start-foot">
      <div class="user"><span class="avatar">C</span>Crystal user</div>
      <button class="icon-btn" type="button" id="start-power" aria-label="Power options" title="Power">${svg('power')}</button>
    </div>`;
  const q = $('#start-q');
  q.addEventListener('input', () => renderStartBody(q.value.trim()));
  q.addEventListener('keydown', e => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!startItems.length) return;
      startSel = (startSel + (e.key === 'ArrowDown' ? 1 : -1) + startItems.length) % startItems.length;
      $$('#start-body [data-si]').forEach(b => b.classList.toggle('sel', +b.dataset.si === startSel));
    } else if (e.key === 'Enter' && startItems[startSel]) {
      e.preventDefault(); const it = startItems[startSel]; closePanels(); it.run();
    }
  });
  $('#start-power').onclick = e => powerMenu(e);
  renderStartBody('');
}
function renderStartBody(q) {
  const body = $('#start-body');
  startSel = 0;
  if (!q) {
    startItems = PINNED.map(id => ({ run: () => appClick(id) }));
    body.innerHTML = `
      <div class="sec-head">Pinned <span>${PINNED.length} apps</span></div>
      <div class="app-grid">${PINNED.map((id, i) => `<button class="app-cell" type="button" data-si="${i}">${tile(id, 'lg')}<span>${APPS[id].name}</span></button>`).join('')}</div>
      <div class="sec-head" style="margin-top:4px">Recent</div>
      <div class="recent">${RECENT.map((f, i) => `<button class="row-btn" type="button" data-ri="${i}"><span class="ficon">${svg(f.icon)}</span><span class="meta"><b>${esc(f.n)}</b><small>${esc(f.where)}</small></span></button>`).join('')}</div>`;
  } else {
    const ql = q.toLowerCase();
    const apps = Object.entries(APPS).filter(([, a]) => (a.name + ' ' + a.kind).toLowerCase().includes(ql))
      .map(([id, a]) => ({ html: `${tile(id)}<span class="meta"><b>${a.name}</b><small>App · ${a.kind}</small></span>`, run: () => appClick(id) }));
    const acts = ACTIONS.filter(a => !(a.desktopOnly && compact()) && (a.label + ' ' + a.kw).toLowerCase().includes(ql))
      .map(a => ({ html: `<span class="ficon">${svg(a.icon)}</span><span class="meta"><b>${a.label}</b><small>${a.sub}</small></span>`, run: a.run }));
    const files = RECENT.filter(f => f.n.toLowerCase().includes(ql))
      .map(f => ({ html: `<span class="ficon">${svg(f.icon)}</span><span class="meta"><b>${esc(f.n)}</b><small>File · ${esc(f.where)}</small></span>`, run: f.run }));
    startItems = [...apps, ...acts, ...files];
    body.innerHTML = startItems.length
      ? `<div class="results">${startItems.map((it, i) => `<button class="row-btn ${i === 0 ? 'sel' : ''}" type="button" data-si="${i}">${it.html}</button>`).join('')}</div>`
      : `<div class="empty-note">Nothing matches “${esc(q)}”.</div>`;
  }
}
startEl.addEventListener('click', e => {
  const b = e.target.closest('[data-si],[data-ri]');
  if (!b) return;
  const it = b.dataset.si !== undefined ? startItems[+b.dataset.si] : RECENT[+b.dataset.ri];
  closePanels(); it.run();
});

/* Quick settings */
const qsEl = $('#qs');
function layoutRadio(prefix) {
  return `<div class="layout-radio" role="radiogroup" aria-label="Window layout">
    <label><input type="radio" name="layout-${prefix}" id="layout-${prefix}-tiling" value="tiling" data-layout-radio ${S.layout === 'tiling' ? 'checked' : ''} />
      <span class="card"><span class="mini"><i style="left:4px;top:4px;width:30px;height:34px"></i><i style="left:38px;top:4px;width:30px;height:15px"></i><i style="left:38px;top:23px;width:30px;height:15px"></i></span>Tiling</span></label>
    <label><input type="radio" name="layout-${prefix}" id="layout-${prefix}-floating" value="floating" data-layout-radio ${S.layout === 'floating' ? 'checked' : ''} />
      <span class="card"><span class="mini"><i style="left:8px;top:6px;width:38px;height:24px"></i><i style="left:26px;top:13px;width:38px;height:24px"></i></span>Floating</span></label>
  </div>`;
}
function qtile(key, icon, label, sub, on) {
  return `<button class="qtile" type="button" data-q="${key}" aria-pressed="${on}"><span class="ic">${svg(icon)}</span><span class="meta"><b>${label}</b><small>${sub}</small></span></button>`;
}
/* Usage applet. Crystal samples once a minute and when the panel opens; the
   demo invents plausible figures from the open windows. */
function sampleUsage() {
  const n = S.wins ? S.wins.length : 0;
  USE.cpu = Math.min(95, 3 + n * 2 + Math.round(Math.random() * 4));
  USE.used = +(4.4 + n * 0.3 + Math.random() * 0.3).toFixed(1);
}
function useApps() {
  const per = { onyx: ['Onyx', 'terminal', 12], lattice: ['Lattice', 'folder', 16], refract: ['Refract', 'gear', 12], beryl: ['Beryl', 'pen', 10] };
  const rows = [['Firefox', 'globe', 1240, 4], ['Crystal', 'crystal', 52, 1]];
  for (const w of (S.wins || [])) { const p = per[w.app]; if (p && !rows.some(r => r[0] === p[0])) rows.push([p[0], p[1], p[2], 0]); }
  return rows.sort((a, b) => b[2] - a[2]).slice(0, 6);
}
const sizeText = mb => mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${mb} MB`;
function renderUsageBtn() {
  const b = $('#usage-btn'); if (!b) return;
  b.innerHTML = `${svg('chip')}<span class="pct">${USE.cpu}%</span>${svg('memory')}<span class="pct">${USE.used} GB</span>`;
  dmg(b);
}
function renderUsage() {
  const meter = (ic, name, val, frac, note) => `<div class="use-meter"><div class="head">${svg(ic)}<b>${name}</b><span>${val}</span></div><div class="use-bar"><i style="width:${Math.round(frac * 100)}%"></i></div><div class="use-note">${note}</div></div>`;
  const crystal = '<svg class="crystal" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"><polygon class="f1" points="12,1.5 4.5,7 12,9"/><polygon class="f2" points="12,1.5 19.5,7 12,9"/><polygon class="f3" points="4.5,7 12,9 12,18 4.5,16.5"/><polygon class="f4" points="19.5,7 12,9 12,18 19.5,16.5"/><polygon class="f5" points="4.5,16.5 12,18 12,22.5"/><polygon class="f6" points="19.5,16.5 12,18 12,22.5"/></svg>';
  $('#usage').innerHTML = meter('chip', 'CPU', `${USE.cpu}%`, USE.cpu / 100, 'Average since the last update')
    + meter('memory', 'Memory', `${USE.used} GB`, USE.used / USE.total, `${USE.used} GB of ${USE.total} GB in use`)
    + '<div class="use-head">Apps<span>CPU · Memory</span></div>'
    + useApps().map(([n, ic, mb, cpu]) => `<div class="use-app">${ic === 'crystal' ? crystal : svg(ic)}<span class="n">${n}</span><span class="v">${cpu}%</span><span class="v">${sizeText(mb)}</span></div>`).join('')
    + '<div class="use-note">Updates every minute and when opened</div>';
  dmg($('#usage'));
}

function renderQS() {
  qsEl.innerHTML = `
    <div class="qs-tiles">
      ${qtile('wifi', S.wifi ? 'wifi' : 'wifiOff', 'Wi-Fi', S.wifi ? 'crystal-home' : 'Off', S.wifi)}
      ${qtile('bt', 'bt', 'Bluetooth', S.bt ? 'On' : 'Off', S.bt)}
      ${qtile('dnd', 'moon', 'Do not disturb', S.dnd ? 'Banners muted' : 'Off', S.dnd)}
      ${qtile('saver', 'leaf', 'Power saver', S.saver ? 'No blur or motion' : 'Off', S.saver)}
    </div>
    <div class="slider-row">${svg('sun')}<input type="range" id="qs-bright" aria-label="Brightness" min="5" max="100" value="${S.bright}" /></div>
    <div class="slider-row">${svg(+S.vol === 0 ? 'mute' : 'volume')}<input type="range" id="qs-vol" aria-label="Volume" min="0" max="100" value="${S.vol}" /></div>
    ${S.bt ? `<div class="qs-foot"><span class="batt">${svg('headphones')} Studio Headphones</span><span class="batt">72%</span></div>` : ''}
    ${compact() ? '' : `<div class="qs-label">Window layout</div>${layoutRadio('qs')}`}
    <div class="qs-foot">
      <span class="batt">${svg('battery')} 84% · about 6 h 10 min left</span>
      <span style="display:flex">
        <button class="icon-btn" type="button" id="qs-settings" aria-label="Open Refract settings" title="Settings">${svg('gear')}</button>
        <button class="icon-btn" type="button" id="qs-power" aria-label="Power options" title="Power">${svg('power')}</button>
      </span>
    </div>`;
}
qsEl.addEventListener('click', e => {
  const t = e.target.closest('[data-q]');
  if (t) {
    const k = t.dataset.q;
    if (k === 'wifi') { S.wifi = !S.wifi; renderQS(); renderTaskbar(); }
    else if (k === 'bt') { S.bt = !S.bt; renderQS(); }
    else if (k === 'dnd') setDnd(!S.dnd);
    else if (k === 'saver') setSaver(!S.saver);
    if (k === 'wifi' || k === 'bt') { if (S.wifi || S.bt) S.cfg.airplane = false; for (const w of S.wins) if (w.refresh) w.refresh(); }
    dmg(qsEl);
    return;
  }
  if (e.target.closest('#qs-settings')) { closePanels(); openSettings('desktop'); }
  if (e.target.closest('#qs-power')) powerMenu(e);
});
qsEl.addEventListener('input', e => {
  if (e.target.id === 'qs-bright') S.bright = +e.target.value;
  if (e.target.id === 'qs-vol') { const was = +S.vol === 0; S.vol = +e.target.value; if (was !== (S.vol === 0)) renderTaskbar(); }
});

/* Notifications */
const slot = $('#banner-slot'), ncEl = $('#nc');
let banner = null, bannerTimer = 0;
function ago(t) {
  const s = Math.round((Date.now() - t) / 1000);
  if (s < 60) return 'now';
  if (s < 3600) return Math.floor(s / 60) + ' min ago';
  return Math.floor(s / 3600) + ' h ago';
}
function notify(app, title, body, t = Date.now(), quiet = false) {
  if (S.cfg && S.cfg.appNotif && S.cfg.appNotif[app] === false) return null; // app turned off in Refract
  const n = { id: S.nextN++, app, title, body, t };
  S.notifs.unshift(n);
  if (S.notifs.length > 50) S.notifs.length = 50; // bounded history
  if (quiet) return n;
  if (S.open === 'nc') { renderNC(); return n; }
  S.unread++; updateBadge();
  if (!S.dnd) showBanner(n);
  return n;
}
function nHTML(n, when) {
  return `${tile(n.app, 'lg')}<div><div class="n-head"><span class="app">${esc(appInfo(n.app).name)}</span><time>${when}</time></div>
    <div class="n-title">${esc(n.title)}</div><div class="n-body">${esc(n.body)}</div></div>`;
}
function showBanner(n) {
  if (banner) retireBanner(true);
  const el = document.createElement('div');
  el.className = 'banner glass';
  el.setAttribute('role', 'status');
  el.innerHTML = nHTML(n, 'now') + `<button class="n-x" type="button" aria-label="Dismiss">${svg('x')}</button>`;
  slot.append(el);
  banner = { el, n };
  dmg(el);
  arm();
  el.addEventListener('mouseenter', () => clearTimeout(bannerTimer));
  el.addEventListener('mouseleave', arm);
  $('.n-x', el).addEventListener('click', ev => { ev.stopPropagation(); retireBanner(); });
  el.addEventListener('pointerdown', ev => {
    if (ev.target.closest('.n-x')) return;
    // The banner does not follow the pointer; the lift plays on release.
    const y0 = ev.clientY; let dy = 0;
    const mv = e2 => { dy = Math.min(0, (e2.clientY - y0) / fit); };
    const up = () => {
      removeEventListener('pointermove', mv); removeEventListener('pointerup', up);
      if (dy < -24) retireBanner();
      else if (dy > -4) openFromNotif(n);
    };
    addEventListener('pointermove', mv); addEventListener('pointerup', up);
  });
}
function arm() { clearTimeout(bannerTimer); bannerTimer = setTimeout(() => retireBanner(), S.bannerMs); }
function retireBanner(instant) {
  if (!banner) return;
  clearTimeout(bannerTimer);
  const { el } = banner;
  banner = null;
  dmg(el);
  if (instant || !S.anim || S.saver) { el.remove(); return; }
  el.classList.add('leaving');
  setTimeout(() => el.remove(), 230);
}
function openFromNotif(n) {
  S.notifs = S.notifs.filter(x => x !== n);
  S.unread = Math.max(0, S.unread - 1); updateBadge();
  if (banner && banner.n === n) retireBanner();
  closePanels();
  if (APPS[n.app]) appClick(n.app);
  else openSettings(n.app === 'power' ? 'power' : 'notifications');
}
function sendDemoNotif() {
  const [app, title, body] = DEMO_NOTIFS[S.demoN++ % DEMO_NOTIFS.length];
  notify(app, title, body);
}
function renderNCClock() {
  const d = new Date(), t = $('#nc-time'), dt = $('#nc-date');
  if (!t) return;
  t.textContent = timeStr(d);
  dt.textContent = d.toLocaleDateString([], { weekday: 'long', day: 'numeric', month: 'long' });
}
function renderNC() {
  ncEl.innerHTML = `
    <div class="nc-clock"><div class="big" id="nc-time"></div><div class="date" id="nc-date"></div></div>
    <div class="nc-bar">
      <button class="pill-btn" type="button" id="nc-dnd" aria-pressed="${S.dnd}">${svg('moon')} Do not disturb</button>
      ${S.notifs.length ? '<button class="pill-btn" type="button" id="nc-clear">Clear all</button>' : ''}
    </div>
    <div class="nc-list">${groupsHTML()}</div>`;
  renderNCClock();
}
function groupsHTML() {
  if (!S.notifs.length) return `<div class="nc-empty">${svg('bell')}<div>No notifications</div></div>`;
  const groups = new Map();
  for (const n of S.notifs) { if (!groups.has(n.app)) groups.set(n.app, []); groups.get(n.app).push(n); }
  const card = n => `<div class="card-n" data-n="${n.id}">${nHTML(n, ago(n.t))}<button class="n-x" type="button" data-dismiss="${n.id}" aria-label="Dismiss">${svg('x')}</button></div>`;
  let h = '';
  for (const [app, list] of groups) {
    const name = esc(appInfo(app).name);
    if (list.length === 1) h += `<div class="group">${card(list[0])}</div>`;
    else if (S.expanded.has(app)) {
      h += `<div class="group"><div class="group-head"><span>${name}</span><span><button type="button" data-collapse="${app}">Show less</button><button type="button" data-clear-app="${app}">Clear</button></span></div>${list.map(card).join('')}</div>`;
    } else {
      h += `<div class="group"><div class="stack" data-expand="${app}" role="button" tabindex="0" aria-label="Show ${list.length} notifications from ${name}">${card(list[0])}<span class="ghost g1"></span>${list.length > 2 ? '<span class="ghost g2"></span>' : ''}</div><div class="more">${list.length - 1} more from ${name}</div></div>`;
    }
  }
  return h;
}
ncEl.addEventListener('click', e => {
  const t = e.target;
  const dis = t.closest('[data-dismiss]');
  if (dis) { S.notifs = S.notifs.filter(n => n.id !== +dis.dataset.dismiss); renderNC(); dmg(ncEl); return; }
  if (t.closest('#nc-dnd')) { setDnd(!S.dnd); return; }
  if (t.closest('#nc-clear')) { S.notifs = []; S.expanded.clear(); renderNC(); dmg(ncEl); return; }
  const col = t.closest('[data-collapse]');
  if (col) { S.expanded.delete(col.dataset.collapse); renderNC(); dmg(ncEl); return; }
  const clr = t.closest('[data-clear-app]');
  if (clr) { S.notifs = S.notifs.filter(n => n.app !== clr.dataset.clearApp); S.expanded.delete(clr.dataset.clearApp); renderNC(); dmg(ncEl); return; }
  const ex = t.closest('[data-expand]');
  if (ex) { S.expanded.add(ex.dataset.expand); renderNC(); dmg(ncEl); return; }
  const c = t.closest('[data-n]');
  if (c) { const n = S.notifs.find(x => x.id === +c.dataset.n); if (n) openFromNotif(n); }
});
ncEl.addEventListener('keydown', e => {
  const ex = e.target.closest('[data-expand]');
  if (ex && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); S.expanded.add(ex.dataset.expand); renderNC(); }
});

/* ───────────── Menus: desktop context menus and phone action sheets ─────────────
   One menu model drives both. A spec is { title, sub, icon, strip, items }.
   Items: { label, icon, k, danger, disabled, checked, run, sub: [items] } or '-'.
   Desktop: a Windows 11-style menu with an icon strip and flyout submenus.
   Phone: an iOS-style action sheet from the bottom, opened by long-press. */
const ctxEl = $('#ctx');
const ctx2El = Object.assign(document.createElement('div'), { id: 'ctx2', className: 'pop ctx glass' });
ctx2El.setAttribute('role', 'menu');
desk.append(ctx2El);
const sheetScrim = Object.assign(document.createElement('div'), { className: 'sheet-scrim' });
const sheetEl = Object.assign(document.createElement('div'), { className: 'sheet' });
sheetEl.setAttribute('role', 'dialog');
desk.append(sheetScrim, sheetEl);
let ctxSpec = null, ctx2Items = [], sheetItems = [], sheetStack = [], sheetBack = null;
const normSpec = spec => Array.isArray(spec) ? { items: spec } : spec;
/* Rows for a menu. Items the quick-action strip already offers are left out
   (one control per action), and stray dividers are collapsed. */
function visibleRows(items, hasStrip) {
  const rows = [];
  items.forEach((it, i) => {
    if (hasStrip && it.inStrip) return;
    if (it === '-' && (!rows.length || rows[rows.length - 1][0] === '-')) return;
    rows.push([it, i]);
  });
  while (rows.length && rows[rows.length - 1][0] === '-') rows.pop();
  return rows;
}
function menuRows(items, hasStrip = false) {
  return visibleRows(items, hasStrip).map(([it, i]) => it === '-' ? '<hr />'
    : `<button type="button" role="menuitem" data-i="${i}" class="${it.danger ? 'danger' : ''} ${it.disabled ? 'disabled' : ''}" ${it.disabled ? 'aria-disabled="true"' : ''}>`
      + `${it.checked ? svg('check') : it.icon ? svg(it.icon) : '<span class="ico-gap"></span>'}<span class="lbl">${esc(it.label)}</span>`
      + `${it.sub ? svg('chev', 'sub-chev') : it.k ? `<span class="k">${it.k}</span>` : ''}</button>`).join('');
}
function showMenu(e, spec) {
  spec = normSpec(spec);
  if (compact()) showSheet(spec); else showCtx(e, spec);
}
function showCtx(e, spec) {
  ctxSpec = normSpec(spec);
  hideSub();
  ctxEl.innerHTML = (ctxSpec.strip ? `<div class="ctx-strip">${ctxSpec.strip.map((b, i) => `<button type="button" data-s="${i}" ${b.disabled ? 'aria-disabled="true" class="disabled"' : ''} title="${esc(b.label)}${b.k ? ` (${b.k})` : ''}" aria-label="${esc(b.label)}">${svg(b.icon)}</button>`).join('')}</div><hr />` : '')
    + menuRows(ctxSpec.items, !!ctxSpec.strip);
  const p = local(e), r = R();
  ctxEl.style.left = '0px'; ctxEl.style.top = '0px';
  const w = ctxEl.offsetWidth, h = ctxEl.offsetHeight;
  ctxEl.style.left = Math.max(8, Math.min(p.x, r.w - w - 8)) + 'px';
  ctxEl.style.top = Math.max(8, Math.min(p.y, r.h - h - 8)) + 'px';
  ctxEl.classList.add('open');
  dmg(ctxEl);
}
function openSub(btn, it) {
  ctx2Items = it.sub;
  ctx2El.innerHTML = menuRows(it.sub);
  const b = rectOf(btn), m = rectOf(ctxEl), r = R();
  const w = ctx2El.offsetWidth, h = ctx2El.offsetHeight;
  let x = m.x + m.w - 4;
  if (x + w > r.w - 8) x = m.x - w + 4;
  ctx2El.style.left = x + 'px';
  ctx2El.style.top = Math.max(8, Math.min(b.y - 6, r.h - h - 8)) + 'px';
  $$('[data-i]', ctxEl).forEach(x2 => x2.classList.toggle('sub-open', x2 === btn));
  ctx2El.classList.add('open');
  dmg(ctx2El);
}
function hideSub() {
  if (ctx2El.classList.contains('open')) { dmg(ctx2El); ctx2El.classList.remove('open'); }
  $$('.sub-open', ctxEl).forEach(x => x.classList.remove('sub-open'));
}
function hideCtx() {
  hideSub();
  if (ctxEl.classList.contains('open')) { dmg(ctxEl); ctxEl.classList.remove('open'); }
  hideSheet();
}
function runItem(it) { if (!it || it === '-' || it.disabled) return; hideCtx(); closePanels(); if (it.run) it.run(); }
ctxEl.addEventListener('mouseover', e => {
  const b = e.target.closest('[data-i]');
  if (!b) return;
  const it = ctxSpec.items[+b.dataset.i];
  if (it.sub && !it.disabled) openSub(b, it); else hideSub();
});
ctxEl.addEventListener('click', e => {
  const s2 = e.target.closest('[data-s]');
  if (s2) return runItem(ctxSpec.strip[+s2.dataset.s]);
  const b = e.target.closest('[data-i]');
  if (!b) return;
  const it = ctxSpec.items[+b.dataset.i];
  if (it.sub) { if (!it.disabled) openSub(b, it); return; }
  runItem(it);
});
ctx2El.addEventListener('click', e => { const b = e.target.closest('[data-i]'); if (b) runItem(ctx2Items[+b.dataset.i]); });

/* Phone action sheet */
function showSheet(spec) {
  ctxSpec = spec; sheetStack = [];
  renderSheet(spec.items, null);
  sheetScrim.classList.add('open'); sheetEl.classList.add('open');
  dmgFull();
}
function renderSheet(items, back, direction) {
  sheetItems = items;
  sheetBack = back;
  const groups = [[]];
  // The sheet's quick-action row already offers these, so skip their rows (iOS keeps sheets short).
  visibleRows(items, !!ctxSpec.strip && !back).forEach(([it, i]) => { if (it === '-') groups.push([]); else groups[groups.length - 1].push([it, i]); });
  const head = ctxSpec.title && !back ? `<div class="sheet-head">${ctxSpec.icon ? `<span class="tile">${svg(ctxSpec.icon)}</span>` : ''}<div><b>${esc(ctxSpec.title)}</b>${ctxSpec.sub ? `<small>${esc(ctxSpec.sub)}</small>` : ''}</div></div>` : '';
  const strip = ctxSpec.strip && !back ? `<div class="sheet-strip">${ctxSpec.strip.map((b, i) => `<button type="button" data-s="${i}" ${b.disabled ? 'aria-disabled="true"' : ''}>${svg(b.icon)}<span>${esc(b.label)}</span></button>`).join('')}</div>` : '';
  const backRow = back ? `<div class="sheet-group"><button type="button" class="sheet-row back" data-back>${svg('back')}<span class="lbl">${esc(back)}</span></button></div>` : '';
  const rows = groups.filter(g => g.length).map(g => `<div class="sheet-group">${g.map(([it, i]) =>
    `<button type="button" class="sheet-row ${it.danger ? 'danger' : ''} ${it.disabled ? 'disabled' : ''}" data-i="${i}" ${it.disabled ? 'aria-disabled="true"' : ''}><span class="lbl">${esc(it.label)}</span><span class="r">${it.checked ? svg('check') : it.sub ? svg('chev') : it.icon ? svg(it.icon) : ''}</span></button>`).join('')}</div>`).join('');
  sheetEl.innerHTML = `<div class="sheet-card glass">${head}${strip}${backRow}${rows}</div><button type="button" class="sheet-cancel glass" data-cancel>Cancel</button>`;
  if (direction) $('.sheet-card', sheetEl).classList.add(`sheet-${direction}`);
}
function hideSheet() {
  if (!sheetEl.classList.contains('open')) return;
  sheetEl.classList.remove('open'); sheetScrim.classList.remove('open'); dmgFull();
}
sheetScrim.addEventListener('click', hideSheet);
sheetEl.addEventListener('click', e => {
  const t = e.target;
  if (t.closest('[data-cancel]')) return hideSheet();
  if (t.closest('[data-back]')) {
    const prev = sheetStack.pop();
    renderSheet(prev.items, prev.back, 'pop');
    if (e.detail === 0) $(`[data-i="${prev.index}"]`, sheetEl)?.focus();
    return;
  }
  const s2 = t.closest('[data-s]');
  if (s2) return runItem(ctxSpec.strip[+s2.dataset.s]);
  const b = t.closest('[data-i]');
  if (!b) return;
  const it = sheetItems[+b.dataset.i];
  if (it.sub) {
    if (it.disabled) return;
    sheetStack.push({ items: sheetItems, back: sheetBack, index: +b.dataset.i });
    renderSheet(it.sub, it.label, 'push');
    if (e.detail === 0) $('[data-back]', sheetEl)?.focus();
    return;
  }
  runItem(it);
});

/* Keyboard navigation is local to the open menu and leaves Super shortcuts alone. */
document.addEventListener('keydown', e => {
  if (e.altKey || e.metaKey || e.ctrlKey) return;
  const compactMenu = sheetEl.classList.contains('open');
  if (!compactMenu && !ctxEl.classList.contains('open')) return;
  const flyout = ctx2El.classList.contains('open');
  const active = document.activeElement;
  const panel = compactMenu ? sheetEl : flyout && !ctxEl.contains(active) ? ctx2El : ctxEl;
  const buttons = $$('button:not([aria-disabled="true"])', panel);
  const current = buttons.indexOf(active);
  const key = e.key;
  if (key === 'Escape') hideCtx();
  else if (['ArrowDown', 'ArrowUp', 'Tab', 'Home', 'End'].includes(key)) {
    const forward = key === 'ArrowDown' || (key === 'Tab' && !e.shiftKey);
    const index = key === 'Home' ? 0 : key === 'End' ? buttons.length - 1
      : forward ? (current + 1) % buttons.length : current <= 0 ? buttons.length - 1 : current - 1;
    buttons[index]?.focus();
  } else if (key === 'ArrowLeft' || key === 'Backspace') {
    if (compactMenu) $('[data-back]', sheetEl)?.click();
    else if (flyout) {
      const parent = $('.sub-open', ctxEl);
      hideSub();
      parent?.focus();
    }
  } else if (key === 'ArrowRight' || key === 'Enter' || key === ' ') {
    if (current >= 0) {
      const b = buttons[current];
      const item = (compactMenu ? sheetItems : panel === ctxEl ? ctxSpec.items : ctx2Items)[+b.dataset.i];
      if (!compactMenu && panel === ctxEl && item?.sub) {
        openSub(b, item);
        $('button:not([aria-disabled="true"])', ctx2El)?.focus();
      } else if (key !== 'ArrowRight' || item?.sub) b.click();
    }
  } else return;
  e.preventDefault();
  e.stopPropagation();
}, true);

/* Phone: long-press anywhere opens the menu for what is under the finger. */
let lpTimer = 0, lpFired = false;
desk.addEventListener('pointerdown', e => {
  if (!compact() || e.button !== 0) return;
  lpFired = false;
  if (e.target.closest('.sheet, .sheet-scrim, .home-ind, .switcher, input, textarea, .start-btn')) return;
  const x0 = e.clientX, y0 = e.clientY, target = e.target;
  clearTimeout(lpTimer);
  lpTimer = setTimeout(() => {
    lpFired = true;
    target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: x0, clientY: y0 }));
  }, 480);
  const cancel = ev => {
    if (ev.type === 'pointermove' && Math.hypot(ev.clientX - x0, ev.clientY - y0) <= 8) return;
    clearTimeout(lpTimer);
    removeEventListener('pointermove', cancel); removeEventListener('pointerup', cancel);
    removeEventListener('pointercancel', cancel);
  };
  addEventListener('pointermove', cancel); addEventListener('pointerup', cancel);
  addEventListener('pointercancel', cancel);
});
desk.addEventListener('click', e => { if (lpFired && e.detail > 0) { lpFired = false; e.stopPropagation(); e.preventDefault(); } }, true);

/* ───────────── Files: shared operations for Lattice and the desktop ───────────── */
const KIND = { txt: 'Text document', md: 'Markdown document', png: 'PNG image', jpg: 'JPEG image', iso: 'Disc image file', zip: 'Compressed folder', ods: 'Spreadsheet' };
const kindOf = n => KIND[(n.split('.').pop() || '').toLowerCase()] || 'File';
const fileIcon = n => /\.(png|jpe?g)$/i.test(n) ? 'image' : /\.(txt|md)$/i.test(n) ? 'note' : /\.zip$/i.test(n) ? 'zip' : 'file';
const ageText = a => !a ? 'Today' : a === 1 ? 'Yesterday' : `${a} days ago`;
/* XDG user directories in Home draw their glyph on the folder (Lattice
   reads ~/.config/user-dirs.dirs and shows only those that exist). */
const USER_DIR_EMBLEMS = { Desktop: 'monitor', Documents: 'file', Downloads: 'download', Pictures: 'image' };
const PLACES = [['Home', 'home'], ['Desktop', 'monitor'], ['Documents', 'file'], ['Downloads', 'download'], ['Pictures', 'image'], ['Trash', 'trash']];
function uniqName(list, name) {
  if (!list.some(f => f.n === name)) return name;
  const m = name.match(/^(.*?)(\.[^.]+)?$/), base = m[1], ext = m[2] || '';
  let k = 2; while (list.some(f => f.n === `${base} (${k})${ext}`)) k++;
  return `${base} (${k})${ext}`;
}
function filesChanged() {
  for (const w of S.wins) if (w.app === 'lattice' && w.refresh) w.refresh();
  renderDeskIcons();
}
const FILES = {
  list: folder => (FS[folder] = FS[folder] || []),
  add(folder, f) { this.list(folder).push(f); if (f.d && !FS[f.n]) FS[f.n] = []; filesChanged(); return f; },
  newFolder(folder) { return this.add(folder, { n: uniqName(this.list(folder), 'New folder'), d: 1, age: 0 }); },
  newFile(folder) { const n = uniqName(this.list(folder), 'New text file.txt'); if (TEXT[n] === undefined) TEXT[n] = ''; return this.add(folder, { n, age: 0 }); },
  clip(folder, f, op) { S.clip = { op, f, from: folder }; showOSD(op === 'cut' ? 'cut' : 'copy', `${op === 'cut' ? 'Cut' : 'Copied'} ${f.n}`); filesChanged(); },
  paste(folder) {
    const c = S.clip; if (!c) return;
    const list = this.list(folder);
    if (c.op === 'cut') {
      const src = this.list(c.from), i = src.indexOf(c.f);
      if (i >= 0) src.splice(i, 1);
      c.f.n = uniqName(list, c.f.n); list.push(c.f); S.clip = null;
    } else list.push({ ...c.f, n: uniqName(list, c.f.n), age: 0 });
    filesChanged();
  },
  zip(folder, f) { const list = this.list(folder); list.push({ n: uniqName(list, f.n.replace(/\.[^.]+$/, '') + '.zip'), age: 0 }); filesChanged(); showOSD('zip', 'Compressed to ZIP'); },
  trash(folder, f) {
    const list = this.list(folder), i = list.indexOf(f);
    if (i < 0) return;
    list.splice(i, 1);
    if (folder !== 'Trash') { f.from = folder; FS.Trash.push(f); }
    if (S.clip && S.clip.f === f) S.clip = null;
    filesChanged();
  },
  restore(f) { const i = FS.Trash.indexOf(f); if (i < 0) return; FS.Trash.splice(i, 1); this.list(f.from || 'Home').push(f); filesChanged(); },
  emptyTrash() { FS.Trash.length = 0; filesChanged(); },
  rename(folder, f, name) {
    name = name.trim();
    if (!name || name === f.n) return;
    if (this.list(folder).some(x => x !== f && x.n === name)) { showOSD('file', `“${name}” already exists here`); return; }
    if (f.d) FS[name] = FS[f.n] || [];
    if (TEXT[f.n] !== undefined && TEXT[name] === undefined) TEXT[name] = TEXT[f.n];
    const pi = S.places.indexOf(f.n); if (pi >= 0) S.places[pi] = name;
    f.n = name; f.age = 0;
    filesChanged();
  },
  path: (folder, f) => `~/${folder && folder !== 'Home' ? folder + '/' : ''}${f ? f.n : ''}`,
};
function togglePlace(n) { const i = S.places.indexOf(n); if (i >= 0) S.places.splice(i, 1); else S.places.push(n); filesChanged(); }
function startRename(btn, name, commit) {
  const span = btn && $('.fname', btn);
  if (!span) return;
  const inp = document.createElement('input');
  inp.className = 'rename'; inp.value = name; inp.setAttribute('aria-label', 'New name'); inp.spellcheck = false;
  span.replaceWith(inp);
  inp.focus();
  const dot = name.lastIndexOf('.');
  inp.setSelectionRange(0, dot > 0 ? dot : name.length);
  let done = false;
  const fin = ok => { if (done) return; done = true; if (ok) commit(inp.value); filesChanged(); };
  inp.addEventListener('keydown', e => { e.stopPropagation(); if (e.key === 'Enter') fin(true); if (e.key === 'Escape') fin(false); });
  inp.addEventListener('blur', () => fin(true));
  for (const ev of ['click', 'dblclick', 'pointerdown', 'contextmenu']) inp.addEventListener(ev, e => e.stopPropagation());
}
function fileMenu(folder, f, h) {
  if (folder === 'Trash') return {
    title: f.n, sub: `In Trash · from ${f.from || 'Home'}`, icon: f.d ? 'folder' : fileIcon(f.n),
    items: [{ label: 'Restore', icon: 'restore', run: () => FILES.restore(f) }, '-',
      { label: 'Delete forever', icon: 'trash', danger: true, run: () => FILES.trash('Trash', f) }, '-',
      { label: 'Properties', icon: 'info', k: 'Alt+Enter', run: () => showProps('Trash', f) }],
  };
  const openWith = f.d
    ? [{ label: 'Lattice', icon: 'folder', run: h.open }, { label: 'Onyx terminal', icon: 'terminal', run: () => launch('onyx') }]
    : [{ label: 'Beryl', icon: 'pen', run: () => launch('beryl', { file: f.n }) }, { label: 'Onyx (as text)', icon: 'terminal', run: () => launch('onyx') }];
  return {
    title: f.n, sub: f.d ? 'File folder' : kindOf(f.n), icon: f.d ? 'folder' : fileIcon(f.n),
    strip: [
      { icon: 'cut', label: 'Cut', k: 'Ctrl+X', run: () => FILES.clip(folder, f, 'cut') },
      { icon: 'copy', label: 'Copy', k: 'Ctrl+C', run: () => FILES.clip(folder, f, 'copy') },
      { icon: 'rename', label: 'Rename', k: 'F2', run: h.rename },
      { icon: 'trash', label: 'Delete', k: 'Del', run: () => FILES.trash(folder, f) },
    ],
    items: [
      { label: 'Open', icon: f.d ? 'folder' : fileIcon(f.n), k: 'Enter', run: h.open },
      ...(h.newWindow ? [{ label: 'Open in new window', icon: 'window', run: h.newWindow }] : []),
      ...(h.newTab ? [{ label: 'Open in new tab', icon: 'plus', run: h.newTab }] : []),
      { label: 'Open with', icon: 'window', sub: openWith },
      '-',
      { label: 'Cut', icon: 'cut', k: 'Ctrl+X', inStrip: true, run: () => FILES.clip(folder, f, 'cut') },
      { label: 'Copy', icon: 'copy', k: 'Ctrl+C', inStrip: true, run: () => FILES.clip(folder, f, 'copy') },
      { label: 'Rename', icon: 'rename', k: 'F2', inStrip: true, run: h.rename },
      '-',
      { label: 'Compress to ZIP', icon: 'zip', run: () => FILES.zip(folder, f) },
      { label: 'Copy path', icon: 'path', k: 'Ctrl+⇧+C', run: () => showOSD('path', `Copied ${FILES.path(folder, f)}`) },
      ...(f.d ? [{ label: S.places.includes(f.n) ? 'Remove from Places' : 'Add to Places', icon: 'star', run: () => togglePlace(f.n) }] : []),
      '-',
      { label: 'Move to Trash', icon: 'trash', k: 'Del', danger: true, inStrip: true, run: () => FILES.trash(folder, f) },
      '-',
      { label: 'Properties', icon: 'info', k: 'Alt+Enter', run: () => showProps(folder, f) },
    ],
  };
}
function folderMenu(folder, h) {
  return {
    title: folder, sub: `${FILES.list(folder).length} items`, icon: folder === 'Trash' ? 'trash' : 'folder',
    items: [
      { label: 'View', icon: 'view', sub: [
        { label: 'Grid', icon: 'view', checked: h.view === 'grid', run: () => h.setView('grid') },
        { label: 'List', icon: 'list', checked: h.view === 'list', run: () => h.setView('list') },
        '-',
        { label: 'Show hidden files', icon: 'eye', k: 'Ctrl+H', checked: h.showHidden, run: h.toggleHidden }] },
      { label: 'Sort by', icon: 'sort', sub: [
        { label: 'Name', checked: h.sort === 'name', run: () => h.setSort('name') },
        { label: 'Date modified', checked: h.sort === 'date', run: () => h.setSort('date') }] },
      '-',
      ...(folder === 'Trash' ? [] : [{ label: 'New', icon: 'plus', sub: [
        { label: 'Folder', icon: 'newfolder', k: 'Ctrl+⇧+N', run: h.newFolder },
        { label: 'Text file', icon: 'newfile', run: h.newFile }] }]),
      { label: S.clip ? `Paste “${S.clip.f.n}”` : 'Paste', icon: 'paste', k: 'Ctrl+V', disabled: !S.clip || folder === 'Trash', run: () => FILES.paste(folder) },
      '-',
      ...(folder === 'Trash' ? [{ label: 'Empty Trash', icon: 'trash', danger: true, disabled: !FS.Trash.length, run: () => FILES.emptyTrash() }, '-'] : []),
      { label: 'Open terminal here', icon: 'terminal', run: () => launch('onyx') },
      { label: 'Properties', icon: 'info', k: 'Alt+Enter', run: () => showProps(null, { n: folder, d: 1 }) },
    ],
  };
}

/* Properties card */
const propsEl = Object.assign(document.createElement('div'), { className: 'pop props glass' });
propsEl.setAttribute('role', 'dialog'); propsEl.setAttribute('aria-label', 'Properties');
desk.append(propsEl);
function toggleHiddenFiles() { S.cfg.showHidden = !S.cfg.showHidden; save(); filesChanged(); }
function showProps(folder, f) {
  const items = f.d ? (FS[f.n] || []) : null;
  const size = f.d ? `${items.filter(x => !x.d).length} files, ${items.filter(x => x.d).length} folders`
    : `${(([...f.n].reduce((a, c) => a + c.charCodeAt(0), 0) % 900) / 10 + 1.2).toFixed(1)} KB`;
  const rows = [['Type', f.d ? 'File folder' : kindOf(f.n)], ['Location', FILES.path(folder, null)], [f.d ? 'Contains' : 'Size', size], ['Modified', ageText(f.age || 0)]];
  if (folder === 'Trash') rows.push(['Original location', FILES.path(f.from || 'Home', null)]);
  propsEl.innerHTML = `<div class="props-head"><span class="tile lg" style="--c:${f.d ? 'var(--accent)' : 'var(--text-2)'}">${svg(f.d ? 'folder' : fileIcon(f.n))}</span><div><b>${esc(f.n)}</b><small>${esc(rows[0][1])}</small></div></div>
    <div class="panel">${rows.map(([k, v]) => `<div class="prow"><div class="meta"><span class="lbl">${k}</span></div><span class="val">${esc(v)}</span></div>`).join('')}
      <div class="prow"><div class="meta"><span class="lbl">Show hidden files</span></div><button class="sw" type="button" role="switch" aria-checked="${!!S.cfg.showHidden}" aria-label="Show hidden files" data-props-hidden></button></div>
    </div>
    <div class="props-foot"><button class="chip-btn" type="button" data-props-close>Close</button></div>`;
  propsEl.classList.add('open');
  dmg(propsEl);
  $('[data-props-close]', propsEl).focus({ preventScroll: true });
}
function hideProps() { if (propsEl.classList.contains('open')) { dmg(propsEl); propsEl.classList.remove('open'); } }
propsEl.addEventListener('click', e => {
  if (e.target.closest('[data-props-close]')) hideProps();
  const sw = e.target.closest('[data-props-hidden]');
  if (sw) { toggleHiddenFiles(); sw.setAttribute('aria-checked', String(!!S.cfg.showHidden)); dmg(propsEl); }
});

function deskMenu(e) {
  const setDesk = (k, v) => { S[k] = v; renderDeskIcons(); dmgFull(); };
  const newOnDesk = kind => { const f = kind === 'folder' ? FILES.newFolder('Desktop') : FILES.newFile('Desktop'); renameDesk(f); };
  showMenu(e, {
    title: 'Desktop', sub: `${WALLS[S.wall].name} wallpaper`, icon: 'monitor',
    items: [
      { label: 'View', icon: 'view', sub: [
        { label: 'Large icons', checked: S.deskSize === 'lg', run: () => setDesk('deskSize', 'lg') },
        { label: 'Medium icons', checked: S.deskSize === 'md', run: () => setDesk('deskSize', 'md') },
        { label: 'Small icons', checked: S.deskSize === 'sm', run: () => setDesk('deskSize', 'sm') },
        '-',
        { label: 'Show desktop icons', checked: S.deskShow, run: () => setDesk('deskShow', !S.deskShow) },
        { label: 'Snap to grid', checked: S.cfg.deskSnap, run: () => { S.cfg.deskSnap = !S.cfg.deskSnap; save(); } },
        { label: 'Show hidden files', icon: 'eye', k: 'Ctrl+H', checked: !!S.cfg.showHidden, run: toggleHiddenFiles }] },
      { label: 'Sort by', icon: 'sort', sub: [
        { label: 'Name', checked: S.deskSort === 'name', run: () => setDesk('deskSort', 'name') },
        { label: 'Date modified', checked: S.deskSort === 'date', run: () => setDesk('deskSort', 'date') }] },
      '-',
      { label: 'New', icon: 'plus', sub: [
        { label: 'Folder', icon: 'newfolder', run: () => newOnDesk('folder') },
        { label: 'Text file', icon: 'newfile', run: () => newOnDesk('file') }] },
      { label: S.clip ? `Paste “${S.clip.f.n}”` : 'Paste', icon: 'paste', k: 'Ctrl+V', disabled: !S.clip, run: () => FILES.paste('Desktop') },
      '-',
      { label: 'Open terminal', icon: 'terminal', k: 'Super+Q', run: () => launch('onyx') },
      { label: 'Open files', icon: 'folder', k: 'Super+E', run: () => launch('lattice') },
      ...(compact() ? [] : [S.layout === 'tiling'
        ? { label: 'Switch to floating', icon: 'floating', k: 'Super+⇧+Space', run: () => setLayout('floating') }
        : { label: 'Switch to tiling', icon: 'tiling', k: 'Super+⇧+Space', run: () => setLayout('tiling') }]),
      '-',
      { label: 'Change wallpaper', icon: 'image', run: () => openSettings('wallpaper') },
      { label: 'Display settings', icon: 'monitor', run: () => openSettings('display') },
      { label: 'Personalize', icon: 'gear', run: () => openSettings('appearance') },
    ],
  });
}
function winMenu(e, w) {
  const items = [];
  if (S.layout === 'tiling' && !compact()) items.push({ label: w.float ? 'Tile window' : 'Float window', icon: w.float ? 'tiling' : 'floating', run: () => toggleFloat(w) });
  if (floats(w) && !compact()) items.push({ label: w.max ? 'Restore' : 'Maximize', icon: 'max', run: () => toggleMax(w) });
  items.push({ label: w.fs ? 'Leave fullscreen' : 'Fullscreen', icon: 'full', k: 'Super+F', run: () => toggleFs(w) });
  items.push('-');
  for (let n = 1; n <= 4; n++) if (n !== w.ws) items.push({ label: `Move to workspace ${n}`, k: `Super+⇧+${n}`, run: () => moveToWs(w, n) });
  items.push('-', { label: 'Close', icon: 'x', k: 'Super+C', danger: true, run: () => closeWin(w) });
  showMenu(e, { title: w.titleEl.textContent, icon: APPS[w.app].icon, items });
}
function powerMenu(e) {
  const demo = label => () => showOSD('power', `${label} is not part of the demo`);
  showMenu(e, { title: 'Power', icon: 'power', items: [
    { label: 'Lock', run: demo('Lock') }, { label: 'Sleep', run: demo('Sleep') },
    '-', { label: 'Log out', run: demo('Log out') }, { label: 'Restart', run: demo('Restart') }, { label: 'Shut down', icon: 'power', danger: true, run: demo('Shut down') },
  ] });
}
/* Level OSD for the volume and brightness keys (plan/ui_design_spec.md,
   "Level OSD"): 5% steps, raising unmutes, one 1.5s deadline. */
const levelEl = $('#level-osd');
let levelTimer = 0;
function showLevel(icon, frac, text) {
  levelEl.innerHTML = svg(icon) + (frac === null ? '' : `<div class="use-bar"><i style="width:${Math.round(frac * 100)}%"></i></div>`) + `<span>${esc(text)}</span>`;
  levelEl.classList.add('on');
  dmg(levelEl);
  clearTimeout(levelTimer);
  levelTimer = setTimeout(() => { dmg(levelEl); levelEl.classList.remove('on'); }, 1500);
}
function mediaKey(key) {
  const step = (v, up, min) => up ? (v >= 100 ? v : Math.min(100, (Math.floor(v / 5) + 1) * 5)) : Math.max(min, Math.floor((Math.min(v, 100) - 1) / 5) * 5);
  if (key === 'AudioVolumeMute') S.cfg.mute = !S.cfg.mute;
  else if (key === 'AudioVolumeUp') { S.vol = step(+S.vol, true, 0); S.cfg.mute = false; }
  else if (key === 'AudioVolumeDown') S.vol = step(+S.vol, false, 0);
  else if (key === 'BrightnessUp' || key === 'BrightnessDown') {
    S.bright = step(+S.bright, key === 'BrightnessUp', 5);
    showLevel('sun', S.bright / 100, `${S.bright}%`);
    syncControls();
    return;
  } else return;
  const muted = S.cfg.mute;
  showLevel(muted || +S.vol === 0 ? 'mute' : +S.vol < 34 ? 'volume2' : 'volume', muted ? 0 : S.vol / 100, muted ? 'Muted' : `${S.vol}%`);
  renderTaskbar();
  syncControls();
}
document.addEventListener('keydown', e => {
  if (['AudioVolumeUp', 'AudioVolumeDown', 'AudioVolumeMute', 'BrightnessUp', 'BrightnessDown'].includes(e.key)) {
    e.preventDefault();
    mediaKey(e.key);
  }
});

const osdEl = $('#osd');
let osdTimer = 0;
function showOSD(icon, text) {
  osdEl.innerHTML = svg(icon) + esc(text);
  osdEl.classList.add('on');
  dmg(osdEl);
  clearTimeout(osdTimer);
  osdTimer = setTimeout(() => { dmg(osdEl); osdEl.classList.remove('on'); }, 1100);
}

/* ───────────── Apps ───────────── */
const APP_INIT = {};

APP_INIT.onyx = (w, opts) => {
  w.body.innerHTML = `<div class="term"><div class="out"></div><div class="inrow"><span class="p">~ ❯</span><input aria-label="Terminal input" spellcheck="false" autocomplete="off" /></div></div>`;
  const term = $('.term', w.body), out = $('.out', w.body), input = $('input', w.body);
  w.focusEl = input;
  setTitle(w, 'Onyx — ~');
  const hist = []; let hi = 0;
  const print = html => { out.insertAdjacentHTML('beforeend', `<div class="line">${html}</div>`); term.scrollTop = term.scrollHeight; };
  const info = () => {
    const r = R(), b = budget();
    const logo = ['    ▄    ', '   ███   ', '  █████  ', '  █████  ', '   ███   ', '    ▀    '];
    const rows = [
      ['os', 'LunaOS'], ['desktop', 'Crystal 0.1 (design build)'], ['look', `adaptive · ${WALLS[S.wall].name}`],
      ['screen', `${r.phys[0]}×${r.phys[1]} @${r.scale}x`], ['memory', `${Math.round(b.total / 1e6)} of ${Math.round(b.ceiling / 1e6)} MB`], ['idle', '0 wakeups/s'],
    ];
    rows.forEach(([k, v], i) => print(`<span class="p">${logo[i] || '         '}</span>  <span class="ok">${k.padEnd(10)}</span>${esc(v)}`));
  };
  const CMDS = {
    help: () => print('<span class="dim">crystal-info  free  ls  layout [tiling|floating]  ws N  wall NAME  notify TEXT  date  clear  exit</span>'),
    'crystal-info': info,
    free: () => {
      const b = budget();
      b.items.forEach(([k, v]) => print(`${esc(k.padEnd(48))}<span class="ok">${mb(v).padStart(6)} MB</span>`));
      print(`${'Estimate'.padEnd(48)}<span class="ok">${mb(b.total).padStart(6)} MB</span>`);
      print(`${'Ceiling'.padEnd(48)}<span class="dim">${mb(b.ceiling).padStart(6)} MB</span>`);
    },
    ls: () => print(FS.Home.map(f => f.d ? `<span class="p">${f.n}/</span>` : esc(f.n)).join('  ')),
    layout: a => { if (a === 'tiling' || a === 'floating') setLayout(a); print(`layout: ${S.layout}`); },
    ws: a => { const n = +a; if (n >= 1 && n <= 9) goWs(n); else print('<span class="warn">usage: ws 1-9</span>'); },
    wall: a => { if (WALLS[a]) setWall(a); print(`wallpaper: ${S.wall} (${Object.keys(WALLS).join(', ')})`); },
    notify: (...t) => { notify('onyx', 'Message from Onyx', t.join(' ') || 'Hello from the terminal'); },
    date: () => print(esc(new Date().toString())),
    clear: () => { out.innerHTML = ''; },
    exit: () => closeWin(w),
  };
  const run = line => {
    print(`<span class="p">~ ❯</span> ${esc(line)}`);
    const [c, ...args] = line.split(/\s+/);
    if (!c) return;
    if (CMDS[c]) CMDS[c](...args); else print(`<span class="warn">onyx: command not found: ${esc(c)}</span>`);
    dmg(w.body);
  };
  input.addEventListener('keydown', e => {
    if (e.altKey || e.metaKey) return;
    if (e.key === 'Enter') { const v = input.value.trim(); input.value = ''; if (v) { hist.push(v); hi = hist.length; } run(v); }
    else if (e.key === 'ArrowUp' && hi > 0) { e.preventDefault(); input.value = hist[--hi]; }
    else if (e.key === 'ArrowDown') { e.preventDefault(); hi = Math.min(hist.length, hi + 1); input.value = hist[hi] || ''; }
  });
  term.addEventListener('click', () => { if (!getSelection().toString()) input.focus({ preventScroll: true }); });
  print('<span class="dim">Onyx 0.1. Type</span> help <span class="dim">for commands.</span>');
  if (opts.intro) run('crystal-info');
};

APP_INIT.lattice = (w, opts) => {
  w.path = opts.path || ['Home'];
  w.tabs = [w.path]; w.activeTab = 0;
  const selectTab = i => { w.activeTab = i; w.path = w.tabs[i]; w.sel = null; render(); };
  const newTab = (path = w.path) => { if (w.tabs.length < 32) { w.tabs.push([...path]); selectTab(w.tabs.length - 1); } };
  const closeTab = i => {
    if (w.tabs.length === 1) return;
    w.tabs.splice(i, 1);
    selectTab(Math.min(w.activeTab - Number(i < w.activeTab), w.tabs.length - 1));
  };
  w.sel = null; w.view = 'grid'; w.sort = 'name';
  w.collapsed = new Set();
  const here = () => w.path[w.path.length - 1];
  // One view, two sub-groups like Windows 11: folders, then files (never split by extension).
  const kindGroups = items => {
    const cmp = w.sort === 'date' ? (a, b) => (a.age || 0) - (b.age || 0) || a.n.localeCompare(b.n) : (a, b) => a.n.localeCompare(b.n);
    return [['Folders', items.filter(f => f.d).sort(cmp)], ['Files', items.filter(f => !f.d).sort(cmp)]].filter(([, g]) => g.length);
  };
  const render = () => {
    if (!FS[here()]) w.path = ['Home'];
    w.tabs[w.activeTab] = w.path;
    const all = FS[here()] || [];
    const items = (S.cfg.showHidden || here() === 'Trash') ? all : all.filter(f => !f.n.startsWith('.'));
    setTitle(w, `Lattice — ${here()}`);
    const places = [...PLACES, ...S.places.filter(n => FS[n]).map(n => [n, 'star'])];
    w.body.innerHTML = `${w.tabs.length > 1 ? `<nav class="lat-tabs" aria-label="Tabs">
      ${w.tabs.map((path, i) => `<div class="lat-tab ${i === w.activeTab ? 'on' : ''}">
        <button type="button" data-lat-tab="${i}">${esc(path[path.length - 1])}</button>
        <button type="button" data-lat-close="${i}" aria-label="Close tab">${svg('x')}</button>
      </div>`).join('')}
      <button type="button" data-lat-new aria-label="New tab">${svg('plus')}</button>
    </nav>` : ''}<div class="lat ${w.drawer ? 'drawer-open' : ''}">
      <nav class="lat-side" aria-label="Places"><div class="head">Places</div>
        ${places.map(([n, ic]) => `<button class="nav-item ${here() === n ? 'on' : ''}" type="button" data-place="${esc(n)}">${svg(ic)}${esc(n)}</button>`).join('')}
        <div class="head">Devices</div>
        <button class="nav-item" type="button" data-volume="usb">${svg('usb')}PHOTOS</button>
        <div class="head">Network</div>
        <button class="nav-item" type="button" data-volume="server">${svg('plus')}Connect to server…</button>
      </nav>
      <div class="lat-scrim" data-drawer-close></div>
      <div class="lat-main">
        <div class="lat-top"><button class="icon-btn lat-menu" type="button" data-drawer aria-label="Show places" aria-expanded="${!!w.drawer}">${svg('menu')}</button><div class="crumbs">${w.path.map((p, i) => `${i ? svg('chev') : ''}<button type="button" data-crumb="${i}">${esc(p)}</button>`).join('')}</div>
          <button class="icon-btn" type="button" data-newfolder aria-label="New folder" title="New folder">${svg('plus')}</button></div>
        <div class="lat-grid view-${w.view}" role="listbox" aria-label="${esc(here())}">
          ${items.length ? `<section class="fgroup">${kindGroups(items).map(([label, g]) => {
            const open = !w.collapsed.has(label);
            return `<div class="sub"><button class="sub-head" type="button" data-sub="${esc(label)}" aria-expanded="${open}">${svg('chev')}<b>${esc(label)}</b><span>(${g.length})</span><em class="rule"></em></button>
              ${open ? `<div class="fgrid">${g.map(f => { const i = all.indexOf(f), cut = S.clip && S.clip.op === 'cut' && S.clip.f === f;
                const emb = f.d && here() === 'Home' && USER_DIR_EMBLEMS[f.n];
                return `<button class="fitem ${w.sel === i ? 'sel' : ''} ${cut ? 'is-cut' : ''}" type="button" data-fi="${i}"><span class="big ${f.d ? 'folder' : ''}">${svg(f.d ? 'folder' : fileIcon(f.n))}${emb ? `<span class="emb">${svg(emb)}</span>` : ''}</span><span class="fname">${esc(f.n)}</span><span class="fmeta">${ageText(f.age || 0)}</span><span class="fmeta">${f.d ? 'File folder' : kindOf(f.n)}</span></button>`; }).join('')}</div>` : ''}</div>`;
          }).join('')}</section>`
            : `<div class="nc-empty lat-empty">${here() === 'Trash' ? svg('trash') + '<div>Trash is empty</div>' : svg('folder') + '<div>This folder is empty</div>'}</div>`}
        </div>
      </div></div>`;
    dmg(w.body);
  };
  w.refresh = () => { const g = $('.lat-grid', w.body), sc = g ? g.scrollTop : 0; render(); const g2 = $('.lat-grid', w.body); if (g2) g2.scrollTop = sc; };
  const openItem = f => {
    if (f.d) { if (!FS[f.n]) FS[f.n] = []; w.path = [...w.path, f.n]; w.sel = null; render(); }
    else if (TEXT[f.n] !== undefined || /\.(txt|md)$/.test(f.n)) launch('beryl', { file: f.n });
    else showOSD('file', `No app opens ${f.n} in the demo`);
  };
  const btnFor = f => $(`[data-fi="${FILES.list(here()).indexOf(f)}"]`, w.body);
  const rename = f => startRename(btnFor(f), f.n, v => FILES.rename(here(), f, v));
  const handlers = f => ({
    open: () => openItem(f), rename: () => rename(f),
    newWindow: f.d ? () => launch('lattice', { path: [...w.path, f.n] }) : null,
    newTab: f.d ? () => newTab([...w.path, f.n]) : null,
  });
  const newAndRename = kind => { const f = kind === 'folder' ? FILES.newFolder(here()) : FILES.newFile(here()); w.sel = FILES.list(here()).indexOf(f); rename(f); };
  const bgHandlers = () => ({
    view: w.view, sort: w.sort, showHidden: !!S.cfg.showHidden,
    setView: v => { w.view = v; render(); }, setSort: v => { w.sort = v; render(); },
    toggleHidden: toggleHiddenFiles,
    newFolder: () => newAndRename('folder'), newFile: () => newAndRename('file'),
  });
  w.body.addEventListener('click', e => {
    const t = e.target;
    const tab = t.closest('[data-lat-tab]'), close = t.closest('[data-lat-close]');
    if (tab) return selectTab(+tab.dataset.latTab);
    if (close) return closeTab(+close.dataset.latClose);
    if (t.closest('[data-lat-new]')) return newTab();
    const pl = t.closest('[data-place]');
    if (pl) { w.path = pl.dataset.place === 'Home' ? ['Home'] : ['Home', pl.dataset.place]; w.sel = null; w.drawer = false; return render(); }
    const vol = t.closest('[data-volume]');
    if (vol) return showOSD('info', vol.dataset.volume === 'usb' ? 'Drives mount through UDisks2 in the real Lattice' : 'sftp://, smb://, dav://, and ftp:// shares are not part of the demo');
    // Phone: the Places sidebar is a drawer.
    const setDrawer = open => { w.drawer = open; const root = $('.lat', w.body); root.classList.toggle('drawer-open', open); $('[data-drawer]', w.body).setAttribute('aria-expanded', open); dmg(w.body); };
    if (t.closest('[data-drawer]')) return setDrawer(!w.drawer);
    if (t.closest('[data-drawer-close]')) return setDrawer(false);
    const cr = t.closest('[data-crumb]');
    if (cr) { w.path = w.path.slice(0, +cr.dataset.crumb + 1); w.sel = null; return render(); }
    if (t.closest('[data-newfolder]')) return newAndRename('folder');
    const sub = t.closest('[data-sub]');
    if (sub) { const k = sub.dataset.sub; if (w.collapsed.has(k)) w.collapsed.delete(k); else w.collapsed.add(k); return render(); }
    const fi = t.closest('[data-fi]');
    w.sel = fi ? +fi.dataset.fi : null;
    $$('.fitem', w.body).forEach(b => b.classList.toggle('sel', +b.dataset.fi === w.sel));
    // Phone: a tap opens, as on iOS.
    if (fi && compact()) openItem(FILES.list(here())[+fi.dataset.fi]);
  });
  // Phone: swipe right from the window's left edge to open the drawer.
  w.body.addEventListener('pointerdown', e => {
    if (!compact() || w.drawer || !e.target.closest('.lat-main')) return;
    const x0 = local(e).x;
    if (x0 > (w.rect?.x || 0) + 20) return;
    const mv = ev => { if (local(ev).x - x0 > 40) { up(); $('[data-drawer]', w.body).click(); } };
    const up = () => { removeEventListener('pointermove', mv); removeEventListener('pointerup', up); };
    addEventListener('pointermove', mv); addEventListener('pointerup', up);
  });
  w.body.addEventListener('auxclick', e => {
    if (e.button !== 1) return;
    const fi = e.target.closest('[data-fi]');
    const f = fi && FILES.list(here())[+fi.dataset.fi];
    if (f?.d && here() !== 'Trash') { e.preventDefault(); handlers(f).newTab(); }
  });
  w.body.addEventListener('dblclick', e => {
    const fi = e.target.closest('[data-fi]');
    if (fi && !compact()) openItem(FILES.list(here())[+fi.dataset.fi]);
  });
  w.body.addEventListener('keydown', e => {
    if (e.target.matches('input, textarea')) return;
    const list = FILES.list(here()), f = w.sel != null ? list[w.sel] : null, ctrl = e.ctrlKey, k = e.key.toLowerCase();
    let done = true;
    if (ctrl && k === 't') newTab();
    else if (ctrl && k === 'w' && w.tabs.length > 1) closeTab(w.activeTab);
    else if (ctrl && k === 'h') toggleHiddenFiles();
    else if (e.key === 'F2' && f) rename(f);
    else if (e.key === 'Delete' && f) FILES.trash(here(), f);
    else if (e.key === 'Enter' && e.altKey) showProps(f ? here() : null, f || { n: here(), d: 1 });
    else if (e.key === 'Enter' && f) openItem(f);
    else if (ctrl && e.shiftKey && k === 'n') newAndRename('folder');
    else if (ctrl && e.shiftKey && k === 'c' && f) showOSD('path', `Copied ${FILES.path(here(), f)}`);
    else if (ctrl && k === 'c' && f) FILES.clip(here(), f, 'copy');
    else if (ctrl && k === 'x' && f) FILES.clip(here(), f, 'cut');
    else if (ctrl && k === 'v') FILES.paste(here());
    else done = false;
    if (done) { e.preventDefault(); e.stopPropagation(); }
  });
  w.body.addEventListener('contextmenu', e => {
    e.preventDefault(); e.stopPropagation();
    if (e.target.closest('.lat-side, .lat-top')) {
      const pl = e.target.closest('[data-place]');
      if (!pl) return;
      const n = pl.dataset.place, path = n === 'Home' ? ['Home'] : ['Home', n];
      showMenu(e, { title: n, sub: 'Place', icon: 'folder', items: [
        { label: 'Open', icon: 'folder', run: () => { w.path = path; w.drawer = false; render(); } },
        { label: 'Open in new window', icon: 'window', run: () => launch('lattice', { path }) },
        ...(S.places.includes(n) ? ['-', { label: 'Remove from Places', icon: 'star', run: () => togglePlace(n) }] : []),
        ...(n === 'Trash' ? ['-', { label: 'Empty Trash', icon: 'trash', danger: true, disabled: !FS.Trash.length, run: () => FILES.emptyTrash() }] : []),
        '-', { label: 'Properties', icon: 'info', run: () => showProps(null, { n, d: 1 }) }] });
      return;
    }
    const fi = e.target.closest('[data-fi]');
    if (fi) {
      w.sel = +fi.dataset.fi;
      $$('.fitem', w.body).forEach(b => b.classList.toggle('sel', +b.dataset.fi === w.sel));
      const f = FILES.list(here())[w.sel];
      showMenu(e, fileMenu(here(), f, handlers(f)));
    } else showMenu(e, folderMenu(here(), bgHandlers()));
  });
  render();
};

APP_INIT.beryl = (w, opts) => {
  let file = opts.file || 'notes.txt';
  let saveTimer;
  w.body.innerHTML = '<textarea class="beryl" spellcheck="false"></textarea>';
  const ta = $('textarea', w.body);
  function load(name) {
    file = name;
    ta.value = TEXT[file] ?? '';
    ta.setAttribute('aria-label', file);
    setTitle(w, `${file} — Beryl`);
  }
  function save() {
    clearTimeout(saveTimer);
    saveTimer = undefined;
    TEXT[file] = ta.value;
  }
  function armSave() {
    clearTimeout(saveTimer);
    saveTimer = setTimeout(save, 1000);
  }
  ta.addEventListener('input', armSave);
  ta.addEventListener('keydown', e => {
    if (saveTimer !== undefined) armSave();
    if (!e.ctrlKey || e.altKey || e.metaKey) return;
    if (e.key.toLowerCase() === 's') {
      e.preventDefault();
      save();
      notify('beryl', 'Note saved', file);
    } else if (e.key.toLowerCase() === 'o') {
      e.preventDefault();
      const name = prompt('Open note', '');
      if (name) { save(); load(name); }
    }
  });
  w.onClose = save;
  w.focusEl = ta;
  load(file);
};

/* Refract: macOS System Settings layout. Sidebar with search, account card and
   coloured category icons; content with back/forward, page title, inset
   grouped rows and footnotes under each group. */
const PAGES = [
  ['wifi', 'Wi-Fi', 'wifi', '#2f8ae6', '', 'wireless internet network wlan'],
  ['bluetooth', 'Bluetooth', 'bt', '#2f7cf0', '', 'devices headphones keyboard pair'],
  ['network', 'Network', 'globe', '#16a072', '', 'internet ethernet vpn airplane metered ip'],
  '-',
  ['notifications', 'Notifications', 'bell', '#e5483e', '', 'banner do not disturb focus history apps'],
  ['sound', 'Sound', 'volume', '#d9407a', '', 'audio volume speakers headphones microphone mute alert'],
  '-',
  ['appearance', 'Appearance', 'appearance', 'var(--text)', '', 'adaptive theme dark light accent colour glass blur motion animation'],
  ['windows', 'Desktop & Windows', 'tiling', 'var(--text)', '', 'tiling floating layout hyprland workspaces gaps snap'],
  ['wallpaper', 'Wallpaper', 'image', '#17a2e6', '', 'dark background aurora midnight dusk ember snow nebula'],
  ['display', 'Displays', 'monitor', '#2f7cf0', '', 'resolution scale brightness night light refresh screens memory'],
  ['accessibility', 'Accessibility', 'access', '#2f7cf0', '', 'text size bold contrast transparency motion pointer sticky keys screen reader'],
  '-',
  ['battery', 'Battery', 'battery', '#22a85a', '', 'power saver energy wakeups health charging usage'],
  ['storage', 'Storage', 'drive', 'var(--text-2)', '', 'disk space trash temporary files'],
  '-',
  ['keyboard', 'Keyboard', 'keyboard', 'var(--text-2)', '', 'layout repeat caps lock super shortcuts'],
  ['mouse', 'Mouse & Touchpad', 'mouse', 'var(--text-2)', '', 'pointer speed scrolling tap click gestures trackpad'],
  ['printers', 'Printers & Scanners', 'printer', 'var(--text-2)', '', 'printer scanner print queue cups sane scan'],
  '-',
  ['users', 'Users & Accounts', 'users', '#7b5cff', '', 'account password login'],
  ['privacy', 'Privacy & Security', 'shield', '#2f7cf0', '', 'lock screen password firewall encryption location camera microphone diagnostics'],
  '-',
  ['datetime', 'Date & Time', 'clock', 'var(--text-2)', '', 'clock time zone 24-hour week'],
  ['language', 'Language & Region', 'lang', '#2f8ae6', '', 'language region formats spelling'],
  ['defaults', 'Default Apps', 'grid', 'var(--text-2)', '', 'terminal files editor browser open with'],
  ['updates', 'Software Update', 'update', 'var(--text-2)', '', 'update upgrade version restart'],
  ['about', 'About', 'info', 'var(--text-2)', '', 'version memory budget license'],
];
const PAGE_ALIAS = { desktop: 'appearance', power: 'battery', network_: 'network' };
const ACCENTS = [['', 'System blue'], ['#7b5cff', 'Violet'], ['#d9407a', 'Rose'], ['#e0702a', 'Amber'], ['#16a072', 'Jade'], ['#5b6474', 'Graphite']];
const CRYSTAL_SVG = (cls = '') => `<svg class="crystal ${cls}" viewBox="0 0 24 24" aria-hidden="true"><polygon class="f1" points="12,1.5 4.5,7 12,9"/><polygon class="f2" points="12,1.5 19.5,7 12,9"/><polygon class="f3" points="4.5,7 12,9 12,18 4.5,16.5"/><polygon class="f4" points="19.5,7 12,9 12,18 19.5,16.5"/><polygon class="f5" points="4.5,16.5 12,18 12,22.5"/><polygon class="f6" points="19.5,16.5 12,18 12,22.5"/></svg>`;
function sw(id, key, on, label) { return `<span class="switch"><input type="checkbox" id="${id}" data-set="${key}" aria-label="${label}" ${on ? 'checked' : ''} /><span></span></span>`; }
const row = (label, control, sub = '') => `<div class="prow"><div class="meta"><span class="lbl">${label}</span>${sub ? `<small>${sub}</small>` : ''}</div>${control}</div>`;
const group = (rows, foot = '') => `<div class="panel">${rows}</div>${foot ? `<p class="foot">${foot}</p>` : ''}`;
const val = t => `<span class="val">${t}</span>`;
/* ───────────── Refract pages: system settings ─────────────
   Values live in S.cfg (demo only). Controls bind with data-set="cfg:key".
   Wi-Fi, Bluetooth, volume and brightness share state with Quick Settings. */
const NETWORKS = [
  { n: 'crystal-home', lock: true, sig: 4, band: 'Wi-Fi 6' },
  { n: 'Café Lumen', lock: false, sig: 3, band: 'Wi-Fi 5' },
  { n: 'Office-5G', lock: true, sig: 2, band: 'Wi-Fi 6' },
  { n: 'Neighbour 2.4', lock: true, sig: 1, band: 'Wi-Fi 4' },
];
const BT_DEVICES = [
  { n: 'Studio Headphones', kind: 'Headphones', icon: 'headphones', batt: 72 },
  { n: 'MX Keys', kind: 'Keyboard', icon: 'keyboard', batt: 40 },
  { n: 'Travel Mouse', kind: 'Mouse', icon: 'mouse', batt: 88 },
];
S.cfg = {
  net: 'crystal-home', known: ['crystal-home', 'Café Lumen'], askJoin: true, btOn: ['Studio Headphones'],
  airplane: false, vpn: false, metered: false, ethernet: false,
  mute: false, balance: 50, out: 'speakers', inp: 'mic', inVol: 70, micMute: false, appMusic: 80, appBrowser: 100, profile: 'duplex', alert: 'crystal', volFeedback: true, monoAudio: false,
  previews: 'always', dndSched: false, dndFrom: '22:00', dndTo: '07:00', appNotif: { onyx: true, lattice: true, refract: true, beryl: true, system: true },
  night: false, nightTemp: 50, nightSched: 'sunset', nightFrom: '20:00', nightTo: '07:00', hdr: false, sdrWhite: '203', iccProfile: 'none', refresh: '60', renderer: 'auto',
  textSize: '100', contrast: false, bold: false, pointer: 'normal', sticky: false,
  chargeLimit: true, autoSaver: '15', powerMode: 'balanced', lidBattery: 'suspend-then-hibernate', lidPlugged: 'suspend', hibernateAfter: '2h',
  layout: 'us', repeat: 60, delay: 40, capsAs: 'caps', rightAltSuper: true,
  pointerSpeed: 50, natural: false, tapClick: true, twoFinger: true, swipeWs: true,
  autoLogin: false,
  location: false, camera: { beryl: false, onyx: false }, mic: { onyx: false }, micFirefox: true, search: 'names', lockAfter: '5', pwSleep: true, firewall: true, diag: false,
  autoTime: true, tz: 'Europe/London', h24: true, weekStart: 'mon',
  lang: 'en-GB', region: 'GB', spell: true,
  deskSnap: false, showHidden: false, defTerm: 'onyx', defFiles: 'lattice', defText: 'beryl',
  autoUpd: true, updMetered: false,
};
const cfgSw = (id, key, label) => sw(`c${id}-${key}`, 'cfg:' + key, S.cfg[key], label);
const cfgSel = (id, key, label, opts) => `<select class="ref-select" id="c${id}-${key}" data-set="cfg:${key}" aria-label="${label}">${opts.map(([v, n]) => `<option value="${v}" ${String(S.cfg[key]) === String(v) ? 'selected' : ''}>${n}</option>`).join('')}</select>`;
const cfgRange = (id, key, label, min = 0, max = 100) => `<input type="range" class="ref-range" id="c${id}-${key}" data-set="cfg:${key}" aria-label="${label}" min="${min}" max="${max}" value="${S.cfg[key]}" />`;
const act = (a, label, cls = '') => `<button class="chip-btn ${cls}" type="button" data-act="${a}">${label}</button>`;
const bars = n => `<span class="sigbars" aria-label="Signal ${n} of 4">${[1, 2, 3, 4].map(i => `<i class="${i <= n ? 'on' : ''}"></i>`).join('')}</span>`;
const CFG_FX = {
  h24: () => tick(true),
  airplane: () => { if (S.cfg.airplane) { S.wifi = false; S.bt = false; } renderTaskbar(); if (S.open === 'qs') renderQS(); },
  mute: () => renderTaskbar(),
  bold: () => desk.classList.toggle('bold-text', S.cfg.bold),
  contrast: () => desk.classList.toggle('more-contrast', S.cfg.contrast),
};
function morePages(id) {
  const lockIcon = '<span class="dim-ico">' + svg('lock') + '</span>';
  return {
    wifi: () => {
      const cur = NETWORKS.find(x => x.n === S.cfg.net);
      const others = NETWORKS.filter(x => x.n !== S.cfg.net);
      return group(row('Wi-Fi', sw(`w${id}`, 'wifi', S.wifi, 'Wi-Fi'))
          + (S.wifi && cur ? `<div class="prow net-cur">${svg('wifi')}<div class="meta"><span class="lbl">${esc(cur.n)}</span><small>Connected · ${cur.band} · ${cur.lock ? 'Secured' : 'Open'}</small></div>${svg('check', 'ok-ico')}</div>` : ''),
          S.wifi ? '' : 'Wi-Fi is off.' + (S.cfg.airplane ? ' Airplane mode is on.' : ''))
        + (S.wifi ? group(others.map(x => `<button class="prow net-row" type="button" data-net="${esc(x.n)}">${bars(x.sig)}<div class="meta"><span class="lbl">${esc(x.n)}</span><small>${S.cfg.known.includes(x.n) ? 'Saved' : x.band}</small></div>${x.lock ? lockIcon : ''}</button>`).join('')
            + `<div class="prow"><div class="meta"><span class="lbl">Other network…</span></div>${act('other-net', 'Join')}</div>`,
            'Crystal scans for networks only while this page or Quick Settings is open, never in the background.') : '')
        + group(row('Ask to join new networks', cfgSw(id, 'askJoin', 'Ask to join new networks')) + row('Known networks', val(`${S.cfg.known.length} saved`)));
    },
    bluetooth: () => group(row('Bluetooth', sw(`b${id}`, 'bt', S.bt, 'Bluetooth')), S.bt ? 'Visible to nearby devices as “crystal” while this page is open.' : 'Bluetooth is off.')
      + (S.bt ? group(BT_DEVICES.map(d => { const on = S.cfg.btOn.includes(d.n);
          return `<button class="prow net-row" type="button" data-btdev="${esc(d.n)}"><span class="dev-ico">${svg(d.icon)}</span><div class="meta"><span class="lbl">${esc(d.n)}</span><small>${d.kind} · ${on ? `Connected · battery ${d.batt}%` : 'Not connected'}</small></div>${on ? svg('check', 'ok-ico') : ''}</button>`; }).join(''),
          'Click a device to connect or disconnect it. Crystal searches for new devices only while this page is open.') : ''),
    network: () => group(row('Airplane mode', cfgSw(id, 'airplane', 'Airplane mode')) + row('Ethernet', val(S.cfg.ethernet ? 'Connected' : 'Cable unplugged')) + row('VPN · Home', cfgSw(id, 'vpn', 'Home VPN')),
        'Airplane mode turns off Wi-Fi and Bluetooth together.')
      + group(row('Metered connection', cfgSw(id, 'metered', 'Metered connection'), 'Pauses updates and background syncing on this network') + row('Host name', val('crystal')) + row('IP address', val(S.wifi ? '192.168.1.42' : '—'))),
    notifications: () => group(
        row('Do not disturb', sw('rd-' + id, 'dnd', S.dnd, 'Do not disturb'))
        + row('Turn on automatically', cfgSw(id, 'dndSched', 'Scheduled do not disturb'), S.cfg.dndSched ? `${S.cfg.dndFrom} to ${S.cfg.dndTo}` : 'Off')
        + row('Show previews', cfgSel(id, 'previews', 'Show previews', [['always', 'Always'], ['unlocked', 'When unlocked'], ['never', 'Never']]))
        + row('Banner time', `<select class="ref-select" id="rb-${id}" data-set="bannerMs" aria-label="Banner time">${[3000, 5000, 8000].map(v => `<option value="${v}" ${S.bannerMs === v ? 'selected' : ''}>${v / 1000} seconds</option>`).join('')}</select>`),
        'Banners drop in at the top, wait, then move to the notification centre. With Do not disturb on, they go straight to the centre.')
      + group(Object.keys(S.cfg.appNotif).map(k => row(`<span class="row-ico" style="color:${appInfo(k).c}">${svg(appInfo(k).icon)}</span>${appInfo(k).name}`,
          `<span class="switch"><input type="checkbox" data-appnotif="${k}" aria-label="Allow notifications from ${appInfo(k).name}" ${S.cfg.appNotif[k] ? 'checked' : ''} /><span></span></span>`)).join(''),
        'Notifications from apps that are turned off are dropped without waking the shell.')
      + group(row('Grouping', val('By app')) + row('History', val('50 newest')) + row('Test notification', act('test', 'Send'))),
    sound: () => group(
        `<div class="prow stack-row"><span class="lbl">Output volume</span><div class="slider-row">${svg(S.vol == 0 || S.cfg.mute ? 'mute' : 'volume')}<input type="range" class="ref-range" data-set="vol" aria-label="Output volume" min="0" max="100" value="${S.vol}" /></div></div>`
        + row('Mute', cfgSw(id, 'mute', 'Mute'))
        + `<div class="prow stack-row"><span class="lbl">Balance · ${S.cfg.balance == 50 ? 'Centre' : S.cfg.balance < 50 ? `${(50 - S.cfg.balance) * 2}% left` : `${(S.cfg.balance - 50) * 2}% right`}</span>${cfgRange(id, 'balance', 'Balance')}</div>`
        + row('Output', cfgSel(id, 'out', 'Output device', [['speakers', 'Built-in speakers'], ['phones', 'Studio Headphones'], ['hdmi', 'HDMI display']])),
        'The audio server keeps the device choice. Bluetooth headphones appear here once connected.')
      + group(row('Input', cfgSel(id, 'inp', 'Input device', [['mic', 'Built-in microphone'], ['phones', 'Studio Headphones']]))
        + `<div class="prow stack-row"><span class="lbl">Input volume</span>${cfgRange(id, 'inVol', 'Input volume')}</div>`
        + row('Mute microphone', cfgSw(id, 'micMute', 'Mute microphone'))
        + `<div class="prow stack-row"><span class="lbl">Input level</span><div class="slider-row"><div class="use-bar" style="flex:1"><i style="width:${S.cfg.micMute ? 0 : 38}%"></i></div>${act('mic-test', 'Test')}</div></div>`,
        S.cfg.micMute ? 'The microphone is muted: apps that record hear silence.' : 'No app is using the microphone. Test it to see its level.')
      + group(`<div class="prow stack-row"><span class="lbl">Music</span>${cfgRange(id, 'appMusic', 'Music volume')}</div>`
        + `<div class="prow stack-row"><span class="lbl">Brave</span>${cfgRange(id, 'appBrowser', 'Brave volume')}</div>`,
        'Apps appear here while they play sound. Each keeps its own level within the output volume.')
      + group(row('Built-in Audio', cfgSel(id, 'profile', 'Built-in Audio profile', [['duplex', 'Analog Stereo Duplex'], ['output', 'Analog Stereo Output'], ['input', 'Analog Stereo Input'], ['off', 'Off']])),
        'A profile chooses which of a card’s outputs and inputs are on. A Bluetooth headset needs its headset profile for the microphone.')
      + group(row('Alert sound', cfgSel(id, 'alert', 'Alert sound', [['crystal', 'Crystal'], ['chime', 'Chime'], ['pop', 'Pop'], ['none', 'None']])) + row('Play feedback when volume changes', cfgSw(id, 'volFeedback', 'Volume feedback')) + row('Mono audio', cfgSw(id, 'monoAudio', 'Mono audio'))),
    display: () => { const r = R(); return group(
        `<div class="prow stack-row"><span class="lbl">Brightness</span><div class="slider-row">${svg('sun')}<input type="range" class="ref-range" data-set="bright" aria-label="Brightness" min="5" max="100" value="${S.bright}" /></div></div>`
        + row('Night light', cfgSw(id, 'night', 'Night light'), 'Warmer colours in the evening')
        + (S.cfg.night ? `<div class="prow stack-row"><span class="lbl">Warmth</span>${cfgRange(id, 'nightTemp', 'Night light warmth')}</div>` + row('Schedule', cfgSel(id, 'nightSched', 'Night light schedule', [['sunset', 'Sunset to sunrise'], ['custom', 'Custom'], ['manual', 'Manual']]))
          + (S.cfg.nightSched === 'custom' ? row('From', cfgSel(id, 'nightFrom', 'Night light from', ['18:00', '19:00', '20:00', '21:00', '22:00', '23:00'].map(t => [t, t]))) + row('To', cfgSel(id, 'nightTo', 'Night light to', ['05:00', '06:00', '07:00', '08:00', '09:00'].map(t => [t, t])))
            : S.cfg.nightSched === 'sunset' ? row('Today', val('Sunset 16:52 · Sunrise 07:48')) : row('While on', val('Always warm'))) : ''),
        'Night light warms the screen in the evening. The display applies it, so it costs nothing while the screen is still; Crystal wakes only when the schedule changes.')
      + group(row('HDR', cfgSw(id, 'hdr', 'HDR'))
        + (S.cfg.hdr ? row('SDR content brightness', cfgSel(id, 'sdrWhite', 'SDR content brightness', [['120', '120 cd/m²'], ['160', '160 cd/m²'], ['203', '203 cd/m² (standard)'], ['250', '250 cd/m²'], ['300', '300 cd/m²']])) : '')
        + row('Color profile', cfgSel(id, 'iccProfile', 'Color profile', [['none', 'None (sRGB)'], ['studio', 'Studio Display']])),
        'Crystal HDR: HDR needs a display that accepts HDR10 and the Automatic renderer; it switches immediately. A color profile’s calibration is loaded into the display; add profiles to ~/.local/share/icc.')
      + group(row('Resolution', `<select class="ref-select" id="rr-${id}" data-set="res" aria-label="Resolution">${Object.entries(RES).map(([k, v]) => `<option value="${k}" ${S.res === k ? 'selected' : ''}>${v.label} · ${v.phys[0]}×${v.phys[1]}</option>`).join('')}</select>`)
        + row('Scale', val(`${r.scale * 100}% · looks like ${r.w}×${r.h}`))
        + row('Refresh rate', cfgSel(id, 'refresh', 'Refresh rate', [['60', '60 Hz'], ['120', '120 Hz']]))
        + row('Turn off screen', val('After 5 minutes')),
        'Crystal draws a frame only when something changes, so a higher refresh rate costs energy only while things move.')
      + group(row('Rendering', cfgSel(id, 'renderer', 'Rendering', [['auto', 'Automatic'], ['software', 'Software']])),
        'Automatic draws with the GPU when it supports Vulkan. Software draws the whole desktop on the CPU, apps included: use it if the GPU shows glitches. Applies the next time you sign in.')
      + group(row('Screens', `<select class="ref-select" id="rs-${id}" data-set="screens" aria-label="Screens">${[1, 2, 3].map(v => `<option value="${v}" ${S.screens === v ? 'selected' : ''}>${v}${v > 1 ? ' (v3)' : ''}</option>`).join('')}</select>`)
        + row('Scanout memory', val(`${mb(scanoutBytes(r) * S.screens)} MB`))
        + row('Memory ceiling', val(`${mb(ceilingBytes())} MB`)),
        'Multiple screens arrive in v3. The memory ceiling is 128 MB for one 1080p screen and grows with screen pixels.'); },
    accessibility: () => group(
        row('Text size', cfgSel(id, 'textSize', 'Text size', [['100', 'Default'], ['115', 'Large'], ['130', 'Larger']]))
        + row('Bold text', cfgSw(id, 'bold', 'Bold text'))
        + row('Increase contrast', cfgSw(id, 'contrast', 'Increase contrast'), 'Stronger edges and less transparent text areas'),
        'Text size applies to apps after they restart.')
      + group(row('Reduce transparency', `<span class="switch"><input type="checkbox" data-invert="glass" aria-label="Reduce transparency" ${S.glass ? '' : 'checked'} /><span></span></span>`, 'Turns off frosted glass')
        + row('Reduce motion', `<span class="switch"><input type="checkbox" data-invert="anim" aria-label="Reduce motion" ${S.anim ? '' : 'checked'} /><span></span></span>`, 'Turns off animations'),
        'Both also save energy.')
      + group(row('Pointer size', cfgSel(id, 'pointer', 'Pointer size', [['normal', 'Normal'], ['large', 'Large'], ['xl', 'Extra large']])) + row('Sticky keys', cfgSw(id, 'sticky', 'Sticky keys'), 'Press modifier keys one at a time') + row('Screen reader', val('Not installed'))),
    battery: () => `<div class="batt-hero">${svg('battery')}<b>84%</b><small>About 6 h 10 min left</small></div>`
      + group(row('Power saver', sw('rp-' + id, 'saver', S.saver, 'Power saver')) + row('Turn on power saver at', cfgSel(id, 'autoSaver', 'Automatic power saver', [['10', '10%'], ['15', '15%'], ['20', '20%'], ['never', 'Never']])),
        'Power saver turns off glass and motion and caps the frame rate at 30 Hz.')
      + group(row('Battery health', val('96% · Normal')) + row('Limit charging to 80%', cfgSw(id, 'chargeLimit', 'Limit charging to 80%'), 'Keeps the battery healthy when plugged in most of the time'))
      + group([['Onyx', 'terminal', 9], ['Lattice', 'folder', 4], ['Beryl', 'pen', 2], ['Crystal desktop', 'crystal', 1]].map(([n, ic, p]) =>
          `<div class="prow use-row">${ic === 'crystal' ? CRYSTAL_SVG('row-crystal') : `<span class="row-ico">${svg(ic)}</span>`}<div class="meta"><span class="lbl">${n}</span><span class="usebar"><i style="width:${p * 8}%"></i></span></div>${val(p + '%')}</div>`).join(''),
        'Battery use by app over the last 24 hours. Crystal itself does no work while nothing on screen changes.')
      + group(row('Wakeups when idle', val('0 per second')) + row('Clock', val('Once a minute')))
      + group(row('Power mode', cfgSel(id, 'powerMode', 'Power mode', [['balanced', 'Balanced'], ['power-saver', 'Power saver'], ['performance', 'Performance']])),
        'Power saver switches this to its saving mode and back.')
      + group(row('Lid closed on battery', cfgSel(id, 'lidBattery', 'When the lid closes on battery', [['suspend-then-hibernate', 'Sleep, then hibernate'], ['suspend', 'Sleep'], ['lock', 'Lock the screen'], ['ignore', 'Do nothing']]))
        + row('Lid closed when plugged in', cfgSel(id, 'lidPlugged', 'When the lid closes when plugged in', [['suspend', 'Sleep'], ['lock', 'Lock the screen'], ['ignore', 'Do nothing']]))
        + row('Hibernate after', cfgSel(id, 'hibernateAfter', 'Hibernate after', [['1h', '1 hour'], ['2h', '2 hours'], ['3h', '3 hours']])),
        'Sleep, then hibernate saves the session to disk after a while asleep. Changing these asks for an administrator password.'),
    printers: () => group(
        row(`<span class="row-ico">${svg('printer')}</span>Office laser`, `${act('test-page', 'Test page')} ${act('pause-printer', 'Pause')}`, 'Ready · Default · HP LaserJet')
        + row('', `${act('refresh-printers', 'Refresh')} ${act('add-printer', 'Add printer…')}`),
        'New printers use driverless printing (IPP Everywhere), which works with most printers made since 2010.')
      + group(row('Print queue', val('Empty')), 'Documents waiting to print.')
      + group(row(`<span class="row-ico">${svg('image')}</span>HP OfficeJet 8010`, act('scan', 'Scan'), 'airscan'),
        'Scans are saved as PNG images in your Pictures folder.'),
    storage: () => {
      const seg = [['Apps', 18.4, '#3d8bf2'], ['Documents', 6.1, '#f0a01c'], ['Pictures', 12.9, '#17a2e6'], ['System', 10.8, '#7e8596']];
      const used = seg.reduce((a, [, v]) => a + v, 0), total = 256;
      return `<div class="store-hero"><b>${used.toFixed(1)} GB</b><small>used of ${total} GB · ${(total - used).toFixed(1)} GB free</small>
          <div class="storebar">${seg.map(([n, v, c]) => `<i style="width:${v / total * 100}%;background:${c}" title="${n}"></i>`).join('')}</div></div>`
        + group(seg.map(([n, v, c]) => row(`<span class="dot" style="background:${c}"></span>${n}`, val(v.toFixed(1) + ' GB'))).join(''))
        + group(row('Trash', `${val(`${FS.Trash.length} items`)} ${act('empty-trash', 'Empty', FS.Trash.length ? '' : 'is-disabled')}`) + row('Temporary files', `${val('1.2 GB')} ${act('clean', 'Clean')}`));
    },
    keyboard: () => group(
        row('Layout', cfgSel(id, 'layout', 'Keyboard layout', [['us', 'English (US)'], ['uk', 'English (UK)'], ['de', 'German'], ['fr', 'French'], ['dvorak', 'English (Dvorak)']]))
        + `<div class="prow stack-row"><span class="lbl">Key repeat rate</span>${cfgRange(id, 'repeat', 'Key repeat rate')}</div>`
        + `<div class="prow stack-row"><span class="lbl">Delay until repeat</span>${cfgRange(id, 'delay', 'Delay until repeat')}</div>`)
      + group(row('Caps Lock key', cfgSel(id, 'capsAs', 'Caps Lock key', [['caps', 'Caps Lock'], ['esc', 'Escape'], ['ctrl', 'Control']]))
        + row('Right Alt acts as Super', cfgSw(id, 'rightAltSuper', 'Right Alt acts as Super'), 'For keyboards without a logo key'))
      + group(row('Super+Q · Super+E · Super+C', val('Open terminal, files, close')) + row('Super+1…9', val('Go to workspace')) + row('All shortcuts', act('keys', 'View')),
        'Window shortcuts follow Hyprland’s defaults.'),
    mouse: () => group(
        `<div class="prow stack-row"><span class="lbl">Pointer speed</span>${cfgRange(id, 'pointerSpeed', 'Pointer speed')}</div>`
        + row('Natural scrolling', cfgSw(id, 'natural', 'Natural scrolling'), 'Content follows your fingers'))
      + group(row('Tap to click', cfgSw(id, 'tapClick', 'Tap to click')) + row('Two-finger click for menus', cfgSw(id, 'twoFinger', 'Two-finger click')) + row('Three-finger swipe between workspaces', cfgSw(id, 'swipeWs', 'Three-finger swipe'))),
    users: () => `<div class="about-hero"><span class="avatar big">C</span><b>Crystal user</b><small>Administrator</small></div>`
      + group(row('Picture', act('avatar', 'Change…')) + row('Password', act('password', 'Change…')) + row('Log in automatically', cfgSw(id, 'autoLogin', 'Log in automatically')))
      + group(row(`<span class="avatar">S</span>Sam`, `${act('password', 'Password…')} ${act('make-admin', 'Make admin')}`, 'Standard account · sam')
        + row('Other users', act('add-user', 'Add user…')),
        'Adding, removing, and changing other accounts asks for an administrator password. A removed account’s files stay in its home folder.'),
    privacy: () => group(
        row('Screen lock', cfgSel(id, 'lockAfter', 'Lock the screen after', [['1', 'After 1 minute'], ['5', 'After 5 minutes'], ['15', 'After 15 minutes'], ['never', 'Never']]))
        + row('Require password after sleep', cfgSw(id, 'pwSleep', 'Require password after sleep'))
        + row('Firewall', cfgSw(id, 'firewall', 'Firewall')) + row('Disk encryption', val('On · LUKS2')) + row('Disk password', act('disk-password', 'Change…')),
        'The disk password unlocks your encrypted disk when the computer starts.')
      + group(row(`<span class="row-ico">${svg('location')}</span>Location services`, cfgSw(id, 'location', 'Location services'))
        + row(`<span class="row-ico">${svg('camera')}</span>Camera`, val('No apps have asked'))
        + row(`<span class="row-ico">${svg('mic')}</span>Firefox`, `${act('forget', 'Forget')} ${cfgSw(id, 'micFirefox', 'Firefox may use the microphone')}`, 'Microphone · Allowed'),
        'Apps must ask before using location, the camera, or the microphone. Forget an answer to be asked again.')
      + group(row('Search files in Start', cfgSel(id, 'search', 'Search files in Start', [['names', 'File names'], ['contents', 'Names and contents'], ['off', 'Off']])),
        'The index stays on this computer. It is refreshed only when you open Start, at most every 30 minutes.')
      + group(row('Share diagnostics', cfgSw(id, 'diag', 'Share diagnostics')), 'Crystal sends nothing unless you turn this on.'),
    datetime: () => group(
        row('Set time automatically', cfgSw(id, 'autoTime', 'Set time automatically'))
        + row('Time zone', cfgSel(id, 'tz', 'Time zone', [['Europe/London', 'London (GMT)'], ['Europe/Berlin', 'Berlin (CET)'], ['America/New_York', 'New York (EST)'], ['Asia/Tokyo', 'Tokyo (JST)']]))
        + row('24-hour time', cfgSw(id, 'h24', '24-hour time'))
        + row('First day of week', cfgSel(id, 'weekStart', 'First day of week', [['mon', 'Monday'], ['sun', 'Sunday']])),
        'The taskbar clock never shows seconds: that would wake the processor every second.'),
    language: () => group(
        row('Language', cfgSel(id, 'lang', 'Language', [['en-GB', 'English (UK)'], ['en-US', 'English (US)'], ['de', 'Deutsch'], ['fr', 'Français'], ['es', 'Español']]))
        + row('Region', cfgSel(id, 'region', 'Region', [['GB', 'United Kingdom'], ['US', 'United States'], ['DE', 'Germany'], ['FR', 'France']]))
        + row('Formats', val(S.cfg.region === 'US' ? '1,234.56 · 11/19/2026' : S.cfg.region === 'GB' ? '1,234.56 · 19/11/2026' : '1.234,56 · 19.11.2026')))
      + group(row('Check spelling', cfgSw(id, 'spell', 'Check spelling'))),
    defaults: () => group(
        row(`<span class="row-ico">${svg('terminal')}</span>Terminal`, cfgSel(id, 'defTerm', 'Default terminal', [['onyx', 'Onyx']]))
        + row(`<span class="row-ico">${svg('folder')}</span>Files`, cfgSel(id, 'defFiles', 'Default file manager', [['lattice', 'Lattice']]))
        + row(`<span class="row-ico">${svg('pen')}</span>Text editor`, cfgSel(id, 'defText', 'Default text editor', [['beryl', 'Beryl']]))
        + row(`<span class="row-ico">${svg('globe')}</span>Web browser`, val('None installed')),
        'Apps you install that can open these types appear here.')
      + group([['Images', 'Loupe'], ['PDF documents', 'Papers'], ['Video', 'Showtime'], ['Music', 'Decibels'], ['Mail', 'Thunderbird'], ['Calendar', 'Calendar'], ['Calculator', 'Calculator']]
          .map(([label, app]) => row(label, act('get-app', `Get ${app}`))).join(''),
        'Crystal recommends these apps from Flathub for jobs it leaves to other apps. They use nothing until opened, and Software Update keeps them current.'),
    updates: () => `<div class="about-hero">${svg('update', 'upd-ico')}<b>Crystal 0.1.1 is ready</b><small>Installs when you restart · 18 MB</small></div>`
      + group(row('Update', act('restart', 'Restart now')) + row('Last checked', val('Today, 08:12')))
      + group(row('Automatic updates', cfgSw(id, 'autoUpd', 'Automatic updates')) + row('Download on metered connections', cfgSw(id, 'updMetered', 'Download updates on metered connections')),
        'Crystal checks for updates once a day, together with other network work, so the radio wakes once.'),
  };
}

APP_INIT.refract = (w, opts) => {
  const id = w.id;
  w.page = PAGE_ALIAS[opts.page] || opts.page || 'appearance';
  w.hist = [w.page]; w.hi = 0; w.q = '';
  w.mlist = !opts.direct; // phone: open on the list unless a page was asked for
  const pageInfo = k => PAGES.find(p => p !== '-' && p[0] === k);
  const pages = {
    appearance: () => {
      const L = wallLuma(), pct = Math.round(L * 100);
      return group(
        row('Appearance', val('Adaptive'))
        + `<div class="prow stack-row"><span class="lbl">Wallpaper brightness</span>
            <div class="gauge" aria-hidden="true"><span class="gfill" style="width:${pct}%"></span><span class="gband"></span><span class="gdot" style="left:${pct}%"></span></div>
            <small class="gcap">${pct}% · ${S.side === 'bright' ? 'clear glass, dark text' : 'smoked glass, light text'}</small></div>`
        + row('Accent colour', `<div class="swatches">${ACCENTS.map(([c, n]) => `<button class="swatch" type="button" data-accent="${c}" aria-label="${n}" title="${n}" aria-pressed="${S.accent === c}" style="background:${c || 'var(--accent)'}"></button>`).join('')}</div>`),
        'Crystal has no light or dark mode. Glass, text and cards follow your wallpaper: bright wallpapers get clear glass and dark text, dark ones get smoked glass and light text. The band marks where the look switches.')
        + group(row('Frosted glass', sw('rg-' + id, 'glass', S.glass, 'Frosted glass')) + row('Motion', sw('ra-' + id, 'anim', S.anim, 'Motion')),
        'With glass off, windows and panels are solid. Power saver turns off glass and motion to save energy.');
    },
    windows: () => compact()
      ? group(row('Window layout', val('Full screen')) + row('Workspaces', val('Off on phones')),
        'On phones every app opens full screen, one at a time. Floating windows and workspaces are off. Swipe up on the home bar to switch apps. Your desktop layout comes back on a larger screen.')
      : group(`<div class="prow stack-row"><span class="lbl">Window layout</span>${layoutRadio('ref' + id)}</div>`,
        'Tiling places windows side by side and fills the screen, like Hyprland. Floating lets you move and overlap them, like Windows. Super+Shift+Space switches at any time.')
      + group(row('Workspaces', val('1–9')) + row('Gaps between tiled windows', val('10 px')) + row('Snap to screen edges', val('Floating only'))
        + row('Snap desktop icons to grid', cfgSw(id, 'deskSnap', 'Snap desktop icons to grid')),
        'Phones have no workspaces. Apps open full screen and the home bar switches between them.'),
    wallpaper: () => {
      const cur = WALLS[S.wall];
      return `<div class="wall-hero"><span class="wall-big wp-${S.wall}"></span><div><b>${cur.name}</b><small>${cur.kind} · ${cur.L >= 0.5 ? 'bright: clear glass, dark text' : 'dark: smoked glass, light text'}</small></div></div>`
        + group(`<div class="prow stack-row"><span class="lbl">Wallpapers</span><div class="walls">${Object.entries(WALLS).map(([k, w2]) => `<button class="wall-opt wp-${k} ${w2.L >= 0.5 ? 'on-bright' : 'on-dim'}" type="button" data-wall="${k}" aria-pressed="${S.wall === k}"><span>${w2.name}</span></button>`).join('')}</div></div>`,
        'The wallpaper sets the whole look. Gradient wallpapers are drawn at your exact resolution and need no image file in memory.');
    },
    notifications: () => group(
        row('Do not disturb', sw('rd-' + id, 'dnd', S.dnd, 'Do not disturb'))
        + row('Banner time', `<select class="ref-select" id="rb-${id}" data-set="bannerMs" aria-label="Banner time">${[3000, 5000, 8000].map(v => `<option value="${v}" ${S.bannerMs === v ? 'selected' : ''}>${v / 1000} seconds</option>`).join('')}</select>`)
        + row('Grouping', val('By app'))
        + row('History', val('50 newest')),
        'Banners drop in at the top, wait, then move to the notification centre. With Do not disturb on, they go straight to the centre.')
      + group(row('Test notification', `<button class="chip-btn" type="button" data-test-notif>Send</button>`)),
    display: () => { const r = R(); return group(
        row('Resolution', `<select class="ref-select" id="rr-${id}" data-set="res" aria-label="Resolution">${Object.entries(RES).map(([k, v]) => `<option value="${k}" ${S.res === k ? 'selected' : ''}>${v.label} · ${v.phys[0]}×${v.phys[1]}</option>`).join('')}</select>`)
        + row('Scale', val(`${r.scale * 100}% · looks like ${r.w}×${r.h}`))
        + row('Turn off screen', val('After 5 minutes')),
        'In the demo, resolution changes the simulated screen.')
      + group(row('Rendering', cfgSel(id, 'renderer', 'Rendering', [['auto', 'Automatic'], ['software', 'Software']])),
        'Software draws the whole desktop on the CPU, apps included. Applies the next time you sign in.')
      + group(row('Screens', `<select class="ref-select" id="rs-${id}" data-set="screens" aria-label="Screens">${[1, 2, 3].map(v => `<option value="${v}" ${S.screens === v ? 'selected' : ''}>${v}${v > 1 ? ' (v3)' : ''}</option>`).join('')}</select>`)
        + row('Scanout memory', val(`${mb(scanoutBytes(r) * S.screens)} MB`))
        + row('Memory ceiling', val(`${mb(ceilingBytes())} MB`)),
        'Multiple screens arrive in v3. The memory ceiling is 128 MB for one 1080p screen and grows with screen pixels.'); },
    battery: () => `<div class="batt-hero">${svg('battery')}<b>84%</b><small>About 6 h 10 min left</small></div>`
      + group(row('Power saver', sw('rp-' + id, 'saver', S.saver, 'Power saver')), 'Turns off glass and motion and caps the frame rate at 30 Hz. Turns on by itself at 15%.')
      + group(row('Wakeups when idle', val('0 per second')) + row('Clock', val('Once a minute')), 'Crystal does no work while nothing on screen changes.'),
    about: () => { const b = budget(); return `<div class="about-hero">${CRYSTAL_SVG('xl')}<b>Crystal</b><small>Version 0.1 (design build)</small></div>`
      + group(row('System', val('LunaOS')) + row('Display', val(`${R().label} · ${R().phys[0]}×${R().phys[1]}`)) + row('Memory', val(`${mb(b.total)} of ${mb(b.ceiling)} MB`)) + row('Licence', val('GPL-3.0-or-later')) + row('Icons', val('Font Awesome Free · CC BY 4.0')))
      + group(`<table class="budget"><tbody>${b.items.map(([k, v]) => `<tr><td>${esc(k)}</td><td>${mb(v)} MB</td></tr>`).join('')}</tbody></table>`,
        'Crystal’s own memory, not counting apps. These are design targets, not measurements.'); },
  };
  Object.assign(pages, morePages(id));
  const navHTML = () => {
    const q = w.q.toLowerCase();
    let out = '', prevSep = true;
    for (const p of PAGES) {
      if (p === '-') { if (!prevSep && !q) out += '<div class="side-gap"></div>'; prevSep = true; continue; }
      const [k, n, ic, a, bb, kw] = p;
      if (q && !(n + ' ' + kw).toLowerCase().includes(q)) continue;
      out += `<button class="nav-item ${w.page === k ? 'on' : ''}" type="button" data-page="${k}"><span class="tile xs" style="--c:${a}">${svg(ic)}</span>${esc(n)}</button>`;
      prevSep = false;
    }
    return out || '<div class="empty-note">No results</div>';
  };
  /* Phone: iOS Settings. A list page (large title, search, account, grouped
     rows with chevrons) pushes a detail page with a back button. */
  const iosGroups = () => {
    const q = w.q.toLowerCase(), groups = [[]];
    for (const p of PAGES) {
      if (p === '-') { groups.push([]); continue; }
      const [k, n, ic, a, , kw] = p;
      if (q && !(n + ' ' + kw).toLowerCase().includes(q)) continue;
      groups[groups.length - 1].push(`<button class="ios-row" type="button" data-page="${k}"><span class="tile xs" style="--c:${a}">${svg(ic)}</span><span class="lbl">${esc(n)}</span>${svg('chev', 'ios-chev')}</button>`);
    }
    const html = groups.filter(g => g.length).map(g => `<div class="panel ios-group">${g.join('')}</div>`).join('');
    return html || '<div class="empty-note">No results</div>';
  };
  const renderIOS = () => {
    const info = pageInfo(w.page);
    if (w.mlist) {
      setTitle(w, 'Refract — Settings');
      w.body.innerHTML = `<div class="ios"><div class="ios-scroll">
        <h1 class="ios-title">Settings</h1>
        <label class="ios-search" for="rq-${id}">${svg('search')}<input id="rq-${id}" placeholder="Search" autocomplete="off" spellcheck="false" value="${esc(w.q)}" /></label>
        <div class="panel ios-group"><div class="ios-row ios-user"><span class="avatar">C</span><span class="meta"><b>Crystal user</b><small>Local account</small></span></div></div>
        <div class="ios-groups">${iosGroups()}</div>
      </div></div>`;
      const q = $(`#rq-${id}`, w.body);
      q.addEventListener('input', () => { w.q = q.value; $('.ios-groups', w.body).innerHTML = iosGroups(); });
    } else {
      setTitle(w, `Refract — ${info[1]}`);
      w.body.innerHTML = `<div class="ios">
        <div class="ios-bar"><button class="ios-back" type="button" data-ios-back>${svg('back')}Settings</button><h2>${esc(info[1])}</h2><span></span></div>
        <div class="ref-main ios-main"><div class="ref-inner">${pages[w.page]()}</div></div></div>`;
    }
  };
  const render = () => {
    if (compact()) return renderIOS();
    const info = pageInfo(w.page);
    setTitle(w, `Refract — ${info[1]}`);
    w.body.innerHTML = `<div class="ref">
      <nav class="ref-side" aria-label="Settings pages">
        <label class="ref-search" for="rq-${id}">${svg('search')}<input id="rq-${id}" placeholder="Search" autocomplete="off" spellcheck="false" value="${esc(w.q)}" /></label>
        <div class="ref-user"><span class="avatar">C</span><span class="meta"><b>Crystal user</b><small>Local account</small></span></div>
        <div class="ref-nav">${navHTML()}</div>
      </nav>
      <div class="ref-content">
        <div class="ref-bar">
          <button class="icon-btn" type="button" data-nav="-1" aria-label="Back" ${w.hi > 0 ? '' : 'disabled'}>${svg('back')}</button>
          <button class="icon-btn" type="button" data-nav="1" aria-label="Forward" ${w.hi < w.hist.length - 1 ? '' : 'disabled'}>${svg('chev')}</button>
          <h2>${esc(info[1])}</h2>
        </div>
        <div class="ref-main"><div class="ref-inner">${pages[w.page]()}</div></div>
      </div></div>`;
    const q = $(`#rq-${id}`, w.body);
    q.addEventListener('input', () => { w.q = q.value; $('.ref-nav', w.body).innerHTML = navHTML(); });
    q.addEventListener('keydown', e => { if (e.key === 'Enter') { const b = $('.ref-nav [data-page]', w.body); if (b) go(b.dataset.page); } });
  };
  const go = k => {
    k = PAGE_ALIAS[k] || k;
    const wasList = w.mlist;
    w.mlist = false;
    if (k === w.page) { if (wasList && compact()) { render(); dmg(w.body); } return; }
    w.hist = w.hist.slice(0, w.hi + 1); w.hist.push(k); w.hi = w.hist.length - 1;
    w.page = k; render(); dmg(w.body);
  };
  w.refresh = () => { const sc = $('.ref-main', w.body)?.scrollTop || 0; const hadQ = document.activeElement?.id === `rq-${id}`; render(); const m = $('.ref-main', w.body); if (m) m.scrollTop = sc; if (hadQ) $(`#rq-${id}`, w.body).focus(); };
  w.body.addEventListener('click', e => {
    const t = e.target;
    if (t.closest('[data-ios-back]')) { w.mlist = true; render(); dmg(w.body); return; }
    const pg = t.closest('[data-page]'); if (pg) return go(pg.dataset.page);
    const nv = t.closest('[data-nav]');
    if (nv && !nv.disabled) { w.hi = Math.max(0, Math.min(w.hist.length - 1, w.hi + +nv.dataset.nav)); w.page = w.hist[w.hi]; render(); dmg(w.body); return; }
    const ac = t.closest('[data-accent]'); if (ac) return setAccent(ac.dataset.accent);
    const wl = t.closest('[data-wall]'); if (wl) return setWall(wl.dataset.wall);
    if (t.closest('[data-test-notif]')) sendDemoNotif();
    const net = t.closest('[data-net]');
    if (net) { S.cfg.net = net.dataset.net; if (!S.cfg.known.includes(S.cfg.net)) S.cfg.known.push(S.cfg.net); showOSD('wifi', `Connected to ${S.cfg.net}`); render(); dmg(w.body); return; }
    const bd = t.closest('[data-btdev]');
    if (bd) { const n = bd.dataset.btdev, i = S.cfg.btOn.indexOf(n); if (i >= 0) S.cfg.btOn.splice(i, 1); else S.cfg.btOn.push(n); render(); dmg(w.body); return; }
    const a = t.closest('[data-act]');
    if (a && !a.classList.contains('is-disabled')) {
      const demo = m => showOSD('info', m);
      ({ test: sendDemoNotif, keys: openKeys, 'empty-trash': () => { FILES.emptyTrash(); render(); },
         clean: () => demo('Cleaned 1.2 GB of temporary files'), 'other-net': () => demo('Joining hidden networks is not part of the demo'),
         password: () => demo('Changing the password is not part of the demo'), 'add-user': () => demo('Adding users is not part of the demo'),
         avatar: () => demo('Choosing a picture is not part of the demo'), 'make-admin': () => demo('Account types are not part of the demo'),
         'disk-password': () => demo('The disk password is not part of the demo'), forget: () => demo('Firefox will ask again'),
         'test-page': () => demo('Printing is not part of the demo'), 'pause-printer': () => demo('Printing is not part of the demo'),
         'refresh-printers': () => demo('Printing is not part of the demo'), 'add-printer': () => demo('Finding printers is not part of the demo'),
         scan: () => demo('Scanning is not part of the demo'), 'get-app': () => demo('Installing apps is not part of the demo'),
         restart: () => showOSD('update', 'Restart is not part of the demo'),
         'mic-test': () => showOSD('mic', 'The level meter needs a real microphone') })[a.dataset.act]?.();
    }
  });
  w.body.addEventListener('input', e => {
    const t = e.target, k = t.dataset.set;
    if (k === 'vol') { const was = +S.vol === 0; S.vol = +t.value; if (was !== (S.vol === 0)) renderTaskbar(); }
    else if (k === 'bright') S.bright = +t.value;
    else if (k && k.startsWith('cfg:') && t.type === 'range') S.cfg[k.slice(4)] = +t.value;
  });
  w.body.addEventListener('change', e => {
    const t = e.target;
    const k = t.dataset.set;
    if (SETTERS[k]) return SETTERS[k](t.checked);
    if (k === 'bannerMs') { S.bannerMs = +t.value; save(); }
    if (k === 'res') setRes(t.value);
    if (k === 'screens') setScreens(+t.value);
    if (t.dataset.appnotif) S.cfg.appNotif[t.dataset.appnotif] = t.checked;
    if (t.dataset.invert === 'glass') return setGlass(!t.checked);
    if (t.dataset.invert === 'anim') return setAnim(!t.checked);
    if (k && k.startsWith('cfg:') && t.type !== 'range') {
      const key = k.slice(4);
      S.cfg[key] = t.type === 'checkbox' ? t.checked : t.value;
      if (CFG_FX[key]) CFG_FX[key]();
      for (const x of S.wins) if (x.refresh) x.refresh();
    }
  });
  w.openPage = p => go(p);
  render();
};
function openSettings(page) {
  const w = S.wins.filter(x => x.app === 'refract').sort((a, b) => b.z - a.z)[0];
  if (w) { if (w.ws !== S.ws) goWs(w.ws); w.openPage(page); focus(w.id); }
  else launch('refract', { page, direct: true });
}

/* ───────────── Desktop surface (Lattice desktop mode) ───────────── */
const deskPositions = new WeakMap();
const SHORTCUTS = [['Trash', 'trash', ['Home', 'Trash']]];
function renderDeskIcons() {
  const el = $('#desk-icons');
  el.className = `desk-icons size-${S.deskSize}`;
  el.hidden = !S.deskShow;
  const list = FILES.list('Desktop');
  const cmp = S.deskSort === 'date'
    ? (a, b) => (a.age || 0) - (b.age || 0) || a.n.localeCompare(b.n)
    : (a, b) => (b.d || 0) - (a.d || 0) || a.n.localeCompare(b.n);
  el.innerHTML = SHORTCUTS.map(([n, ic], i) => `<button class="desk-icon" type="button" data-short="${i}"><span class="tile lg">${svg(ic)}</span><span class="fname">${n}</span></button>`).join('')
    + list.filter(f => S.cfg.showHidden || !f.n.startsWith('.')).sort(cmp).map(f => {
      const cut = S.clip && S.clip.op === 'cut' && S.clip.f === f;
      const at = deskPositions.get(f);
      return `<button class="desk-icon ${cut ? 'is-cut' : ''}" type="button" data-df="${list.indexOf(f)}" ${at ? `style="translate:${at.x}px ${at.y}px"` : ''}><span class="tile lg">${svg(f.d ? 'folder' : fileIcon(f.n))}</span><span class="fname">${esc(f.n)}</span></button>`;
    }).join('');
}
const deskBtn = f => $(`#desk-icons [data-df="${FILES.list('Desktop').indexOf(f)}"]`);
function renameDesk(f) { startRename(deskBtn(f), f.n, v => FILES.rename('Desktop', f, v)); }
function openDeskItem(b) {
  if (b.dataset.short !== undefined) return launch('lattice', { path: SHORTCUTS[+b.dataset.short][2] });
  const f = FILES.list('Desktop')[+b.dataset.df];
  if (!f) return;
  if (f.d) launch('lattice', { path: ['Home', 'Desktop', f.n] });
  else if (/\.(txt|md)$/.test(f.n)) launch('beryl', { file: f.n });
  else showOSD('file', `No app opens ${f.n} in the demo`);
}
function deskIconMenu(e, b) {
  if (b.dataset.short !== undefined) {
    const [n, ic, path] = SHORTCUTS[+b.dataset.short];
    showMenu(e, { title: n, sub: 'Shortcut', icon: ic, items: [
      { label: 'Open', icon: 'folder', k: 'Enter', run: () => launch('lattice', { path }) },
      { label: 'Open in new window', icon: 'window', run: () => launch('lattice', { path }) },
      ...(n === 'Trash' ? ['-', { label: 'Empty Trash', icon: 'trash', danger: true, disabled: !FS.Trash.length, run: () => FILES.emptyTrash() }] : []),
      '-', { label: 'Properties', icon: 'info', run: () => showProps(null, { n: path[path.length - 1], d: 1 }) }] });
    return;
  }
  const f = FILES.list('Desktop')[+b.dataset.df];
  showMenu(e, fileMenu('Desktop', f, { open: () => openDeskItem(b), rename: () => renameDesk(f), newWindow: f.d ? () => openDeskItem(b) : null }));
}
renderDeskIcons();
$('#desk-icons').addEventListener('pointerdown', e => {
  const button = e.target.closest('[data-df]');
  if (!button || e.button !== 0 || compact() || e.metaKey || e.altKey || e.target.matches('input')) return;
  const file = FILES.list('Desktop')[+button.dataset.df];
  const origin = local(e), bounds = rectOf(button);
  const previous = deskPositions.get(file) || { x: 0, y: 0 };
  const step = { sm: 76, md: 104, lg: 112 }[S.deskSize];
  let moved = false;
  const placed = event => {
    const point = local(event);
    const dx = point.x - origin.x, dy = point.y - origin.y;
    if (!moved && Math.abs(dx) + Math.abs(dy) < 6) return;
    moved = true;
    const snap = offset => S.cfg.deskSnap ? Math.round(offset / step) * step : offset;
    const x = Math.max(0, Math.min(R().w - bounds.w, bounds.x + snap(dx)));
    const y = Math.max(0, Math.min(R().h - bounds.h - 64, bounds.y + snap(dy)));
    const at = { x: previous.x + x - bounds.x, y: previous.y + y - bounds.y };
    deskPositions.set(file, at);
    dmg(button);
    button.style.translate = `${at.x}px ${at.y}px`;
    dmg(button);
  };
  const stop = () => {
    removeEventListener('pointermove', placed);
    removeEventListener('pointerup', stop);
    removeEventListener('pointercancel', stop);
  };
  addEventListener('pointermove', placed);
  addEventListener('pointerup', stop);
  addEventListener('pointercancel', stop);
});
$('#desk-icons').addEventListener('click', e => {
  const b = e.target.closest('.desk-icon');
  $$('.desk-icon').forEach(x => x.classList.toggle('sel', x === b));
  if (b && compact()) openDeskItem(b);
});
$('#desk-icons').addEventListener('dblclick', e => { const b = e.target.closest('.desk-icon'); if (b && !compact()) openDeskItem(b); });

desk.addEventListener('pointerdown', e => {
  if (!e.target.closest('#ctx, #ctx2, .sheet, .sheet-scrim')) hideCtx();
  if (!e.target.closest('.props')) hideProps();
  if (S.open && !e.target.closest('.pop, #start-btn, #tray-btn, #clock-btn, #ss-left, #ss-right')) closePanels();
}, true);
desk.addEventListener('contextmenu', e => {
  e.preventDefault();
  if (e.altKey || e.metaKey) return; // Super+right-drag resizes
  if (e.target.closest('.win, .taskbar, .pop, .banner, .status-strip, .switcher, .home-ind, .sheet, .sheet-scrim')) return;
  const ic = e.target.closest('.desk-icon');
  if (ic) deskIconMenu(e, ic); else deskMenu(e);
});
let wheelAt = 0;
desk.addEventListener('wheel', e => {
  if (!(e.altKey || e.metaKey || e.target.closest('#ws-switch'))) return;
  e.preventDefault();
  if (Date.now() - wheelAt < 180) return;
  wheelAt = Date.now();
  goWs(Math.max(1, Math.min(9, S.ws + (e.deltaY > 0 ? 1 : -1))));
}, { passive: false });

$('#start-btn').onclick = () => openPanel('start');
$('#tray-btn').onclick = () => openPanel('qs');
$('#usage-btn').onclick = () => openPanel('usage');
/* Reading indicator (I8): only the compositor's a11y_reading drives it.
   kinds: bit 0 screen reader, bit 1 agent. Try setA11yReading(3). */
function setA11yReading(kinds) {
  const el = $('#a11y-reading'); if (!el) return;
  const parts = [], labels = [];
  if (kinds & 1) { parts.push(svg('access')); labels.push('Screen reader is reading windows'); }
  if (kinds & 2) { parts.push(svg('eye')); labels.push('Assistant is reading windows'); }
  el.innerHTML = parts.join('');
  el.setAttribute('aria-label', labels.join(', '));
  el.hidden = parts.length === 0;
}
window.setA11yReading = setA11yReading;
$('#clock-btn').onclick = () => openPanel('nc');
$('#ss-left').onclick = () => openPanel('nc');
$('#ss-right').onclick = () => openPanel('qs');
$('#nc-scrim').onclick = () => closePanels();
modePill.onclick = () => setLayout(S.layout === 'tiling' ? 'floating' : 'tiling');
wsEl.addEventListener('click', e => { const b = e.target.closest('[data-ws]'); if (b) goWs(+b.dataset.ws); });
appsEl.addEventListener('click', e => { const b = e.target.closest('[data-app]'); if (b) appClick(b.dataset.app); });
appsEl.addEventListener('auxclick', e => { const b = e.target.closest('[data-app]'); if (b && e.button === 1) launch(b.dataset.app); });
appsEl.addEventListener('contextmenu', e => {
  const b = e.target.closest('[data-app]');
  if (!b) return;
  e.preventDefault(); e.stopPropagation();
  const id = b.dataset.app, mine = S.wins.filter(w => w.app === id);
  showMenu(e, { title: APPS[id].name, sub: APPS[id].kind, icon: APPS[id].icon, items: [
    { label: 'New window', icon: 'plus', run: () => launch(id) },
    { label: S.pins.includes(id) ? 'Unpin from taskbar' : 'Pin to taskbar', icon: 'star', run: () => {
      S.pins = S.pins.includes(id) ? S.pins.filter(p => p !== id) : [...S.pins, id];
      renderTaskbar();
    } },
    ...(mine.length ? ['-', { label: mine.length > 1 ? `Close ${mine.length} windows` : 'Close window', icon: 'x', danger: true, run: () => mine.forEach(closeWin) }] : []),
  ] });
});

/* ───────────── Phone: home bar and app switcher ───────────── */
const homeInd = $('#home-ind'), swEl = $('#switcher');
function goHome() { if (!compact()) return; S.home = true; layoutCompact(); renderTaskbar(); dmgFull(); }
function cycleApp(dir) {
  const list = S.wins.filter(w => !w.min);
  if (list.length < 2) return;
  const cur = compactTop(), i = list.indexOf(cur);
  focus(list[(i + dir + list.length) % list.length].id);
}
homeInd.addEventListener('pointerdown', e => {
  e.preventDefault();
  const p0 = local(e), top = compactTop();
  let dx = 0, dy = 0;
  if (top) top.el.style.transition = 'none';
  const mv = ev => {
    const p = local(ev); dx = p.x - p0.x; dy = p0.y - p.y;
    if (top && dy > 0 && dy > Math.abs(dx)) top.el.style.transform = `translateY(${-dy * 0.4}px) scale(${Math.max(0.6, 1 - dy / 700)})`;
  };
  const up = () => {
    removeEventListener('pointermove', mv); removeEventListener('pointerup', up);
    if (top) { top.el.style.transition = ''; top.el.style.transform = ''; }
    if (Math.abs(dx) > 60 && Math.abs(dx) > dy) cycleApp(dx < 0 ? 1 : -1);
    else if (dy > 140) openSwitcher();
    else if (dy > 24) goHome();
    else openSwitcher();
  };
  addEventListener('pointermove', mv); addEventListener('pointerup', up);
});
homeInd.addEventListener('keydown', e => {
  if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openSwitcher(); }
  if (e.key === 'ArrowUp') { e.preventDefault(); goHome(); }
});
let swTok = 0;
function openSwitcher() {
  if (!compact()) return;
  closePanels(); retireBanner(true);
  const list = S.wins.filter(w => !w.min).sort((a, b) => b.z - a.z);
  const r = R(), A = area(), cw = Math.round(r.w * 0.66), sc = cw / A.w, ch = Math.round(A.h * sc);
  S.switcher = true; swTok++;
  swEl.innerHTML = list.length
    ? `<div class="sw-track">${list.map(w => `<div class="sw-item" data-id="${w.id}"><div class="sw-label">${tile(w.app, 'sm')}${esc(APPS[w.app].name)}</div>
        <button class="sw-card" type="button" aria-label="${esc(w.titleEl.textContent)}. Press Delete to close." style="width:${cw}px;height:${ch}px"><div class="sw-shot" style="width:${A.w}px;height:${A.h}px;transform:scale(${sc})"></div></button></div>`).join('')}</div>
       <p class="sw-hint">Tap a card to open it. Swipe a card up to close it.</p>`
    : '<div class="sw-empty">No open apps</div>';
  // Each card shows the app's last frame. Nothing in the switcher redraws live.
  for (const w of list) {
    const c = w.el.cloneNode(true);
    c.querySelectorAll('[id]').forEach(n => n.removeAttribute('id'));
    c.querySelectorAll('[name]').forEach(n => n.removeAttribute('name'));
    const ta = $('textarea', w.el), tc = $('textarea', c);
    if (ta && tc) tc.value = ta.value;
    c.inert = true;
    c.classList.remove('covered', 'focused', 'opening', 'hidden');
    Object.assign(c.style, { left: '0px', top: '0px', width: A.w + 'px', height: A.h + 'px', transform: '', transition: 'none' });
    $(`[data-id="${w.id}"] .sw-shot`, swEl).append(c);
  }
  swEl.classList.add('open');
  dmgFull();
  $('.sw-card', swEl)?.focus({ preventScroll: true });
}
function closeSwitcher() {
  if (!S.switcher) return;
  S.switcher = false;
  swEl.classList.remove('open');
  dmgFull();
  const tok = swTok;
  setTimeout(() => { if (tok === swTok && !S.switcher) swEl.innerHTML = ''; }, 200); // drop snapshots
}
function killCard(item) {
  const w = S.wins.find(x => x.id === +item.dataset.id);
  item.classList.add('gone');
  if (w) closeWin(w);
  setTimeout(() => {
    item.remove();
    if (!$('.sw-item', swEl)) { closeSwitcher(); goHome(); }
  }, S.anim && !S.saver ? 200 : 0);
}
swEl.addEventListener('pointerdown', e => {
  const card = e.target.closest('.sw-card');
  if (!card) { if (!e.target.closest('.sw-label')) { closeSwitcher(); goHome(); } return; }
  const item = card.closest('.sw-item'), x0 = e.clientX, y0 = e.clientY;
  let dx = 0, dy = 0;
  card.style.transition = 'none';
  const mv = ev => {
    dx = (ev.clientX - x0) / fit; dy = (ev.clientY - y0) / fit;
    if (dy < 0 && -dy > Math.abs(dx)) card.style.transform = `translateY(${dy}px)`;
  };
  const up = () => {
    removeEventListener('pointermove', mv); removeEventListener('pointerup', up);
    card.style.transition = ''; card.style.transform = '';
    if (dy < -80 && -dy > Math.abs(dx)) killCard(item);
    else if (Math.abs(dx) < 6 && Math.abs(dy) < 6) { closeSwitcher(); focus(+item.dataset.id); }
  };
  addEventListener('pointermove', mv); addEventListener('pointerup', up);
});
swEl.addEventListener('click', e => {
  if (e.detail !== 0) return; // keyboard activation only; pointer taps are handled above
  const item = e.target.closest('.sw-item');
  if (item) { closeSwitcher(); focus(+item.dataset.id); }
});
swEl.addEventListener('keydown', e => {
  const item = e.target.closest('.sw-item');
  if (item && (e.key === 'Delete' || e.key === 'Backspace')) { e.preventDefault(); const next = item.nextElementSibling || item.previousElementSibling; killCard(item); $('.sw-card', next || swEl)?.focus(); }
  if (item && (e.key === 'ArrowRight' || e.key === 'ArrowLeft')) { e.preventDefault(); const sib = e.key === 'ArrowRight' ? item.nextElementSibling : item.previousElementSibling; $('.sw-card', sib || item)?.focus(); }
});

/* ───────────── Stage controls ───────────── */
$('#res-select').addEventListener('change', e => setRes(e.target.value));
$('#screens-select').addEventListener('change', e => setScreens(+e.target.value));
$('#opt-glass').addEventListener('change', e => setGlass(e.target.checked));
$('#opt-anim').addEventListener('change', e => setAnim(e.target.checked));
$('#opt-damage').addEventListener('change', e => { S.damage = e.target.checked; });
$('#opt-wall').addEventListener('input', e => {
  S.wallShift = +e.target.value;
  const v = S.wallShift / 100, ov = $('.wallpaper-shift');
  ov.style.background = v < 0 ? '#000' : '#fff';
  ov.style.opacity = Math.abs(v);
  adaptGlass(); syncControls(); dmgFull();
});
$('#send-notif').addEventListener('click', sendDemoNotif);
document.addEventListener('change', e => { if (e.target.matches('[data-layout-radio]')) setLayout(e.target.value); });

const KEYS = [
  ['Windows', [['Super+Q', 'Open Onyx (terminal)'], ['Super+E', 'Open Lattice (files)'], ['Super+C', 'Close window'], ['Super+V', 'Clipboard history'], ['Super+F', 'Fullscreen'], ['Super+J', 'Flip the split direction'], ['Super+Arrows', 'Move focus'], ['Super+Shift+Arrows', 'Swap window (tiling) or snap (floating)'], ['Super+Drag', 'Move window, or swap tiles'], ['Super+Right-drag', 'Resize a floating window']]],
  ['Workspaces', [['Super+1…9', 'Go to workspace'], ['Super+Shift+1…9', 'Send window to workspace'], ['Super+Scroll', 'Next or previous workspace']]],
  ['Phone', [['Swipe up on the home bar', 'Go home'], ['Swipe up further, or tap the bar', 'App switcher'], ['Swipe sideways on the bar', 'Previous or next app'], ['Swipe a card up', 'Close that app'], ['Super+Tab', 'App switcher']]],
  ['Shell', [['Super', 'Start (tap)'], ['Super+R', 'Search'], ['Super+A', 'Quick settings'], ['Super+N', 'Notification centre'], ['Super+Shift+Space', 'Switch tiling ↔ floating'], ['Esc', 'Close the open panel']]],
];
function openKeys() {
  $('#keys-body').innerHTML = KEYS.map(([h, rows]) => `<h3>${h}</h3>${rows.map(([k, d]) => `<div class="krow"><span>${d}</span><kbd>${k}</kbd></div>`).join('')}`).join('')
    + '<p class="keys-note">In this demo Alt also works as Super, because Hyprland and most desktops keep the Super key for themselves. Click inside the desktop first.</p>';
  $('#keys-dialog').showModal();
}
$('#open-keys').addEventListener('click', openKeys);
$('#keys-close').addEventListener('click', () => $('#keys-dialog').close());

/* ───────────── Hotkeys (Hyprland defaults, Windows shell keys) ───────────── */
let superDown = false, superUsed = false;
const isSuperKey = e => e.key === 'Meta' || e.key === 'OS' || e.key === 'Alt' || e.key === 'Super';
document.addEventListener('keydown', e => {
  if ($('#keys-dialog').open) return;
  if (isSuperKey(e)) { if (!e.repeat) { superDown = true; superUsed = false; } e.preventDefault(); return; }
  if (e.key === 'Escape' && S.switcher) { closeSwitcher(); e.preventDefault(); return; }
  if (e.key === 'Escape') {
    if (propsEl.classList.contains('open')) { hideProps(); e.preventDefault(); return; }
    if (ctxEl.classList.contains('open') || sheetEl.classList.contains('open') || S.open) { closePanels(); hideCtx(); e.preventDefault(); }
    return;
  }
  if (!(e.altKey || e.metaKey)) return;
  superUsed = true;
  const c = e.code, w = focused();
  const digit = /^Digit([1-9])$/.exec(c);
  let done = true;
  if (digit) { if (e.shiftKey) moveToWs(w, +digit[1]); else goWs(+digit[1]); }
  else if (c === 'Space' && e.shiftKey) setLayout(S.layout === 'tiling' ? 'floating' : 'tiling');
  else if (c === 'Tab' && compact()) { if (S.switcher) closeSwitcher(); else openSwitcher(); }
  else if (c === 'KeyQ') launch('onyx');
  else if (c === 'KeyE') launch('lattice');
  else if (c === 'KeyC') { if (w) closeWin(w); }
  else if (c === 'KeyV') { if (w) toggleFloat(w); }
  else if (c === 'KeyF') { if (w) toggleFs(w); }
  else if (c === 'KeyJ') { S.flip[S.ws] = !S.flip[S.ws]; layoutWs(S.ws); }
  else if (c === 'KeyR') { if (S.open !== 'start') openPanel('start'); }
  else if (c === 'KeyA') openPanel('qs');
  else if (c === 'KeyN') openPanel('nc');
  else if (c.startsWith('Arrow') && w) {
    const dir = c.slice(5).toLowerCase();
    if (!e.shiftKey) { const n = neighbor(w, dir); if (n) focus(n.id); }
    else if (floats(w) && !compact()) {
      if (dir === 'up') { w.max = true; layoutWs(w.ws); }
      else if (dir === 'down') { if (w.max) { w.max = false; layoutWs(w.ws); } else minimize(w); }
      else { const r = snapRect(dir); Object.assign(w, { max: false, gx: r.x, gy: r.y, gw: r.w, gh: r.h }); layoutWs(w.ws); }
    } else { const n = neighbor(w, dir); if (n) swap(w, n); }
  } else done = false;
  if (done) e.preventDefault();
});
document.addEventListener('keyup', e => {
  if (!isSuperKey(e)) return;
  e.preventDefault();
  if (superDown && !superUsed && !$('#keys-dialog').open) openPanel('start');
  superDown = false;
});
addEventListener('blur', () => { superDown = false; });

/* ───────────── Start ───────────── */
load();
// Shareable views: ?res=phone&wall=nebula&layout=floating
for (const [k, v] of new URLSearchParams(location.search)) {
  if (k === 'res' && RES[v]) S.res = v;
  if (k === 'app' && APPS[v]) setTimeout(() => appClick(v), 150);
  if (k === 'page') setTimeout(() => openSettings(v), 200);
  if (k === 'drawer') setTimeout(() => { const w = S.wins.find(x => x.app === 'lattice'); if (w) { focus(w.id); $('[data-drawer]', w.body)?.click(); } }, 250);
  if (k === 'wb' && /^-?\d+$/.test(v)) setTimeout(() => { const el = $('#opt-wall'); el.value = v; el.dispatchEvent(new Event('input')); }, 0);
  if (k === 'ws' && /^[1-9]$/.test(v)) setTimeout(() => goWs(+v), 100);
  if (k === 'screens' && ['1', '2', '3'].includes(v)) S.screens = +v;
  if (k === 'open') setTimeout(() => (v === 'switcher' ? openSwitcher() : v === 'home' ? goHome() : openPanel(v)), 2200);
  if (k === 'layout' && ['tiling', 'floating'].includes(v)) S.layout = v;
  if (k === 'wall' && WALLS[v]) S.wall = v;
}
if (!WALLS[S.wall]) S.wall = 'aurora';
desk.dataset.wall = S.wall;
$('.wallpaper', desk).className = 'wallpaper wp-' + S.wall;
desk.dataset.layout = S.layout;
applyFx();
$('#screens-select').value = S.screens;
setRes(S.res);
tick();

const now = Date.now();
notify('system', 'Update ready', 'Crystal 0.1.1 installs at the next restart', now - 2 * 3600e3, true);
notify('lattice', 'Download complete', 'crystal-0.1.iso finished downloading', now - 42 * 60e3, true);
notify('lattice', 'Copy complete', '12 photos copied to Pictures', now - 20 * 60e3, true);
notify('onyx', 'Build finished', 'cargo build --release finished in 41 s', now - 5 * 60e3, true);

launch('lattice', { path: ['Home'] });
launch('onyx', { intro: true });
S.ws = 2; launch('refract', { page: 'desktop' }); launch('beryl', { file: 'notes.txt' });
S.ws = 1; settleLayers(); focusTop();
renderTaskbar();
setTimeout(() => notify('network', 'Connected to crystal-home', 'Wi-Fi 6 · strong signal'), 1600);
