use slint::platform::WindowEvent;
use slint::winit_030::winit::{
    event::{ElementState, WindowEvent as NativeEvent},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

#[derive(Default)]
pub(crate) struct EditingShortcuts {
    modifiers: ModifiersState,
    /// The held AltGr key. A layout switch can change the symbol its release
    /// reports, so the release is matched by position.
    alt_graph: Option<PhysicalKey>,
}

impl EditingShortcuts {
    pub(crate) fn translate(&mut self, event: &NativeEvent) -> Option<WindowEvent> {
        match event {
            NativeEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            NativeEvent::Focused(false) => *self = Self::default(),
            NativeEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                self.track_alt_graph(&event.logical_key, event.physical_key, event.state);
                if !is_synthetic {
                    let text = self
                        .command_key(&event.logical_key, event.physical_key)?
                        .into();
                    return Some(match event.state {
                        ElementState::Pressed if event.repeat => {
                            WindowEvent::KeyPressRepeated { text }
                        }
                        ElementState::Pressed => WindowEvent::KeyPressed { text },
                        ElementState::Released => WindowEvent::KeyReleased { text },
                    });
                }
            }
            _ => {}
        }
        None
    }

    /// The in-window dictation shortcut. Kept separate from editing chords so
    /// Ctrl+Shift+Space never leaks into the composer as a plain space.
    pub(crate) fn voice_shortcut(&self, event: &NativeEvent) -> bool {
        let NativeEvent::KeyboardInput {
            event,
            is_synthetic,
            ..
        } = event
        else {
            return false;
        };
        let PhysicalKey::Code(code) = event.physical_key else {
            return false;
        };
        voice_shortcut_matches(
            self.modifiers,
            self.alt_graph.is_some(),
            code,
            event.state == ElementState::Pressed,
            event.repeat,
            *is_synthetic,
        )
    }

    fn track_alt_graph(&mut self, key: &Key, position: PhysicalKey, state: ElementState) {
        if state.is_pressed() {
            if *key == Key::Named(NamedKey::AltGraph) {
                self.alt_graph = Some(position);
            }
        } else if self.alt_graph == Some(position) {
            self.alt_graph = None;
        }
    }

    /// The Latin letter of an editing shortcut typed in a non-Latin layout.
    /// Latin layouts keep the letter they produce, wherever the key is.
    fn command_key(&self, key: &Key, position: PhysicalKey) -> Option<&'static str> {
        // Slint maps Command to Control on Apple platforms.
        let primary = if i_slint_core::is_apple_platform() {
            self.modifiers.super_key() && !self.modifiers.control_key()
        } else {
            self.modifiers.control_key() && !self.modifiers.super_key()
        };
        if !primary
            || self.modifiers.alt_key()
            || self.alt_graph.is_some()
            || !is_non_latin(key)
        {
            return None;
        }
        let PhysicalKey::Code(code) = position else {
            return None;
        };
        // Normalize only editing shortcuts. Text entry still uses the layout
        // and IME through the native backend.
        match code {
            KeyCode::KeyA => Some("a"),
            KeyCode::KeyC => Some("c"),
            KeyCode::KeyV => Some("v"),
            KeyCode::KeyX => Some("x"),
            KeyCode::KeyY => Some("y"),
            KeyCode::KeyZ => Some("z"),
            _ => None,
        }
    }
}

fn is_non_latin(key: &Key) -> bool {
    let Key::Character(text) = key else {
        return false;
    };
    // Greek starts at U+0370; the later block holds accented Latin letters.
    text.chars()
        .next()
        .is_some_and(|c| c >= '\u{370}' && !('\u{1e00}'..='\u{1eff}').contains(&c))
}

