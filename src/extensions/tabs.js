// Added by the browser (see src/extensions.rs) to an extension's pages,
// ahead of their own scripts.
//
// The browser's tabs aren't Chrome tabs: chrome.tabs.create and
// chrome.windows.create have no window to open a tab in, or open a window of
// Chromium's own. A web page asked for that way (Proton Pass's sign-in, for
// example) opens through window.open instead, which the browser turns into a
// new tab of its own. Other URLs, such as the extension's own pages, are
// left to Chrome.
(() => {
  const chrome = globalThis.chrome;
  if (typeof window === "undefined" || !chrome?.tabs?.create) return;

  const isWeb = (url) => {
    try {
      return ["http:", "https:"].includes(new URL(url).protocol);
    } catch {
      return false;
    }
  };
  // Opens `url` in a new tab; returns a stand-in for Chrome's tab.
  const open = (url) => {
    window.open(url, "_blank", "noopener");
    return { id: chrome.tabs.TAB_ID_NONE, index: -1, url, pendingUrl: url, active: true };
  };
  // Answers like Chrome's API would: to `callback` if there is one, else with
  // a promise.
  const reply = (value, callback) => {
    if (typeof callback === "function") {
      setTimeout(() => callback(value));
      return undefined;
    }
    return Promise.resolve(value);
  };
  const replace = (api, name, wrap) => {
    const original = api?.[name];
    if (typeof original !== "function") return;
    Object.defineProperty(api, name, {
      value: wrap(original.bind(api)),
      writable: true,
      configurable: true,
    });
  };

  replace(chrome.tabs, "create", (create) => (properties, callback) =>
    isWeb(properties?.url) ? reply(open(properties.url), callback) : create(properties, callback));

  replace(chrome.windows, "create", (create) => (properties, callback) => {
    const urls = [properties?.url].flat().filter((url) => url !== undefined);
    if (urls.length === 0 || !urls.every(isWeb)) return create(properties, callback);
    const tabs = urls.map(open);
    return reply({ id: chrome.windows.WINDOW_ID_NONE, focused: true, tabs }, callback);
  });
})();
