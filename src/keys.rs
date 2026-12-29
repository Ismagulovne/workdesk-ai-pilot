//! Разбор клавиш и сочетаний в формате Computer Use («ctrl+s», «Return», «super»).

use enigo::Key;

/// Клавиши для нажатия в текущей раскладке и признак `acts_like_enter`. Признак считается до
/// перевода в коды клавиш: по коду букву уже не узнать.
#[cfg(not(target_os = "macos"))]
pub fn combo(text: &str) -> Result<(Vec<Key>, bool), String> {
    let keys = parse_combo(text)?;
    if leaves_window_pc(&keys) {
        return Err(format!("сочетание «{text}» действует не только на выбранное окно - оно отклонено"));
    }
    let enter = acts_like_enter(&keys);
    Ok((keys, enter))
}

/// Windows и Linux: сочетания, которые переключают или закрывают окна, открывают меню «Пуск»
/// и системные окна, блокируют экран или меняют рабочий стол. Клавиша Windows (Super) - в любом
/// сочетании: почти все её сочетания системные.
#[cfg(any(not(target_os = "macos"), test))]
fn leaves_window_pc(keys: &[Key]) -> bool {
    let has = |k: Key| keys.contains(&k);
    let any = |l: &[Key]| l.iter().any(|k| keys.contains(k));
    let fkeys = [Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12];
    let arrows = [Key::UpArrow, Key::DownArrow, Key::LeftArrow, Key::RightArrow];
    let ctrl_alt = has(Key::Control) && has(Key::Alt);
    has(Key::Meta)
        || (has(Key::Alt) && any(&[Key::Tab, Key::Escape, Key::F4]))
        || (has(Key::Control) && has(Key::Escape))
        || (ctrl_alt && (any(&fkeys) || any(&arrows) || any(&[Key::Delete, Key::Backspace, Key::Tab])))
        || (ctrl_alt && any(&[char_key('t'), char_key('l'), char_key('d')]))
}

#[cfg(target_os = "macos")]
pub fn combo(text: &str) -> Result<(Vec<Key>, bool), String> {
    combo_in(text, crate::mac::layout_key)
}

/// То же в раскладке, которую описывает `find`.
#[cfg(target_os = "macos")]
fn combo_in(text: &str, find: impl Fn(char, bool) -> Option<crate::mac::Hit>) -> Result<(Vec<Key>, bool), String> {
    let refused = || format!("сочетание «{text}» действует не только на выбранное окно - оно отклонено");
    let keys = parse_combo(text)?;
    let enter = acts_like_enter(&keys);
    if leaves_window(&keys) {
        return Err(refused());
    }
    let keys = resolve(keys, find)?;
    if reaches_others(&keys) {
        return Err(refused());
    }
    Ok((keys, enter))
}

/// Нажмёт ли сочетание кнопку, на которой стоит фокус, или откроет выделенное: Enter, пробел,
/// Ctrl+M и Ctrl+J, а также Cmd+O и Cmd+стрелка вниз (так открывают в Finder).
fn acts_like_enter(keys: &[Key]) -> bool {
    let ctrl = keys.contains(&Key::Control);
    let cmd = keys.contains(&Key::Meta);
    keys.iter().any(|k| {
        matches!(k, Key::Return | Key::Space)
            || (ctrl && (*k == char_key('m') || *k == char_key('j')))
            || (cmd && (*k == char_key('o') || *k == Key::DownArrow))
    })
}

