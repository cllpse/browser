# browser

This project is a simple browser written in TAURI using GPUI and GPUI Kit.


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

This project aims to use the system web-view to display web pages. Each tab has an associated web-view. Only one instance of a web-view is visible according to the active tab.
