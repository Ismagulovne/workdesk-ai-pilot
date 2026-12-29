//! Разбор клавиш и сочетаний в формате Computer Use («ctrl+s», «Return», «super»).

use enigo::Key;

/// Клавиши для нажатия в текущей раскладке и признак `acts_like_enter`. Признак считается до
/// перевода в коды клавиш: по коду букву уже не узнать.
pub fn combo(text: &str) -> Result<(Vec<Key>, bool), String> {
    let keys = parse_combo(text)?;
    let enter = acts_like_enter(&keys);
    #[cfg(target_os = "macos")]
    if leaves_window(&keys) {
        return Err(format!("сочетание «{text}» действует на всю систему, а не на выбранное окно, - оно отклонено"));
    }
    #[cfg(target_os = "macos")]
    let keys = resolve(keys, crate::mac::layout_key)?;
    Ok((keys, enter))
}

/// Нажмёт ли сочетание кнопку, на которой стоит фокус: Enter, пробел, Ctrl+M и Ctrl+J.
fn acts_like_enter(keys: &[Key]) -> bool {
    let ctrl = keys.contains(&Key::Control);
    keys.iter().any(|k| matches!(k, Key::Return | Key::Space) || (ctrl && (*k == char_key('m') || *k == char_key('j'))))
}

/// Сочетания macOS, которые открывают Spotlight, переключают программы и рабочие столы,
/// снимают экран или блокируют Mac.
#[cfg(target_os = "macos")]
fn leaves_window(keys: &[Key]) -> bool {
    let has = |k: Key| keys.contains(&k);
    let any = |l: &[Key]| l.iter().any(|k| keys.contains(k));
    let digits = [Key::Unicode('3'), Key::Unicode('4'), Key::Unicode('5'), Key::Unicode('6')];
    (has(Key::Meta) && any(&[Key::Space, Key::Tab]))
        || (has(Key::Meta) && has(Key::Alt) && has(Key::Escape))
        || (has(Key::Meta) && has(Key::Shift) && any(&digits))
        || (has(Key::Meta) && has(Key::Control) && has(Key::Unicode('q')))
        || (has(Key::Control) && any(&[Key::Space, Key::UpArrow, Key::DownArrow, Key::LeftArrow, Key::RightArrow]))
}

pub fn parse_combo(text: &str) -> Result<Vec<Key>, String> {
    let parts: Vec<&str> = text.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        // «+» как самостоятельная клавиша
        return if text.trim() == "+" { Ok(vec![Key::Unicode('+')]) } else { Err("пустое сочетание клавиш".into()) };
    }
    parts.iter().map(|p| parse_key(p)).collect()
}

/// macOS: символ → код клавиши текущей раскладки. Библиотека ввода для ненайденного символа
/// молча берёт код 0, то есть клавишу A; здесь ненайденный символ — ошибка.
#[cfg(target_os = "macos")]
fn resolve(keys: Vec<Key>, find: impl Fn(char, bool) -> Option<crate::mac::Hit>) -> Result<Vec<Key>, String> {
    let shortcut = keys.iter().any(|k| matches!(k, Key::Meta | Key::Control));
    let mut out = Vec::with_capacity(keys.len() + 1);
    for k in keys {
        let Key::Unicode(c) = k else {
            out.push(k);
            continue;
        };
        let hit = find(c, shortcut).ok_or_else(|| {
            format!("клавиши «{c}» нет в текущей раскладке, ничего не нажато. Чтобы ввести текст, используйте type")
        })?;
        if hit.shift && !out.contains(&Key::Shift) {
            out.push(Key::Shift);
        }
        out.push(Key::Other(hit.code.into()));
    }
    Ok(out)
}

