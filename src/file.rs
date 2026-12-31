//! The size-rotated log file.
//!
//! Lines go to `<stem>.<stamp>.<ext>`; `<stem>.<ext>` is a symlink to the
//! current file. Stamps only ever grow, even when the clock is set back, so
//! sorting the names sorts the files by age.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::logger::Config;
use crate::time::{Zone, civil_millis, file_stamp, parse_file_stamp};

pub(crate) struct RotatingFile {
    link: PathBuf,
    dir: PathBuf,
    /// File name up to and including the dot before the stamp.
    prefix: String,
    /// Extension with its dot, or empty.
    suffix: String,
    limit: u64,
    backups: usize,
    zone: Zone,
    create_dir: bool,

    file: File,
    size: u64,
    /// Stamp of the current file.
    stamp: i64,
    /// The file ends in the middle of a line.
    torn: bool,
}

impl RotatingFile {
    /// Continues the newest file if it has room, otherwise starts a new one.
    pub fn open(c: &Config, report: &dyn Fn(io::Error)) -> io::Result<Self> {
        let link = std::path::absolute(&c.path)?;
        let bad = || io::Error::new(ErrorKind::InvalidInput, "log path has no usable file name");
        let dir = link.parent().ok_or_else(bad)?.to_path_buf();
        let stem = link.file_stem().and_then(|s| s.to_str()).ok_or_else(bad)?;
        let suffix = match link.extension() {
            Some(e) => format!(".{}", e.to_str().ok_or_else(bad)?),
            None => String::new(),
        };
        let prefix = format!("{stem}.");
        if c.create_dir {
            fs::create_dir_all(&dir)?;
        }
        adopt(&link, &dir, &prefix, &suffix, c.file_zone)?;

        let limit = if c.max_size == 0 { u64::MAX } else { c.max_size };
        let newest = list(&dir, &prefix, &suffix)?.pop();
        let mut stamp = newest.as_ref().map_or(i64::MIN, |(stamp, _)| *stamp);
        let resumed = match newest {
            Some((_, name)) => resume(&dir.join(&name), limit)?.map(|r| (name, r)),
            None => None,
        };
        let (name, (file, size, torn)) = match resumed {
            Some(r) => r,
            None => {
                let (file, name) = create(&dir, &prefix, &suffix, c.file_zone, &mut stamp)?;
                (name, (file, 0, false))
            }
        };
        let f = RotatingFile {
            link,
            dir,
            prefix,
            suffix,
            limit,
            backups: c.max_backups,
            zone: c.file_zone,
            create_dir: c.create_dir,
            file,
            size,
            stamp,
            torn,
        };
        f.tidy(&name, report);
        Ok(f)
    }

    /// Writes whole lines, rotating before a line that would exceed the limit.
    pub fn write(&mut self, mut lines: &[u8], report: &dyn Fn(io::Error)) {
        while !lines.is_empty() {
            let n = match self.fitting(lines) {
                0 => match self.rotate(report) {
                    Ok(()) => continue,
                    // Better a file that is too large than lost lines.
                    Err(e) => {
                        report(e);
                        lines.len()
                    }
                },
                n => n,
            };
            if let Err(e) = self.put(&lines[..n]) {
                report(e);
            }
            lines = &lines[n..];
        }
    }

    /// Length of the lines that still fit into the current file. A line larger
    /// than the limit gets a file of its own.
    fn fitting(&self, lines: &[u8]) -> usize {
        let room = self.limit.saturating_sub(self.size + u64::from(self.torn));
        if lines.len() as u64 <= room {
            return lines.len();
        }
        match lines[..room as usize].iter().rposition(|&b| b == b'\n') {
            Some(i) => i + 1,
            None if self.size > 0 => 0,
            None => lines.iter().position(|&b| b == b'\n').map_or(lines.len(), |i| i + 1),
        }
    }

    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        if self.torn {
            self.file.write_all(b"\n")?;
            self.size += 1;
            self.torn = false;
        }
        let mut done = 0;
        while done < data.len() {
            match self.file.write(&data[done..]) {
                Ok(n) if n > 0 => {
                    done += n;
                    self.size += n as u64;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                r => {
                    self.torn = done > 0 && data[done - 1] != b'\n';
                    return Err(r.err().unwrap_or_else(|| ErrorKind::WriteZero.into()));
                }
            }
        }
        Ok(())
    }

