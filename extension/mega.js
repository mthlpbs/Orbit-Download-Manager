// Public MEGA links must be recognized before navigation drops their decryption fragment.
(() => {
  const domains = ["mega.nz", "mega.co.nz", "mega.io"];
  const host = (name) => domains.includes(name) || (name.startsWith("www.") && domains.includes(name.slice(4)));
  const modern = /^\/(file|folder)\/([\w-]{8})\/?$/;
  const fileKey = /^[\w-]{43}=?$/;
  const folderKey = /^[\w-]{22}(?:==)?(?:\/(?:file|folder)\/[\w-]{8})?$/;
  const legacyFile = /^#![\w-]{8}![\w-]{43}=?$/;
  const legacyFolder = /^#F![\w-]{8}![\w-]{22}(?:==)?(?:![\w-]{8})?$/;

  function shareKind(value) {
    if (typeof value !== "string" || !/^https?:\/\//i.test(value)) return null;
    try {
      const url = new URL(value);
      if (!host(url.hostname) || url.username || url.password || url.port) return null;
      const path = modern.exec(url.pathname);
      if (path) return (path[1] === "file" ? fileKey : folderKey).test(url.hash.slice(1)) ? path[1] : null;
      if (url.pathname === "/") {
        if (legacyFile.test(url.hash)) return "file";
        if (legacyFolder.test(url.hash)) return "folder";
      }
    } catch {
      // Invalid URL.
    }
    return null;
  }

  globalThis.__orbitMega = {
    isHost: host,
    matches: (value) => shareKind(value) !== null,
    isFile: (value) => shareKind(value) === "file",
    targets: domains.flatMap((name) => [`*://${name}/*`, `*://www.${name}/*`]),
    // The page script is serialized by executeScript, so pass a pattern source as an argument.
    textPattern: String.raw`https?://(?:www\.)?(?:mega\.nz|mega\.co\.nz|mega\.io)/[^\s<>"'\[\](){};,]+`,
  };
})();