/// Сочетания macOS, которые действуют не только на выбранное окно: закрывают, прячут или переключают
/// другие окна программы, открывают Spotlight, переключают программы и рабочие столы,
/// снимают экран, блокируют Mac, завершают сеанс или включают VoiceOver.
#[cfg(target_os = "macos")]
fn leaves_window(keys: &[Key]) -> bool {
    let has = |k: Key| keys.contains(&k);
    let any = |l: &[Key]| l.iter().any(|k| keys.contains(k));
    let digits = [Key::Unicode('3'), Key::Unicode('4'), Key::Unicode('5'), Key::Unicode('6')];
    (has(Key::Meta) && any(&[Key::Space, Key::Tab]))
        || (has(Key::Meta) && has(Key::Alt) && has(Key::Escape))
        || (has(Key::Meta) && has(Key::Shift) && any(&digits))
        || (has(Key::Meta) && any(&[Key::Unicode('q'), Key::Unicode('h'), Key::Unicode('`')]))
        || (has(Key::Meta) && has(Key::Alt) && any(&[Key::Unicode('d'), Key::Unicode('w'), Key::Unicode('m')]))
        || (has(Key::Meta) && has(Key::F5))
        || has(Key::F11)
        || (has(Key::Control) && any(&[Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8]))
        || (has(Key::Control) && any(&[Key::Space, Key::UpArrow, Key::DownArrow, Key::LeftArrow, Key::RightArrow]))
        // Увеличение и инверсия цветов всего экрана: ⌥⌘8, ⌥⌘=, ⌥⌘-, ^⌥⌘8.
        || (has(Key::Meta) && has(Key::Alt) && any(&[Key::Unicode('8'), Key::Unicode('='), Key::Unicode('-'), Key::Unicode('+')]))
        // Переход на рабочий стол 1-9.
        || (has(Key::Control) && !has(Key::Meta) && any(&DESKTOPS))
}

#[cfg(target_os = "macos")]
const DESKTOPS: [Key; 9] = [
    Key::Unicode('1'), Key::Unicode('2'), Key::Unicode('3'), Key::Unicode('4'), Key::Unicode('5'),
    Key::Unicode('6'), Key::Unicode('7'), Key::Unicode('8'), Key::Unicode('9'),
];

