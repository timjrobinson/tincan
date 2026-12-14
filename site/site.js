// The string between the two cans in the header, and the download buttons.
(function () {
  const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  /* ── 1. Interactive Taut String Physics & Signal Pulse ── */
  const stage = document.getElementById('string-stage');
  const stringPath = document.getElementById('tincan-string');
  const twistPath = document.getElementById('tincan-string-twist');
  const shadowPath = document.getElementById('tincan-string-shadow');
  const pulseGroup = document.getElementById('signal-pulse');
  const pulseCore = document.getElementById('pulse-core');
  const pulseHalo = document.getElementById('pulse-halo');
  const wavesLeft = document.getElementById('waves-left');
  const wavesRight = document.getElementById('waves-right');
  const readout = document.getElementById('line-readout');

  const X0 = 232, X1 = 808, BASE_Y = 123;
  let amplitude = 0;
  let phase = 0;
  let pluckX = 520;
  let pulseT = -1;
  let pulseDir = 1;
  let rafId = null;

  // A point on the string, which is drawn as a quadratic curve from (X0, BASE_Y) through
  // the control point (cx, cy) to (X1, BASE_Y). Both coordinates come from the same `t`,
  // so the pulse stays on the string wherever it was plucked.
  function onString(t, cx, cy) {
    const a = (1 - t) * (1 - t), b = 2 * (1 - t) * t, c = t * t;
    return { x: a * X0 + b * cx + c * X1, y: a * BASE_Y + b * cy + c * BASE_Y };
  }

  function updatePaths(cx, cy) {
    const d = `M ${X0} ${BASE_Y} Q ${cx.toFixed(1)} ${cy.toFixed(1)} ${X1} ${BASE_Y}`;
    const dShadow = `M ${X0} ${BASE_Y + 3} Q ${cx.toFixed(1)} ${(cy + 4).toFixed(1)} ${X1} ${BASE_Y + 3}`;
    stringPath.setAttribute('d', d);
    twistPath.setAttribute('d', d);
    shadowPath.setAttribute('d', dShadow);
  }

  function tick() {
    let active = false;
    let cy = BASE_Y;

    if (amplitude > 0.2) {
      active = true;
      phase += 0.42;
      amplitude *= 0.935;
      cy = BASE_Y + Math.sin(phase) * amplitude;
      updatePaths(pluckX, cy);
    } else if (amplitude !== 0) {
      amplitude = 0;
      updatePaths(520, BASE_Y);
    }

    if (pulseT >= 0 && pulseT <= 1) {
      active = true;
      const progress = pulseDir === 1 ? pulseT : 1 - pulseT;
      const at = onString(progress, pluckX, cy);
      pulseCore.setAttribute('cx', at.x.toFixed(1));
      pulseCore.setAttribute('cy', at.y.toFixed(1));
      pulseHalo.setAttribute('cx', at.x.toFixed(1));
      pulseHalo.setAttribute('cy', at.y.toFixed(1));
      pulseGroup.setAttribute('opacity', String(Math.sin(pulseT * Math.PI)));

      if (pulseT > 0.78) {
        const boost = (0.5 + 0.5 * Math.sin((pulseT - 0.78) / 0.22 * Math.PI)).toFixed(2);
        (pulseDir === 1 ? wavesRight : wavesLeft).setAttribute('opacity', boost);
      }

      pulseT += 0.022;
      if (pulseT > 1) {
        pulseT = -1;
        pulseGroup.setAttribute('opacity', '0');
        wavesLeft.setAttribute('opacity', '0.5');
        wavesRight.setAttribute('opacity', '0.5');
      }
    }

    if (active) {
      rafId = requestAnimationFrame(tick);
    } else {
      rafId = null;
    }
  }

  function triggerPluck(strength, targetX, userTriggered) {
    if (reducedMotion) return;
    pluckX = Math.max(X0 + 80, Math.min(X1 - 80, targetX || 520));
    amplitude = Math.max(amplitude, strength || 18);
    phase = 0;
    pulseDir = pulseDir === 1 ? -1 : 1;
    pulseT = 0;

    if (userTriggered && readout) {
      readout.textContent = pulseDir === 1
        ? 'Encrypted packet sent · Can 01 → Can 02'
        : 'Encrypted packet sent · Can 02 → Can 01';
    }

    if (!rafId) {
      rafId = requestAnimationFrame(tick);
    }
  }

  // Every part of the drawing has to be there: a page edited without one of them should
  // lose the animation, not the download buttons below.
  const drawn = [stage, stringPath, twistPath, shadowPath, pulseGroup, pulseCore, pulseHalo,
    wavesLeft, wavesRight].every(Boolean);

  if (drawn && !reducedMotion) {
    stage.addEventListener('click', function (e) {
      const rect = stage.getBoundingClientRect();
      const ratio = (e.clientX - rect.left) / rect.width;
      triggerPluck(22, ratio * 1040, true);
    });

    // Gentle automatic demonstration pulse shortly after load
    setTimeout(function () {
      triggerPluck(10, 520, false);
    }, 1200);

    setInterval(function () {
      if (!document.hidden && amplitude < 1 && pulseT < 0) {
        triggerPluck(8, 520, false);
      }
    }, 5200);
  }

  /* ── 2. Downloads ──
     Points the download buttons at the files of the latest release, and puts the visitor's
     own system first. Without this (no JavaScript, or GitHub not answering) every button
     still leads to the release page. */
  const ua = navigator.userAgent || '';
  const os = /Windows/.test(ua)
    ? 'windows'
    : /Android/.test(ua)
      ? 'android'
      : /iPhone|iPad/.test(ua)
        ? 'phone'
      : /Mac OS X|Macintosh/.test(ua)
        ? 'mac'
        : /Linux|X11/.test(ua)
          ? (/SteamOS|Steam Deck/i.test(ua) ? 'steam' : 'linux')
          : null;

  const systems = {
    windows: {
      name: 'Windows',
      sub: 'Windows 10 or 11. On first launch choose More info, then Run anyway.',
      cta: 'Download for Windows'
    },
    mac: {
      name: 'Mac',
      sub: 'Apple Silicon and Intel, macOS 11 or later. Allow it in Privacy & Security on first launch.',
      cta: 'Download for Mac'
    },
    linux: {
      name: 'Linux',
      sub: 'AppImage for most distributions, plus .deb (Debian, Ubuntu) and .rpm (Fedora) below.',
      cta: 'Download AppImage'
    },
    android: {
      name: 'Android',
      sub: 'Android 8 or later. New and little tried. Open the file and allow your browser to install it.',
      cta: 'Download for Android'
    },
    steam: {
      name: 'Steam Deck',
      sub: 'In Desktop Mode, mark the AppImage as executable and run it. Add to Steam for Gaming Mode.',
      cta: 'Download AppImage'
    }
  };

  const label = document.getElementById('detected-label');
  const title = document.getElementById('detected-title');
  const sub = document.getElementById('detected-sub');
  const cta = document.getElementById('detected-cta');
  const ctaText = document.getElementById('detected-cta-text');
  const note = document.getElementById('main-note');
  const mine = systems[os];
  const card = mine && document.querySelector('.platform-card[data-os="' + os + '"]');

  function say(el, text) {
    if (el) el.textContent = text;
  }

  if (card) {
    card.classList.add('is-current');
    card.parentNode.insertBefore(card, card.parentNode.firstChild);
    say(label, 'Detected · ' + mine.name);
    say(title, 'Download Tincan for ' + mine.name);
    say(sub, mine.sub);
    say(ctaText, mine.cta);
  } else if (os === 'phone') {
    const text = 'Tincan runs on Windows, Mac, Linux and Android. There is nothing for iPhone yet.';
    say(note, text);
    say(title, 'Not on iPhone yet');
    say(sub, text);
    say(ctaText, 'See the latest release');
  }

  // Only ever a file of this project's own releases, whatever the answer says.
  const DOWNLOADS = 'https://github.com/timjrobinson/tincan/releases/download/';

  fetch('https://api.github.com/repos/timjrobinson/tincan/releases/latest', {
    headers: { Accept: 'application/vnd.github+json' }
  })
    .then(function (res) {
      if (!res.ok) throw new Error(res.status);
      return res.json();
    })
    .then(function (release) {
      const assets = (Array.isArray(release.assets) ? release.assets : []).filter(function (a) {
        return a && typeof a.name === 'string' && typeof a.browser_download_url === 'string' &&
          a.browser_download_url.indexOf(DOWNLOADS) === 0;
      });
      document.querySelectorAll('[data-asset]').forEach(function (link) {
        const suffix = link.getAttribute('data-asset');
        if (!suffix) return;
        const asset = assets.find(function (a) {
          return a.name.endsWith(suffix);
        });
        if (asset) link.href = asset.browser_download_url;
      });
      const version = typeof release.tag_name === 'string' ? release.tag_name.replace(/^v/, '') : '';
      if (/^\d+\.\d+\.\d+$/.test(version)) {
        const when = new Date(release.published_at);
        const date = isNaN(when) ? '' :
          ', released ' + when.toLocaleDateString(undefined, { dateStyle: 'long' });
        say(label, (card ? 'Detected · ' + mine.name : 'Latest release') +
          ' · Version ' + version + date);
      }
      const file = card && card.querySelector('a.platform-dl');
      if (file && cta) cta.href = file.href;
    })
    .catch(function () {});
})();
