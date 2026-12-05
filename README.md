# browser

This project is a simple browser written in Rust using GPUI and GPUI Kit, with Chromium (CEF) displaying web pages. It runs natively on Wayland.

Build and run it with `./run.sh [url or search]`.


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

## displaying content

This project uses Chromium, through CEF's off-screen rendering, to display web pages. Each tab has its own browser instance. Only the active tab's browser is visible; the others are hidden so they stop drawing.

Chromium renders each frame into one of a small pool of GPU buffers (dmabufs) and hands it over. Each buffer goes to the compositor once, and the page is shown in a Wayland subsurface over the page area. A new frame is just an attach and commit, so neither GPUI nor the CPU does any per-frame work for it. See `src/subsurface.rs`.

GPUI draws the page itself while something it draws (a tooltip, for example) covers the page, or when subsurfaces aren't available. Its renderer patch reports when that happens. It imports each pool buffer once and draws the newest frame directly, with no copy. See `src/dmabuf.rs`.

## measuring performance

- `BROWSER_PROFILE=1 ./run.sh` prints once a second where the main thread's time went: CEF's work, frame imports and GPUI. It also shows how CEF schedules its work and how Chromium reuses its frame buffers.
- `bench/probe.py` launches this browser or Chrome on a test page that idles, scrolls and idles again. It reports CPU, GPU time and memory per process, plus Hyprland and Xwayland. For example: `cargo build --release && bench/probe.py mine ours --fullscreen`, then `bench/probe.py chrome chrome --fullscreen` to compare.
