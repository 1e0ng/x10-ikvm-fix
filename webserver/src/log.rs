//! The server's log, in the file the configuration names, in the BMC's memory: so it never holds more than
//! [`ROOM`] twice, the newest lines in the file itself and the ones before in the same name with `.1`.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::text::{log_time, unix_now};
use crate::unpoisoned;

/// What the file may hold before it is turned over.
const ROOM: u64 = 32 * 1024;
/// The longest line. What a client sent may be in one.
const LINE: usize = 400;
/// How many lines about clients' own faults are written in a minute. A scanner makes thousands, which would push out
/// what matters.
const FAULTS: u32 = 10;

struct Log {
    path: PathBuf,
    file: File,
    size: u64,
    /// The minute whose faults are counted, and how many it has had.
    minute: i64,
    faults: u32,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

fn opened(path: &Path) -> std::io::Result<(File, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata()?.len();
    Ok((file, size))
}

/// Logs into `path` from now on.
pub fn to(path: &Path) -> std::io::Result<()> {
    let (file, size) = opened(path)?;
    *unpoisoned(&LOG) = Some(Log { path: path.to_path_buf(), file, size, minute: 0, faults: 0 });
    Ok(())
}

fn write(log: &mut Log, line: &dyn Display) {
    let mut text: String = line.to_string().chars().take(LINE).map(|c| if c.is_control() { ' ' } else { c }).collect();
    text = format!("{}: {text}\n", log_time(unix_now()));
    if log.size + text.len() as u64 > ROOM {
        let mut older = log.path.clone().into_os_string();
        older.push(".1");
        // A log that can't be turned over is emptied: the BMC's memory matters more than its old lines.
        if std::fs::rename(&log.path, older).is_err() {
            let _ = log.file.set_len(0);
        }
        if let Ok((file, size)) = opened(&log.path) {
            (log.file, log.size) = (file, size);
        }
    }
    // A log that can't be written has nowhere left to say so.
    if log.file.write_all(text.as_bytes()).is_ok() {
        log.size += text.len() as u64;
    }
}

/// Writes `line`. Before [`to`], as in the tests, it goes to the standard error.
pub fn say(line: impl Display) {
    match &mut *unpoisoned(&LOG) {
        Some(log) => write(log, &line),
        None => eprintln!("bmc-web: {line}"),
    }
}

/// Writes `line`, about something a client did: only [`FAULTS`] of them a minute, and then that more follow.
pub fn fault(line: impl Display) {
    if let Some(log) = &mut *unpoisoned(&LOG) {
        let minute = unix_now() / 60;
        if minute != log.minute {
            (log.minute, log.faults) = (minute, 0);
        }
        log.faults = log.faults.saturating_add(1);
        match log.faults.cmp(&FAULTS) {
            std::cmp::Ordering::Less => write(log, &line),
            std::cmp::Ordering::Equal => write(log, &format!("{line} (more like this in this minute aren't written)")),
            std::cmp::Ordering::Greater => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_never_outgrows_its_room() {
        let folder = std::env::temp_dir().join(format!("bmc-web-log-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("error.log");
        let (file, size) = opened(&path).unwrap();
        let mut log = Log { path: path.clone(), file, size, minute: 0, faults: 0 };
        for number in 0..3000 {
            write(&mut log, &format!("line {number} with a\nbreak {}", "x".repeat(number % 700)));
        }
        let (now, before) = (std::fs::read(&path).unwrap(), std::fs::read(folder.join("error.log.1")).unwrap());
        assert!(now.len() as u64 <= ROOM && before.len() as u64 <= ROOM);
        let last = String::from_utf8(now).unwrap().lines().last().unwrap().to_string();
        assert!(last.contains("line 2999 with a break"), "{last}");
        assert!(last.len() < LINE + 30);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
