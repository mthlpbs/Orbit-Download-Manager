// Public MEGA links must be recognized before navigation drops their decryption fragment.
(() => {
  const domains = ["mega.nz", "mega.co.nz", "mega.io"];
  const host = (name) => domains.includes(name) || (name.startsWith("www.") && domains.includes(name.slice(4)));
  const modern = /^\/(file|folder)\/([\w-]{8})\/?$/;
  const fileKey = /^[\w-]{43}=?$/;
  const folderKey = /^[\w-]{22}(?:==)?(?:\/(?:file|folder)\/[\w-]{8})?$/;
  const legacyFile = /^#![\w-]{8}![\w-]{43}=?$/;
  const legacyFolder = /^#F![\w-]{8}![\w-]{22}(?:==)?(?:![\w-]{8})?$/;

  function matches(value) {
    if (typeof value !== "string" || !/^https?:\/\//i.test(value)) return false;
    try {
      const url = new URL(value);
      if (!host(url.hostname) || url.username || url.password || url.port) return false;
      const path = modern.exec(url.pathname);
      if (path) return (path[1] === "file" ? fileKey : folderKey).test(url.hash.slice(1));
      return url.pathname === "/" && (legacyFile.test(url.hash) || legacyFolder.test(url.hash));
    } catch {
      return false;
    }
  }

  globalThis.__orbitMega = {
    matches,
    targets: domains.flatMap((name) => [`*://${name}/*`, `*://www.${name}/*`]),
    // The page script is serialized by executeScript, so pass a pattern source as an argument.
    textPattern: String.raw`https?://(?:www\.)?(?:mega\.nz|mega\.co\.nz|mega\.io)/[^\s<>"'\[\](){};,]+`,
  };
})();
