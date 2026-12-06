//! The browser's colors and font come from the desktop's Omarchy theme:
//!
//! - colors from the current theme's `colors.toml`, by role (background,
//!   foreground, accent, ...), so any theme works, light or dark;
//! - the desktop's proportional UI font, whatever fontconfig's `sans-serif`
//!   is (Omarchy's own font setting is a monospace one, which the browser
//!   never uses);
//! - text size from the shell's type scale (`[font]` in the theme's
//!   `shell.toml`).
//!
//! Both the toolbar ([`Look`]) and GPUI Kit's theme (the text field) follow
//! them, and change along when the theme or the font does.
//! Without an Omarchy theme, the toolbar takes its colors and text size from
//! GPUI Kit's theme instead.

use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::{
    component::{Theme, ThemeMode},
    *,
};
use std::{
    ffi::CString,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Omarchy's type scale: its heading size, relative to the base size (see
/// `Commons/Style.qml` in Omarchy's shell). Tab titles use it.
const HEADING_SCALE: f64 = 1.333;

/// How much of the text color a dark theme's surfaces and states mix in:
/// the pills and the active tab are lighter than the toolbar (higher
/// surfaces are lighter in the dark, as in Chromium), and hover a state
/// layer over a pill.
const DARK_PILL: f32 = 0.05;
const DARK_TAB: f32 = 0.17;
const DARK_HOVER: f32 = 0.07;
/// Over a pill, in either mode: dividers, and disabled icons (Chromium's
/// on-surface at 38%).
const DIVIDER: f32 = 0.2;
const DISABLED: f32 = 0.38;

/// A theme switch writes many files; apply once they have settled.
const SETTLE: Duration = Duration::from_millis(250);

/// The toolbar's colors and font. The colors follow Chromium's roles (its
/// `kColorSys*` names in brackets): surfaces, and states mixed from the text
/// color on them. See [`Omarchy::look`].
#[derive(Clone)]
pub struct Look {
    /// The toolbar behind the pills (the header).
    pub bar: Hsla,
    /// The pills that group the controls (containers, like the omnibox's).
    pub pill: Hsla,
    /// The active tab, raised from its pill (the base, as Chromium's active
    /// tab and toolbar).
    pub tab: Hsla,
    /// Hovered buttons and tabs (the hover state layer).
    pub hover: Hsla,
    /// Lines between inactive tabs (the divider).
    pub separator: Hsla,
    pub text: Hsla,
    /// Text and icons while hovered or edited.
    pub text_strong: Hsla,
    pub disabled: Hsla,
    /// The smart search field's ring, a bookmarked page, a hovered close.
    pub accent: Hsla,
    pub font_family: SharedString,
    pub font_size: Pixels,
}

impl Global for Look {}

/// Applies the Omarchy theme, and again whenever it or the font changes.
pub fn init(cx: &mut App) {
    apply(cx);
    watch(cx);
}

fn apply(cx: &mut App) {
    let omarchy = Omarchy::read();
    if let Some(mode) = omarchy.mode() {
        // Starts from GPUI Kit's own colors for that mode, so whatever the
        // theme doesn't set still fits it.
        Theme::change(mode, None, cx);
    }
    let look = omarchy.look(Theme::global(cx));
    Theme::update(cx, |theme| {
        if omarchy.colors.is_some() {
            omarchy.style(theme, &look);
        }
        theme.font_family = look.font_family.clone();
    });
    crate::pages::set_font(&look.font_family, crate::toolbar::text_size(&look));
    cx.set_global(look);
    cx.refresh_windows();
}

/// What the desktop's Omarchy theme says; empty without one.
struct Omarchy {
    colors: Option<toml::Table>,
    /// `[font]` from the shell's `shell.toml`.
    shell_font: Option<toml::Table>,
    font_family: Option<SharedString>,
}

impl Omarchy {
    fn read() -> Self {
        let theme = current_dir().join("theme");
        let colors = read_table(&theme.join("colors.toml"));
        let shell_font = read_table(&theme.join("shell.toml"))
            .and_then(|shell| shell.get("font")?.as_table().cloned());
        let font_family = sans_serif_family();
        Self {
            colors,
            shell_font,
            font_family,
        }
    }

    fn color(&self, role: &str) -> Option<Hsla> {
        let value = self.colors.as_ref()?.get(role)?.as_str()?;
        Rgba::try_from(value).ok().map(Into::into)
    }

    fn mode(&self) -> Option<ThemeMode> {
        match self.colors.as_ref()?.get("mode")?.as_str()? {
            "light" => Some(ThemeMode::Light),
            "dark" => Some(ThemeMode::Dark),
            _ => None,
        }
    }

    /// The size of the shell's type-scale `token`: its own setting, or
    /// `scale` times the base size, as the shell works it out.
    fn font_size(&self, token: &str, scale: f64) -> Option<Pixels> {
        let font = self.shell_font.as_ref()?;
        let number = |key: &str| {
            let value = font.get(key)?;
            value
                .as_float()
                .or_else(|| value.as_integer().map(|n| n as f64))
                .filter(|n| *n > 0.)
        };
        let size =
            number(token).or_else(|| number("base-size").map(|base| (base * scale).round()))?;
        Some(px(size as f32))
    }

    /// The toolbar's look, from the theme's colors (or GPUI Kit's theme's
    /// where it has none). The surfaces are the background and shades of
    /// it; hover, dividers and disabled icons mix the text color into the
    /// pills, as Chromium's state layers do, so they show on any surface.
    ///
    /// A light theme's own darker backgrounds make the pills and hover. A
    /// dark theme's darker backgrounds sink to black, where nothing would
    /// show, so its shades step lighter instead, mixed from the text color.
    fn look(&self, kit: &Theme) -> Look {
        let color = |role: &str, fallback: Hsla| self.color(role).unwrap_or(fallback);
        let bar = color("background", kit.background);
        let text = color("foreground", kit.foreground);
        let mix = |base: Hsla, amount: f32| base.blend(text.opacity(amount));
        let dark = match self.mode() {
            Some(mode) => mode == ThemeMode::Dark,
            None => bar.l < 0.5,
        };
        let (pill, tab, hover, separator, disabled) = if dark {
            let pill = mix(bar, DARK_PILL);
            (pill, mix(bar, DARK_TAB), mix(pill, DARK_HOVER), mix(pill, DIVIDER), mix(pill, DISABLED))
        } else {
            let pill = color("dark_background", kit.secondary);
            let hover = color("darker_background", kit.secondary_hover);
            (pill, bar, hover, hover, color("muted", mix(pill, DISABLED)))
        };
        Look {
            bar,
            pill,
            tab,
            hover,
            separator,
            text,
            text_strong: color("bright_foreground", kit.foreground),
            disabled,
            accent: color("accent", kit.ring),
            font_family: self
                .font_family
                .clone()
                .unwrap_or_else(|| kit.font_family.clone()),
            font_size: self
                .font_size("heading", HEADING_SCALE)
                .unwrap_or(kit.font_size),
        }
    }

    /// Colors GPUI Kit's theme (the text field) like the toolbar.
    fn style(&self, theme: &mut Theme, look: &Look) {
        theme.background = look.bar;
        theme.foreground = look.text;
        theme.popover = look.bar;
        theme.popover_foreground = look.text;
        theme.border = look.separator;
        theme.input = look.separator;
        theme.muted = look.pill;
        theme.muted_foreground = self.color("dark_foreground").unwrap_or(look.disabled);
        theme.secondary = look.pill;
        theme.secondary_hover = look.hover;
        theme.accent = look.hover;
        theme.accent_foreground = look.text_strong;
        theme.primary = look.accent;
        theme.ring = look.accent;
        theme.caret = look.text_strong;
        if let Some(selection) = self.color("selection") {
            theme.selection = selection;
        }
    }
}

fn read_table(path: &Path) -> Option<toml::Table> {
    std::fs::read_to_string(path).ok()?.parse().ok()
}

/// The family fontconfig's `sans-serif` is.
fn sans_serif_family() -> Option<SharedString> {
    let output = Command::new("fc-match")
        .args(["-f", "%{family[0]}", "sans-serif"])
        .output()
        .ok()?;
    let family = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !family.is_empty()).then(|| family.into())
}

