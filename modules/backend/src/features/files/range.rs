use std::ops::Range;

/// A single range of a `Range` header, before it is applied to a file
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
  /// `bytes=5-` or `bytes=5-9`; `last` is inclusive
  From { first: u64, last: Option<u64> },
  /// `bytes=-5`: the last bytes of the file
  Suffix(u64),
}

impl ByteRange {
  /// `None` for anything but one valid byte range: several ranges, other units and malformed values
  /// are ignored, so the client gets the whole file (RFC 9110, 14.2)
  pub fn parse(header: &str) -> Option<Self> {
    let (unit, range) = header.split_once('=')?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
      return None;
    }

    match range.trim().split_once('-')? {
      ("", length) => parse_position(length).map(Self::Suffix),
      (first, "") => Some(Self::From {
        first: parse_position(first)?,
        last: None,
      }),
      (first, last) => {
        let (first, last) = (parse_position(first)?, parse_position(last)?);
        (first <= last).then_some(Self::From {
          first,
          last: Some(last),
        })
      }
    }
  }

  /// The range (end exclusive) within a file of `size` bytes; `None` if it is outside the file
  pub fn resolve(self, size: u64) -> Option<Range<u64>> {
    let range = match self {
      Self::From { first, last } => {
        first..last.map_or(size, |last| last.saturating_add(1).min(size))
      }
      Self::Suffix(length) => size.saturating_sub(length)..size,
    };

    (range.start < range.end).then_some(range)
  }
}

/// Digits only, so signs are refused. A number that is too large for `u64` is past any file's end
fn parse_position(value: &str) -> Option<u64> {
  if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }

  Some(value.parse().unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn resolve(header: &str) -> Option<Range<u64>> {
    ByteRange::parse(header).unwrap().resolve(100)
  }

  #[test]
  fn ranges_are_cut_at_the_end_of_the_file() {
    for (header, expected) in [
      ("bytes=0-0", 0..1),
      ("bytes=0-99", 0..100),
      ("bytes=10-19", 10..20),
      ("bytes=99-", 99..100),
      ("bytes=0-", 0..100),
      ("bytes=50-1000", 50..100),
      ("bytes=50-18446744073709551615", 50..100),
      ("bytes=50-99999999999999999999999", 50..100),
      ("bytes=-1", 99..100),
      ("bytes=-1000", 0..100),
      ("Bytes=1-2", 1..3),
      ("bytes= 1-2 ", 1..3),
    ] {
      assert_eq!(resolve(header), Some(expected), "{header}");
    }
  }

  #[test]
  fn ranges_outside_the_file_are_none() {
    for header in [
      "bytes=100-",
      "bytes=100-200",
      "bytes=99999999999999999999999-",
      "bytes=-0",
    ] {
      assert_eq!(resolve(header), None, "{header}");
    }
    assert_eq!(ByteRange::parse("bytes=0-").unwrap().resolve(0), None);
    assert_eq!(ByteRange::parse("bytes=-5").unwrap().resolve(0), None);
  }

  #[test]
  fn several_or_malformed_ranges_are_ignored() {
    for header in [
      "",
      "bytes",
      "bytes=",
      "bytes=-",
      "bytes=5",
      "bytes=9-5",
      "bytes=a-b",
      "bytes=+1-2",
      "bytes=--1",
      "bytes=1-2-3",
      "bytes=0-1,5-6",
      "bytes=0-,",
      "items=0-1",
    ] {
      assert_eq!(ByteRange::parse(header), None, "{header}");
    }
  }
}
