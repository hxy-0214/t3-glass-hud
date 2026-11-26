(() => {
  'use strict';
  const el = id => document.getElementById(id);
  const bridge = window.chrome?.webview;
  const token = window.__HUD_TOKEN__ || new URLSearchParams(location.search).get('token');
  const reduce = matchMedia('(prefers-reduced-motion: reduce)');
  const surface = el('surface');
  const finite = Number.isFinite;
  const pct = value => finite(value) ? Number(value.toFixed(1)) + '%' : '—';
  const k = value => {
    if (!finite(value)) return '—';
    if (value >= 1000000) return Number((value / 1000000).toFixed(2)) + 'M';
    if (value >= 1000) return Number((value / 1000).toFixed(1)) + 'k';
    return String(Math.round(value));
  };
  const post = message => bridge?.postMessage(message);
  if (bridge) document.documentElement.classList.add('native');

  const COMPACT = {x: 0, y: 0, width: 54, height: 54, radius: 27, smoothing: 0};

  let caption = '', expanded = false, timer = 0;
  let request = null, last = null;
  let positionSave = Promise.resolve();
  let pressed = null, dragged = false;
  let agySignature = '';
  const hud = el('hud');
  const beam = el('edge-waves');
  const clamp = value => Math.max(0, Math.min(1, value));
  const smooth = value => { const t = clamp(value); return t*t*(3-2*t); };
  const TAU = 2 * Math.PI;
  const wrap = value => value - Math.floor(value);
  const mix = (a, b, t) => a + (b - a) * t;
  const edgeContext = beam.getContext('2d');
  const maskScale = .75, maskPad = 4;
  const maskCanvas = new OffscreenCanvas(270, 147);
  const maskContext = maskCanvas.getContext('2d');
  const waveContext = new OffscreenCanvas(maskCanvas.width, maskCanvas.height).getContext('2d');
  let contour, edgeFrame = 0, lastEdgeFrame = null, parkedPhase;
  let orbitPhase = .32, breathPhase = .72, playbackRate = 1, geometryKey = '', paletteKey = '';
  let profile, edgeColors;
  let morphFrame = 0, morphX = 0, morphY = 0, morphDirection = false;
  const detailReveals = [
    {property: '--primary-reveal', ramp: py => smooth((py - .45) / .38), opacity: 0, from: 0},
    {property: '--secondary-reveal', ramp: py => smooth((py - .64) / .34), opacity: 0, from: 0}
  ];
  let collapseFrom = 0, revealFrom = 0;
  const edgeProfiles = {
    standby: {colors: ['#cbd5e1'], caustic: .10},
    idle: {
      colors: ['#e0f2fe', '#93c5fd', '#38bdf8', '#60a5fa', '#bae6fd'],
      caustic: .24, lap: 7200, breath: 4400, depth: .56, peak: .46, valleys: [.12, .08], echo: .37
    },
    thinking: {
      colors: ['#ede9fe', '#a78bfa', '#60a5fa', '#7363ed', '#c4b5fd'],
      caustic: .42, lap: 3800, breath: 2600, depth: 1, peak: .94, valleys: [.24, .20], echo: .76
    },
    streaming: {
      colors: ['#ecfeff', '#34d399', '#38bdf8', '#0d9488', '#5eead4'],
      caustic: .62, lap: 2600, breath: 2000, depth: 1, peak: .96, valleys: [.22, .18], echo: .76
    },
    warning: {
      colors: ['#fef3c7', '#fbbf24', '#fb923c', '#ea580c', '#fcd34d'],
      caustic: .56, lap: 3200, breath: 2300, depth: 1, peak: .96, valleys: [.24, .20], echo: .76
    }
  };
  const interiorPalettes = {
    standby: {
      arc: ['#e2e8f0', '#cbd5e1', '#94a3b8'], spark: ['#94a3b8', '#cbd5e1', '#e2e8f0'],
      bar: ['#94a3b8', '#cbd5e1', '#e2e8f0']
    },
    idle: {
      arc: ['#f0f9ff', '#93c5fd', '#38bdf8'], spark: ['#60a5fa', '#7dd3fc', '#bae6fd'],
      bar: ['#60a5fa', '#93c5fd', '#bae6fd']
    },
    thinking: {
      arc: ['#f5f3ff', '#c084fc', '#38bdf8'], spark: ['#38bdf8', '#818cf8', '#c084fc'],
      bar: ['#38bdf8', '#818cf8', '#c4b5fd']
    },
    streaming: {
      arc: ['#ecfeff', '#5eead4', '#38bdf8'], spark: ['#38bdf8', '#2dd4bf', '#34d399'],
      bar: ['#38bdf8', '#2dd4bf', '#6ee7b7']
    },
    warning: {
      arc: ['#fef9c3', '#fbbf24', '#f97316'], spark: ['#f97316', '#fbbf24', '#fde68a'],
      bar: ['#f59e0b', '#fbbf24', '#fde68a']
    },
    critical: {
      arc: ['#ffe4e6', '#fb7185', '#f43f5e'], spark: ['#fb923c', '#fb7185', '#fda4af'],
      bar: ['#fb923c', '#fb7185', '#fda4af']
    }
  };
  const coralEdge = ['#ffe4e6', '#fb7185', '#f43f5e', '#be123c', '#fda4af'];
  const mixColor = (a, b, t) => 'color-mix(in oklab, ' + a + ', ' + b + ' ' + (t * 100) + '%)';

  function atmosphere(state, usage, threshold) {
    const thermal = state === 'warning' || state === 'critical';
    const warmStart = Math.min(threshold + 7, 91);
    const warm = thermal ? smooth((usage - warmStart) / (92 - warmStart)) : 0;
    const key = state + '/' + warm;
    if (key === paletteKey) return;
    paletteKey = key;
    hud.dataset.state = state;
    profile = edgeProfiles[thermal ? 'warning' : state];
    edgeColors = thermal ? profile.colors.map((color, i) => mixColor(color, coralEdge[i], warm)) : profile.colors;
    const {arc, spark, bar} = interiorPalettes[thermal ? 'warning' : state];
    const tint = (colors, channel) => thermal
      ? colors.map((color, i) => mixColor(color, interiorPalettes.critical[channel][i], warm))
      : colors;
    const [head, mid, tail] = tint(arc, 'arc');
    const [sparkStart, sparkMid, sparkEnd] = tint(spark, 'spark');
    const [barStart, barMid, barEnd] = tint(bar, 'bar');
    const [edgeCore, causticB, causticC] = state === 'standby' ? arc : edgeColors;
    const causticA = state === 'thinking' ? '#f5d0fe' : edgeCore;
    for (const [name, color] of Object.entries({
      'caustic-a': causticA, 'caustic-b': causticB, 'caustic-c': causticC,
      'caustic-color': causticB,
      'caustic': profile.caustic + .08 * warm,
      'arc-head': head, 'arc-mid': mid, 'arc-tail': tail,
      'spark-start': sparkStart, 'spark-mid': sparkMid, 'spark-end': sparkEnd,
      'bar-start': barStart, 'bar-mid': barMid, 'bar-end': barEnd,
      'dot-core': causticA, 'dot-color': causticB, 'dot-glow': causticC
    })) hud.style.setProperty('--' + name, color);
    syncMotion();
  }

  function cornerGeometry(width, height, radius, smoothing) {
    const budget = Math.min(width, height) / 2;
    const r = Math.min(radius, budget);
    const p = Math.min(r * (1 + smoothing), budget);
    const effective = r > 0 ? Math.min(smoothing, Math.max(0, p / r - 1)) : 0;
    const alpha = Math.PI / 4 * effective;
    const d = r * (1 - Math.cos(alpha));
    const c = alpha > 1e-6 ? d / Math.tan(alpha) : 0;
    const arcStart = r * (1 - Math.sin(alpha));
    const t = Math.tan(alpha / 2);
    const ab = Math.max(0, p - arcStart - c);
    const b = Math.min(ab, .75 * r * t * (1 + t * t)), a = Math.max(0, ab - b);
    return {r, p, alpha, d, arcStart, a, b};
  }

  const quarterTurns = [[1, 0], [0, 1], [-1, 0], [0, -1]];

  function squirclePath(x, y, width, height, {r, p, alpha, d, arcStart, a, b}) {
    const fmt = value => Number(value.toFixed(5));
    const right = x + width, bottom = y + height;
    const corners = [[right, y], [right, bottom], [x, bottom], [x, y]];
    return corners.map(([cx, cy], i) => {
      const [cos, sin] = quarterTurns[i];
      const at = (u, v) => fmt(cx + cos * u - sin * v) + ' ' + fmt(cy + sin * u + cos * v);
      const shoulderIn = alpha ? ' C' + [at(-p + a, 0), at(-p + a + b, 0), at(-arcStart, d)].join(' ') : '';
      const arc = ' A' + fmt(r) + ' ' + fmt(r) + ' 0 0 1 ' + at(-d, arcStart);
      const shoulderOut = alpha ? ' C' + [at(0, p - a - b), at(0, p - a), at(0, p)].join(' ') : '';
      return (i ? ' L' : 'M') + at(-p, 0) + shoulderIn + arc + shoulderOut;
    }).join('') + ' Z';
  }

  function sampleContour(w, h, {r, p, alpha, d, arcStart, a, b}, count) {
    // Each corner is a rotation of the same shoulder, arc and reflected shoulder.
    const x1 = -p + a, x2 = x1 + b, x3 = -arcStart;
    const shoulder = t => {
      const u = 1 - t;
      return u ** 3 * -p + 3 * u*u*t*x1 + 3 * u*t*t*x2 + t ** 3 * x3;
    };
    // Invert shoulder arc length with a short table, then evaluate the cubic and its tangent.
    const steps = 12;
    const lengths = [0];
    if (alpha) {
      let x = -p, y = 0;
      for (let i = 1; i <= steps; i++) {
        const t = i / steps, nextX = shoulder(t), nextY = d * t ** 3;
        lengths.push(lengths[i - 1] + Math.hypot(nextX - x, nextY - y));
        x = nextX;
        y = nextY;
      }
    }
    const shoulderLength = lengths[lengths.length - 1];
    const arcLength = r * (Math.PI / 2 - 2 * alpha);
    const cornerLength = 2 * shoulderLength + arcLength;
    const horizontal = w - 2 * p, vertical = h - 2 * p;
    const length = 4 * cornerLength + 2 * (horizontal + vertical);
    const corners = [[w, 0], [w, h], [0, h], [0, 0]];
    const points = [];
    let corner = 0, start = 0, straight = vertical;
    for (let i = 0; i < count; i++) {
      let at = i * length / count - start;
      while (at >= cornerLength + straight) {
        start += cornerLength + straight;
        corner++;
        straight = corner % 2 ? horizontal : vertical;
        at = i * length / count - start;
      }
      let x, y, nx, ny;
      if (at >= cornerLength) {
        x = 0;
        y = p + at - cornerLength;
        nx = -1;
        ny = 0;
      } else if (at >= shoulderLength && at < shoulderLength + arcLength) {
        const angle = alpha + (at - shoulderLength) / r;
        nx = -Math.sin(angle);
        ny = Math.cos(angle);
        x = r * (-1 - nx);
        y = r * (1 - ny);
      } else {
        const incoming = at < shoulderLength;
        const distance = incoming ? at : cornerLength - at;
        let j = 1;
        while (j < steps && lengths[j] < distance) j++;
        const t = (j - 1 + (distance - lengths[j - 1]) / (lengths[j] - lengths[j - 1])) / steps;
        const u = 1 - t;
        const dx = u*u*a + 2*u*t*b + t*t*(x3 - x2), dy = t*t*d;
        const norm = Math.hypot(dx, dy);
        if (incoming) {
          x = shoulder(t); y = d * t ** 3; nx = -dy / norm; ny = dx / norm;
        } else {
          x = -d * t ** 3; y = -shoulder(t); nx = -dx / norm; ny = dy / norm;
        }
      }
      const [cx, cy] = corners[corner], [cos, sin] = quarterTurns[corner];
      const X = cx + cos*x - sin*y, Y = cy + sin*x + cos*y;
      points.push({x: X, y: Y, nx: cos*nx - sin*ny, ny: sin*nx + cos*ny, s: i / count,
                   angle: wrap(Math.atan2(Y - h / 2, X - w / 2) / TAU + .25)});
    }
    return points;
  }

  function configureContour(path, w, h, dpr, shape, corner) {
    const points = sampleContour(w, h, corner, shape === 'circle' ? 56 : 96);
    const canvasWidth = shape === 'moving' ? 352 : w;
    const canvasHeight = shape === 'moving' ? 188 : h;
    const width = Math.round(canvasWidth * dpr), height = Math.round(canvasHeight * dpr);
    if (beam.width !== width) beam.width = width;
    if (beam.height !== height) beam.height = height;
    beam.style.width = canvasWidth + 'px';
    beam.style.height = canvasHeight + 'px';
    const outer = new Path2D();
    points.forEach(({x, y, nx, ny}, i) => {
      const ox = x + maskPad - nx * 3, oy = y + maskPad - ny * 3;
      if (i === 0) outer.moveTo(ox, oy);
      else outer.lineTo(ox, oy);
    });
    outer.closePath();
    contour = {clip: new Path2D(path), points, outer, reach: new Float32Array(points.length), w, h,
               scaleX: width / canvasWidth, scaleY: height / canvasHeight};
    if (!edgeFrame || parkedPhase) paintEdge();
  }

  // The conic stops and the two depth crests share the same angular phase.
  const echoOffset = .38;
  function paintEdge() {
    if (!contour) return;
    const {clip, points, outer, reach, w, h, scaleX, scaleY} = contour;
    edgeContext.clearRect(0, 0, beam.width, beam.height);
    if (!profile?.lap) return;
    const spread = smooth(morphY);
    const breathWave = .5 + .5 * Math.sin(TAU * breathPhase);
    const breath = mix(.42, 1, breathWave);
    const orbitAngle = TAU * orbitPhase;
    for (let i = 0; i < points.length; i++) {
      const {angle, s} = points[i];
      const phase = wrap(angle - orbitPhase + .5) - .5;
      const echoPhase = wrap(phase + echoOffset + .5) - .5;
      const primary = 1 - smooth(Math.abs(phase) / .25);
      const echo = 1 - smooth(Math.abs(echoPhase) / .19);
      const ripple = .5 + .5 * Math.sin(TAU * mix(3, 6, spread) * s - orbitAngle);
      const orb = 5.6 * mix(.78, 1, profile.depth) * primary * (.80 + .20 * ripple);
      const card = (2.4 + 1.9*ripple + Math.max(primary, .79*echo) * (8.3 - .6*ripple)) * profile.depth;
      reach[i] = mix(orb, card, spread) * breath;
    }

    maskContext.clearRect(0, 0, maskCanvas.width, maskCanvas.height);
    maskContext.setTransform(maskScale, 0, 0, maskScale, 0, 0);
    // Feather the broad base and brighter rim together at mask resolution.
    for (const [fraction, alpha] of [[1, .52], [.38, 1]]) {
      const band = new Path2D(outer);
      for (let i = 0; i < points.length; i++) {
        const {x, y, nx, ny} = points[i];
        const ix = x + maskPad + nx * reach[i] * fraction, iy = y + maskPad + ny * reach[i] * fraction;
        if (i === 0) band.moveTo(ix, iy);
        else band.lineTo(ix, iy);
      }
      band.closePath();
      maskContext.globalAlpha = alpha;
      maskContext.fill(band, 'evenodd');
    }
    maskContext.resetTransform();

    const wave = waveContext.canvas;
    waveContext.clearRect(0, 0, wave.width, wave.height);
    waveContext.filter = 'blur(.75px)';
    waveContext.drawImage(maskCanvas, 0, 0);
    waveContext.filter = 'none';
    waveContext.setTransform(maskScale, 0, 0, maskScale, maskScale * maskPad, maskScale * maskPad);
    const gradient = waveContext.createConicGradient(orbitAngle - Math.PI / 2, w / 2, h / 2);
    const [crest, bank, wake, valley, echo] = edgeColors;
    const stops = [
      [0, crest, profile.peak], [.06, bank, profile.peak * .90],
      [.15, wake, profile.peak * .71], [.25, valley, profile.valleys[0] * spread],
      [.36, valley, profile.valleys[0] * spread], [.52, valley, profile.valleys[0] * spread],
      [1 - echoOffset, echo, profile.echo * spread], [.76, bank, profile.valleys[1] * spread],
      [.82, valley, profile.valleys[1] * spread], [.92, bank, profile.peak * .72], [1, crest, profile.peak]
    ];
    for (const [offset, color, alpha] of stops) {
      gradient.addColorStop(offset, mixColor('transparent', color, alpha * breath));
    }
    waveContext.globalCompositeOperation = 'source-in';
    waveContext.fillStyle = gradient;
    waveContext.fillRect(-maskPad, -maskPad, w + 2*maskPad, h + 2*maskPad);
    waveContext.globalCompositeOperation = 'source-over';
    waveContext.resetTransform();

    edgeContext.save();
    edgeContext.setTransform(scaleX, 0, 0, scaleY, 0, 0);
    edgeContext.clip(clip);
    edgeContext.drawImage(wave, -maskPad, -maskPad, wave.width / maskScale, wave.height / maskScale);
    edgeContext.lineWidth = mix(1, 1.35, spread);
    edgeContext.globalAlpha = .58 * breath;
    edgeContext.strokeStyle = gradient;
    edgeContext.stroke(clip);
    edgeContext.restore();
  }

  function animateEdge(now) {
    edgeFrame = 0;
    const elapsed = lastEdgeFrame === null ? 0 : Math.min(now - lastEdgeFrame, 100);
    lastEdgeFrame = now;
    orbitPhase = wrap(orbitPhase + elapsed * playbackRate / profile.lap);
    breathPhase = wrap(breathPhase + elapsed / profile.breath);
    paintEdge();
    edgeFrame = requestAnimationFrame(animateEdge);
  }

  function syncMotion() {
    const paused = document.hidden || reduce.matches || parkedPhase || !profile?.lap;
    if (paused) {
      cancelAnimationFrame(edgeFrame);
      edgeFrame = 0;
      lastEdgeFrame = null;
    } else if (!edgeFrame) {
      edgeFrame = requestAnimationFrame(animateEdge);
    }
    if (parkedPhase || reduce.matches) [orbitPhase, breathPhase] = parkedPhase || [.18, .25];
    paintEdge();
  }

  window.__hudEdge = {
    get orbitPhase() { return wrap(orbitPhase); },
    get breathPhase() { return breathPhase; },
    get playbackRate() { return playbackRate; },
    get state() { return hud.dataset.state; },
    get shape() { return hud.dataset.shape; },
    setPhase(orbit, breath) {
      parkedPhase = finite(orbit) && finite(breath) ? [wrap(orbit), wrap(breath)] : null;
      syncMotion();
    }
  };

  function applySquircleGeometry(clip) {
    const {x, y, width:w, height:h, radius:r, smoothing:cornerSmoothing} = clip;
    const {canvasWidth = 352, canvasHeight = 188} = clip;
    const p = finite(clip.progress) ? clamp(clip.progress) : clamp((w - 54) / 298);
    const px = finite(clip.px) ? clamp(clip.px) : p;
    const py = finite(clip.py) ? clamp(clip.py) : clamp((h - 54) / 134);
    const direction = clip.expanding ?? expanded;
    if (direction !== morphDirection) {
      if (direction) revealFrom = morphY;
      else collapseFrom = morphY;
      for (const reveal of detailReveals) reveal.from = reveal.opacity;
      morphDirection = direction;
    }
    morphX = px;
    morphY = py;

    const style = hud.style;
    const orbitOpacity = reduce.matches ? 1 : Math.max(1 - smooth(px / .24), smooth((py - .20) / .20));
    const midDots = (!reduce.matches && direction) ? smooth((py - .16) / .18) * (1 - smooth((py - .44) / .16)) : 0;
    style.setProperty('--orbit-opacity', orbitOpacity);
    style.setProperty('--mid-dots', midDots);
    for (const reveal of detailReveals) {
      if (reduce.matches) reveal.opacity = Number(direction);
      else if (direction) {
        const blend = smooth((py - revealFrom) / Math.max(.001, 1 - revealFrom));
        reveal.opacity = clamp(reveal.ramp(py) + (reveal.from - reveal.ramp(revealFrom)) * (1 - blend));
      } else {
        reveal.opacity = reveal.from * smooth(1 - (collapseFrom - py) / Math.max(.001, .35 * collapseFrom));
      }
      style.setProperty(reveal.property, reveal.opacity);
    }
    style.setProperty('--morph-p', p);
    style.setProperty('--morph-px', px);
    style.setProperty('--morph-py', py);
    style.setProperty('--clip-x', x + 'px');
    style.setProperty('--clip-y', y + 'px');
    style.setProperty('--clip-width', w + 'px');
    style.setProperty('--clip-height', h + 'px');
    if (!bridge) {
      style.width = w + 'px';
      style.height = h + 'px';
    }

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const shape = p === 0 && py === 0 ? 'circle' : p === 1 && py === 1 ? 'panel' : 'moving';
    const key = [x, y, w, h, r, cornerSmoothing, dpr, canvasWidth, canvasHeight, shape].join(',');
    if (geometryKey === key) return;
    geometryKey = key;
    const vb = '0 0 ' + (bridge ? canvasWidth : w) + ' ' + (bridge ? canvasHeight : h);
    el('glass-layer').setAttribute('viewBox', vb);
    el('rim-layer').setAttribute('viewBox', vb);

    const corner = cornerGeometry(w, h, r, cornerSmoothing);
    const fill = squirclePath(x, y, w, h, corner);
    el('clip-path-d').setAttribute('d', fill);
    el('glass-fill').setAttribute('d', fill);
    el('glass-sheen').setAttribute('d', fill);
    el('glass-caustic').setAttribute('d', fill);
    const frost = el('glass-frost-rect');
    for (const [key, value] of Object.entries({x,y,width:w,height:h})) frost.setAttribute(key, value);
    el('rim-specular').setAttribute('d', fill);
    el('rim-bevel').setAttribute('d', fill);

    const local = x || y ? squirclePath(0, 0, w, h, corner) : fill;
    const clipPath = 'path("' + local + '")';
    el('blur-core').style.clipPath = clipPath;
    if (!bridge) surface.style.clipPath = clipPath;
    hud.dataset.shape = shape;
    configureContour(local, w, h, dpr, shape, corner);
  }

  function spring(ms, duration, omega) {
    const damping = .92;
    const decay = omega * damping, frequency = omega * Math.sqrt(1 - damping*damping);
    const response = t => 1 - Math.exp(-decay*t)*(Math.cos(frequency*t) + decay/frequency*Math.sin(frequency*t));
    return clamp(response(clamp(ms/duration)*duration/1000)/response(duration/1000));
  }

  function previewMorph(value) {
    cancelAnimationFrame(morphFrame);
    const startX = morphX, startY = morphY, target = Number(value);
    const start = performance.now();
    const draw = time => {
      const ms = time - start, length = value ? 330 : 250;
      const px = startX + (target-startX)*spring(ms, length, value ? 18.5 : 16.5);
      const py = startY + (target-startY)*(value ? spring(ms-54, 276, 16.5) : spring(ms, 230, 16.5));
      const height = 54 + 134*py, k = smooth((py - .30) / .70);
      applySquircleGeometry({x:0, y:0, width:54 + 298*px, height,
                             radius:height*.5*(1-k) + 28*k, smoothing:.60*k,
                             progress:px, px, py, expanding:value});
      if (ms < length) morphFrame = requestAnimationFrame(draw);
    };
    if (reduce.matches) draw(start + 330);
    else morphFrame = requestAnimationFrame(draw);
  }

  function monotonePath(xy) {
    let d = 'M' + xy[0][0].toFixed(2) + ' ' + xy[0][1].toFixed(2);
    const slopes = xy.slice(1).map(([x, y], i) => (y - xy[i][1]) / (x - xy[i][0]));
    const tangents = xy.map((_, i) => {
      if (i === 0) return slopes[0];
      if (i === xy.length - 1) return slopes[i - 1];
      return slopes[i-1]*slopes[i] > 0 ? (slopes[i-1] + slopes[i])/2 : 0;
    });
    slopes.forEach((s, i) => {
      if (!s) tangents[i] = tangents[i+1] = 0;
      else {
        const length = Math.hypot(tangents[i]/s, tangents[i+1]/s);
        if (length > 3) { tangents[i] *= 3/length; tangents[i+1] *= 3/length; }
      }
    });
    slopes.forEach((_, i) => {
      const [x, y] = xy[i], [nx, ny] = xy[i+1], dx = (nx-x)/3;
      d += ' C' + [x+dx, y + dx*tangents[i], nx-dx, ny - dx*tangents[i+1], nx, ny]
        .map(v => v.toFixed(2)).join(' ');
    });
    return d;
  }

  let sparkBounds, sparkKey;
  function spark(values, live) {
    let points = values;
    const line = el('trend'), fill = el('trend-fill'), tip = el('trend-tip'), halo = el('trend-tip-halo');
    tip.setAttribute('visibility', points.length ? 'visible' : 'hidden');
    halo.setAttribute('visibility', points.length && live ? 'visible' : 'hidden');
    if (!points.length) {
      line.setAttribute('d', '');
      fill.setAttribute('d', '');
      return;
    }
    if (points.length === 1) points = [points[0], points[0]];
    const low = Math.min(...points), high = Math.max(...points);
    const span = Math.max(8, high*.25, (high-low)*1.22);
    const center = (high+low)/2;
    const target = [center-span/2, center+span/2];
    const key = points.join(',');
    if (key !== sparkKey) {
      sparkKey = key;
      sparkBounds = sparkBounds ? sparkBounds.map((b, i) => b*.68 + target[i]*.32) : target;
    }
    const bottom = Math.min(low-span*.08, sparkBounds[0]);
    const top = Math.max(high+span*.08, sparkBounds[1]);
    const xy = points.map((value, i) => [2 + 202*i/(points.length-1), 24 - 21*(value-bottom)/(top-bottom)]);
    const d = monotonePath(xy);
    line.setAttribute('d', d);
    fill.setAttribute('d', d + ' L204 28 L2 28 Z');
    for (const dot of [tip, halo]) {
      dot.setAttribute('cx', '204');
      dot.setAttribute('cy', xy.at(-1)[1].toFixed(2));
    }
  }

  function setBar(node, value) {
    const width = finite(value) ? Math.max(0, Math.min(100, value)) : 0;
    const track = node.parentElement;
    node.style.width = width + '%';
    track.toggleAttribute('data-value', finite(value));
    track.dataset.empty = String(!finite(value) || value <= 0);
    track.dataset.low = String(finite(value) && value <= 15);
    const bucket = track.closest('.bucket');
    if (bucket) bucket.dataset.low = track.dataset.low;
  }

  function quotas(week) {
    const codex = week?.codex, agy = week?.antigravity;
    el('codex-value').textContent = pct(codex?.remaining_pct);
    setBar(el('codex-fill'), codex?.remaining_pct);
    el('codex-quota').title = codex?.reset_in_human || week?.codex_hint || '等待周额度';

    const rows = agy?.groups || [];
    const signature = JSON.stringify([rows, agy?.state, agy?.source]);
    if (signature === agySignature) return;
    agySignature = signature;
    const container = el('agy-groups');
    container.replaceChildren();
    for (const [index, row] of rows.entries()) {
      const cell = document.createElement('span');
      cell.className = 'bucket';
      const name = document.createElement('small');
      name.className = 'quota-name';
      name.textContent = index === 0
        ? (row.label === '账号' ? 'Antigravity' : 'Antigravity ' + row.label)
        : row.label;
      cell.setAttribute('aria-label', 'Antigravity ' + row.label + ' 周额度剩余 ' + pct(row.remaining_pct));
      const reading = document.createElement('b');
      reading.textContent = pct(row.remaining_pct);
      const track = document.createElement('i');
      track.className = 'track';
      const fill = document.createElement('i');
      track.append(fill);
      cell.append(name, track, reading);
      setBar(fill, row.remaining_pct);
      container.append(cell);
    }
    if (!rows.length) {
      const placeholder = document.createElement('span');
      placeholder.className = 'placeholder';
      placeholder.textContent = 'Antigravity　' + (agy?.state === 'loading' ? '读取中…' : '—');
      container.append(placeholder);
    }
    const cached = agy?.state === 'cached' ? ' · 最近一次成功读取' : '';
    el('agy-quota').title = rows.length ? agy.source + cached : '等待 Antigravity 上报周额度';
  }

  let tokenizer, streamKey, liveRate, liveCount, liveSeconds, job = 0;
  let scope, sparkSeries = [], settledByMode = Object.create(null);

  function appendRates(values) {
    sparkSeries = [...sparkSeries, ...values.filter(finite)].slice(-24);
  }

  function recordSettled(active) {
    const mode = active.speed_mode || 'default';
    const entry = settledByMode[mode] ??= {history: [], end: null};
    const history = (active.tps_history || []).filter(finite).slice(-24);
    const end = active.sample_ended_at;
    let overlap = Math.min(entry.history.length, history.length);
    while (overlap && entry.history.slice(-overlap).some((value, i) => value !== history[i])) overlap--;
    if (overlap < history.length) appendRates(history.slice(overlap));
    else if (end != null && end !== entry.end) appendRates([active.tok_per_sec]);
    if (history.length) entry.history = history;
    if (end != null) entry.end = end;
  }

  function updateLive(active, windowSample) {
    if (active) {
      const next = JSON.stringify([active.thread_id, active.model_id]);
      if (scope !== next) {
        scope = next;
        sparkSeries = [];
        settledByMode = Object.create(null);
        sparkBounds = sparkKey = streamKey = liveRate = liveCount = liveSeconds = null;
        job++;
      }
      recordSettled(active);
    }
    if (!windowSample) {
      if (streamKey !== null) job++;
      streamKey = liveRate = liveCount = liveSeconds = null;
      return;
    }
    const key = JSON.stringify([windowSample.item, windowSample.ended_at]);
    if (key === streamKey) return;
    streamKey = key;
    if (!tokenizer) {
      tokenizer = new Worker('/stream-worker.js');
      tokenizer.onmessage = ({data}) => {
        if (data.id !== job || !last?.stream_window) return;
        liveCount = data.tokens;
        liveSeconds = last.stream_window.seconds;
        liveRate = liveCount / liveSeconds;
        appendRates([liveRate]);
        render(last);
      };
      tokenizer.onerror = () => {
        tokenizer.terminate();
        tokenizer = streamKey = liveRate = liveCount = liveSeconds = null;
        job++;
        render(last);
      };
    }
    tokenizer.postMessage({id: ++job, text: windowSample.text});
  }

  function setState(snap) {
    const active = snap?.active, usage = active?.used_pct;
    const threshold = snap?.settings?.warn_usage_pct ?? 80;
    const generating = Boolean(active?.is_generating);
    const state = !active ? 'standby'
      : finite(usage) && usage >= 92 ? 'critical'
      : finite(usage) && usage >= threshold ? 'warning'
      : generating && (active.activity_state === 'streaming' ||
                       (finite(liveRate) && active.activity_state !== 'reasoning')) ? 'streaming'
      : generating ? 'thinking' : 'idle';
    hud.dataset.flow = generating ? 'active' : 'idle';
    hud.dataset.live = String(finite(liveRate));
    atmosphere(state, usage, threshold);
  }

  let displayedUsage = null, targetUsage = null, usageScope, arcFrame = 0;

  function paintUsage() {
    const v = displayedUsage ?? 0;
    const visibility = v > 0 ? 'visible' : 'hidden';
    const arc = el('arc'), index = el('index-mark');
    arc.style.strokeDashoffset = String(100 - v);
    arc.style.visibility = visibility;
    index.setAttribute('transform', 'rotate(' + 3.6 * v + ' 22 22)');
    index.setAttribute('visibility', visibility);
  }

  function setUsage(usage) {
    const next = finite(usage) ? Math.max(0, Math.min(100, usage)) : null;
    const snap = displayedUsage === null || scope !== usageScope || next === null || reduce.matches;
    if (!snap && next === targetUsage) return;
    cancelAnimationFrame(arcFrame);
    arcFrame = 0;
    usageScope = scope;
    targetUsage = next;
    if (snap) {
      displayedUsage = targetUsage;
      paintUsage();
      return;
    }

    const from = displayedUsage, start = performance.now();
    function animateUsage(now) {
      const t = clamp((now - start) / 320);
      displayedUsage = mix(from, targetUsage, 1 - (1 - t) ** 3);
      paintUsage();
      arcFrame = t < 1 ? requestAnimationFrame(animateUsage) : 0;
    }
    arcFrame = requestAnimationFrame(animateUsage);
  }

  function render(snap, offline = false) {
    const active = snap?.active, usage = active?.used_pct;
    const generating = !offline && Boolean(active?.is_generating);
    setState(snap);
    const live = finite(liveRate);
    const tps = live ? liveRate : active?.tok_per_sec;
    playbackRate = generating && (live || active?.current_sample) && finite(tps) &&
        (hud.dataset.state === 'streaming' || hud.dataset.state === 'warning' || hud.dataset.state === 'critical')
      ? 1 - 1.2*Math.expm1(-Math.max(0, tps)/55) : 1;
    el('percent').textContent = finite(usage) ? Math.round(usage) + '%' : '—';
    setUsage(usage);
    const action = expanded ? '收起' : '展开';
    surface.setAttribute('aria-label', action + '当前对话指标，上下文 ' + el('percent').textContent);

    const connectState = snap?.connect_state;
    const connectLabel = {pending: '等待远端确认', offline: '远端连接不可用',
                          ambiguous: '会话同名，请指定来源', missing: '未找到当前会话'}[connectState];
    el('model').textContent = offline ? '连接中…' : (active?.model || active?.provider || connectLabel || '等待当前对话');
    el('model').title = active?.model_id && active.model_id !== active.model
      ? `${active.model} (${active.model_id})`
      : (active?.model || connectLabel || '');
    if (active?.model_is_selection) el('model').title = `T3 已选模型：${active.model}`;

    const tagEl = el('model-tag');
    const modelTag = connectState === 'local_peer_offline' ? '本机' : active?.model_tag || (connectState === 'remote' ? '远端' : '');
    tagEl.title = connectState === 'local_peer_offline' ? '远端暂时不可用，当前显示本机会话' : '';
    if (!offline && modelTag) {
      tagEl.textContent = modelTag;
      tagEl.classList.remove('hidden');
    } else {
      tagEl.textContent = '';
      tagEl.classList.add('hidden');
    }

    el('used').textContent = k(active?.used_tokens);
    el('limit').textContent = k(active?.max_tokens);

    const pillEl = el('ctx-pill');
    if (finite(active?.cached_pct) && active.cached_pct > 0) {
      pillEl.textContent = `缓存 ${Math.round(active.cached_pct)}%`;
      pillEl.classList.remove('hidden');
    } else if (finite(active?.used_tokens) && finite(active?.max_tokens) && active.max_tokens > active.used_tokens) {
      pillEl.textContent = `剩余 ${k(active.max_tokens - active.used_tokens)}`;
      pillEl.classList.remove('hidden');
    } else {
      pillEl.classList.add('hidden');
    }

    const measured = finite(tps);
    const turn = active?.speed_mode === 'last_turn';
    const badge = el('speed-label');
    const waiting = {reasoning:'思考中', working:'执行中'};
    const thermalBadge = {warning: '预警', critical: '临界'}[hud.dataset.state];
    badge.textContent = live ? '实时估算' : generating && waiting[active.activity_state] ? waiting[active.activity_state]
      : thermalBadge || (!measured && generating ? '待上报' : '');
    badge.classList.toggle('hidden', !badge.textContent);
    el('tps').textContent = measured ? tps.toFixed(1) : '—';
    const tokens = active?.last_step_tokens, seconds = active?.last_step_duration_sec;
    el('speed').title = live
      ? '本地 o200k_base 分词 · 新增文本 ' + liveCount + ' token ÷ ' + Number(liveSeconds.toFixed(3)) + ' 秒'
      : measured && finite(tokens) && finite(seconds)
      ? (turn ? '整轮（含工具等待）' : '模型步骤') + ' · ' + tokens.toLocaleString('zh-CN') +
        ' 个输出 token ÷ ' + Number(seconds.toFixed(3)) + ' 秒'
      : '等待提供方上报输出 token 和对应耗时';
    spark(active ? sparkSeries : [], live);

    el('peak-tps').textContent = finite(active?.peak_tok_per_sec) ? active.peak_tok_per_sec.toFixed(1) : '—';
    el('avg-tps').textContent = finite(active?.avg_tok_per_sec) ? active.avg_tok_per_sec.toFixed(1) : '—';
    el('total-out').textContent = k(active?.total_output_tokens);
    const totalLabel = active?.total_scope === 'reported_turns' ? '已结算主代理轮次' : '提供方会话';
    el('total-out').title = finite(active?.total_output_tokens)
      ? totalLabel + '累计 ' + active.total_output_tokens.toLocaleString('zh-CN') + ' 个输出 token' : '';

    quotas(snap?.weekly);
  }

  function cancelPoll() {
    clearTimeout(timer);
    const previous = request;
    request = null;
    previous?.abort();
  }

  async function refresh(clearSelection = false) {
    clearTimeout(timer);
    if (document.hidden) return;
    if (!token || (bridge && !expanded && !caption && !clearSelection)) {
      updateLive(null, null);
      render(null);
      return;
    }
    const controller = new AbortController();
    request = controller;
    const timeout = setTimeout(() => controller.abort(), 5000);
    let delay = 1100;
    try {
      const query = new URLSearchParams({win_title: caption, details: expanded ? '1' : '0'});
      const response = await fetch('/api/snapshot?' + query, {
        headers: {'X-Hud-Token': token}, cache: 'no-store', signal: controller.signal
      });
      if (!response.ok) throw new Error(String(response.status));
      const snap = await response.json();
      if (request === controller) {
        last = snap;
        updateLive(snap.active, snap.active?.is_generating ? snap.stream_window : null);
        render(snap);
        delay = snap.active?.is_generating ? 650 : 1400;
      }
    } catch {
      if (request === controller) {
        last = null;
        updateLive(null, null);
        render(null, true);
      }
    } finally {
      clearTimeout(timeout);
      if (request === controller) {
        request = null;
        if (!bridge || expanded || caption) timer = setTimeout(refresh, delay);
      }
    }
  }

  function setOpen(value) {
    if (expanded === value) return;
    expanded = value;
    el('hud').dataset.open = String(value);
    surface.setAttribute('aria-expanded', String(value));
    if (value) surface.setAttribute('aria-describedby', 'details');
    else surface.removeAttribute('aria-describedby');
    el('details').setAttribute('aria-hidden', String(!value));
    if (!bridge) previewMorph(value);
    post({type: 'presentation', expanded: value, animate: !reduce.matches});
    cancelPoll();
    render(last);
    refresh();
  }

  surface.addEventListener('pointerdown', event => {
    if (event.button !== 0) return;
    pressed = {x: event.screenX, y: event.screenY, id: event.pointerId};
    dragged = false;
    surface.setPointerCapture(event.pointerId);
  });
  surface.addEventListener('pointermove', event => {
    if (!pressed || event.pointerId !== pressed.id || dragged) return;
    if (Math.hypot(event.screenX - pressed.x, event.screenY - pressed.y) >= 5) {
      dragged = true;
      post({type: 'dragStart'});
    }
  });
  surface.addEventListener('pointerup', () => { pressed = null; });
  surface.addEventListener('pointercancel', () => { pressed = null; dragged = true; });
  surface.addEventListener('click', event => {
    if (dragged && event.detail !== 0) {
      dragged = false;
      return;
    }
    setOpen(!expanded);
  });
  surface.addEventListener('keydown', event => {
    if (event.key === 'Escape' && expanded) {
      event.preventDefault();
      setOpen(false);
    }
  });

  async function savePosition({right, bottom, monitor}) {
    if (!token) return;
    try {
      await fetch('/api/settings', {
        method: 'POST',
        headers: {'X-Hud-Token': token, 'Content-Type': 'application/json'},
        body: JSON.stringify({free_right: right, free_bottom: bottom, free_monitor: monitor})
      });
    } catch {}
  }
  bridge?.addEventListener('message', event => {
    const msg = event.data;
    if (msg?.type === 'glassClip' && [msg.x, msg.y, msg.width, msg.height].every(finite)) {
      applySquircleGeometry(msg);
    }
    if (msg?.type === 'winTitle' && typeof msg.title === 'string' && msg.title !== caption) {
      cancelPoll();
      caption = msg.title;
      last = null;
      updateLive(null, null);
      render(null);
      refresh(!caption);
    }
    if (msg?.type === 'savePosition') positionSave = positionSave.then(() => savePosition(msg));
  });

  reduce.addEventListener('change', () => {
    syncMotion();
    if (!reduce.matches) return;
    setUsage(targetUsage);
    if (bridge) post({type:'presentation', expanded, animate:false});
    else previewMorph(expanded);
  });
  document.addEventListener('visibilitychange', () => {
    syncMotion();
    cancelPoll();
    if (!document.hidden) refresh();
  });
  syncMotion();

  applySquircleGeometry(COMPACT);
  render(null);
  post({type: 'ready'});
  if (!bridge) refresh();
})();

