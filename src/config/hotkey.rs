/// Parses a hotkey string such as `"Ctrl+Shift+S"` into Win32 `(modifiers, vk_code)`.
///
/// Supports modifiers `Ctrl`/`Control`, `Shift`, `Alt`, `Win`/`Super`, and keys
/// `A`–`Z`, `0`–`9`, `F1`–`F24`, `Space`, `Enter`, `Esc`/`Escape`, `Tab`,
/// `Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `PrintScreen`/`Snapshot`.
pub fn parse_hotkey(spec: &str) -> Option<(u32, u32)> {
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;

    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let token = raw_part.trim();
        if token.is_empty() {
            return None;
        }
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => modifiers |= MOD_CONTROL,
            "shift" => modifiers |= MOD_SHIFT,
            "alt" => modifiers |= MOD_ALT,
            "win" | "super" | "meta" => modifiers |= MOD_WIN,
            _ => {
                if vk.is_some() {
                    return None;
                }
                vk = parse_virtual_key(&lower);
                vk?;
            }
        }
    }

    vk.and_then(|code| {
        // Standalone unmodified hotkeys are restricted to F1..=F24, PrintScreen, and Pause
        // so normal typing/navigation keys cannot be accidentally hijacked system-wide.
        let allowed_without_modifier =
            (0x70..=0x87).contains(&code) || code == 0x2C || code == 0x13;
        if modifiers == 0 && !allowed_without_modifier {
            None
        } else {
            Some((modifiers, code))
        }
    })
}

fn parse_virtual_key(lower: &str) -> Option<u32> {
    if lower.len() == 1 {
        let ch = lower.as_bytes()[0];
        if ch.is_ascii_lowercase() {
            return Some(ch.to_ascii_uppercase() as u32);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u32);
        }
    }

    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(num) = rest.parse::<u32>()
        && (1..=24).contains(&num)
    {
        return Some(0x70 + (num - 1));
    }

    match lower {
        "space" => Some(0x20),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "tab" => Some(0x09),
        "backspace" | "back" => Some(0x08),
        "insert" | "ins" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" | "prior" => Some(0x21),
        "pagedown" | "pgdn" | "next" => Some(0x22),
        "printscreen" | "prtsc" | "snapshot" => Some(0x2C),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "pause" => Some(0x13),
        _ => None,
    }
}
