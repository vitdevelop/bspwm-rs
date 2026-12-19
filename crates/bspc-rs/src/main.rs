//! `bspc-rs`: command-line client for `bspwm-rs`, matching `bspc`'s
//! arguments, socket protocol and exit codes.
//!
//! bspwm: `src/bspc.c` `main()`. Named `bspc-rs` rather than `bspc`
//! (`docs/design.md`, Project basics) so both can be installed side by
//! side; a script that calls the stock `bspc` still works unchanged by
//! pointing `BSPWM_SOCKET` at this program's socket.

#![deny(missing_docs)]
#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use bsp_ipc::wire;

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.is_empty() {
        eprintln!("No arguments given.");
        return ExitCode::FAILURE;
    }

    let Some(socket_path) = wire::socket_path() else {
        eprintln!(
            "Failed to determine the socket path: set {} or XDG_RUNTIME_DIR.",
            wire::SOCKET_ENV_VAR
        );
        return ExitCode::FAILURE;
    };

    if args[0] == "--print-socket-path" {
        println!("{}", socket_path.display());
        return ExitCode::SUCCESS;
    }

    let mut stream = match UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to connect to the socket: {e}");
            return ExitCode::FAILURE;
        }
    };

    let request = encode_request(&args);
    if let Err(e) = stream.write_all(&request) {
        eprintln!("Failed to send the data: {e}");
        return ExitCode::FAILURE;
    }

    // A blocking read loop rather than bspwm's `poll()`: one iteration per
    // reply chunk works for both an ordinary command (one chunk, then the
    // server closes the connection) and `subscribe` (the connection stays
    // open and each event arrives as its own chunk, forwarded to stdout
    // as it comes rather than buffered). bspc.c additionally polls
    // standard output for `POLLHUP` so a `subscribe | head -1` pipeline
    // exits promptly when the reader goes away; that refinement is not
    // implemented here (`docs/bsp-ipc.md`, IPC scope) — this client
    // instead exits once its own write to a closed pipe fails.
    let had_failure = match relay(&mut stream, &mut std::io::stdout(), &mut std::io::stderr()) {
        Ok(failed) => failed,
        Err(e) => {
            eprintln!("Failed to read the reply: {e}");
            return ExitCode::FAILURE;
        }
    };

    if had_failure {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Copies the reply to `out`, or to `err` if its first byte is the
/// failure marker; returns whether it failed. Only that first byte is
/// the marker, and the rest is raw bytes, since a multi-byte character
/// may be split across reads. Stops quietly once `out` is closed.
fn relay(reply: &mut impl Read, out: &mut impl Write, err: &mut impl Write) -> std::io::Result<bool> {
    let mut had_failure = false;
    let mut first_read = true;
    let mut buf = [0u8; 8192];
    loop {
        let n = reply.read(&mut buf)?;
        if n == 0 {
            return Ok(had_failure);
        }
        let mut chunk = &buf[..n];
        if first_read {
            first_read = false;
            if chunk[0] == wire::FAILURE_MARKER {
                had_failure = true;
                chunk = &chunk[1..];
            }
        }
        if had_failure {
            let _ = err.write_all(chunk);
            let _ = err.flush();
        } else if out.write_all(chunk).is_err() || out.flush().is_err() {
            return Ok(had_failure);
        }
    }
}

/// One NUL-terminated message of raw argument bytes, as
/// `wire::encode_request` makes for UTF-8 ones.
fn encode_request(args: &[OsString]) -> Vec<u8> {
    let mut buf = Vec::new();
    for arg in args {
        buf.extend_from_slice(arg.as_bytes());
        buf.push(0);
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    /// Yields one fixed chunk per `read`.
    struct Chunks(Vec<Vec<u8>>);

    impl Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let chunk = self.0.remove(0);
            buf[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    #[test]
    fn a_character_split_across_reads_arrives_intact() {
        let bytes = "é".as_bytes();
        let mut reply = Chunks(vec![vec![b'a', bytes[0]], vec![bytes[1], b'b']]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert!(!relay(&mut reply, &mut out, &mut err).unwrap());
        assert_eq!(out, "aéb".as_bytes());
        assert!(err.is_empty());
    }

    #[test]
    fn a_failure_marker_on_the_first_byte_sends_the_whole_reply_to_stderr() {
        let mut reply = Chunks(vec![vec![wire::FAILURE_MARKER, b'x'], vec![0x07, b'y']]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert!(relay(&mut reply, &mut out, &mut err).unwrap());
        assert_eq!(err, [b'x', 0x07, b'y']);
        assert!(out.is_empty());
    }

    #[test]
    fn a_non_utf8_argument_is_encoded_as_raw_bytes() {
        let arg = OsString::from_vec(vec![b'a', 0xff, b'b']);
        assert_eq!(encode_request(&[arg]), [b'a', 0xff, b'b', 0]);
    }
}
