// Real Chromium regression tests for the document-start script. No npm deps.
// Run: node --test android/test/web-player.test.mjs
// CHROME_BIN may point to a Chrome/Chromium executable.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

// The frozen-video wait is shortened here, so its tests take seconds.
const source = await readFile(new URL('../app/src/main/assets/web-player.js', import.meta.url), 'utf8');
const script = source.replace('const FROZEN_RELOAD_MS = 20000;', 'const FROZEN_RELOAD_MS = 1500;');
const pages = new Map();
const loads = new Map();
const servers = [];
let chrome, profile, cdp, first, second;

// A short silent WAV exercises the browser's actual media engine, without
// a bundled recording, external network, or audible test tone.
const wav = Buffer.alloc(44 + 8000 * 2 * 4);
wav.write('RIFF', 0); wav.writeUInt32LE(wav.length - 8, 4); wav.write('WAVEfmt ', 8);
wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(8000, 24); wav.writeUInt32LE(16000, 28);
wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write('data', 36);
wav.writeUInt32LE(wav.length - 44, 40);

// The start of a half-minute 48 kHz stereo stream: two seconds of it.
const stall = Buffer.alloc(44 + 192000 * 2);
stall.write('RIFF', 0); stall.writeUInt32LE(36 + 192000 * 30, 4); stall.write('WAVEfmt ', 8);
stall.writeUInt32LE(16, 16); stall.writeUInt16LE(1, 20); stall.writeUInt16LE(2, 22);
stall.writeUInt32LE(48000, 24); stall.writeUInt32LE(192000, 28);
stall.writeUInt16LE(4, 32); stall.writeUInt16LE(16, 34); stall.write('data', 36);
stall.writeUInt32LE(192000 * 30, 40);

