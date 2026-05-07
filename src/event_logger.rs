// Append-only JSONL training-run logger. One event per line; each line
// is self-contained JSON with a top-level `event` discriminator. See
// `claude-explore/PLAN.md` for the schema.
//
// Adds `elapsed_s` automatically using a wall clock anchored at logger
// creation. Call sites build the rest of the event with `serde_json::json!`.
//
// Resumed runs reopen the same `events.jsonl` in append mode, so the
// trajectory stays continuous across kills/restarts. The run dir name
// is persisted in the checkpoint and replayed on resume.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

pub struct EventLogger {
  writer: BufWriter<File>,
  started: Instant,
  run_dir: PathBuf,
}

impl EventLogger {
  /// Open (or create + append-to) `<run_dir>/events.jsonl`.
  ///
  /// Creates the run directory if it doesn't exist. Append mode means
  /// resumed runs preserve the full trajectory in one file.
  pub fn open(run_dir: impl Into<PathBuf>) -> io::Result<Self> {
    let run_dir = run_dir.into();
    std::fs::create_dir_all(&run_dir)?;
    let path = run_dir.join("events.jsonl");
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    Ok(Self {
      writer: BufWriter::new(file),
      started: Instant::now(),
      run_dir,
    })
  }

  pub fn run_dir(&self) -> &Path {
    &self.run_dir
  }

  /// Emit one event. Adds `elapsed_s` (seconds since this logger was opened).
  /// The event must have a top-level `event` field — caller's responsibility.
  ///
  /// Best-effort write: if it fails, log to stderr and keep going. A
  /// truncated trailing line is tolerated by both the dashboard and any
  /// post-hoc parser.
  pub fn emit(&mut self, mut payload: Value) {
    if let Value::Object(ref mut map) = payload {
      let elapsed = self.started.elapsed().as_secs_f64();
      map.insert("elapsed_s".into(), json!(round3(elapsed)));
    }
    let line = match serde_json::to_string(&payload) {
      Ok(s) => s,
      Err(e) => {
        eprintln!("[event_logger] serialize failed: {e}");
        return;
      }
    };
    if let Err(e) = writeln!(self.writer, "{line}") {
      eprintln!("[event_logger] write failed: {e}");
    }
  }

  /// Flush the buffer. Call at the end of every `LOG_EVERY` window so the
  /// dashboard sees fresh data and a SIGINT loses at most one buffered
  /// window's worth.
  pub fn flush(&mut self) {
    let _ = self.writer.flush();
  }
}

fn round3(x: f64) -> f64 {
  (x * 1000.0).round() / 1000.0
}

/// Pick a fresh run directory: `<root>/<UTC ISO timestamp>/`.
/// Sortable, no colons (Windows-safe).
pub fn new_run_dir(root: impl AsRef<Path>) -> PathBuf {
  root.as_ref().join(filesystem_iso_now())
}

/// `2026-05-06T13-25-11` — sortable ISO-ish stamp without depending on chrono.
/// Builds straight from the system clock.
fn filesystem_iso_now() -> String {
  let (year, m, d, hh, mm, ss, _ms) = utc_now_parts();
  format!("{year:04}-{m:02}-{d:02}T{hh:02}-{mm:02}-{ss:02}")
}

/// `2026-05-06T13:25:11.234Z` — RFC-3339-ish UTC stamp for `run_start.ts`.
pub fn iso_now() -> String {
  let (year, m, d, hh, mm, ss, ms) = utc_now_parts();
  format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

/// Civil-from-days breakdown of `SystemTime::now()` (Howard Hinnant's
/// algorithm). Returns `(year, month, day, hour, minute, second, ms)`
/// in UTC. Avoids a chrono dependency for what is fundamentally a
/// 30-line shim.
fn utc_now_parts() -> (i64, u64, u64, u32, u32, u32, u32) {
  use std::time::{SystemTime, UNIX_EPOCH};
  let dur = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default();
  let secs = dur.as_secs();
  let ms = dur.subsec_millis();
  let days = (secs / 86_400) as i64;
  let mut sod = (secs % 86_400) as u32;
  let hh = sod / 3600;
  sod %= 3600;
  let mm = sod / 60;
  let ss = sod % 60;
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = (z - era * 146_097) as u64;
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let y = yoe as i64 + era * 400;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = doy - (153 * mp + 2) / 5 + 1;
  let m = if mp < 10 { mp + 3 } else { mp - 9 };
  let year = if m <= 2 { y + 1 } else { y };
  (year, m, d, hh, mm, ss, ms)
}
