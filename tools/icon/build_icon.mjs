// Rasterize the supplied Orbit SVG for the app, Windows shell and browser extensions.
// Run: npm ci --prefix tools/icon && node tools/icon/build_icon.mjs
import { readFile, writeFile } from 'node:fs/promises';
import { Resvg } from '@resvg/resvg-js';
import pngToIco from 'png-to-ico';

const root = new URL('../../', import.meta.url);
const svg = await readFile(new URL('art/Orbit Download Manager.svg', root), 'utf8');
const sizes = [16, 20, 24, 32, 48, 64, 128, 256];

// Enlarge the ring inside the Windows icon slot and preserve the orbit and satellite.
const windowsSvg = svg
  .replace('viewBox="0 0 128 128"', 'viewBox="6 7 118 118"')
  .replace('<path d="M64 25', '<path transform="translate(-14.08 -14.08) scale(1.22)" d="M64 25');

function rasterize(artwork, size) {
  return new Resvg(artwork, { fitTo: { mode: 'width', value: size } }).render().asPng();
}

const windowsPngs = [];
for (const size of sizes) {
  const png = rasterize(svg, size);
  await writeFile(new URL(`crates/app/assets/icons/app/odm-${size}.png`, root), png);
  if ([16, 32, 48, 128].includes(size)) {
    await writeFile(new URL(`extension/icons/icon-${size}.png`, root), png);
  }
  const windowsPng = rasterize(windowsSvg, size);
  windowsPngs.push(windowsPng);
  if (size !== 256) {
    await writeFile(new URL('crates/app/assets/icons/app/odm-shell-' + size + '.png', root), windowsPng);
  }
  if (size === 256) {
    await writeFile(new URL('crates/app/assets/icons/app/odm-window.png', root), windowsPng);
    await writeFile(new URL('docs/images/logo.png', root), png);
  }
}
await writeFile(new URL('crates/app/assets/icons/app/odm.ico', root), await pngToIco(windowsPngs));
await writeFile(new URL('art/Orbit Download Manager.png', root), rasterize(svg, 1024));
await import('./build_overlay_icons.mjs');
console.log('Built Orbit app, installer, browser extension and README icons.');
