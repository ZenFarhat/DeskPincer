//! Small Unicode batches shared by both input backends. No clipboard is involved.

use anyhow::{bail, Result};

// Leave room below macOS's 20 UTF-16-unit event limit, and keep stops responsive.
pub const MAX_UNITS: usize = 16;
pub const BATCH_DELAY_MS: u64 = 8;

#[derive(Debug, PartialEq)]
pub enum Part<'a> {
    Text(&'a str),
    Return,
    Tab,
}

/// Borrows text directly, preserves Unicode scalar boundaries, and normalizes CRLF.
/// Check before every batch and special key, including the final partial batch.
pub fn type_text(text: &str, go_on: impl Fn() -> bool, mut send: impl FnMut(Part<'_>) -> Result<()>) -> Result<()> {
    let mut remaining = text;
    while !remaining.is_empty() {
        if !go_on() {
            bail!("Stopped while typing.");
        }
        let (part, bytes) = match remaining.as_bytes()[0] {
            b'\r' => (Part::Return, if remaining.starts_with("\r\n") { 2 } else { 1 }),
            b'\n' => (Part::Return, 1),
            b'\t' => (Part::Tab, 1),
            _ => {
                let (mut bytes, mut units) = (0, 0);
                for c in remaining.chars() {
                    if matches!(c, '\r' | '\n' | '\t') || units + c.len_utf16() > MAX_UNITS {
                        break;
                    }
                    bytes += c.len_utf8();
                    units += c.len_utf16();
                }
                (Part::Text(&remaining[..bytes]), bytes)
            }
        };
        send(part)?;
        remaining = &remaining[bytes..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn unicode_and_special_keys_survive_batch_boundaries() {
        let input = "abcdefghijklmno🦀e\u{301}日本語\r\nnext\tfield\r\n\r\nend\r";
        let mut output = String::new();
        type_text(input, || true, |part| {
            match part {
                Part::Text(s) => {
                    assert!(s.encode_utf16().count() <= MAX_UNITS);
                    assert!(!s.contains(['\r', '\n', '\t']));
                    output.push_str(s);
                }
                Part::Return => output.push('\n'),
                Part::Tab => output.push('\t'),
            }
            Ok(())
        }).unwrap();
        assert_eq!(output, input.replace("\r\n", "\n").replace('\r', "\n"));
    }

    #[test]
    fn stops_before_remaining_text_or_special_keys() {
        for input in ["0123456789abcdefremaining", "0123456789abcdef\n", "0123456789abcdef\t"] {
            let sent = Cell::new(0);
            let result = type_text(input, || sent.get() == 0, |_| { sent.set(sent.get() + 1); Ok(()) });
            assert!(result.is_err());
            assert_eq!(sent.get(), 1);
        }
        assert!(type_text("a", || false, |_| panic!("must not send")).is_err());
        assert!(type_text("", || false, |_| panic!("nothing to send")).is_ok());
    }

    #[test]
    fn a_failed_send_does_not_type_the_rest() {
        let sent = Cell::new(0);
        assert!(type_text("hello\nrest", || true, |_| {
            sent.set(sent.get() + 1);
            bail!("input failed")
        }).is_err());
        assert_eq!(sent.get(), 1);
    }

    #[test]
    fn long_text_uses_bounded_batches_instead_of_per_character_delays() {
        let mut batches = 0;
        type_text(&"a".repeat(1000), || true, |_| { batches += 1; Ok(()) }).unwrap();
        assert_eq!(batches, 63);
        assert_eq!(batches * BATCH_DELAY_MS, 504);
    }
}
