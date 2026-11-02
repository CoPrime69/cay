// Mobile menu. Everything else on the site works without JavaScript.
(function () {
  var nav = document.querySelector('.site-nav');
  var btn = document.querySelector('.menu-btn');
  if (!nav || !btn) return;
  function set(open) {
    nav.classList.toggle('open', open);
    btn.setAttribute('aria-expanded', open ? 'true' : 'false');
    btn.setAttribute('aria-label', open ? 'Close menu' : 'Open menu');
  }
  btn.addEventListener('click', function () { set(!nav.classList.contains('open')); });
  document.addEventListener('keydown', function (e) { if (e.key === 'Escape') set(false); });
  document.addEventListener('click', function (e) { if (!nav.contains(e.target)) set(false); });
  window.addEventListener('resize', function () { if (window.innerWidth > 960) set(false); });
})();
