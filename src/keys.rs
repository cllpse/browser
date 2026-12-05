//! Translates GPUI input to CEF's key and mouse event formats.
//!
//! Chromium identifies keys by Windows virtual-key code (`windows_key_code`)
//! and receives typed text as separate `CHAR` events.

use gpui_kit::{Keystroke, Modifiers, MouseButton};

// cef_event_flags_t
const SHIFT_DOWN: u32 = 1 << 1;
const CONTROL_DOWN: u32 = 1 << 2;
const ALT_DOWN: u32 = 1 << 3;
const LEFT_MOUSE_BUTTON: u32 = 1 << 4;
const MIDDLE_MOUSE_BUTTON: u32 = 1 << 5;
const RIGHT_MOUSE_BUTTON: u32 = 1 << 6;
const COMMAND_DOWN: u32 = 1 << 7;
const IS_REPEAT: u32 = 1 << 13;

pub fn modifiers(modifiers: &Modifiers, pressed_button: Option<MouseButton>) -> u32 {
    let mut flags = 0;
    if modifiers.shift {
        flags |= SHIFT_DOWN;
    }
    if modifiers.control {
        flags |= CONTROL_DOWN;
    }
    if modifiers.alt {
        flags |= ALT_DOWN;
    }
    if modifiers.platform {
        flags |= COMMAND_DOWN;
    }
    flags |= match pressed_button {
        Some(MouseButton::Left) => LEFT_MOUSE_BUTTON,
        Some(MouseButton::Middle) => MIDDLE_MOUSE_BUTTON,
        Some(MouseButton::Right) => RIGHT_MOUSE_BUTTON,
        _ => 0,
    };
    flags
}

/// The CEF events for a key press (`down`) or release.
pub fn key_events(keystroke: &Keystroke, down: bool, is_held: bool) -> Vec<cef::KeyEvent> {
    let mut flags = modifiers(&keystroke.modifiers, None);
    if is_held {
        flags |= IS_REPEAT;
    }
    let key = keystroke.key.as_str();
    let code = windows_key_code(key);
    let mut events = Vec::new();
    if !down {
        if code != 0 {
            events.push(key_event(cef::KeyEventType::KEYUP, flags, code, 0));
        }
        return events;
    }
    if code != 0 {
        events.push(key_event(cef::KeyEventType::RAWKEYDOWN, flags, code, 0));
    }
    // Typed text. Ctrl/Alt/Super combinations are shortcuts, not text.
    let shortcut = keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform;
    let text: Option<String> = match key {
        "enter" => Some("\r".into()),
        "tab" if !shortcut => Some("\t".into()),
        _ if shortcut => None,
        _ => keystroke
            .key_char
            .clone()
            .filter(|text| !text.chars().any(char::is_control)),
    };
    for unit in text.iter().flat_map(|text| text.encode_utf16()) {
        events.push(key_event(cef::KeyEventType::CHAR, flags, code, unit));
    }
    events
}

fn key_event(type_: cef::KeyEventType, modifiers: u32, code: i32, character: u16) -> cef::KeyEvent {
    cef::KeyEvent {
        type_,
        modifiers,
        windows_key_code: if type_ == cef::KeyEventType::CHAR && character != 0 {
            character as i32
        } else {
            code
        },
        character,
        unmodified_character: character,
        ..Default::default()
    }
}

/// Windows virtual-key code for a GPUI key name; 0 if unknown.
fn windows_key_code(key: &str) -> i32 {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return match c.to_ascii_lowercase() {
            c @ 'a'..='z' => c.to_ascii_uppercase() as i32,
            c @ '0'..='9' => c as i32,
            ')' => 0x30,
            '!' => 0x31,
            '@' => 0x32,
            '#' => 0x33,
            '$' => 0x34,
            '%' => 0x35,
            '^' => 0x36,
            '&' => 0x37,
            '*' => 0x38,
            '(' => 0x39,
            ' ' => 0x20,
            ';' | ':' => 0xBA,
            '=' | '+' => 0xBB,
            ',' | '<' => 0xBC,
            '-' | '_' => 0xBD,
            '.' | '>' => 0xBE,
            '/' | '?' => 0xBF,
            '`' | '~' => 0xC0,
            '[' | '{' => 0xDB,
            '\\' | '|' => 0xDC,
            ']' | '}' => 0xDD,
            '\'' | '"' => 0xDE,
            _ => 0,
        };
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<i32>().ok())
        && (1..=24).contains(&n)
    {
        return 0x6F + n;
    }
    match key {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" => 0x0D,
        "shift" => 0x10,
        "control" => 0x11,
        "alt" => 0x12,
        "escape" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2D,
        "delete" => 0x2E,
        "menu" => 0x5D,
        _ => 0,
    }
}