fn voice_shortcut_matches(
    modifiers: ModifiersState,
    alt_graph: bool,
    code: KeyCode,
    pressed: bool,
    repeat: bool,
    synthetic: bool,
) -> bool {
    pressed
        && !repeat
        && !synthetic
        && !alt_graph
        && code == KeyCode::Space
        && modifiers.control_key()
        && modifiers.shift_key()
        && !modifiers.alt_key()
        && !modifiers.super_key()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_shortcut_is_ctrl_shift_space_and_has_no_editing_conflict() {
        assert!(voice_shortcut_matches(
            ModifiersState::CONTROL | ModifiersState::SHIFT,
            false,
            KeyCode::Space,
            true,
            false,
            false
        ));
        assert!(!voice_shortcut_matches(
            ModifiersState::CONTROL,
            false,
            KeyCode::Space,
            true,
            false,
            false
        ));
        assert!(!voice_shortcut_matches(
            ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT,
            false,
            KeyCode::Space,
            true,
            false,
            false
        ));
        assert!(!voice_shortcut_matches(
            ModifiersState::CONTROL | ModifiersState::SHIFT,
            false,
            KeyCode::Space,
            true,
            true,
            false
        ));

        let shortcuts = EditingShortcuts {
            modifiers: ModifiersState::CONTROL | ModifiersState::SHIFT,
            ..Default::default()
        };
        assert_eq!(
            shortcuts.command_key(
                &Key::Named(NamedKey::Space),
                PhysicalKey::Code(KeyCode::Space)
            ),
            None,
            "the editing shortcut normalizer must ignore Ctrl+Shift+Space"
        );
    }

    fn primary() -> ModifiersState {
        if i_slint_core::is_apple_platform() {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        }
    }

    fn letter(text: &str) -> Key {
        Key::Character(text.into())
    }

    #[test]
    fn non_latin_editing_shortcuts_use_the_key_position() {
        let mut shortcuts = EditingShortcuts::default();
        let key = PhysicalKey::Code;
        assert_eq!(
            shortcuts.command_key(&letter("с"), key(KeyCode::KeyC)),
            None,
            "plain typing is not a shortcut"
        );
        // A layout switch often leaves Shift held; Latin layouts accept that too.
        for modifiers in [primary(), primary() | ModifiersState::SHIFT] {
            shortcuts.modifiers = modifiers;
            for (text, code, expected) in [
                ("ф", KeyCode::KeyA, "a"),
                ("с", KeyCode::KeyC, "c"),
                ("С", KeyCode::KeyC, "c"),
                ("м", KeyCode::KeyV, "v"),
                ("ч", KeyCode::KeyX, "x"),
                ("н", KeyCode::KeyY, "y"),
                ("я", KeyCode::KeyZ, "z"),
                ("ψ", KeyCode::KeyC, "c"),
                ("ב", KeyCode::KeyC, "c"),
            ] {
                assert_eq!(
                    shortcuts.command_key(&letter(text), key(code)),
                    Some(expected),
                    "{text} with {modifiers:?}"
                );
            }
        }
        assert_eq!(
            shortcuts.command_key(&letter("а"), key(KeyCode::KeyF)),
            None
        );
        shortcuts.modifiers = primary() | ModifiersState::ALT;
        assert_eq!(
            shortcuts.command_key(&letter("с"), key(KeyCode::KeyC)),
            None
        );
    }

    #[test]
    fn latin_editing_shortcuts_keep_the_produced_letter() {
        let shortcuts = EditingShortcuts {
            modifiers: primary(),
            ..Default::default()
        };
        for (layout, text, code) in [
            ("QWERTY", "c", KeyCode::KeyC),
            ("QWERTZ undo", "z", KeyCode::KeyY),
            ("AZERTY", "q", KeyCode::KeyA),
            ("Dvorak", "q", KeyCode::KeyX),
            ("Turkish F", "ö", KeyCode::KeyX),
        ] {
            assert_eq!(
                shortcuts.command_key(&letter(text), PhysicalKey::Code(code)),
                None,
                "{layout}"
            );
        }
    }

    #[test]
    fn alt_graph_is_released_after_a_layout_switch() {
        let mut shortcuts = EditingShortcuts {
            modifiers: primary(),
            ..Default::default()
        };
        let (c, right_alt) = (
            PhysicalKey::Code(KeyCode::KeyC),
            PhysicalKey::Code(KeyCode::AltRight),
        );
        shortcuts.track_alt_graph(
            &Key::Named(NamedKey::AltGraph),
            right_alt,
            ElementState::Pressed,
        );
        assert_eq!(shortcuts.command_key(&letter("с"), c), None);
        // Switching with AltGr+Shift changes what the same key reports.
        shortcuts.track_alt_graph(
            &Key::Named(NamedKey::GroupNext),
            right_alt,
            ElementState::Released,
        );
        assert_eq!(shortcuts.command_key(&letter("с"), c), Some("c"));
    }
}