pub fn parse_key(name: &str) -> Result<Key, String> {
    let n = name.trim().to_lowercase();
    let k = match n.as_str() {
        "ctrl" | "control" | "control_l" | "control_r" => Key::Control,
        "shift" | "shift_l" | "shift_r" => Key::Shift,
        "alt" | "alt_l" | "alt_r" | "option" => Key::Alt,
        "super" | "super_l" | "win" | "windows" | "cmd" | "command" | "meta" => Key::Meta,
        "enter" | "return" | "kp_enter" => Key::Return,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "space" => Key::Space,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "page_up" | "prior" => Key::PageUp,
        "pagedown" | "page_down" | "next" => Key::PageDown,
        "up" | "arrowup" => Key::UpArrow,
        "down" | "arrowdown" => Key::DownArrow,
        "left" | "arrowleft" => Key::LeftArrow,
        "right" | "arrowright" => Key::RightArrow,
        "capslock" | "caps_lock" => Key::CapsLock,
        "f1" => Key::F1, "f2" => Key::F2, "f3" => Key::F3, "f4" => Key::F4,
        "f5" => Key::F5, "f6" => Key::F6, "f7" => Key::F7, "f8" => Key::F8,
        "f9" => Key::F9, "f10" => Key::F10, "f11" => Key::F11, "f12" => Key::F12,
        "minus" => Key::Unicode('-'),
        "plus" => Key::Unicode('+'),
        "equal" | "equals" => Key::Unicode('='),
        "comma" => Key::Unicode(','),
        "period" | "dot" => Key::Unicode('.'),
        "slash" => Key::Unicode('/'),
        "backslash" => Key::Unicode('\\'),
        "semicolon" => Key::Unicode(';'),
        "apostrophe" | "quote" => Key::Unicode('\''),
        "grave" | "backtick" => Key::Unicode('`'),
        _ => {
            let mut chars = n.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if !c.is_control() => char_key(c),
                _ => return Err(format!("неизвестная клавиша: {name}")),
            }
        }
    };
    Ok(k)
}

/// Буква или цифра как клавиша. На Windows латиница и цифры — прямыми кодами VK,
/// чтобы ctrl+s, ctrl+c и т. п. работали при любой раскладке (иначе при русской
/// раскладке enigo шлёт символ текстом, и сочетание не срабатывает).
fn char_key(c: char) -> Key {
    #[cfg(windows)]
    {
        if c.is_ascii_lowercase() {
            return Key::Other(c.to_ascii_uppercase() as u32);
        }
        if c.is_ascii_digit() {
            return Key::Other(c as u32);
        }
    }
    Key::Unicode(c)
}

pub fn is_modifier(k: &Key) -> bool {
    matches!(k, Key::Control | Key::Shift | Key::Alt | Key::Meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        assert_eq!(parse_combo("ctrl+s").unwrap(), vec![Key::Control, char_key('s')]);
        #[cfg(windows)]
        assert_eq!(parse_combo("ctrl+S").unwrap(), vec![Key::Control, Key::Other(0x53)]);
        assert_eq!(parse_combo("Return").unwrap(), vec![Key::Return]);
        assert_eq!(parse_combo("ctrl+shift+T").unwrap().len(), 3);
        assert!(parse_combo("ctrl+nonsense").is_err());
        assert_eq!(parse_combo("+").unwrap(), vec![Key::Unicode('+')]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn missing_key_is_error_not_a() {
        use crate::mac::Hit;
        let find = |c: char, shortcut: bool| match (c, shortcut) {
            ('s', true) => Some(Hit { code: 1, shift: false }),
            ('+', _) => Some(Hit { code: 24, shift: true }),
            _ => None,
        };
        let e = resolve(vec![Key::Unicode('ы')], find).unwrap_err();
        assert!(e.contains("«ы»"), "{e}");
        assert_eq!(resolve(vec![Key::Meta, Key::Unicode('s')], find).unwrap(), vec![Key::Meta, Key::Other(1)]);
        assert_eq!(resolve(vec![Key::Unicode('+')], find).unwrap(), vec![Key::Shift, Key::Other(24)]);
        assert_eq!(resolve(vec![Key::Return], find).unwrap(), vec![Key::Return]);
    }

    #[test]
    fn enter_in_disguise() {
        for c in ["Return", "kp_enter", "space", "ctrl+m", "ctrl+J", "shift+space"] {
            assert!(acts_like_enter(&parse_combo(c).unwrap()), "{c}");
        }
        for c in ["m", "Tab", "ctrl+s"] {
            assert!(!acts_like_enter(&parse_combo(c).unwrap()), "{c}");
        }
        // U+0003 в раскладках macOS — это Enter цифрового блока.
        assert!(parse_combo("\u{3}").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_wide_combos_refused() {
        for c in ["cmd+space", "cmd+tab", "cmd+shift+4", "ctrl+left", "cmd+alt+esc", "ctrl+cmd+q"] {
            assert!(combo(c).unwrap_err().contains("на всю систему"), "{c}");
        }
        for c in ["cmd+s", "cmd+left", "alt+left", "shift+tab"] {
            assert!(!leaves_window(&parse_combo(c).unwrap()), "{c}");
        }
    }
}
