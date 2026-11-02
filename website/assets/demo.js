// The "How it works" demo on the home page: the island plays one everyday
// task while the step list beside it follows along, with play and pause.
(function () {
  var root = document.querySelector('.demo');
  if (!root) return;

  var reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  // ---------- Companion ----------
  function rr(x, y, w, h, r) {
    return 'M' + (x + r) + ' ' + y + 'H' + (x + w - r) + 'A' + r + ' ' + r + ' 0 0 1 ' + (x + w) + ' ' + (y + r) +
      'V' + (y + h - r) + 'A' + r + ' ' + r + ' 0 0 1 ' + (x + w - r) + ' ' + (y + h) + 'H' + (x + r) +
      'A' + r + ' ' + r + ' 0 0 1 ' + x + ' ' + (y + h - r) + 'V' + (y + r) + 'A' + r + ' ' + r + ' 0 0 1 ' + (x + r) + ' ' + y + 'Z';
  }
  function eyes(dx, dy, w, h) {
    var r = Math.min(w, h) / 2;
    return rr(17 - w / 2 + dx, 20 - h / 2 + dy, w, h, r) + rr(31 - w / 2 + dx, 20 - h / 2 + dy, w, h, r);
  }
  var BODY = {
    rest: 'M10 36C6.5 36 5 33.5 5 30V20C5 11 12.5 5 24 5C35.5 5 43 11 43 20V30C43 33.5 41.5 36 38 36Z',
    tall: 'M11 36C7.5 36 6 33.5 6 30V18C6 9 13.5 2 24 2C34.5 2 42 9 42 18V30C42 33.5 40.5 36 37 36Z',
    sq: 'M9 36C6 36 4 34 4 31V22C4 13 12 8 24 8C36 8 44 13 44 22V31C44 34 42 36 39 36Z'
  };
  var HAPPY = 'M13.5 22A3.5 3.5 0 0 1 20.5 22H18.6A1.6 1.6 0 0 0 15.4 22ZM27.5 22A3.5 3.5 0 0 1 34.5 22H32.6A1.6 1.6 0 0 0 29.4 22Z';
  var LAG = '#00DACE', AMB = '#E6C14A', GRN = '#5BD68A';
  var MOOD = {
    idle: [BODY.rest, eyes(0, 0, 6, 10), LAG, 'rgba(0,218,206,0.14)'],
    listen: [BODY.tall, eyes(1, -3, 7, 12), LAG, 'rgba(0,218,206,0.42)'],
    think: [BODY.rest, eyes(-2.5, -1, 6, 10), LAG, 'rgba(0,218,206,0.22)'],
    work: [BODY.sq, eyes(0, 0, 7, 4), LAG, 'rgba(0,218,206,0.22)'],
    need: [BODY.tall, eyes(0, -2, 7, 12), AMB, 'rgba(230,193,74,0.36)'],
    done: [BODY.sq, HAPPY, GRN, 'rgba(91,214,138,0.32)'],
    happy: [BODY.rest, HAPPY, LAG, 'rgba(0,218,206,0.24)'],
    type: [BODY.rest, eyes(-3, 1, 6, 10), LAG, 'rgba(0,218,206,0.14)']
  };

  // ---------- Flows ----------
  function esc(s) { return String(s).replace(/[&<>"]/g, function (c) { return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]; }); }
  function card(title, acc, body, btns) {
    var b = btns.map(function (x) { return '<span' + (x[1] ? ' class="go"' : '') + '>' + esc(x[0]) + '</span>'; }).join('');
    return '<div class="d-card"><div class="to"><span class="ic"></span>' + esc(title) +
      (acc ? ' <small>' + esc(acc) + '</small>' : '') + '</div>' + body + '<div class="acts">' + b + '</div></div>';
  }
  function msg(t) { return '<div class="msg">' + esc(t) + '</div>'; }
  function rows(list) {
    return '<div class="d-rows">' + list.map(function (r) {
      return '<div class="d-row' + (r[2] ? ' pick' : '') + '"><b>' + esc(r[0]) + '</b><span>' + esc(r[1]) + '</span></div>';
    }).join('') + '</div>';
  }

  var FLOWS = [
    {
      name: 'Send a message',
      steps: [
        { cap: 'Hold the hotkey and say it.', ms: 3000, mode: 'listen', scene: 'none', cam: 'full', heard: 'Text Mom that I’m running about 20 minutes late, don’t wait for dinner' },
        { cap: 'Cay works out who and what.', ms: 1500, mode: 'line', mood: 'think', scene: 'none', cam: 'full', line: 'Text Mom: running 20 min late', tail: 'finding Mom…' },
        { cap: 'It opens the app on your PC.', ms: 1800, mode: 'line', mood: 'work', scene: 'app', cam: 'full', line: 'Opening WhatsApp', tail: 'step 1 of 3' },
        { cap: 'It finds the right chat.', ms: 1800, mode: 'line', mood: 'work', scene: 'chat', cam: 'full', line: 'Opening chat with Mom', tail: 'step 2 of 3' },
        { cap: 'It types your message.', ms: 2800, mode: 'line', mood: 'work', scene: 'type', cam: 'chat', line: 'Typing your message', tail: 'step 3 of 3' },
        { cap: 'Anything that sends waits for your yes.', ms: 3000, mode: 'card', mood: 'need', scene: 'confirm', cam: 'card', line: 'Check this before I send it', color: AMB,
          card: card('WhatsApp → Mom ❤', '(Personal)', msg('I’m running 20 minutes late, don’t wait for dinner.'), [['Cancel'], ['Send it', 1]]) },
        { cap: 'Then it sends, and Cay tells you.', ms: 2200, mode: 'line', mood: 'done', scene: 'sent', cam: 'chat', line: 'Sent to Mom ❤', color: GRN }
      ]
    }
  ];

  // ---------- Elements ----------
  var list = root.querySelector('.d-steps');
  var playBtn = root.querySelector('.d-play');
  var stage = root.querySelector('.d-stage');
  var isl = root.querySelector('.d-island');
  var face = isl.querySelector('.d-face');
  var faceBody = face.querySelector('.b');
  var faceEyes = face.querySelector('.e');
  var content = isl.querySelector('.d-content');
  var live = root.querySelector('.d-live');
  var canvas = root.querySelector('.d-canvas');
  var composeBox = root.querySelector('.d-compose .ct');
  var SENT_TEXT = 'I’m running 20 minutes late, don’t wait for dinner.';
  var composeTimer = null;

  // What the desktop behind the island shows at each step:
  // none = empty desktop, app = WhatsApp opens full screen, chat = Mom's chat opens,
  // type = Cay types the message, confirm = it waits for "Send it", sent = it lands.
  var ORDER = ['none', 'app', 'chat', 'type', 'confirm', 'sent'];
  function scene(name, instant) {
    var k = ORDER.indexOf(name);
    canvas.classList.toggle('app-open', k >= 1);
    canvas.classList.toggle('chat-open', k >= 2);
    canvas.classList.toggle('sent', k >= 5);
    compose(k === 3 ? 'type' : k === 4 ? 'confirm' : 'clear', instant);
  }

  // The message box in Mom's chat: Cay types into it, waits for "Send it", then it clears.
  function compose(mode, instant) {
    clearInterval(composeTimer);
    canvas.classList.remove('press');
    var n = SENT_TEXT.length;
    // Keep the end of the text in view once it is longer than the box.
    function draw(i) { composeBox.innerHTML = '<span>' + esc(SENT_TEXT.slice(0, i)) + '</span>'; composeBox.scrollLeft = composeBox.scrollWidth; }
    if (mode === 'clear') {
      canvas.classList.remove('typing', 'ready');
      composeBox.innerHTML = '<span class="ph">Type a message</span>';
      return;
    }
    canvas.classList.add('typing');
    var i = 0, tick = 0;
    if (mode === 'confirm' || instant || reduce) { i = n; draw(i); canvas.classList.add('ready'); }
    else draw(0);
    if (instant || reduce) return;
    composeTimer = setInterval(function () {
      if (!playing) return;
      tick++;
      if (mode === 'type') {
        // Start once the view has settled on the chat.
        if (tick > 12 && i < n) { i = Math.min(n, i + 2); draw(i); if (i >= n) { canvas.classList.add('ready'); clearInterval(composeTimer); } }
      } else if (tick === 40) {
        // Just before the step ends, "Send it" gets pressed.
        var go = isl.querySelector('.acts .go');
        if (go) go.classList.add('press');
        canvas.classList.add('press');
        clearInterval(composeTimer);
      }
    }, 60);
  }

  // ---------- Spring (size of the island + slot of the companion) ----------
  function Spring(v) { this.x = v; this.v = 0; this.t = v; this.k = 170; this.c = 22; }
  Spring.prototype.to = function (t, d, b) { this.t = t; this.k = Math.pow(2 * Math.PI / d, 2); this.c = 4 * Math.PI * (1 - b) / d; };
  Spring.prototype.step = function (dt) { var a = -this.k * (this.x - this.t) - this.c * this.v; this.v += a * dt; this.x += this.v * dt; };
  Spring.prototype.snap = function () { this.x = this.t; this.v = 0; };
  var W = new Spring(168), H = new Spring(44), CX = new Spring(69), CS = new Spring(1);

  var raf = 0, lastT = 0;
  function frame(t) {
    var dt = Math.min(0.05, (t - (lastT || t)) / 1000); lastT = t;
    var n = Math.max(1, Math.round(dt * 240));
    for (var i = 0; i < n; i++) { W.step(dt / n); H.step(dt / n); CX.step(dt / n); CS.step(dt / n); }
    paint();
    var moving = [W, H, CX, CS].some(function (s) { return Math.abs(s.x - s.t) > 0.05 || Math.abs(s.v) > 0.05; });
    raf = moving ? requestAnimationFrame(frame) : 0;
    if (!moving) lastT = 0;
  }
  function kick() { if (reduce) { [W, H, CX, CS].forEach(function (s) { s.snap(); }); paint(); return; } if (!raf) raf = requestAnimationFrame(frame); }
  function paint() {
    isl.style.width = W.x.toFixed(1) + 'px';
    isl.style.height = Math.max(0, H.x).toFixed(1) + 'px';
    isl.style.borderBottomLeftRadius = isl.style.borderBottomRightRadius = Math.min(22, Math.max(0, H.x) / 2).toFixed(1) + 'px';
    face.style.transform = 'translateX(' + CX.x.toFixed(1) + 'px) scale(' + CS.x.toFixed(3) + ')';
  }

  // ---------- Showing a step ----------
  var flow = 0, step = 0, playing = false, elapsed = 0, startedAt = 0, timer = 0, typeTimer = 0;

  function setMood(m) {
    var md = MOOD[m] || MOOD.idle;
    faceBody.setAttribute('d', md[0]); faceBody.setAttribute('fill', md[2]);
    faceEyes.setAttribute('d', md[1]);
    face.style.setProperty('--glow', md[3]);
  }

  function place(w, h, side, scale, spring) {
    var cw = 30;
    var x = side === 'center' ? (w - cw) / 2 : side === 'left' ? 12 + cw * (scale - 1) / 2 : w - cw - 12;
    var sp = { morph: [0.5, 0.15], card: [0.55, 0.12], collapse: [0.45, 0], wake: [0.35, 0.25] }[spring];
    W.to(w, sp[0], sp[1]); H.to(h, sp[0], sp[1]);
    CX.to(x, 0.4, 0.2); CS.to(scale, 0.4, 0.2);
    kick();
  }

  function swap(html, after) {
    content.classList.add('out');
    clearTimeout(swap.t);
    swap.t = setTimeout(function () {
      content.innerHTML = html;
      content.classList.remove('out');
      if (after) after();
    }, reduce ? 0 : 90);
  }

  function measureCard() {
    var c = content.querySelector('.d-card');
    return c ? 44 + c.offsetHeight + 10 : 44;
  }

  function show(s, instant) {
    clearInterval(typeTimer);
    isl.classList.toggle('big', s.mode === 'listen');
    var wide = 360;
    if (s.mode === 'listen') {
      setMood('listen');
      place(Math.min(380, wide + 20), 88, 'left', 1.5, 'wake');
      swap('<div class="d-voice"><small>Listening</small><span class="heard"></span></div>', function () {
        var el = content.querySelector('.heard'); var words = s.heard.split(' '); var i = 0;
        var per = Math.max(90, (s.ms * 0.8) / words.length);
        if (instant || reduce) { el.innerHTML = '<span>' + esc(s.heard) + '</span>'; return; }
        typeTimer = setInterval(function () {
          if (!playing) return;
          i++; el.innerHTML = '<span>' + esc(words.slice(0, i).join(' ')) + (i < words.length ? '<i> …</i>' : '') + '</span>';
          if (i >= words.length) clearInterval(typeTimer);
        }, per);
      });
    } else if (s.mode === 'type') {
      setMood('type');
      place(Math.min(340, wide), 44, 'right', 1, 'morph');
      swap('<div class="d-line typing"><span class="txt"></span><span class="caret"></span></div>', function () {
        var el = content.querySelector('.txt'); var i = 0;
        if (instant || reduce) { el.textContent = s.typed; return; }
        el.innerHTML = '<span class="ph">Type a command…</span>';
        setTimeout(function () {
          typeTimer = setInterval(function () {
            if (!playing) return;
            i++; el.textContent = s.typed.slice(0, i);
            if (i >= s.typed.length) clearInterval(typeTimer);
          }, 90);
        }, 700);
      });
    } else if (s.mode === 'line') {
      setMood(s.mood);
      var w = Math.min(Math.max(220, 90 + s.line.length * 7.2 + (s.tail ? 80 : 0)), wide);
      place(w, 44, s.mood === 'happy' ? 'right' : 'left', 1, s.mood === 'done' ? 'collapse' : 'morph');
      swap('<div class="d-line ' + (s.mood === 'happy' ? 'r' : 'l') + '"><span style="color:' + (s.color || '#F3F3F3') + '">' + esc(s.line) + '</span>' +
        (s.tail ? '<em>' + esc(s.tail) + '</em>' : '') + '</div>');
    } else if (s.mode === 'card') {
      setMood(s.mood);
      swap('<div class="d-line r"><span style="color:' + s.color + '">' + esc(s.line) + '</span></div>' + s.card, function () {
        place(Math.min(360, wide), measureCard(), 'right', 1, 'card');
      });
      place(Math.min(360, wide), H.t, 'right', 1, 'card');
    }
    scene(s.scene, instant);
    live.textContent = s.cap;
  }

  function rest() {
    clearInterval(typeTimer);
    clearInterval(composeTimer);
    isl.classList.remove('big');
    setMood('idle');
    place(168, 44, 'center', 1, 'collapse');
    swap('');
  }

  // ---------- Step list ----------
  function renderList() {
    var f = FLOWS[flow];
    list.innerHTML = f.steps.map(function (s, i) {
      return '<li><button type="button" class="d-step" data-i="' + i + '">' +
        '<span class="ring"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="10" class="bg"/><circle cx="12" cy="12" r="10" class="fg"/></svg></span>' +
        '<span class="cap">' + esc(s.cap) + '</span></button></li>';
    }).join('');
    list.querySelectorAll('.d-step').forEach(function (b) {
      b.addEventListener('click', function () { go(+b.getAttribute('data-i')); if (!playing) { userPaused = false; setPlaying(true); } });
    });
  }

  function markList() {
    list.querySelectorAll('.d-step').forEach(function (b, i) {
      b.classList.toggle('done', i < step);
      b.classList.toggle('now', i === step);
      b.setAttribute('aria-current', i === step ? 'step' : 'false');
      var fg = b.querySelector('.fg');
      fg.style.transition = 'none';
      fg.style.strokeDashoffset = i < step ? '0' : '63';
    });
  }

  function runRing() {
    if (step < 0) return;
    var b = list.querySelectorAll('.d-step')[step];
    if (!b) return;
    var fg = b.querySelector('.fg');
    var s = FLOWS[flow].steps[step];
    var left = s.ms - elapsed;
    var start = 63 * (1 - elapsed / s.ms);
    fg.style.transition = 'none';
    fg.style.strokeDashoffset = String(start);
    void fg.getBoundingClientRect();
    if (playing) {
      fg.style.transition = 'stroke-dashoffset ' + left + 'ms linear';
      fg.style.strokeDashoffset = '0';
    }
  }

  // ---------- Camera: frames a part of the 1000 x 625 desktop ----------
  // full = the whole screen with the taskbar, chat = Mom's chat and the message box,
  // card = the island's check card with the chat below it.
  var CAM = { full: [0, 0, 1000, 625], chat: [280, 175, 720, 450], card: [140, 0, 720, 450] };
  var cam = 'full';
  function fit() {
    var sw = stage.clientWidth, sh = stage.clientHeight, r = CAM[cam];
    var z = Math.min(sw / r[2], sh / r[3]);
    var tx = sw / 2 - (r[0] + r[2] / 2) * z, ty = sh / 2 - (r[1] + r[3] / 2) * z;
    tx = Math.min(0, Math.max(sw - 1000 * z, tx));
    ty = Math.min(0, Math.max(sh - 625 * z, ty));
    stage.style.setProperty('--z', z.toFixed(4));
    stage.style.setProperty('--tx', tx.toFixed(1) + 'px');
    stage.style.setProperty('--ty', ty.toFixed(1) + 'px');
    // On small screens the island grows a little so its words stay readable.
    stage.style.setProperty('--is', Math.max(1, Math.min(2, 0.62 / z)).toFixed(3));
  }
  function camera(c) { if (CAM[c] && c !== cam) { cam = c; fit(); } }
  window.addEventListener('resize', fit);

  // step === -1 means "between runs": zoomed out, nothing highlighted.
  function go(i) {
    clearTimeout(timer);
    step = i; elapsed = 0;
    camera(FLOWS[flow].steps[i].cam);
    markList();
    show(FLOWS[flow].steps[step], !playing);
    schedule();
  }

  function schedule() {
    clearTimeout(timer);
    if (step < 0) return;
    runRing();
    if (!playing) return;
    startedAt = performance.now();
    timer = setTimeout(next, FLOWS[flow].steps[step].ms - elapsed);
  }

  function startRun() {
    clearTimeout(timer);
    step = -1; markList();
    scene('none');
    camera('full');
    timer = setTimeout(function () { if (playing) go(0); }, reduce ? 0 : 700);
  }

  function next() {
    elapsed = 0;
    if (step < FLOWS[flow].steps.length - 1) { go(step + 1); return; }
    // End of the run: the view zooms back out with "Sent" still showing,
    // then the island rests, and the demo plays again.
    camera('full');
    timer = setTimeout(function () {
      rest();
      step = -1;
      list.querySelectorAll('.d-step').forEach(function (b) { b.classList.add('done'); b.classList.remove('now'); b.querySelector('.fg').style.strokeDashoffset = '0'; });
      timer = setTimeout(function () { if (playing) startRun(); }, 2600);
    }, 1800);
  }

  function setPlaying(p) {
    if (p === playing) return;
    if (!p && step >= 0) elapsed += performance.now() - startedAt;
    clearTimeout(timer);
    playing = p;
    root.classList.toggle('is-playing', p);
    playBtn.setAttribute('aria-label', p ? 'Pause the demo' : 'Play the demo');
    playBtn.querySelector('.lbl').textContent = p ? 'Pause' : 'Play';
    if (p) {
      if (step < 0) startRun();
      else { var s = FLOWS[flow].steps[step]; if (elapsed >= s.ms) elapsed = s.ms - 1; schedule(); }
    } else if (step >= 0) runRing();
  }

  playBtn.addEventListener('click', function () { userPaused = playing; setPlaying(!playing); });

  // ---------- Only run while it's on screen ----------
  var userPaused = reduce;
  var visible = false;
  if ('IntersectionObserver' in window) {
    // Start only once the whole laptop, down to its base, is on screen.
    // Keep playing while most of the screen stays in view; pause when it leaves.
    var base = root.querySelector('.d-base') || stage;
    new IntersectionObserver(function (es) {
      if (es[0].isIntersecting && !visible) {
        visible = true;
        if (!userPaused) setPlaying(!document.hidden);
      }
    }, { threshold: 0.9 }).observe(base);
    new IntersectionObserver(function (es) {
      if (!es[0].isIntersecting && visible) {
        visible = false;
        if (!userPaused) setPlaying(false);
      }
    }, { threshold: 0.3 }).observe(stage);
  }
  document.addEventListener('visibilitychange', function () {
    if (!userPaused) setPlaying(visible && !document.hidden);
  });

  setMood('idle'); paint();
  renderList();
  step = -1; markList();
  place(168, 44, 'center', 1, 'collapse');
  fit();
  root.classList.add('ready');
})();
