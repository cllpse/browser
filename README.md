# cllpse-browser

This project is a simple browser written in Rust using GPUI and GPUI Kit, with Chromium (CEF) displaying web pages. It runs natively on Wayland, and is made for [Omarchy](https://omarchy.org).

Build and run it with `./run.sh [url or search]`.

## install

It needs Omarchy on an x86-64 machine. Download `cllpse-browser-<version>-x86_64.tar.zst` from the [releases](https://github.com/cllpse/browser/releases), then:

```sh
tar -xf cllpse-browser-0.1.0-x86_64.tar.zst
cllpse-browser-0.1.0-x86_64/install.sh
```

It installs for your user, without root: the browser goes to `~/.local/lib/cllpse-browser`, with `cllpse-browser` in `~/.local/bin`, and the app launcher lists it. Installing a newer release the same way updates it; `install.sh --uninstall` removes it. Your profile (`~/.local/share/cllpse-browser`) stays either way.

Known limits in 0.1.0:

- No H.264 video or AAC audio, so sites that stream only those, such as Twitch, don't play. YouTube does (VP9 and AV1). The Chromium build CEF ships leaves those codecs out; adding them means building Chromium ourselves.
- It doesn't register as a handler for web links, so it can't be the default browser yet.

## releasing

`./package.sh` builds `dist/cllpse-browser-<version>-x86_64.tar.zst` (and its `.sha256`): the browser and the CEF runtime it runs on, both stripped of debug symbols, its `.desktop` entry and icon, license notices, and `install.sh` (`packaging/`). The version comes from `Cargo.toml`.

## license

MIT; see `LICENSE`. Releases include the notices of what they're built from: `CREDITS.html` for Chromium, and `THIRD-PARTY-NOTICES.txt` for CEF, the Rust crates and the toolbar's Material Symbols icons.


## browser chrome

This browser aims to emulate Safari's "Compact Mode":

Safari’s Compact tab layout eliminates the dedicated tab bar by moving open tabs directly into the main toolbar and turning the active tab into the Smart Search field.

Apple documentation outlines specific structural changes when switching from Separate to Compact layout:

- Unified toolbar and tabs. Instead of keeping tabs in a distinct row below the main toolbar, all open tabs move upward into the single top toolbar strip alongside navigation buttons (such as Back/Forward and Sidebar).

- Combined active tab and Smart Search field. In Compact mode, there is no standalone address bar; the currently active tab itself serves as the Smart Search field where you view URLs and enter search terms or web addresses.

- Condensed inactive tabs. Inactive tabs sit beside the active Smart Search tab on the same horizontal row, automatically shrinking to display primarily website icons (favicons) as more tabs are opened.

### controls

Other than tabs, this browser ships with the following buttons:

- History back
- History forward
- Refresh page
- New tab
- Bookmarks
- History

The active tab has the page's favicon and the Smart Search field; hovering it shows a bookmark toggle (also Ctrl+D) over the end of the field. A new tab, with no page yet, shows a dotted square in place of a favicon, and a page without one (or before it arrives) a dotted circle, as do such suggestions in the Smart Search field. An inactive tab playing sound shows a speaker beside its favicon. Hovering a tab turns its favicon into a close button, as in Safari; narrow tabs close with a middle click, and show the speaker alone where both icons don't fit. CEF can't tell whether a page is audible, so a script in each frame watches its media (playing, unmuted, and decoding audio) and Web Audio (by its output level), and reports through the console; the speaker stays 1.5 s after the sound stops, as in Chrome. See `src/audio.rs`. Ctrl+Shift+T reopens the tab closed last, where it was.

Activating a tab gives its page the keyboard; a new tab, with no page yet, puts the cursor in its Smart Search field instead. Clicking the active tab selects its URL, ready to type over. Tabs can be dragged into another order, or moved with Ctrl+Shift+Page Up / Page Down. Searches go to Google. While it isn't being edited, the active tab's title is cut short with an ellipsis, as inactive tabs' are.

Typing in the Smart Search field shows suggestions from history under the active tab, after Chromium's omnibox (`src/suggest.rs`):

- The first row is what Enter does: what was typed, as a search or an address. When what's typed starts a site that was typed before, or visited 4 times in the last 3 days, the field completes it inline, selected so typing on replaces it, and Enter goes there. Backspace removes the completion.
- Then past Google searches starting with what's typed, and pages from history whose address or title has a word starting with each word typed. Pages rank by where the words matched (the host's start counts most) and by frecency: their latest 10 visits, newer ones counting more and typed visits 20 times as much.
- Up/Down (or Tab/Shift+Tab) select a row and show it in the field; Escape goes back to what was typed, then to the page's address. Shift+Delete removes the selected row from history. Alt+Enter, or a Ctrl-click, opens a row in a new tab; Ctrl+Enter goes to www.<what was typed>.com.
- Matched words are bold; in searches, the part not typed is. Favicons come from the tabs open since the browser started.

Tab widths depend only on how many tabs there are, never on their titles, so loading pages don't move anything (`src/tab_widths.rs`). Inactive tabs share the room equally, up to 300 px and down to 50; below 90 they show just their favicons. The active tab takes the rest, at least 300 px. After closing a tab with the pointer, the widths stay put until the pointer leaves the tabs, so the next tab's close button lands under it, as in Chrome. Animations take the desktop's timings: the Hyprland animation leaves set in omarchy-cllpse-macos, in whole frames at 165 Hz, on Omarchy's curves (`src/motion.rs`). A new tab grows in like a window opening (`windowsIn`: 17 frames, easeOutQuint), a closed one shrinks away like a window closing (`windowsOut`: 10 frames, linear), and tabs trade widths like windows moving (`windows`: 16 frames, easeOutQuint). Controls shown on hover (close buttons, the bookmark toggle) fade like the focus fade (`fadeSwitch`: 10 frames on Hyprland's `default` curve), crossfading with the favicon (`src/fades.rs`). Resizing the window snaps; with reduced motion, nothing animates.

CEF's work runs on the main thread, in slices of up to 10 ms: longer than a frame at 165 Hz. So while the toolbar animates and CEF is busy (a page just started loading or a tab closed, or a recent slice ran long), CEF's work waits for the animation to end, 150 ms at most (`hold_pump` in `src/cef_app.rs`). While a video plays, slices are short and keep running.

Right-clicking a link, or Ctrl+clicking or middle-clicking it, opens it in a new tab directly after the active one, which stays in front; each next link goes there too, so the newest is nearest. Ctrl+Shift+click opens it in the same place, in front. Right-clicking selected text shows a menu, drawn like the toolbar, to copy it or search Google for it. The active tab drags too, until you click into its field or start typing; from then on, dragging there selects text.

### look

The toolbar is three pills on the theme's background, with icons from Material Symbols (`assets/icons`). It's sized at 1.25× a 56 px design, rounded to whole pixels, with 4 px gaps inside the pills and its text at 1.125× the theme's (`src/toolbar.rs`). Its colors and font follow the desktop's [Omarchy](https://omarchy.org) theme (`src/theme.rs`), and change along with it:

- Colors come from the current theme's `colors.toml`, in roles after Chromium's (`src/theme.rs`): the toolbar is `background`; text is `foreground`, and `bright_foreground` while hovered or edited; `accent` is the focus ring; `selection` selects text. A light theme's pills are `dark_background`, its hovers and separators `darker_background`, and the active tab is `background`. A dark theme's darker shades sink toward black, so there the pills, the active tab, hovers, separators and disabled icons mix `foreground` into the background instead, lighter the higher they sit, as Chromium does in dark mode.
- The font is the desktop's proportional UI font, fontconfig's `sans-serif`. (Omarchy's own font, which `omarchy font set` changes, is a monospace one; the browser doesn't use it.) Tab titles use the shell's heading size, from `[font]` in the theme's `shell.toml`.

Without an Omarchy theme, the toolbar takes its colors and text size from GPUI Kit's theme.

## displaying content

This project uses Chromium, through CEF's off-screen rendering, to display web pages. Each tab has its own browser instance. Only the active tab's browser is visible; the others are hidden so they stop drawing. Pages get Chromium's overlay scrollbars, which show only while scrolling (`src/cef_app.rs`).

Chromium renders each frame into one of a small pool of GPU buffers (dmabufs) and hands it over. Each buffer goes to the compositor once, and the page is shown in a Wayland subsurface over the page area. GPUI draws nothing under it meanwhile, so when the window is translucent (unfocused, with Hyprland's `inactive_opacity`) the desktop shows through the page just as through other windows. A new frame is just an attach and commit, so neither GPUI nor the CPU does any per-frame work for it. See `src/subsurface.rs`.

Hyprland rounds the corners of every surface in a window with the window's rounding, subsurfaces included, so it would round the page's top corners under the toolbar too. GPUI draws the page's own pixels in exactly the slivers that rounding cuts away (worked out from Hyprland's `decoration:rounding` and `rounding_power` and its shader), beneath the page, and refreshes them when a frame changes a corner, at most 30 times a second. See `src/corners.rs`.

GPUI draws the page itself while something it draws (the context menu, for example) covers the page, or when subsurfaces aren't available. Its renderer patch reports when that happens; the subsurface then goes away together with GPUI's next frame, which has the page, so the page doesn't blink. It imports each pool buffer once and draws the newest frame directly, with no copy. See `src/dmabuf.rs`.

Pages are drawn at 150% zoom, as Chrome's default zoom set to 150%: the browser tells Chromium the display is 1.5× denser, so pages lay out as when zoomed and stay sharp. Sites zoomed by hand zoom from there (Chromium keeps that zoom per site, in the profile, and it multiplies with the 150%); Ctrl+0 puts the site back at 150% and forgets its zoom, as in Chrome.

## history and bookmarks

Pages visited are kept in `~/.local/share/cllpse-browser/history.json` (one row per address, up to 10,000), bookmarks in `bookmarks.json`. The toolbar's Bookmarks and History buttons show them as tables at `browser://bookmarks` and `browser://history` (`src/pages.rs`):

- History has each page's title, address, site, number of visits, and first and last visit; bookmarks have the title, address, site, when it was added, and its last visit and visits from history.
- They use the toolbar's font (the system's) at the tabs' text size, zoomed to 150% like every page.
- Select rows by clicking them (Shift+click for a range) or with the checkboxes, the one in the header for all. Open (Enter) opens the selected pages in tabs; Delete (the Delete key) removes them.

## blocking ads

Ads and trackers are blocked with Brave's [adblock-rust](https://github.com/brave/adblock-rust) engine and the lists uBlock Origin turns on by default: uBlock filters (with Badware risks, Privacy, Quick fixes and Unbreak), EasyList, EasyPrivacy and Peter Lowe's list. See `src/adblock.rs`.

- Requests a filter blocks are cancelled before they go out, including service workers' requests. Page navigations are never blocked, but filters that strip tracking parameters still apply to them.
- Elements are hidden by site-specific rules when a page starts loading. Generic rules (`##.ad-banner`) are applied as matching classes and ids appear on the page.
- The lists are downloaded to `~/.cache/cllpse-browser/adblock` on first start, and again when they say they expire. Until they're loaded, nothing is blocked. The engine built from them is saved there too, so later starts load it in a few milliseconds.
- Not yet: scriptlets (`##+js(...)`, which uBlock Origin uses against anti-adblock and video ads) and `$redirect` resources, procedural filters such as `:has-text()`, and turning blocking off for a site.
- `BROWSER_NO_ADBLOCK=1 ./run.sh` turns it off.

The lists are downloaded, not shipped with the browser; they have their own licences (GPLv3 for uBlock Origin's, GPLv3 or CC BY-SA for EasyList's).

## extensions

[Proton Pass](https://chromewebstore.google.com/detail/proton-pass-free-password/ghmbeldphafepmbegfdlkpapadhbakde) is installed from the Chrome Web Store on first start, and updated from there. See `src/extensions.rs`.

- It's downloaded in the background to `~/.local/share/cllpse-browser/extensions`, and loaded from the next start on: Chromium loads extensions only as it starts. Updates are checked daily, and come into use the same way.
- The package is unpacked with its public key added to the manifest, so the extension keeps its Web Store ID.
- In pages, its autofill works: it marks login fields and fills them in.
- To sign in, click Proton Pass's icon in a login field and choose "Enable Proton Pass by connecting your Proton account". Proton's sign-in page opens in a new tab, and hands the session back to the extension, which keeps it after the tab is closed.
- Our tabs aren't Chrome tabs, so the extension can't open its own pages, and there's no toolbar popup. Its pages load a small script first (`src/extensions/tabs.js`) that opens web pages it asks Chrome for (`chrome.tabs.create`) in a tab of ours instead.
- `BROWSER_NO_EXTENSIONS=1 ./run.sh` turns it off.

## debugging

- `BROWSER_DEBUG_KEYS=1 ./run.sh` prints each shortcut the window receives (keys pressed with Ctrl, Alt or Super; never plain typing) and the action it triggered, to find out why a shortcut doesn't fire.

## measuring performance

- `BROWSER_PROFILE=1 ./run.sh` prints once a second where the main thread's time went: CEF's work, frame imports and GPUI. It also shows how CEF schedules its work and how Chromium reuses its frame buffers.
- `bench/probe.py` launches this browser or Chrome on a test page that idles, scrolls and idles again. It reports CPU, GPU time and memory per process, plus Hyprland and Xwayland. For example: `cargo build --release && bench/probe.py mine ours --fullscreen`, then `bench/probe.py chrome chrome --fullscreen` to compare.