class CDP {
  pending = new Map();
  contexts = new Map();
  id = 0;
  constructor(socket) {
    this.socket = socket;
    socket.addEventListener('message', event => {
      const m = JSON.parse(event.data);
      if (m.method === 'Runtime.executionContextCreated') this.contexts.set(m.params.context.id, m.params.context);
      if (m.method === 'Runtime.executionContextDestroyed') this.contexts.delete(m.params.executionContextId);
      if (m.method === 'Runtime.executionContextsCleared') this.contexts.clear();
      if (!this.pending.has(m.id)) return;
      const { resolve, reject, timer } = this.pending.get(m.id);
      clearTimeout(timer); this.pending.delete(m.id);
      if (m.error) reject(new Error(JSON.stringify(m.error))); else resolve(m.result);
    });
  }
  send(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++this.id;
      const timer = setTimeout(() => { this.pending.delete(id); reject(new Error(method + ' timed out')); }, 5000);
      this.pending.set(id, { resolve, reject, timer });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async evaluate(expression, contextId) {
    const r = await this.send('Runtime.evaluate', { expression, contextId, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  }
}

async function until(check, message, ms = 8000) {
  const deadline = Date.now() + ms;
  let last;
  while (Date.now() < deadline) {
    try { const value = await check(); if (value) return value; } catch (error) { last = error; }
    await delay(50);
  }
  throw new Error(message, { cause: last });
}

async function server() {
  const s = createServer((request, response) => {
    if (request.url === '/sample.wav') {
      response.writeHead(200, { 'Content-Type': 'audio/wav' }); response.end(wav); return;
    }
    if (request.url === '/stall.wav') {
      // Two seconds of a half-minute stream, then nothing: a live feed
      // that stops while the connection stays open.
      response.writeHead(200, { 'Content-Type': 'audio/wav' });
      response.write(stall);
      return;
    }
    loads.set(request.url, (loads.get(request.url) || 0) + 1);
    const html = pages.get(request.url);
    response.writeHead(html ? 200 : 404, { 'Content-Type': 'text/html' }); response.end(html || 'Missing fixture');
  });
  await new Promise(resolve => s.listen(0, '127.0.0.1', resolve));
  servers.push(s);
  return `http://127.0.0.1:${s.address().port}`;
}

const videoPage = `<!doctype html><title>video fixture</title>
  <header>Page title and navigation</header><button id="overlay" style="position:fixed;z-index:2147483647">Mute / Share / Fullscreen</button>
  <div style="transform:translate(20px, 30px);overflow:hidden;width:320px;height:180px">
    <video id="game" muted controls autoplay loop></video>
  </div>
  <script>
    const game = document.getElementById('game');
    game.muted = true; game.defaultMuted = true; game.volume = 0; game.controls = true;
    game.addEventListener('playing', () => {
      window.atFirstPlay ||= {muted:game.muted, defaultMuted:game.defaultMuted, volume:game.volume, controls:game.controls};
    });
    game.src = '/sample.wav';
    game.play().catch(() => {});
  </script>`;

async function navigate(path, html) {
  pages.set(path, html);
  await cdp.send('Page.navigate', { url: first + path });
  await until(() => cdp.evaluate(`location.pathname === ${JSON.stringify(path)} && document.readyState === 'complete'`), 'Fixture did not load');
}

async function tapCentre() {
  const point = await cdp.evaluate('({x:innerWidth/2,y:innerHeight/2})');
  for (const type of ['mousePressed', 'mouseReleased']) {
    await cdp.send('Input.dispatchMouseEvent', { type, ...point, button: 'left', clickCount: 1 });
  }
}

before(async () => {
  first = await server(); second = await server();
  profile = await mkdtemp(join(tmpdir(), 'rvah-web-player-'));
  let diagnostics = '';
  chrome = spawn(process.env.CHROME_BIN || 'google-chrome', [
    '--headless=new', '--no-sandbox', '--disable-dev-shm-usage', '--no-first-run',
    '--disable-background-networking', '--disable-extensions', '--disable-sync',
    '--autoplay-policy=no-user-gesture-required', '--remote-debugging-port=0',
    '--window-size=1280,720', `--user-data-dir=${profile}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  chrome.stderr.on('data', b => { diagnostics = (diagnostics + b).slice(-5000); });
  const port = await until(async () => {
    if (chrome.exitCode !== null) throw new Error('Chrome exited: ' + diagnostics);
    return (await readFile(join(profile, 'DevToolsActivePort'), 'utf8')).split('\n')[0];
  }, 'Chrome did not start');
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const socket = new WebSocket(targets.find(t => t.type === 'page').webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve, { once: true });
    socket.addEventListener('error', reject, { once: true });
  });
  cdp = new CDP(socket);
  await cdp.send('Runtime.enable'); await cdp.send('Page.enable');
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: script });
});

after(async () => {
  if (cdp) { await cdp.send('Browser.close').catch(() => {}); cdp.socket.close(); }
  if (chrome && chrome.exitCode === null) chrome.kill();
  for (const s of servers) { s.closeAllConnections(); await new Promise(resolve => s.close(resolve)); }
  if (profile) await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
});

test('the first playing frame has sound, even when the page requests muted autoplay', async () => {
  await navigate('/audible', videoPage);
  const initial = await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  assert.deepEqual(initial, { muted: false, defaultMuted: false, volume: 1, controls: false });
  await cdp.evaluate(`game.muted=true; game.defaultMuted=true; game.volume=0; game.controls=true;
    game.setAttribute('muted',''); game.setAttribute('controls','');`);
  await until(() => cdp.evaluate('!game.muted && !game.defaultMuted && game.volume===1 && !game.controls'), 'Page remuted the game');
  await until(() => cdp.evaluate('game.currentTime > 0.1 && !game.paused'), 'Playback stopped');
});

test('only video is visible, fills the viewport, and keeps its aspect ratio', async () => {
  await navigate('/bare', videoPage);
  await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  const result = await cdp.evaluate(`(() => {
    const r = game.getBoundingClientRect();
    return {header:getComputedStyle(document.querySelector('header')).visibility,
      overlay:getComputedStyle(document.getElementById('overlay')).visibility,
      video:getComputedStyle(game).visibility, fit:getComputedStyle(game).objectFit,
      cursor:getComputedStyle(game).cursor, x:r.x, y:r.y,
      receivesTap:document.elementFromPoint(innerWidth/2,innerHeight/2)===game,
      full:r.width===innerWidth && r.height===innerHeight};
  })()`);
  assert.deepEqual(result, { header: 'hidden', overlay: 'hidden', video: 'visible', fit: 'contain', cursor: 'none', x: 0, y: 0, receivesTap: true, full: true });
});

test('OK pauses and resumes without revealing UI or auto-resuming an intentional pause', async () => {
  await navigate('/remote', videoPage);
  await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  await tapCentre();
  assert.equal(await cdp.evaluate('game.paused'), true);
  await cdp.evaluate(`game.dispatchEvent(new Event('canplay', {bubbles:true}))`);
  assert.equal(await cdp.evaluate('game.paused'), true);
  await tapCentre();
  await until(() => cdp.evaluate('!game.paused && !game.muted && !game.controls'), 'Video did not resume audibly');
});

test('nested cross-origin embed frames get the same audible, video-only presentation', async () => {
  pages.set('/inner', videoPage.replace('video fixture', 'inner fixture'));
  pages.set('/middle', `<!doctype html><title>middle fixture</title><p>Embed branding</p><iframe id="inner" src="${first}/inner"></iframe>`);
  await navigate('/outer', `<!doctype html><title>outer fixture</title><p>Page branding</p><iframe id="middle" src="${second}/middle"></iframe>`);
  await until(() => cdp.evaluate(`document.getElementById('middle').hasAttribute('data-rvah-surface')`), 'Nested video did not fill its parent');
  assert.equal(await cdp.evaluate(`document.getElementById('middle').contentDocument === null`), true, 'Fixture must enforce the same-origin boundary');
  const inner = await until(async () => {
    for (const context of cdp.contexts.values()) {
      if (!context.auxData?.isDefault) continue;
      if (await cdp.evaluate(`document.title === 'inner fixture' && !!window.atFirstPlay`, context.id)) return context.id;
    }
  }, 'Nested video did not start');
  assert.deepEqual(await cdp.evaluate('window.atFirstPlay', inner), { muted: false, defaultMuted: false, volume: 1, controls: false });
  const state = await cdp.evaluate(`(() => {const r=game.getBoundingClientRect();return {
    video:getComputedStyle(game).visibility, overlay:getComputedStyle(document.getElementById('overlay')).visibility,
    full:r.width===innerWidth && r.height===innerHeight};})()`, inner);
  assert.deepEqual(state, { video: 'visible', overlay: 'hidden', full: true });
  await tapCentre();
  await until(() => cdp.evaluate('game.paused', inner), 'Centre tap did not reach the cross-origin video');
  await tapCentre();
  await until(() => cdp.evaluate('!game.paused && !game.muted && !game.controls', inner), 'Nested video did not resume audibly');
});

test('a dynamically replaced video inherits sound and hidden controls', async () => {
  await navigate('/replacement', videoPage);
  await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  await cdp.evaluate(`game.pause(); game.remove();
    window.replacement=document.createElement('video'); replacement.id='replacement';
    replacement.setAttribute('muted',''); replacement.setAttribute('controls','');
    replacement.volume=0; replacement.src='/sample.wav'; document.body.append(replacement);`);
  await until(() => cdp.evaluate(`!replacement.paused && !replacement.muted && replacement.volume===1 &&
    !replacement.controls && replacement.hasAttribute('data-rvah-surface')`), 'Replacement did not start audibly');
});

// A player that builds its video only once its own poster is clicked: the
// poster is hidden by the presentation, so the click must be passed on.
const posterPage = `<!doctype html><title>poster fixture</title>
  <div class="player" style="position:relative;width:320px;height:180px">
    <video id="game"></video>
    <a href="https://example.invalid/away" target="_blank" class="play-watermark" onclick="window.left=true">Brand</a>
    <button class="share-button" onclick="window.shared=true">Share</button>
    <div class="player-poster clickable" style="position:absolute;inset:0"
      onclick="window.starts=(window.starts||0)+1; game.src='/sample.wav'; game.loop=true; game.play()">
      <div class="play-wrapper"><svg width="10" height="10"></svg></div>
    </div>
  </div>`;

test('a player waiting behind its hidden poster starts by itself', async () => {
  await navigate('/poster-auto', posterPage);
  await until(() => cdp.evaluate('!game.paused && game.currentTime > 0.1 && !game.muted'), 'Poster player did not start');
  assert.deepEqual(await cdp.evaluate('({starts:window.starts, shared:!!window.shared, left:!!window.left})'),
    { starts: 1, shared: false, left: false });
});

test('OK starts a player waiting behind its hidden poster, then pauses it', async () => {
  await navigate('/poster-tap', posterPage);
  assert.equal(await cdp.evaluate('game.paused && !window.starts'), true);
  await tapCentre();
  assert.equal(await cdp.evaluate('window.starts'), 1, 'OK starts it at once, before it would start by itself');
  await until(() => cdp.evaluate('!game.paused && game.currentTime > 0.1'), 'OK did not start the poster player');
  assert.deepEqual(await cdp.evaluate('({starts:window.starts, shared:!!window.shared, left:!!window.left})'),
    { starts: 1, shared: false, left: false });
  await tapCentre();
  assert.equal(await cdp.evaluate('game.paused'), true);
});

// A live player's buffer bar can grow to several times its track, inside
// the page's hidden controls. On a TV's web view, anything laid out past the
// screen's edge widens the page, and the video centred in a wider box leaves
// the screen: a black picture while the stream plays.
const overflowPage = `<!doctype html><title>overflow fixture</title>
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <div class="player" style="position:relative;width:320px;height:180px">
    <video id="game" autoplay loop src="/sample.wav"></video>
    <div class="media-control"><div class="bar-background" style="position:relative;width:100%;height:4px">
      <div class="bar-fill-1" style="position:absolute;left:0;width:800%;height:4px"></div>
    </div></div>
  </div>
  <script>game.addEventListener('playing', () => { window.atFirstPlay ||= true; });</script>`;

test('page parts wider than the screen do not push the video off it', async () => {
  // A TV's web view at 960x540 CSS pixels lets the page grow to its content.
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 960, height: 540, deviceScaleFactor: 2, mobile: true });
  try {
    await navigate('/overflow', overflowPage);
    await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
    await delay(300);
    const result = await cdp.evaluate(`(() => { const r = game.getBoundingClientRect();
      return {inner: innerWidth + 'x' + innerHeight, page: document.documentElement.scrollWidth,
        video: r.x + ',' + r.y + ' ' + r.width + 'x' + r.height}; })()`);
    assert.deepEqual(result, { inner: '960x540', page: 960, video: '0,0 960x540' });
  } finally {
    await cdp.send('Emulation.clearDeviceMetricsOverride');
  }
});

// A live feed can stop while its player waits for it forever: the picture
// freezes until the page is opened again. The web player does that itself.
const frozenPage = `<!doctype html><title>frozen fixture</title>
  <video id="game" src="/stall.wav"></video>
  <script>game.addEventListener('playing', () => { window.atFirstPlay ||= true; }); game.play().catch(() => {});</script>`;

test('the frozen-video wait is the one the tests shorten', () => {
  assert.notEqual(script, source);
});

// Tests share one tab, and so one session's reload count.
const freshReloads = () => cdp.evaluate(`sessionStorage.removeItem('rvah-reloads')`);

test('a video whose feed stops reloads its page', async () => {
  await navigate('/frozen', frozenPage);
  await freshReloads();
  await until(() => loads.get('/frozen') >= 2, 'Frozen video did not reload its page');
});

test('a frozen video reloads its page at most three times in a row', async () => {
  await navigate('/frozen-cap', frozenPage);
  await freshReloads();
  await until(() => loads.get('/frozen-cap') === 4, 'Frozen video did not reload three times', 20000);
  await delay(4000);
  assert.equal(loads.get('/frozen-cap'), 4);
});

test('a video paused with OK is never reloaded, even with no data', async () => {
  await navigate('/frozen-paused', frozenPage);
  await freshReloads();
  await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  await tapCentre();
  assert.equal(await cdp.evaluate('game.paused'), true);
  await delay(4000);
  assert.equal(loads.get('/frozen-paused'), 1);
});

test('steady playback earns the reloads back', async () => {
  await navigate('/steady', videoPage);
  await cdp.evaluate(`sessionStorage.setItem('rvah-reloads', '3')`);
  await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  await delay(5000);
  await cdp.evaluate(`game.loop = false; game.src = '/stall.wav'; game.play().catch(() => {})`);
  await until(() => loads.get('/steady') >= 2, 'Frozen video did not reload after steady playback');
});

// Amazon's WebView (Fire OS) shows a page's video only in the page's own
// fullscreen mode, which needs a user's action: there the app sends F12.
test('F12 puts the playing video in fullscreen, and the page never sees the key', async () => {
  await navigate('/fullscreen', videoPage.replace('<script>',
    '<script>window.pageKeys = []; addEventListener("keydown", e => pageKeys.push(e.key));'));
  await until(() => cdp.evaluate('window.atFirstPlay'), 'Video did not start');
  await cdp.evaluate(`document.dispatchEvent(new KeyboardEvent('keydown', {key: 'F12', bubbles: true}))`);
  await delay(200);
  assert.equal(await cdp.evaluate('document.fullscreenElement === null'), true, 'A key a script made is no user action');
  for (const type of ['rawKeyDown', 'keyUp']) {
    await cdp.send('Input.dispatchKeyEvent', { type, key: 'F12', code: 'F12', windowsVirtualKeyCode: 123 });
  }
  await until(() => cdp.evaluate('document.fullscreenElement === game'), 'F12 did not put the video in fullscreen');
  assert.deepEqual(await cdp.evaluate('pageKeys'), ['F12'], 'Only the key the script made reached the page');
  await cdp.evaluate('document.exitFullscreen()');
});
