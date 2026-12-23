//! Timestamped log lines on stderr, optionally copied to a log file.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;

static LOG_FILE: Mutex<Option<File>> = Mutex::new(None);

/// Also append log lines to the log file inside `output_dir`.
pub fn log_to(output_dir: &Path) -> std::io::Result<()> {
    let path = output_dir.join(crate::common::LOG_FILENAME);
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    if let Ok(mut slot) = LOG_FILE.lock() {
        *slot = Some(file);
    }
    info(&format!("Log file: {}", path.display()));
    Ok(())
}

fn write(level: &str, message: &str) {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    let line = format!("{now} - {level} - {message}\n");
    // A failed log write must never abort the run.
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Ok(mut slot) = LOG_FILE.lock()
        && let Some(file) = slot.as_mut()
    {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn info(message: &str) {
    write("INFO", message);
}

pub fn warning(message: &str) {
    write("WARNING", message);
}

pub fn error(message: &str) {
    write("ERROR", message);
}
