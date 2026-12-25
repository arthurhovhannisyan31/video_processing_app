use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use tracing::warn;

use crate::core::error::ServerError;
use crate::features::video::constants::{VIDEO_MAX_PROGRESS_VALUE, VIDEO_MIN_PROGRESS_VALUE};

/// Runs `ffmpeg` to the end and calls `on_progress` with values from 0 to 1. Dropping the future
/// kills the process
pub async fn process_file(
  args: Vec<String>,
  duration_seconds: f64,
  process_timeout: Duration,
  on_progress: impl Fn(f64) + Send + Sync,
) -> Result<(), ServerError> {
  let mut ffmpeg_process = Command::new("ffmpeg")
    .kill_on_drop(true)
    .args(args)
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|err| ServerError::Processing(format!("Failed to spawn 'ffmpeg' process: {err:?}")))?;
  let stderr = ffmpeg_process
    .stderr
    .take()
    .ok_or(ServerError::Processing("Missing ffmpeg stderr".to_string()))?;
  let mut lines = BufReader::new(stderr).split(b'\n');

  let run = async {
    // Reads until ffmpeg closes the pipe, otherwise it would block on a full one
    loop {
      match lines.next_segment().await {
        Ok(Some(line)) => {
          let line = String::from_utf8_lossy(&line);
          if let Some(progress) = parse_progress(&line, duration_seconds) {
            on_progress(progress);
          }
        }
        Ok(None) => break,
        Err(err) => {
          warn!(error = %err, "Failed to read ffmpeg progress");
          break;
        }
      }
    }

    ffmpeg_process.wait().await
  };

  let Ok(status) = timeout(process_timeout, run).await else {
    // Waits until the process is gone, so nothing writes to its files any more
    if let Err(err) = ffmpeg_process.kill().await {
      warn!(error = %err, "Failed to stop ffmpeg");
    }
    return Err(ServerError::ProcessingTimeout);
  };
  let status = status?;
  if !status.success() {
    return Err(ServerError::Processing(format!("ffmpeg error: {status}")));
  }

  Ok(())
}

/// Progress from a line of `-progress` output. `out_time_ms` is in microseconds, despite its name
fn parse_progress(line: &str, duration_seconds: f64) -> Option<f64> {
  if duration_seconds <= 0.0 {
    return None;
  }
  let value = line.trim().strip_prefix("out_time_ms=")?;
  // "N/A" until the first frame is written
  let microseconds = value.parse::<i64>().ok()?;
  let progress = microseconds as f64 / 1_000_000.0 / duration_seconds;

  Some(progress.clamp(VIDEO_MIN_PROGRESS_VALUE, VIDEO_MAX_PROGRESS_VALUE))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn progress_is_parsed_and_limited() {
    for (line, expected) in [
      ("out_time_ms=1000000", Some(0.5)),
      ("out_time_ms=2000000\r", Some(1.0)),
      ("out_time_ms=9000000", Some(1.0)),
      ("out_time_ms=-5000", Some(0.0)),
      ("out_time_ms=N/A", None),
      ("out_time_us=1000000", None),
      ("progress=end", None),
      ("", None),
    ] {
      assert_eq!(parse_progress(line, 2.0), expected, "{line}");
    }
    assert_eq!(parse_progress("out_time_ms=1000000", 0.0), None);
  }
}
