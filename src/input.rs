extern crate alloc;

use core::time::Duration;

use crate::executor::sleep;
use crate::gui::GLOBAL_VRAM;
use crate::keyboard::KeyEvent;
use crate::mutex::Mutex;
use crate::result::Result;
use alloc::collections::VecDeque;

#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct MouseButtonState(u64);
pub const MOUSE_BUTTON_L: u64 = 1 << 0;
pub const MOUSE_BUTTON_C: u64 = 1 << 1;
pub const MOUSE_BUTTON_R: u64 = 1 << 2;
impl MouseButtonState {
    pub const fn from_lrc(l: bool, r: bool, c: bool) -> Self {
        MouseButtonState(
            MOUSE_BUTTON_L * l as u64
                + MOUSE_BUTTON_C * c as u64
                + MOUSE_BUTTON_R * r as u64,
        )
    }
    pub fn l(self) -> bool {
        self.0 & MOUSE_BUTTON_L != 0
    }
    pub fn c(self) -> bool {
        self.0 & MOUSE_BUTTON_C != 0
    }
    pub fn r(self) -> bool {
        self.0 & MOUSE_BUTTON_R != 0
    }
}

// Origin (0, 0) is at top-left of the virtual 2D screen.
// Moving right or down increases the value on each axis.
// Unit: px
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct PointerPosition {
    pub x: i64,
    pub y: i64,
}
impl PointerPosition {
    pub const fn from_xy(x: i64, y: i64) -> Self {
        Self { x, y }
    }
}

#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct MouseEvent {
    pub button: MouseButtonState,
    pub position: PointerPosition,
}

// A key going down or coming back up, from any device that has keys:
// a keyboard, or a terminal at the other end of a serial line or a
// TCP connection. Terminals only send characters, so they only ever
// report Down.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum KeyInput {
    Down(KeyEvent),
    Up(KeyEvent),
}

pub static GLOBAL_INPUT_MANAGER: InputManager = InputManager::new();

pub struct InputManager {
    key_inputs: Mutex<VecDeque<KeyInput>>,
    mouse_events: Mutex<VecDeque<MouseEvent>>,
    current_mouse_state: Mutex<MouseEvent>,
    // The mouse events that the app has not taken yet, oldest first.
    app_mouse_events: Mutex<VecDeque<MouseEvent>>,
}
impl InputManager {
    const fn new() -> Self {
        Self {
            key_inputs: Mutex::new(VecDeque::new()),
            mouse_events: Mutex::new(VecDeque::new()),
            current_mouse_state: Mutex::new(MouseEvent {
                button: MouseButtonState::from_lrc(false, false, false),
                position: PointerPosition::from_xy(0, 0),
            }),
            app_mouse_events: Mutex::new(VecDeque::new()),
        }
    }
    pub fn push_key_input(&self, k: KeyInput) {
        self.key_inputs.lock().push_back(k)
    }
    pub fn pop_key_input(&self) -> Option<KeyInput> {
        self.key_inputs.lock().pop_front()
    }
    pub fn push_mouse_event(&self, e: MouseEvent) {
        self.mouse_events.lock().push_back(e)
    }
    pub fn pop_mouse_event(&self) -> Option<MouseEvent> {
        self.mouse_events.lock().pop_front()
    }
    pub fn current_mouse_state(&self) -> MouseEvent {
        *self.current_mouse_state.lock()
    }
    /// Keeps e for the app, which takes the events in order with
    /// pop_app_mouse_event(). An app that is busy takes them late,
    /// and looking only at the current state then would miss a
    /// button that went down and up in the meantime. While the
    /// buttons stay the same, only the first event and the last one
    /// are kept: the app needs to know where a button went down or
    /// up and where the pointer is now, but not every place that the
    /// pointer has passed.
    pub fn push_app_mouse_event(&self, e: MouseEvent) {
        let mut events = self.app_mouse_events.lock();
        let len = events.len();
        if len >= 2
            && events[len - 1].button == e.button
            && events[len - 2].button == e.button
        {
            events.pop_back();
        }
        events.push_back(e)
    }
    pub fn pop_app_mouse_event(&self) -> Option<MouseEvent> {
        self.app_mouse_events.lock().pop_front()
    }
    /// Forgets the events that no app has taken. What the mouse did
    /// before an app started is not for that app.
    pub fn clear_app_mouse_events(&self) {
        self.app_mouse_events.lock().clear()
    }
}

pub async fn input_task() -> Result<()> {
    // The cursor stays away until the mouse has said where it is.
    let mut cursor_pos = None;
    loop {
        while let Some(e) = GLOBAL_INPUT_MANAGER.pop_mouse_event() {
            *GLOBAL_INPUT_MANAGER.current_mouse_state.lock() = e;
            GLOBAL_INPUT_MANAGER.push_app_mouse_event(e);
            cursor_pos = Some((e.position.x, e.position.y));
        }
        // Draw the cursor when the mouse has moved, and also when
        // drawing something else has taken the cursor away.
        if let Some((x, y)) = cursor_pos {
            let mut screen = GLOBAL_VRAM.lock();
            if screen.cursor_at() != cursor_pos {
                screen.show_cursor(x, y);
            }
        }
        sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn mouse_button_state_keeps_the_three_buttons_apart() {
        for (l, r, c) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let b = MouseButtonState::from_lrc(l, r, c);
            assert_eq!((b.l(), b.r(), b.c()), (l, r, c));
        }
    }

    #[test_case]
    fn mouse_events_come_out_in_the_order_they_went_in() {
        let m = InputManager::new();
        assert!(m.pop_mouse_event().is_none());
        for x in 0..3 {
            m.push_mouse_event(MouseEvent {
                position: PointerPosition::from_xy(x, 2 * x),
                ..Default::default()
            });
        }
        for x in 0..3 {
            let e = m.pop_mouse_event().unwrap();
            assert_eq!((e.position.x, e.position.y), (x, 2 * x));
        }
        assert!(m.pop_mouse_event().is_none());
    }

    #[test_case]
    fn key_inputs_come_out_in_the_order_they_went_in() {
        let m = InputManager::new();
        assert_eq!(m.pop_key_input(), None);
        let typed = [
            KeyInput::Down(KeyEvent::ShiftLeft),
            KeyInput::Down(KeyEvent::Char('A')),
            KeyInput::Up(KeyEvent::ShiftLeft),
        ];
        for k in typed {
            m.push_key_input(k);
        }
        for k in typed {
            assert_eq!(m.pop_key_input(), Some(k));
        }
        assert_eq!(m.pop_key_input(), None);
    }
}
