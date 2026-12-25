//! Key names and codes. Settings store Windows virtual-key codes; Linux input
//! devices report evdev codes.

pub const CTRL: u32 = 1;
pub const ALT: u32 = 2;
pub const SHIFT: u32 = 4;
pub const SUPER: u32 = 8;

/// (virtual-key code, evdev code, name)
#[rustfmt::skip]
pub const KEYS: &[(u32, u16, &str)] = &[
    (160, 42, "Left Shift"), (161, 54, "Right Shift"), (162, 29, "Left Ctrl"), (163, 97, "Right Ctrl"),
    (164, 56, "Left Alt"), (165, 100, "Right Alt"), (91, 125, "Left Super"), (92, 126, "Right Super"),
    (8, 14, "Backspace"), (9, 15, "Tab"), (13, 28, "Enter"), (19, 119, "Pause"), (20, 58, "Caps Lock"),
    (27, 1, "Escape"), (32, 57, "Space"), (33, 104, "Page Up"), (34, 109, "Page Down"), (35, 107, "End"),
    (36, 102, "Home"), (37, 105, "Left Arrow"), (38, 103, "Up Arrow"), (39, 106, "Right Arrow"),
    (40, 108, "Down Arrow"), (45, 110, "Insert"), (46, 111, "Delete"), (93, 127, "Menu"),
    (144, 69, "Num Lock"), (145, 70, "Scroll Lock"),
    (48, 11, "0"), (49, 2, "1"), (50, 3, "2"), (51, 4, "3"), (52, 5, "4"),
    (53, 6, "5"), (54, 7, "6"), (55, 8, "7"), (56, 9, "8"), (57, 10, "9"),
    (65, 30, "A"), (66, 48, "B"), (67, 46, "C"), (68, 32, "D"), (69, 18, "E"), (70, 33, "F"), (71, 34, "G"),
    (72, 35, "H"), (73, 23, "I"), (74, 36, "J"), (75, 37, "K"), (76, 38, "L"), (77, 50, "M"), (78, 49, "N"),
    (79, 24, "O"), (80, 25, "P"), (81, 16, "Q"), (82, 19, "R"), (83, 31, "S"), (84, 20, "T"), (85, 22, "U"),
    (86, 47, "V"), (87, 17, "W"), (88, 45, "X"), (89, 21, "Y"), (90, 44, "Z"),
    (96, 82, "Numpad 0"), (97, 79, "Numpad 1"), (98, 80, "Numpad 2"), (99, 81, "Numpad 3"),
    (100, 75, "Numpad 4"), (101, 76, "Numpad 5"), (102, 77, "Numpad 6"), (103, 71, "Numpad 7"),
    (104, 72, "Numpad 8"), (105, 73, "Numpad 9"),
    (112, 59, "F1"), (113, 60, "F2"), (114, 61, "F3"), (115, 62, "F4"), (116, 63, "F5"), (117, 64, "F6"),
    (118, 65, "F7"), (119, 66, "F8"), (120, 67, "F9"), (121, 68, "F10"), (122, 87, "F11"), (123, 88, "F12"),
    (186, 39, ";"), (187, 13, "="), (188, 51, ","), (189, 12, "-"), (190, 52, "."), (191, 53, "/"),
    (192, 41, "`"), (219, 26, "["), (220, 43, "\\"), (221, 27, "]"), (222, 40, "'"),
];

#[cfg(target_os = "linux")]
pub fn evdev_to_vk(code: u16) -> Option<u32> {
    KEYS.iter().find(|k| k.1 == code).map(|k| k.0)
}

/// The modifier bit a key stands for, or 0 for an ordinary key.
pub fn modifier_bit(vk: u32) -> u32 {
    match vk {
        162 | 163 => CTRL,
        164 | 165 => ALT,
        160 | 161 => SHIFT,
        91 | 92 => SUPER,
        _ => 0,
    }
}