/// Снимок экрана и переход к другому окну macOS узнаёт по клавише, а не по символу:
/// cmd+# - это та же Cmd+Shift+3, а cmd+~ - та же Cmd+Shift+`.
#[cfg(target_os = "macos")]
fn reaches_others(keys: &[Key]) -> bool {
    const DIGITS_3_TO_6: [u32; 4] = [20, 21, 23, 22];
    // Клавиша слева от единицы; на клавиатурах ISO она и соседка Shift меняются местами.
    const NEXT_WINDOW: [u32; 2] = [50, 10];
    let code = |list: &[u32]| keys.iter().any(|k| matches!(k, Key::Other(c) if list.contains(c)));
    keys.contains(&Key::Meta) && (code(&NEXT_WINDOW) || (keys.contains(&Key::Shift) && code(&DIGITS_3_TO_6)))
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
            if shortcut && !c.is_ascii() {
                return format!("в сочетаниях с cmd и ctrl нужны латинские буквы, а не «{c}» - ничего не нажато");
            }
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

    /// Что дают настоящие раскладки macOS с Command (снято с Mac) и что уходит в нажатие.
    #[cfg(target_os = "macos")]
    #[test]
    fn shortcuts_in_every_layout() {
        // 1 - с Command, 2 - с Shift, 0 - просто клавиша.
        type Row = (u16, [&'static str; 3]);
        const LATIN: [Row; 5] = [(50, ["`", "`", "~"]), (1, ["s", "s", "S"]), (8, ["c", "c", "C"]), (12, ["q", "q", "Q"]), (20, ["3", "3", "#"])];
        const RUSSIAN: [Row; 4] = [(1, ["ы", "s", "Ы"]), (8, ["с", "c", "С"]), (12, ["й", "q", "Й"]), (20, ["3", "3", "№"])];
        const KAZAKH: [Row; 4] = [(1, ["ы", "s", "Ы"]), (8, ["с", "c", "С"]), (12, ["й", "q", "Й"]), (19, ["ә", "2", "Ә"])];
        for (name, rows) in [("ABC", &LATIN[..]), ("Русская", &RUSSIAN), ("Казахская", &KAZAKH)] {
            let press = |text: &str| {
                combo_in(text, |c, s| {
                    crate::mac::find_key(c, s, |k, m| rows.iter().find(|r| r.0 == k).map(|r| r.1[m as usize].into()))
                })
                .map(|(keys, _)| keys)
            };
            assert_eq!(press("cmd+c").unwrap(), [Key::Meta, Key::Other(8)], "{name}");
            assert_eq!(press("cmd+shift+s").unwrap(), [Key::Meta, Key::Shift, Key::Other(1)], "{name}");
            for c in ["cmd+й", "ctrl+cmd+й", "cmd+ә", "ctrl+с"] {
                assert!(press(c).unwrap_err().contains("латинские"), "{name}: {c}");
            }
            if name == "ABC" {
                assert!(press("cmd+#").unwrap_err().contains("не только на выбранное"), "снимок экрана под другим именем");
                assert!(press("cmd+~").unwrap_err().contains("не только на выбранное"), "другое окно под другим именем");
                assert_eq!(press("cmd+3").unwrap(), [Key::Meta, Key::Other(20)]);
            }
        }
    }

    #[test]
    fn pc_system_combos_refused() {
        for c in ["alt+tab", "alt+shift+tab", "alt+F4", "alt+esc", "win+d", "win+l", "win", "super+r", "ctrl+esc",
            "ctrl+shift+esc", "ctrl+alt+delete", "ctrl+alt+F2", "ctrl+alt+left", "ctrl+alt+t", "ctrl+alt+l", "ctrl+alt+backspace"] {
            assert!(leaves_window_pc(&parse_combo(c).unwrap()), "{c}");
        }
        for c in ["ctrl+s", "alt+f", "ctrl+tab", "ctrl+w", "ctrl+F4", "alt+left", "shift+tab", "F5", "ctrl+alt+s", "Return"] {
            assert!(!leaves_window_pc(&parse_combo(c).unwrap()), "{c}");
        }
    }

    #[test]
    fn enter_in_disguise() {
        for c in ["Return", "kp_enter", "space", "ctrl+m", "ctrl+J", "shift+space"] {
            assert!(acts_like_enter(&parse_combo(c).unwrap()), "{c}");
        }
        // Открыть выделенное в Finder - то же, что Enter.
        for c in ["cmd+o", "cmd+down", "cmd+O"] {
            assert!(acts_like_enter(&parse_combo(c).unwrap()), "{c}");
        }
        for c in ["m", "Tab", "ctrl+s", "o", "down", "cmd+up"] {
            assert!(!acts_like_enter(&parse_combo(c).unwrap()), "{c}");
        }
        // U+0003 в раскладках macOS — это Enter цифрового блока.
        assert!(parse_combo("\u{3}").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_wide_combos_refused() {
        for c in ["cmd+space", "cmd+tab", "cmd+shift+4", "ctrl+left", "cmd+alt+esc", "ctrl+cmd+q",
            "cmd+shift+q", "cmd+alt+shift+q", "cmd+alt+d", "cmd+F5", "F11", "ctrl+F2",
            "cmd+q", "cmd+h", "cmd+alt+h", "cmd+alt+w", "cmd+alt+m", "cmd+grave",
            "cmd+alt+8", "cmd+alt+equal", "cmd+alt+minus", "ctrl+alt+cmd+8", "ctrl+1", "ctrl+9"] {
            assert!(combo(c).unwrap_err().contains("не только на выбранное"), "{c}");
        }
        for c in ["cmd+s", "cmd+left", "alt+left", "shift+tab", "cmd+w", "cmd+d", "F5", "cmd+shift+z", "cmd+1", "cmd+equal"] {
            assert!(!leaves_window(&parse_combo(c).unwrap()), "{c}");
        }
    }
}
