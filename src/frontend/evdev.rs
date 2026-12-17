//! Linux evdev keyboard codes shared by GTK and handheld devices.
use super::keys::{InputKey, parse_named_key};

pub(super) const LETTERS: [(u16, &str); 3] =
    [(16, "qwertyuiop"), (30, "asdfghjkl"), (44, "zxcvbnm")];

/// The PC key name (as in script/ws_cli.py) for an evdev code.
pub(super) fn guest_name(code: u16) -> Option<&'static str> {
    const DIGITS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    const FKEYS: [&str; 10] = ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10"];
    const LETTER_NAMES: &str = "abcdefghijklmnopqrstuvwxyz";
    for (first, row) in LETTERS {
        if let Some(ch) = row.chars().nth(code.wrapping_sub(first) as usize) {
            let index = LETTER_NAMES.find(ch).unwrap();
            return Some(&LETTER_NAMES[index..index + 1]);
        }
    }
    Some(match code {
        1 => "escape",
        2..=11 => DIGITS[usize::from(code - 2)],
        12 => "minus",
        13 => "equal",
        14 => "backspace",
        15 => "tab",
        26 => "leftbracket",
        27 => "rightbracket",
        28 => "enter",
        29 => "controlleft",
        39 => "semicolon",
        40 => "apostrophe",
        41 => "grave",
        42 => "leftshift",
        43 => "backslash",
        51 => "comma",
        52 => "dot",
        53 => "slash",
        54 => "rightshift",
        55 => "numpadmultiply",
        56 => "altleft",
        57 => "space",
        58 => "capslock",
        59..=68 => FKEYS[usize::from(code - 59)],
        69 => "numlock",
        70 => "scrolllock",
        71 => "numpad7",
        72 => "numpad8",
        73 => "numpad9",
        74 => "numpadsubtract",
        75 => "numpad4",
        76 => "numpad5",
        77 => "numpad6",
        78 => "numpadadd",
        79 => "numpad1",
        80 => "numpad2",
        81 => "numpad3",
        82 => "numpad0",
        83 => "numpaddecimal",
        86 => "intlbackslash",
        87 => "f11",
        88 => "f12",
        96 => "numpadenter",
        97 => "controlright",
        98 => "numpaddivide",
        99 => "printscreen",
        100 => "altright",
        102 => "home",
        103 => "up",
        104 => "pageup",
        105 => "left",
        106 => "right",
        107 => "end",
        108 => "down",
        109 => "pagedown",
        110 => "insert",
        111 => "delete",
        119 => "pause",
        125 => "metaleft",
        126 => "metaright",
        127 => "contextmenu",
        _ => return None,
    })
}

pub fn guest_key(code: u16) -> Option<InputKey> {
    guest_name(code).map(|name| parse_named_key(name).expect("valid built-in key name"))
}