fn home_dir(xdg: &str, fallback: &str) -> PathBuf {
    std::env::var_os(xdg)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback)
        })
}

/// Omarchy's state for the current theme: `theme/` and what names it.
fn current_dir() -> PathBuf {
    home_dir("XDG_STATE_HOME", ".local/state").join("omarchy/current")
}

/// The user's fontconfig settings: `fonts.conf`, and `conf.d/`, where a
/// theme may set the UI font.
fn fontconfig_dir() -> PathBuf {
    home_dir("XDG_CONFIG_HOME", ".config").join("fontconfig")
}

/// Applies the theme again after it or the font changes. The files are
/// watched with inotify from a thread that sleeps until they change.
fn watch(cx: &mut App) {
    let (changes, mut changed) = mpsc::unbounded();
    let watcher = std::thread::Builder::new()
        .name("theme-watch".into())
        .spawn(move || watch_files(&current_dir(), &fontconfig_dir(), changes));
    if watcher.is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while changed.next().await.is_some() {
            cx.background_executor().timer(SETTLE).await;
            while changed.try_recv().is_ok() {}
            cx.update(apply);
        }
    })
    .detach();
}

fn watch_files(current: &Path, fontconfig: &Path, changes: mpsc::UnboundedSender<()>) {
    // SAFETY: plain syscalls on a descriptor this function owns.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        return;
    }
    let add = |path: &Path| {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mask = libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_CREATE
            | libc::IN_DELETE;
        unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) >= 0 }
    };
    // `omarchy theme set` replaces `theme/` (seen in `current`); edits to
    // the theme in place show in `theme/` itself.
    let theme = current.join("theme");
    let watching = [
        add(current),
        add(&theme),
        add(fontconfig),
        add(&fontconfig.join("conf.d")),
    ];
    if watching.contains(&true) {
        let mut events = [0u8; 4096];
        loop {
            let read = unsafe { libc::read(fd, events.as_mut_ptr().cast(), events.len()) };
            if read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            if read <= 0 {
                break;
            }
            // A replaced `theme/` is a new directory to watch.
            add(&theme);
            if changes.unbounded_send(()).is_err() {
                break;
            }
        }
    }
    unsafe { libc::close(fd) };
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI Kit's glob import brings a `test` macro that
    // shadows the built-in one.
    use super::{HEADING_SCALE, Omarchy, current_dir, read_table, watch_files};
    use futures::channel::mpsc;
    use gpui_kit::{component::ThemeMode, px, rgb};
    use std::{fs, time::Duration};

    fn omarchy(colors: &str, shell_font: &str) -> Omarchy {
        Omarchy {
            colors: Some(colors.parse().unwrap()),
            shell_font: Some(shell_font.parse().unwrap()),
            font_family: None,
        }
    }

    #[test]
    fn reads_color_roles_and_mode() {
        let theme = omarchy("mode = \"dark\"\naccent = \"#7aa2f7\"\n", "");
        assert!(matches!(theme.mode(), Some(ThemeMode::Dark)));
        assert_eq!(theme.color("accent"), Some(rgb(0x7aa2f7).into()));
        assert_eq!(theme.color("background"), None);
    }

    #[test]
    fn sizes_text_like_the_shell() {
        assert_eq!(
            omarchy("", "base-size = 12").font_size("heading", HEADING_SCALE),
            Some(px(16.))
        );
        assert_eq!(
            omarchy("", "base-size = 15").font_size("heading", HEADING_SCALE),
            Some(px(20.))
        );
        assert_eq!(
            omarchy("", "base-size = 12\nheading = 18").font_size("heading", HEADING_SCALE),
            Some(px(18.))
        );
        assert_eq!(omarchy("", "").font_size("heading", HEADING_SCALE), None);
    }

    /// Every installed Omarchy theme, and the current one, names each role
    /// the toolbar uses, with a color GPUI can read.
    #[test]
    fn installed_themes_have_every_role() {
        let themes = std::fs::read_dir("/usr/share/omarchy/themes")
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("colors.toml"))
            .chain([current_dir().join("theme/colors.toml")])
            .filter(|path| path.exists());
        for path in themes {
            let theme = Omarchy {
                colors: read_table(&path),
                shell_font: None,
                font_family: None,
            };
            for role in [
                "background",
                "dark_background",
                "darker_background",
                "foreground",
                "bright_foreground",
                "muted",
                "accent",
                "selection",
            ] {
                assert!(
                    theme.color(role).is_some(),
                    "{} lacks {role}",
                    path.display()
                );
            }
            assert!(theme.mode().is_some(), "{} lacks a mode", path.display());
        }
    }

    /// Notices what `omarchy theme set` does (replace `theme/`), an edit to
    /// the new `theme/` in place, and `omarchy font set`.
    #[test]
    fn notices_theme_and_font_changes() {
        let root = std::env::temp_dir().join(format!("browser-theme-watch-{}", std::process::id()));
        let (current, fontconfig) = (root.join("current"), root.join("fontconfig"));
        fs::create_dir_all(current.join("theme")).unwrap();
        fs::create_dir_all(&fontconfig).unwrap();
        let (changes, mut changed) = mpsc::unbounded();
        let (watched, fonts) = (current.clone(), fontconfig.clone());
        std::thread::spawn(move || watch_files(&watched, &fonts, changes));
        std::thread::sleep(Duration::from_millis(100));
        let mut noticed = || {
            std::thread::sleep(Duration::from_millis(200));
            let mut any = false;
            while changed.try_recv().is_ok() {
                any = true;
            }
            any
        };

        fs::create_dir_all(current.join("next-theme")).unwrap();
        fs::write(current.join("next-theme/colors.toml"), "mode = \"dark\"").unwrap();
        noticed();
        fs::remove_dir_all(current.join("theme")).unwrap();
        fs::rename(current.join("next-theme"), current.join("theme")).unwrap();
        assert!(noticed(), "theme switch");
        fs::write(current.join("theme/colors.toml"), "mode = \"light\"").unwrap();
        assert!(noticed(), "edit to the new theme");
        fs::write(fontconfig.join("fonts.conf"), "<fontconfig/>").unwrap();
        assert!(noticed(), "font change");
        assert!(!noticed(), "nothing changed");
        fs::remove_dir_all(&root).unwrap();
    }
}
