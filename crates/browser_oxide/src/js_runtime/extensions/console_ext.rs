use crate::js_runtime::state::{ConsoleLevel, ConsoleMessage, DomState};
use deno_core::op2;
use deno_core::OpState;

/// How many console messages the engine retains.
///
/// The buffer used to grow without bound: a page that logs in a loop (polling
/// dashboards, or a widget narrating every XHR) made a long-lived session grow
/// for as long as it ran. Chrome keeps no history at all unless devtools is
/// attached, so a cap is closer to real behaviour than an unbounded vector.
const CONSOLE_HISTORY_MAX: usize = 1000;

/// Longest single console argument retained, in bytes. A page can log a
/// multi-megabyte string; keeping it whole serves nobody.
const CONSOLE_ARG_MAX: usize = 8 * 1024;

fn push_console(state: &mut DomState, level: ConsoleLevel, msg: String) {
    if state.console_output.len() >= CONSOLE_HISTORY_MAX {
        // Drop the oldest half in one go — amortised O(1) per push.
        state.console_output.drain(..CONSOLE_HISTORY_MAX / 2);
    }
    let mut msg = msg;
    if msg.len() > CONSOLE_ARG_MAX {
        // Truncate on a char boundary so the string stays valid UTF-8.
        let mut cut = CONSOLE_ARG_MAX;
        while cut > 0 && !msg.is_char_boundary(cut) {
            cut -= 1;
        }
        msg.truncate(cut);
    }
    state.console_output.push(ConsoleMessage {
        level,
        args: vec![msg],
    });
}

#[op2(fast)]
pub fn op_console_log(state: &mut OpState, #[string] msg: String) {
    let state = state.borrow_mut::<DomState>();
    push_console(&mut *state, ConsoleLevel::Log, msg);
}

#[op2(fast)]
pub fn op_console_warn(state: &mut OpState, #[string] msg: String) {
    let state = state.borrow_mut::<DomState>();
    push_console(&mut *state, ConsoleLevel::Warn, msg);
}

#[op2(fast)]
pub fn op_console_error(state: &mut OpState, #[string] msg: String) {
    let state = state.borrow_mut::<DomState>();
    push_console(&mut *state, ConsoleLevel::Error, msg);
}

deno_core::extension!(
    console_extension,
    ops = [op_console_log, op_console_warn, op_console_error],
);