    fn rotate(&mut self, report: &dyn Fn(io::Error)) -> io::Result<()> {
        let mut new = || create(&self.dir, &self.prefix, &self.suffix, self.zone, &mut self.stamp);
        let (file, name) = match new() {
            Err(e) if e.kind() == ErrorKind::NotFound && self.create_dir => {
                fs::create_dir_all(&self.dir)?;
                new()?
            }
            r => r?,
        };
        self.file = file;
        self.size = 0;
        self.torn = false;
        self.tidy(&name, report);
        Ok(())
    }

    /// Points the symlink at the current file and deletes surplus old files.
    fn tidy(&self, current: &str, report: &dyn Fn(io::Error)) {
        let tmp = self.dir.join(format!(".{}{}.tmp", self.prefix, std::process::id()));
        let _ = fs::remove_file(&tmp);
        if let Err(e) = symlink(current, &tmp).and_then(|()| fs::rename(&tmp, &self.link)) {
            report(e);
        }
        match list(&self.dir, &self.prefix, &self.suffix) {
            Ok(files) => {
                let surplus = files.len().saturating_sub(self.backups.saturating_add(1));
                for (_, name) in &files[..surplus] {
                    if let Err(e) = fs::remove_file(self.dir.join(name)) {
                        report(e);
                    }
                }
            }
            Err(e) => report(e),
        }
    }
}

/// Opens the next file, with a stamp later than `last`.
fn create(dir: &Path, prefix: &str, suffix: &str, zone: Zone, last: &mut i64) -> io::Result<(File, String)> {
    let mut stamp = civil_millis(zone, SystemTime::now()).max(last.saturating_add(1));
    loop {
        let name = format!("{prefix}{}{suffix}", file_stamp(stamp));
        match OpenOptions::new().append(true).create_new(true).mode(0o644).open(dir.join(&name)) {
            Ok(file) => {
                *last = stamp;
                return Ok((file, name));
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => stamp += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Opens an existing file for appending; `None` if it is full.
fn resume(path: &Path, limit: u64) -> io::Result<Option<(File, u64, bool)>> {
    let mut file = OpenOptions::new().read(true).append(true).open(path)?;
    let size = file.metadata()?.len();
    if size >= limit {
        return Ok(None);
    }
    let mut last = *b"\n";
    if size > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }
    Ok(Some((file, size, last[0] != b'\n')))
}

/// The log files in `dir`, oldest first.
fn list(dir: &Path, prefix: &str, suffix: &str) -> io::Result<Vec<(i64, String)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(name) = entry?.file_name().into_string() else { continue };
        let stamp = name.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix));
        if let Some(stamp) = stamp.and_then(parse_file_stamp) {
            files.push((stamp, name));
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// A regular file where the symlink belongs (written by some other logger)
/// becomes the first of the old files instead of being overwritten.
fn adopt(link: &Path, dir: &Path, prefix: &str, suffix: &str, zone: Zone) -> io::Result<()> {
    let meta = match fs::symlink_metadata(link) {
        Ok(m) if m.is_symlink() => return Ok(()),
        Ok(m) if m.is_file() => m,
        Ok(_) => return Err(io::Error::new(ErrorKind::InvalidInput, "log path exists and is not a file")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut stamp = civil_millis(zone, meta.modified()?);
    loop {
        let to = dir.join(format!("{prefix}{}{suffix}", file_stamp(stamp)));
        if fs::symlink_metadata(&to).is_err() {
            return fs::rename(link, to);
        }
        stamp += 1;
    }
}
