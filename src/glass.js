// Glass or solid. `solid` comes from the app: Ops' Glass or Solid switch, or the Mac's own Reduce transparency and
// Increase contrast (WebKit can't ask for the first). Windows answers through the media queries.
function glass(solid) {
  const asked = q => matchMedia(q).matches;
  document.querySelector('link[href="glass.css"]').disabled = !!solid || asked('(prefers-reduced-transparency: reduce)') || asked('(prefers-contrast: more)');
}
glass(window.__SR_DESKTOP__ && window.__SR_DESKTOP__.solid);
