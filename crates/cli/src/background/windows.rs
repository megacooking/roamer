//! What it takes on Windows to leave the terminal.
#![expect(unsafe_code, reason = "no library offers these calls in a safe form")]

use tokio::process::Command;
use windows::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation},
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        Threading::CREATE_NO_WINDOW,
    },
};

/// Separates what `command` starts from this terminal.
pub fn detach(command: &mut Command) {
    // It gets a console that nobody sees, which FreeRDP then uses too. Without
    // any, Windows would open one for FreeRDP.
    command.creation_flags(CREATE_NO_WINDOW.0);
    // It would also get the handles of this terminal, or of a script that reads
    // what this program prints. The script would wait until the app ends.
    for name in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: neither call takes a pointer. The handles belong to this process,
        // and one that does not exist is only an error.
        let _ = unsafe {
            GetStdHandle(name).and_then(|handle| {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            })
        };
    }
}
