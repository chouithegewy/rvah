/* A web-source video fills the TV. Pages keep their media engine and iframe
 * chain; their mute state, volume slider and controls do not own the remote.
 * Injected at document start in every frame, with no native JavaScript bridge.
 */
(() => {
  'use strict';

  const media = HTMLMediaElement.prototype;
  const properties = { muted: false, defaultMuted: false, volume: 1, controls: false };
  const original = new Map();
  let surface = null;
  let userPaused = false;

  // Keep the real media state correct, rather than just hiding its value.
  // Audio elements are left alone; this policy belongs to the game video.
  for (const [name, value] of Object.entries(properties)) {
    const descriptor = Object.getOwnPropertyDescriptor(media, name);
    original.set(name, descriptor);
    Object.defineProperty(media, name, {
      ...descriptor,
      set(next) { descriptor.set.call(this, this instanceof HTMLVideoElement ? value : next); },
    });
  }

  function prepare(video) {
    for (const [name, value] of Object.entries(properties)) {
      const descriptor = original.get(name);
      if (descriptor.get.call(video) !== value) descriptor.set.call(video, value);
    }
    // Parser-created attributes do not go through JavaScript setters.
    for (const name of ['muted', 'controls']) {
      if (video.hasAttribute(name)) video.removeAttribute(name);
    }
    video.disablePictureInPicture = true;
  }

  const play = media.play;
  media.play = function (...args) {
    if (this instanceof HTMLVideoElement) prepare(this);
    return play.apply(this, args);
  };

  function present(node) {
    if (surface === node && node.isConnected) return;
    for (const old of document.querySelectorAll('[data-rvah-surface], [data-rvah-path]')) {
      old.removeAttribute('data-rvah-surface');
      old.removeAttribute('data-rvah-path');
    }
    surface = node;
    userPaused = false;
    document.documentElement.setAttribute('data-rvah-shown', '');
    if (node instanceof HTMLVideoElement) setTimeout(() => start(node), START_AFTER_MS);
    node.setAttribute('data-rvah-surface', '');
    for (let parent = node.parentElement; parent; parent = parent.parentElement) {
      parent.setAttribute('data-rvah-path', '');
    }
    // A parent cannot read a cross-origin frame's DOM. Announce only that
    // this frame contains the video, so its iframe can fill the parent too.
    if (window.parent !== window) window.parent.postMessage('rvah-video-surface', '*');
  }

  // Some players build their video only once their own poster or play
  // button is clicked, and here those are hidden. While the shown video has
  // nothing to play, the start is passed on to them: the things around the
  // video named like a start control, nearest first, one at a time until
  // the video has a source. Links are never followed.
  const START_AFTER_MS = 2000;
  const START_STEP_MS = 800;
  const STARTS = /play|poster|start/i;
  const NOT_STARTS = /pause|stop|playlist|playback|rate|replay|airplay|display/i;
  let starting = false;

  const waiting = video => video.isConnected && video.paused && video.readyState === 0 &&
    !video.currentSrc && !video.getAttribute('src') && !video.querySelector('source');

  function startControls(video) {
    const found = [];
    let box = video.parentElement;
    for (let up = 0; box && box !== document.documentElement && up < 4; up++, box = box.parentElement) {
      for (const el of box.querySelectorAll('*')) {
        if (el.contains(video) || found.includes(el) || el.closest('a[href], iframe, video')) continue;
        const name = [el.id, el.getAttribute('class'), el.getAttribute('aria-label'), el.getAttribute('title'),
          ...el.getAttributeNames().filter(attribute => attribute.startsWith('data-'))].join(' ');
        if (STARTS.test(name) && !NOT_STARTS.test(name)) found.push(el);
      }
    }
    return found.slice(0, 6);
  }

  function start(video) {
    if (starting || surface !== video || !waiting(video)) return;
    starting = true;
    const controls = startControls(video);
    const step = at => {
      if (surface !== video || !waiting(video) || at >= controls.length) { starting = false; return; }
      controls[at].click();
      setTimeout(() => step(at + 1), START_STEP_MS);
    };
    step(0);
  }

  const css = `
    html, body { margin: 0 !important; padding: 0 !important; width: 100% !important;
      height: 100% !important; overflow: hidden !important; background: #000 !important;
      cursor: none !important; }
    html body, html body * { visibility: hidden !important; cursor: none !important; }
    /* Hidden parts still take space, and on a TV's web view a page wider
       than the screen grows to fit (a live player's buffer bar can be many
       screens wide), moving the video off the screen. Once the video is
       shown, the rest of the page takes none. Other videos keep their box,
       so that a replacement stream can still be found. */
    html[data-rvah-shown] body *:not([data-rvah-path]):not([data-rvah-surface]):not(video) {
      display: none !important; }
    [data-rvah-path] { display: block !important; position: static !important;
      transform: none !important; filter: none !important; perspective: none !important;
      contain: none !important; overflow: visible !important; clip-path: none !important;
      opacity: 1 !important; }
    html body [data-rvah-surface] { visibility: visible !important; display: block !important;
      position: fixed !important; inset: 0 !important; width: 100vw !important;
      height: 100vh !important; min-width: 0 !important; min-height: 0 !important;
      max-width: none !important; max-height: none !important; margin: 0 !important;
      padding: 0 !important; border: 0 !important; object-fit: contain !important;
      opacity: 1 !important; z-index: 2147483647 !important; background: #000 !important; }
    video::-webkit-media-controls, video::-webkit-media-controls-enclosure,
    video::-webkit-media-controls-panel { display: none !important; }
  `;

  function scan() {
    if (!document.documentElement) return;
    if (!document.getElementById('rvah-video-style')) {
      const style = document.createElement('style');
      style.id = 'rvah-video-style';
      style.textContent = css;
      document.documentElement.appendChild(style);
    }
    const videos = Array.from(document.querySelectorAll('video'));
    for (const video of videos) prepare(video);
    // A replacement stream takes over once it plays. Otherwise keep the
    // current surface, or select the largest video when it first appears.
    const playing = videos.find(video => !video.paused && video.readyState >= 2);
    const largest = videos.reduce((best, video) => {
      const area = node => { const r = node.getBoundingClientRect(); return r.width * r.height; };
      return !best || area(video) > area(best) ? video : best;
    }, null);
    const next = playing || (surface instanceof HTMLVideoElement && surface.isConnected ? surface : largest);
    if (next) present(next);
    else if (surface && !surface.isConnected) surface = null;
  }

  new MutationObserver(scan).observe(document, {
    subtree: true, childList: true, attributes: true, attributeFilter: ['muted', 'controls', 'src'],
  });
  document.addEventListener('DOMContentLoaded', scan);

  window.addEventListener('message', event => {
    if (event.data !== 'rvah-video-surface') return;
    const frame = Array.from(document.querySelectorAll('iframe'))
      .find(frame => frame.contentWindow === event.source);
    if (frame && !(surface instanceof HTMLVideoElement)) present(frame);
  });

  for (const name of ['loadedmetadata', 'canplay', 'play', 'playing', 'volumechange']) {
    document.addEventListener(name, event => {
      const video = event.target;
      if (!(video instanceof HTMLVideoElement)) return;
      prepare(video);
      scan();
      if (name === 'canplay' && surface === video && video.paused && !userPaused) {
        video.play().catch(() => {});
      }
    }, true);
  }

  // The native OK/Play-Pause key is a centre tap. Handle it on the video,
  // before a site's click handler can reveal controls or a pop-up.
  document.addEventListener('click', event => {
    if (!event.isTrusted || !(surface instanceof HTMLVideoElement)) return;
    if (waiting(surface)) { start(surface); return; }
    if (surface.readyState < 2) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    userPaused = !surface.paused;
    if (userPaused) surface.pause();
    else { prepare(surface); surface.play().catch(() => {}); }
  }, true);

  // Amazon's WebView (Fire OS) shows a page's video only in the page's own
  // fullscreen mode, which a page may enter only on a user's action. On it
  // the app sends F12 until the video is in fullscreen; the top frame
  // answers by putting its surface (the video, or the iframe holding it) in
  // fullscreen once it has something to show.
  window.addEventListener('keydown', event => {
    if (event.key !== 'F12' || !event.isTrusted) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (window.parent !== window || document.fullscreenElement) return;
    if (!surface || !surface.isConnected) return;
    if (surface instanceof HTMLVideoElement && surface.readyState < 2) return;
    surface.requestFullscreen().catch(() => {});
  }, true);

  // A live feed can stop while the page's player waits for it forever: the
  // picture freezes, not paused, until the page is opened again. A shown
  // video that should be playing but has had nothing to play for this long
  // reloads its own frame, at most MAX_RELOADS times in a row; a minute of
  // steady playback earns them back. A video paused (with OK or by its page)
  // is never frozen. Without session storage, nothing is reloaded.
  const FROZEN_RELOAD_MS = 20000;
  const STEADY_MS = 3 * FROZEN_RELOAD_MS;
  const MAX_RELOADS = 3;
  const RELOADS = 'rvah-reloads';
  const WATCH_MS = 500;
  let frozenFor = 0;
  let steadyFor = 0;

  function reloads() {
    try { return Number(sessionStorage.getItem(RELOADS)) || 0; } catch (e) { return MAX_RELOADS; }
  }
  function setReloads(count) {
    try {
      if (count) sessionStorage.setItem(RELOADS, String(count));
      else sessionStorage.removeItem(RELOADS);
    } catch (e) { /* nothing to count with: no reloads */ }
  }

  setInterval(() => {
    const video = surface instanceof HTMLVideoElement && surface.isConnected ? surface : null;
    if (!video || video.paused || userPaused) { frozenFor = 0; steadyFor = 0; return; }
    if (video.readyState >= HTMLMediaElement.HAVE_FUTURE_DATA) {
      frozenFor = 0;
      steadyFor += WATCH_MS;
      if (steadyFor >= STEADY_MS && reloads()) setReloads(0);
      return;
    }
    steadyFor = 0;
    frozenFor += WATCH_MS;
    if (frozenFor < FROZEN_RELOAD_MS) return;
    frozenFor = 0;
    const done = reloads();
    if (done >= MAX_RELOADS) return;
    setReloads(done + 1);
    location.reload();
  }, WATCH_MS);

  scan();
})();
