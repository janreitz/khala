//! The pure input layer: input in, state change and high-level events out.
//!
//! Ports `ui::handle_user_input` and `handle_keyboard_input` from
//! `src/ui.cpp` one to one; [`crate::App::handle`] calls this, then reacts to
//! the events (the part `src/launcher.cpp` does in C++: mode switching by
//! prefix, ranker requests, running commands, `adjust_visible_range` on
//! selection changes).
//!
//! Tested against the transcripts in `rust/goldens/state/`, which run the
//! C++ `handle_user_input` on scripted inputs. Like the C++, this layer does
//! not call `adjust_visible_range` itself.
//!
//! Deviation: the cursor moves by characters, not bytes, so non-ASCII input
//! can't be split. The C++ moves by bytes and only accepts ASCII text input;
//! this accepts any printable text. The transcripts only use ASCII.

use crate::input::Input;
use crate::state::State;
use khala_core::actions::Command;
use khala_core::config::Config;

/// Ports `ui::Event`
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    InputChanged,
    SelectionChanged,
    CursorPositionChanged,
    ActionRequested(Command),
    ContextMenuToggled,
    ViewportChanged,
    ExitRequested,
    VisibilityToggleRequested,
}

/// Applies `input` to `state`, returning the resulting events in order.
pub fn handle_input(state: &mut State, input: &Input, config: &Config) -> Vec<Event> {
    let _ = (state, input, config);
    todo!()
}
