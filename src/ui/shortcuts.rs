use slint::platform::WindowEvent;
use slint::winit_030::winit::{
    event::{ElementState, WindowEvent as NativeEvent},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

#[derive(Default)]
pub(crate) struct EditingShortcuts {
    modifiers: ModifiersState,
    alt_graph: bool,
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
                if event.logical_key == Key::Named(NamedKey::AltGraph) {
                    self.alt_graph = event.state.is_pressed();
                } else if !is_synthetic {
                    let text = self.command_key(event.physical_key)?.into();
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

    fn command_key(&self, key: PhysicalKey) -> Option<&'static str> {
        // Slint maps Command to Control on Apple platforms.
        let primary = if i_slint_core::is_apple_platform() {
            self.modifiers.super_key() && !self.modifiers.control_key()
        } else {
            self.modifiers.control_key() && !self.modifiers.super_key()
        };
        if !primary || self.modifiers.alt_key() || self.alt_graph {
            return None;
        }
        let PhysicalKey::Code(code) = key else {
            return None;
        };
        if self.modifiers.shift_key() && code != KeyCode::KeyZ {
            return None;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_shortcuts_use_physical_keys_only_for_command_chords() {
        let primary = if i_slint_core::is_apple_platform() {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        let mut shortcuts = EditingShortcuts::default();
        let key = PhysicalKey::Code;
        assert_eq!(shortcuts.command_key(key(KeyCode::KeyC)), None);
        shortcuts.modifiers = primary;
        for (code, expected) in [
            (KeyCode::KeyA, "a"),
            (KeyCode::KeyC, "c"),
            (KeyCode::KeyV, "v"),
            (KeyCode::KeyX, "x"),
            (KeyCode::KeyY, "y"),
            (KeyCode::KeyZ, "z"),
        ] {
            assert_eq!(shortcuts.command_key(key(code)), Some(expected));
        }
        assert_eq!(shortcuts.command_key(key(KeyCode::KeyF)), None);
        shortcuts.modifiers = primary | ModifiersState::SHIFT;
        assert_eq!(shortcuts.command_key(key(KeyCode::KeyZ)), Some("z"));
        assert_eq!(shortcuts.command_key(key(KeyCode::KeyV)), None);
        shortcuts.modifiers = primary | ModifiersState::ALT;
        assert_eq!(shortcuts.command_key(key(KeyCode::KeyC)), None);
        shortcuts.modifiers = primary;
        shortcuts.alt_graph = true;
        assert_eq!(shortcuts.command_key(key(KeyCode::KeyC)), None);
    }
}
