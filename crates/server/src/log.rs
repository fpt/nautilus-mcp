//! Diagnostics, on stderr — stdout is the transport.

use std::io::Write;

/// Log one line, or nothing if stderr is gone.
///
/// Not `eprintln!`, which panics when the write fails: a client may close our
/// stderr before we have exited (mcp-go does, on every shutdown), and a lost
/// log line is no reason to die.
pub fn log(text: &str) {
    let _ = std::io::stderr().write_all(format!("nautilus-mcp: {text}\n").as_bytes());
}
