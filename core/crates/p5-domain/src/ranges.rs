//! Serving part of a file, which is what a console's installer asks for. The
//! PS4's Remote Package Installer fetches a package from this app itself and
//! may resume a read, so it sends `Range` - and these are the rules for
//! answering it. The twin of `writePkgRange` in
//! `backend/src/routes/library.js`.

/// Which bytes of a file to answer with.
#[derive(Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u64,
    /// Inclusive, as HTTP counts it.
    pub end: u64,
}

impl Span {
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start) + 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A range this app cannot answer: the caller replies 416 and says how big
/// the file is.
#[derive(Debug, PartialEq, Eq)]
pub struct Unsatisfiable;

impl std::fmt::Display for Unsatisfiable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("that range is not one this file can answer")
    }
}

impl std::error::Error for Unsatisfiable {}

/// What a `Range` header asks for. `None` means the whole file; an error
/// means the request cannot be satisfied and the answer is 416.
pub fn parse(header: Option<&str>, size: u64) -> Result<Option<Span>, Unsatisfiable> {
    let Some(header) = header else {
        return Ok(None);
    };
    let spec = header.trim().strip_prefix("bytes=").ok_or(Unsatisfiable)?;
    // One range only: an installer never asks for several, and answering
    // several means multipart.
    if spec.contains(',') {
        return Err(Unsatisfiable);
    }
    let (first, last) = spec.split_once('-').ok_or(Unsatisfiable)?;
    let (first, last) = (first.trim(), last.trim());
    if first.is_empty() && last.is_empty() {
        return Err(Unsatisfiable);
    }
    let (start, end) = if first.is_empty() {
        // "-500": the last 500 bytes.
        let from_the_end: u64 = last.parse().map_err(|_| Unsatisfiable)?;
        if from_the_end == 0 {
            return Err(Unsatisfiable);
        }
        (size.saturating_sub(from_the_end), size.saturating_sub(1))
    } else {
        let start: u64 = first.parse().map_err(|_| Unsatisfiable)?;
        let end = if last.is_empty() {
            size.saturating_sub(1)
        } else {
            last.parse().map_err(|_| Unsatisfiable)?
        };
        (start, end)
    };
    if size == 0 || start > end || start >= size {
        return Err(Unsatisfiable);
    }
    Ok(Some(Span {
        start,
        // A request past the end of the file is answered to the end of it.
        end: end.min(size - 1),
    }))
}

/// The `Content-Range` of an answer, and of a refusal.
pub fn content_range(span: &Span, size: u64) -> String {
    format!("bytes {}-{}/{size}", span.start, span.end)
}

pub fn unsatisfiable(size: u64) -> String {
    format!("bytes */{size}")
}

/// A file name that is safe in a `Content-Disposition` header: no control
/// characters, no quote, nothing outside printable ASCII.
pub fn safe_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '"' | '\r' | '\n' => '_',
            c if ('\u{20}'..='\u{7e}').contains(&c) => c,
            _ => '_',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_range_is_the_whole_file() {
        assert_eq!(parse(None, 1000), Ok(None));
    }

    #[test]
    fn a_range_is_read_the_way_an_installer_sends_it() {
        assert_eq!(
            parse(Some("bytes=0-99"), 1000),
            Ok(Some(Span { start: 0, end: 99 }))
        );
        // Open-ended: to the end of the file.
        assert_eq!(
            parse(Some("bytes=500-"), 1000),
            Ok(Some(Span { start: 500, end: 999 }))
        );
        // The last so many bytes.
        assert_eq!(
            parse(Some("bytes=-100"), 1000),
            Ok(Some(Span { start: 900, end: 999 }))
        );
        // Past the end of the file is answered to the end of it.
        assert_eq!(
            parse(Some("bytes=900-5000"), 1000),
            Ok(Some(Span { start: 900, end: 999 }))
        );
        assert_eq!(
            parse(Some(" bytes=0-0 "), 1000).map(|span| span.map(|s| s.len())),
            Ok(Some(1))
        );
    }

    #[test]
    fn a_range_that_cannot_be_answered_is_refused() {
        // Backwards, past the file, empty, not bytes, and several at once.
        assert!(parse(Some("bytes=100-0"), 1000).is_err());
        assert!(parse(Some("bytes=1000-1100"), 1000).is_err());
        assert!(parse(Some("bytes=-"), 1000).is_err());
        assert!(parse(Some("bytes=-0"), 1000).is_err());
        assert!(parse(Some("items=0-99"), 1000).is_err());
        assert!(parse(Some("bytes=0-10,20-30"), 1000).is_err());
        assert!(parse(Some("bytes=abc-def"), 1000).is_err());
        // An empty file has no range to answer with.
        assert!(parse(Some("bytes=0-0"), 0).is_err());
    }

    #[test]
    fn the_headers_say_which_bytes_these_are() {
        let span = Span { start: 0, end: 99 };
        assert_eq!(content_range(&span, 1000), "bytes 0-99/1000");
        assert_eq!(span.len(), 100);
        assert!(!span.is_empty());
        assert_eq!(unsatisfiable(1000), "bytes */1000");
    }

    #[test]
    fn a_name_in_a_header_cannot_break_out_of_it() {
        assert_eq!(safe_filename("My Game.pkg"), "My Game.pkg");
        assert_eq!(safe_filename("a\"b.pkg"), "a_b.pkg");
        assert_eq!(safe_filename("a\r\nX: y.pkg"), "a__X: y.pkg");
        assert_eq!(safe_filename("Hra 🎮.pkg"), "Hra _.pkg");
    }
}
