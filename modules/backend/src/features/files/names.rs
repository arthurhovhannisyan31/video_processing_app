//! File names shown to users: for outputs and in `Content-Disposition`

use std::fmt::Write;

use crate::features::video::constants::FILE_NAME_MAX_LEN;
use crate::features::video::process::configs::OUTPUT_PATH_SUFFIX;

/// Name of a job's output: the source name without its extension, plus `_output` and the new
/// extension. A long source name is cut so that the result fits `files.name`
#[allow(dead_code)] // Used by the workers from ticket 10 onwards
pub fn output_file_name(source_name: &str, extension: &str) -> String {
  let stem = match source_name.rsplit_once('.') {
    Some((stem, _)) if !stem.is_empty() => stem,
    _ => source_name,
  };
  let ending = format!("{OUTPUT_PATH_SUFFIX}.{extension}");
  let stem_len = FILE_NAME_MAX_LEN.saturating_sub(ending.chars().count());

  stem.chars().take(stem_len).chain(ending.chars()).collect()
}

/// `Content-Disposition` with the name twice: `filename` in plain ASCII for old clients, and
/// `filename*` with the exact name in UTF-8 (RFC 6266). The result is always a valid header value
pub fn content_disposition(name: &str, is_attachment: bool) -> String {
  let disposition = if is_attachment {
    "attachment"
  } else {
    "inline"
  };
  let name: String = name.chars().filter(|c| !c.is_control()).collect();
  // Clients disagree on escapes in quoted strings, so there are none. Some also decode `%`
  let fallback: String = name
    .chars()
    .map(|c| match c {
      '"' | '\\' | '%' => '_',
      c if c.is_ascii() => c,
      _ => '_',
    })
    .collect();

  format!(
    "{disposition}; filename=\"{fallback}\"; filename*=UTF-8''{}",
    percent_encode(&name)
  )
}

/// Keeps only the characters RFC 8187 allows unencoded in `filename*`
fn percent_encode(value: &str) -> String {
  let mut encoded = String::with_capacity(value.len());
  for byte in value.bytes() {
    if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
      encoded.push(char::from(byte));
    } else {
      // Writing to a `String` can't fail
      let _ = write!(encoded, "%{byte:02X}");
    }
  }

  encoded
}

#[cfg(test)]
mod tests {
  use axum::http::HeaderValue;
  use proptest::prelude::*;

  use super::*;

  #[test]
  fn output_name_replaces_the_extension() {
    for (source, expected) in [
      ("video.mp4", "video_output.webm"),
      ("my.holiday.mp4", "my.holiday_output.webm"),
      ("видео.mp4", "видео_output.webm"),
      ("video", "video_output.webm"),
      (".mp4", ".mp4_output.webm"),
    ] {
      assert_eq!(output_file_name(source, "webm"), expected);
    }
  }

  #[test]
  fn long_output_name_fits_the_column() {
    let name = output_file_name(&format!("{}.mp4", "é".repeat(251)), "webm");

    assert_eq!(name.chars().count(), FILE_NAME_MAX_LEN);
    assert!(name.ends_with("é_output.webm"));
  }

  #[test]
  fn disposition_encodes_the_name() {
    for (name, expected) in [
      (
        "video.mp4",
        r#"inline; filename="video.mp4"; filename*=UTF-8''video.mp4"#,
      ),
      (
        r#"a "b"\c.mp4"#,
        r#"inline; filename="a _b__c.mp4"; filename*=UTF-8''a%20%22b%22%5Cc.mp4"#,
      ),
      (
        "a\r\nSet-Cookie: x=1.mp4",
        r#"inline; filename="aSet-Cookie: x=1.mp4"; filename*=UTF-8''aSet-Cookie%3A%20x%3D1.mp4"#,
      ),
      (
        "é😀.mp4",
        r#"inline; filename="__.mp4"; filename*=UTF-8''%C3%A9%F0%9F%98%80.mp4"#,
      ),
      (
        "100%25.mp4",
        r#"inline; filename="100_25.mp4"; filename*=UTF-8''100%2525.mp4"#,
      ),
    ] {
      assert_eq!(content_disposition(name, false), expected);
    }
    assert!(content_disposition("a.mp4", true).starts_with("attachment; filename=\"a.mp4\";"));
  }

  proptest! {
    #[test]
    fn disposition_is_always_a_valid_header(name in any::<String>()) {
      let value = content_disposition(&name, true);

      prop_assert!(HeaderValue::from_str(&value).is_ok());
      prop_assert_eq!(value.matches('"').count(), 2);
    }
  }
}
