// Orbit Download Manager's link watcher (a content script, in every page and frame):
//  - a link clicked with the configured skip key is the browser’s to download (background.js
//    leaves its download alone), the key the app's help names for it. The background hears of
//    it as the button goes down, before the browser can start a download (Chromium and Safari
//    download such a link themselves at the click). Firefox does nothing with that click (its
//    Alt+click saves a link only with browser.altClickSave set, off by default), so there the
//    link is followed as a plain click follows it, once the background knows (#332);
//  - Safari only: it has no downloads API, so background.js can't take a download from the
//    browser. The click on a link to a file type Options lists is held here instead and offered
//    to the app (message `link`); if the app doesn't take it, the click goes on as if never held.
(() => {
  // One watcher per page: a copy cut off from the extension (after an update) gives way.
  const prev = globalThis.__odmPage;
  if (prev && typeof prev === "object" && prev.alive()) return;
  if (prev && typeof prev.stop === "function") prev.stop();
  globalThis.__mdmPage?.stop?.(); // A tab that is still open from the previous extension.
  const ext = globalThis.browser ?? globalThis.chrome;
  const SAFARI = Boolean(ext.runtime.getManifest?.().browser_specific_settings?.safari);
  const FIREFOX = /^moz-extension:/i.test(ext.runtime.getURL?.("") || "");

  const tell = (message) => {
    try {
      return ext.runtime.sendMessage(message).catch(() => null);
    } catch {
      // The extension was updated or removed since this page loaded: nothing to tell.
      return Promise.resolve(null);
    }
  };

  let feedbackHost;
  let feedbackTimer;
  const showRefreshFeedback = (message, sender) => {
    if (sender.id !== ext.runtime.id || message?.type !== "link-refresh-resuming") return;
    const page = new URL(location.href);
    page.hash = "";
    if (message.page !== page.href || !document.documentElement) return;

    feedbackHost?.remove();
    clearTimeout(feedbackTimer);
    const host = document.createElement("div");
    const notice = document.createElement("div");
    notice.setAttribute("popover", "manual");
    notice.setAttribute("role", "status");
    notice.setAttribute("aria-atomic", "true");
    notice.style.cssText = "box-sizing:border-box;position:fixed;inset:auto 0 24px;margin:0 auto;"
      + "width:max-content;max-width:calc(100% - 32px);padding:10px 16px;border:0;"
      + "border-radius:24px;background:linear-gradient(145deg,#ffffff26,transparent 55%),#081425ce;backdrop-filter:blur(18px) saturate(150%);color:#fff;font:14px/1.45 system-ui,sans-serif;"
      + "box-shadow:inset 0 1px #fff6,0 4px 16px #03112233;z-index:2147483647;pointer-events:none";
    host.attachShadow({ mode: "closed" }).append(notice);
    document.documentElement.append(host);
    feedbackHost = host;
    notice.showPopover?.();
    requestAnimationFrame(() => {
      notice.textContent = "Link sent to Orbit. Resuming download…";
    });
    feedbackTimer = setTimeout(() => host.remove(), 7000);
  };
  ext.runtime.onMessage?.addListener(showRefreshFeedback);

  // ---- Safari: the file types to hold links for (Options, as background.js keeps them) --------

  let skipKey = "Alt";
  const learnSkip = (value) => { skipKey = ["Alt", "Ctrl", "Shift"].includes(value) ? value : "Alt"; };
  const skipping = (event) => Boolean(event[{ Alt: "altKey", Ctrl: "ctrlKey", Shift: "shiftKey" }[skipKey]]);
  ext.storage.local.get({ skipKey: "Alt" }).then((prefs) => learnSkip(prefs.skipKey), () => {});
  let patterns = [];
  // The app's Torrent settings leave .torrent files to the browser (#1058).
  let noTorrents = false;
  let captureTorrents = true;
  const learn = (rules) => {
    noTorrents = Boolean(rules && rules.torrents === false);
    // As background.js typePatterns reads the list: names separated by spaces, `*` any run.
    patterns =
      rules && rules.capture
        ? String(rules.types || "")
            .split(/\s+/)
            .filter(Boolean)
            .map((t) => new RegExp("^" + t.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*") + "$", "i"))
        : [];
  };
  const onStorage = (changes, area) => {
    if (area !== "local") return;
    if (changes.captureTorrents) captureTorrents = changes.captureTorrents.newValue !== false;
    if (SAFARI && changes.rules) learn(changes.rules.newValue);
    if (changes.skipKey) learnSkip(changes.skipKey.newValue);
  };
  ext.storage.onChanged.addListener(onStorage);
  if (SAFARI) {
    ext.storage.local.get({ rules: null, captureTorrents: true }).then((v) => { captureTorrents = v.captureTorrents !== false; learn(v.rules); }, () => {});
    // Safari's background script sees no downloads, so nothing else would ask the app for
    // Options' rules once they are old: changed types, or capture turned back on, would never
    // reach the stored copy this reads. Asked here, it refreshes them when stale (onStorage).
    tell({ type: "rules" });
  }

  // The file type a link leads to: its `download` name's, else its path's last name's.
  const typeOf = (a) => {
    let name = a.getAttribute("download") || "";
    if (!name) {
      try {
        name = new URL(a.href).pathname;
      } catch {
        return "";
      }
    }
    const base = name.split("/").pop() || "";
    const dot = base.lastIndexOf(".");
    return dot > 0 ? base.slice(dot + 1) : "";
  };

  const hold = (e, control, url, mega = false) => {
    e.preventDefault();
    if (mega) e.stopImmediatePropagation();
    // The `download` name, when the link has one: the app's rules decide by it, as page.js did.
    const name = control.getAttribute("download") || "";
    return tell({ type: mega ? "mega-link" : "link", url, ...(name ? { name } : {}) }).then((reply) => {
      if (reply && reply.taken) return;
      if (control.isConnected === false || (mega && !control.href && location.href !== url)) return;
      // Not the app's (Options, an excluded site, ODM not running): the click as it was, its
      // Cmd/Shift/Ctrl too (a new tab or window stays one). This one isn't trusted, so `note`
      // leaves it alone.
      const keys = { ctrlKey: e.ctrlKey, metaKey: e.metaKey, shiftKey: e.shiftKey };
      try {
        control.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ...keys }));
      } catch {
        control.click();
      }
    });
  };

  // The web link a person's click (or press) is on, else null.
  const linkOf = (e) => {
    if (!e.isTrusted || !(e.target instanceof Element)) return null;
    const a = e.target.closest("a[href]");
    return a && /^https?:/i.test(a.href) ? a : null;
  };

  // Alt held as the button goes down on a link: said before the click starts any download.
  const press = (e) => {
    if (!skipping(e) || e.button > 1) return;
    const a = linkOf(e);
    if (a) tell({ type: "bypass", url: a.href });
  };

  // Firefox: an Alt+click on a link the page left alone (no script of its own took it) is
  // followed as a plain click once the background has it; the browser's own handling of it
  // (nothing, or a save with browser.altClickSave) is stopped, so it happens once.
  const follow = (e) => {
    if (!FIREFOX || skipKey !== "Alt" || !e.altKey || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey) return;
    if (e.defaultPrevented) return;
    const a = linkOf(e);
    if (!a) return;
    e.preventDefault();
    // Not trusted: `note` and `follow` leave this click alone.
    tell({ type: "bypass", url: a.href }).then(() => a.click());
  };

  // MEGA's public file page starts a transfer in JavaScript. Only take its download
  // controls, which carry the loader class. The account import button is separate.
  const megaButtons = ".download-page :is(.nv-container > .body > .footer, .dl-header) "
    + "button.icon-loading:not(.loading, .disabled)";
  const pendingMega = new Set();
  const plainClick = (e) => e.type === "click" && e.button === 0 && !e.defaultPrevented &&
    !e.ctrlKey && !e.metaKey && !e.shiftKey && !e.altKey;

  const note = (e) => {
    const mega = globalThis.__orbitMega;
    if (e.isTrusted && plainClick(e) && e.target instanceof Element &&
        mega?.isFile(globalThis.location?.href)) {
      const url = location.href;
      const button = e.target.closest(megaButtons);
      if (button && !button.disabled && button.getAttribute("aria-disabled") !== "true") {
        if (pendingMega.has(url)) {
          e.preventDefault();
          e.stopImmediatePropagation();
        } else {
          pendingMega.add(url);
          hold(e, button, url, true).finally(() => pendingMega.delete(url));
        }
        return;
      }
    }
    const a = linkOf(e);
    if (!a) return;
    if (skipping(e)) {
      tell({ type: "bypass", url: a.href });
      return;
    }
    if (plainClick(e) && mega?.matches(a.href)) {
      hold(e, a, a.href, true);
      return;
    }
    // Safari: a plain click (or Cmd/Shift: a link opened elsewhere is held the same).
    if (SAFARI && e.type === "click" && e.button === 0 && patterns.length) {
      const type = typeOf(a);
      if (!captureTorrents && /^torrent$/i.test(type)) return;
      if (type && !(noTorrents && /^torrent$/i.test(type)) && patterns.some((p) => p.test(type))) hold(e, a, a.href);
    }
  };
  // Passive selection scanner: updates the browser context menu item "Download selected links
  // via Orbit Download Manager" so it appears ONLY when selected text contains downloadable links
  // or URLs. Never prevents or stops contextmenu events.
  const TEXT_URL_RE = /(?:https?|ftps?|ftpes):\/\/[^\s<>"'[\](){};,]+/i;
  const LINK_SCHEME_RE = /^(?:https?|ftps?|ftpes):\/\//i;
  const selectionHasDownloadableLinks = () => {
    const sel = globalThis.getSelection?.();
    if (!sel || sel.isCollapsed || !sel.rangeCount) return false;
    const text = sel.toString();
    if (text && TEXT_URL_RE.test(text)) return true;
    const mega = globalThis.__orbitMega;
    if (text && mega?.textPattern && new RegExp(mega.textPattern, "i").test(text)) return true;
    try {
      const range = sel.getRangeAt(0);
      const root = range.commonAncestorContainer;
      const scope = root instanceof Element ? root : root?.parentElement;
      if (scope) {
        if (scope.closest?.("a[href]") && LINK_SCHEME_RE.test(scope.closest("a[href]").href)) {
          return true;
        }
        const anchors = scope.querySelectorAll("a[href]");
        for (let i = 0; i < anchors.length && i < 250; i++) {
          const a = anchors[i];
          if (sel.containsNode(a, true) && LINK_SCHEME_RE.test(a.href)) return true;
        }
      }
    } catch {
      // Ignore transient DOM range errors while selection changes.
    }
    return false;
  };
  let lastSelectionHasLinks = null;
  let selectionTimer = null;
  const syncSelectionMenu = (force = false) => {
    if (SAFARI) return;
    const hasLinks = selectionHasDownloadableLinks();
    if (!force && hasLinks === lastSelectionHasLinks) return;
    lastSelectionHasLinks = hasLinks;
    tell({ type: "selection-links", hasLinks });
  };
  const scheduleSelectionSync = () => {
    clearTimeout(selectionTimer);
    selectionTimer = setTimeout(() => syncSelectionMenu(false), 60);
  };
  const onContextMenu = () => {
    clearTimeout(selectionTimer);
    syncSelectionMenu(true);
  };

  addEventListener("pointerdown", press, true);
  addEventListener("click", note, true);
  addEventListener("auxclick", note, true);
  // After the page's own listeners on the link and its document: a click bubbles to the window
  // last.
  addEventListener("click", follow, false);
  if (!SAFARI) {
    if (typeof document !== "undefined") {
      document.addEventListener("selectionchange", scheduleSelectionSync, { passive: true });
    }
    addEventListener("mouseup", scheduleSelectionSync, { capture: true, passive: true });
    addEventListener("keyup", scheduleSelectionSync, { capture: true, passive: true });
    addEventListener("contextmenu", onContextMenu, { capture: true, passive: true });
  }
  globalThis.__odmPage = {
    alive: () => Boolean(ext.runtime?.id),
    stop: () => {
      removeEventListener("pointerdown", press, true);
      removeEventListener("click", note, true);
      removeEventListener("auxclick", note, true);
      removeEventListener("click", follow, false);
      if (!SAFARI) {
        if (typeof document !== "undefined") {
          document.removeEventListener("selectionchange", scheduleSelectionSync);
        }
        removeEventListener("mouseup", scheduleSelectionSync, true);
        removeEventListener("keyup", scheduleSelectionSync, true);
        removeEventListener("contextmenu", onContextMenu, true);
      }
      clearTimeout(selectionTimer);
      ext.storage.onChanged.removeListener(onStorage);
      ext.runtime.onMessage?.removeListener(showRefreshFeedback);
      clearTimeout(feedbackTimer);
      feedbackHost?.remove();
    },
  };
})();
