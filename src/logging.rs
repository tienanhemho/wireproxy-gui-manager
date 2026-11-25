use chrono::Local;
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub const LOG_DIR: &str = "logs";
const MAX_BYTES: u64 = 1_000_000;
const BACKUP_COUNT: usize = 3;

static LOGGING_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_logging_enabled(enabled: bool) {
    LOGGING_ENABLED.store(enabled, Ordering::Relaxed);
}

struct AppLogger {
    file_path: PathBuf,
    lock: Mutex<()>,
}

impl AppLogger {
    fn rotate_if_needed(&self) {
        if let Ok(meta) = fs::metadata(&self.file_path) {
            if meta.len() <= MAX_BYTES {
                return;
            }
        } else {
            return;
        }

        for i in (1..BACKUP_COUNT).rev() {
            let src = format!("{}.{}", self.file_path.display(), i);
            let dst = format!("{}.{}", self.file_path.display(), i + 1);
            if Path::new(&src).exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        let first_backup = format!("{}.1", self.file_path.display());
        let _ = fs::rename(&self.file_path, &first_backup);
    }
}

impl Log for AppLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        if !LOGGING_ENABLED.load(Ordering::Relaxed) {
            return false;
        }
        metadata.target().starts_with("wireproxy_gui") && metadata.level() <= Level::Debug
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }

        let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
        let line = format!("{} [{}] {}\n", ts, record.level(), record.args());

        if record.level() <= Level::Info {
            eprint!("{}", line);
        }

        if let Ok(_guard) = self.lock.lock() {
            let _ = fs::create_dir_all(LOG_DIR);
            self.rotate_if_needed();
            if let Ok(mut file) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file_path)
            {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {}
}

pub fn init_logging() {
    let _ = fs::create_dir_all(LOG_DIR);
    let logger = Box::new(AppLogger {
        file_path: Path::new(LOG_DIR).join("app.log"),
        lock: Mutex::new(()),
    });
    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
}