fn modifier_names(modifiers: u32) -> String {
    [(CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift"), (SUPER, "Super")]
        .iter()
        .filter(|(bit, _)| modifiers & bit != 0)
        .map(|(_, name)| format!("{name} + "))
        .collect()
}

pub fn hotkey_name(modifiers: u32, vk: u32) -> String {
    let key = KEYS.iter().find(|k| k.0 == vk).map_or_else(|| format!("Key {vk}"), |k| k.2.into());
    modifier_names(modifiers) + &key
}

/// Turns raw key events into the next hotkey the user presses: a key with the
/// modifiers held at the time, or a single modifier pressed and released.
#[derive(Default)]
pub struct Recorder {
    held: Vec<u32>,
}

impl Recorder {
    /// Returns `(modifiers, virtual key)` once a hotkey is complete.
    pub fn key(&mut self, vk: u32, down: bool) -> Option<(u32, u32)> {
        let modifier = modifier_bit(vk) != 0;
        if down {
            if !modifier {
                return Some((self.modifiers(), vk));
            }
            if !self.held.contains(&vk) {
                self.held.push(vk);
            }
            return None;
        }
        let was_held = self.held.contains(&vk);
        self.held.retain(|&k| k != vk);
        (was_held && self.held.is_empty()).then_some((0, vk))
    }

    pub fn prompt(&self) -> String {
        if self.held.is_empty() { "Press key combo...".into() } else { modifier_names(self.modifiers()) + "..." }
    }

    fn modifiers(&self) -> u32 {
        self.held.iter().fold(0, |bits, &vk| bits | modifier_bit(vk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[test]
    fn records_a_combination_and_a_lone_modifier() {
        let mut r = Recorder::default();
        assert_eq!(r.key(162, true), None);
        assert_eq!(r.key(160, true), None);
        assert_eq!(r.key(75, true), Some((CTRL | SHIFT, 75)));
        assert_eq!(hotkey_name(CTRL | SHIFT, 75), "Ctrl + Shift + K");

        let mut r = Recorder::default();
        r.key(163, true);
        assert_eq!(r.key(163, false), Some((0, 163)));
        assert_eq!(hotkey_name(0, 163), "Right Ctrl");
    }

    #[test]
    fn ignores_the_release_of_a_key_pressed_before_recording() {
        assert_eq!(Recorder::default().key(163, false), None);
    }

    #[tear_pbt::test(runs = 2000)]
    fn a_recorded_hotkey_is_what_was_pressed() {
        check_recordings(false);
    }

    // KNOWN BUG: pressing and releasing Ctrl+Shift records only the key released last.
    #[tear_pbt::test(runs = 2000, failure_dir = "none")]
    #[should_panic(expected = "Minimal counterexample")]
    fn known_bug_a_chord_of_modifiers_loses_all_but_one() {
        check_recordings(true);
    }

    /// A completed hotkey is a key with the modifiers held at the time, or a
    /// modifier, which must have been pressed `alone`.
    #[track_caller]
    fn check_recordings(alone: bool) {
        let key = gens::constant_from([162u32, 163, 160, 164, 75]);
        property(gens::vec(key, 0..=8), |cx, presses| {
            let mut recorder = Recorder::default();
            let mut held: Vec<u32> = Vec::new();
            // The modifiers seen since the last moment without any.
            let mut chord: Vec<u32> = Vec::new();
            for vk in presses {
                let down = !held.contains(&vk);
                let bits = held.iter().fold(0, |bits, &k| bits | modifier_bit(k));
                if down {
                    if held.is_empty() {
                        chord.clear();
                    }
                    held.push(vk);
                    chord.push(vk);
                } else {
                    held.retain(|&k| k != vk);
                }
                if let Some(hotkey) = recorder.key(vk, down) {
                    cx.collect(if down { "combination" } else { "lone modifier" });
                    if down {
                        prop_assert_eq!(hotkey, (bits, vk));
                    } else {
                        prop_assert_eq!(hotkey, (0, vk));
                        prop_assert!(!alone || chord == [vk], "{chord:?} was pressed, only {vk} recorded");
                    }
                    return;
                }
            }
        })
        .check();
    }

    #[tear_pbt::test]
    fn hotkey_names_are_unambiguous() {
        let hotkey = || gens::tuple((gens::u32_range(0..=15), gens::usize_range(0..=KEYS.len() - 1)));
        property((hotkey(), hotkey()), |_, ((m1, k1), (m2, k2))| {
            let same = hotkey_name(m1, KEYS[k1].0) == hotkey_name(m2, KEYS[k2].0);
            prop_assert_eq!(same, (m1, k1) == (m2, k2));
        })
        .check();
        for (i, a) in KEYS.iter().enumerate() {
            assert!(KEYS[..i].iter().all(|b| a.0 != b.0 && a.1 != b.1 && a.2 != b.2), "{a:?} is listed twice");
        }
    }
}
