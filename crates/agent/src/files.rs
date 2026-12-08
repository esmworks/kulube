//! Files in and out of the guest as tar archives, for `docker cp` and the Engine API's archive routes. The agent does it
//! rather than a `tar` in the image, which many images do not have.

use crate::exec::Writer;
use kulube_protocol::{PathStat, frame, read_frame, write_frame};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

fn fail(writer: &Writer, e: io::Error) -> io::Result<()> {
    write_frame(
        &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        frame::FAILED,
        e.to_string().as_bytes(),
    )
}

fn stat_of(path: &str) -> io::Result<PathStat> {
    let meta = std::fs::symlink_metadata(path)?;
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
    let link_target = if meta.file_type().is_symlink() {
        std::fs::read_link(path)?.to_string_lossy().into_owned()
    } else {
        String::new()
    };
    Ok(PathStat { name, size: meta.len(), mode: meta.mode(), mtime: meta.mtime(), link_target })
}

pub fn stat(path: &str, writer: Writer) -> io::Result<()> {
    match stat_of(path) {
        Ok(stat) => {
            let mut w = writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            write_frame(&mut *w, frame::STDOUT, &serde_json::to_vec(&stat).map_err(io::Error::other)?)?;
            write_frame(&mut *w, frame::EXIT, &0i32.to_be_bytes())
        }
        Err(e) => fail(&writer, e),
    }
}

/// Output frames as a stream of bytes.
struct Frames(Writer);

impl Write for Frames {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        write_frame(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner), frame::STDOUT, bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn archive(path: &str, writer: Writer) -> io::Result<()> {
    let stat = match stat_of(path) {
        Ok(stat) => stat,
        Err(e) => return fail(&writer, e),
    };
    let out = io::BufWriter::with_capacity(256 * 1024, Frames(writer.clone()));
    let mut builder = tar::Builder::new(out);
    builder.follow_symlinks(false);
    let made = if std::fs::symlink_metadata(path)?.is_dir() {
        builder.append_dir_all(&stat.name, path)
    } else {
        builder.append_path_with_name(path, &stat.name)
    };
    let done = made.and_then(|()| builder.into_inner()).and_then(|mut out| out.flush());
    match done {
        Ok(()) => write_frame(
            &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            frame::EXIT,
            &0i32.to_be_bytes(),
        ),
        Err(e) => fail(&writer, e),
    }
}

/// Input frames as a stream of bytes, ending at the end of the input.
struct Input(File, Vec<u8>, usize, bool);

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.2 == self.1.len() {
            if self.3 {
                return Ok(0);
            }
            match read_frame(&mut self.0)? {
                Some((frame::STDIN, bytes)) => {
                    self.1 = bytes;
                    self.2 = 0;
                }
                Some((frame::STDIN_END, _)) | None => self.3 = true,
                Some(_) => {}
            }
        }
        let pending = self.1.get(self.2..).unwrap_or_default();
        let n = buf.len().min(pending.len());
        buf.iter_mut().zip(pending).for_each(|(to, from)| *to = *from);
        self.2 += n;
        Ok(n)
    }
}

pub fn extract(path: &str, reader: File, writer: Writer) -> io::Result<()> {
    if !Path::new(path).is_dir() {
        return fail(&writer, io::Error::new(io::ErrorKind::NotFound, format!("{path} is not a folder")));
    }
    let mut archive = tar::Archive::new(Input(reader, Vec::new(), 0, false));
    archive.set_preserve_permissions(true);
    archive.set_overwrite(true);
    match archive.unpack(path) {
        Ok(()) => write_frame(
            &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            frame::EXIT,
            &0i32.to_be_bytes(),
        ),
        Err(e) => fail(&writer, e),
    }
}
