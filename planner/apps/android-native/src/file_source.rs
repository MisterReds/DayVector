//! ContentResolver can return a pipe or socket even for ACTION_OPEN_DOCUMENT.
//! A parser that needs Seek receives an unlinked private file. Never use the
//! provider's display name as a path. Bound both elapsed time and actual bytes.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub fn seekable(
    mut input: File,
    dir: &Path,
    max: usize,
    until: Instant,
    cancel: &AtomicBool,
) -> io::Result<(File, usize)> {
    let meta = input.metadata()?;
    let too_large = || io::Error::new(io::ErrorKind::InvalidData, "size");
    if meta.is_file() {
        if meta.len() > max as u64 {
            return Err(too_large());
        }
        input.rewind()?;
        return Ok((input, meta.len() as usize));
    }
    if !meta.file_type().is_fifo() && !meta.file_type().is_socket() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let path = dir.join(format!("provider-{}.tmp", uuid::Uuid::new_v4()));
    let mut output = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    let mut ready = libc::pollfd {
        fd: input.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0usize;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let delay = until.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // SAFETY: one initialized pollfd. input owns its fd across the call.
        let n = unsafe { libc::poll(&mut ready, 1, delay.as_millis().clamp(1, 200) as i32) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            continue;
        }
        if ready.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        size = size.checked_add(count).ok_or_else(too_large)?;
        if size > max {
            return Err(too_large());
        }
        output.write_all(&buffer[..count])?;
    }
    output.rewind()?;
    Ok((output, size))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::{fd::OwnedFd, unix::net::UnixStream},
        time::Duration,
    };
    fn input(bytes: &[u8]) -> File {
        let (mut w, r) = UnixStream::pair().unwrap();
        w.write_all(bytes).unwrap();
        File::from(OwnedFd::from(r))
    }
    #[test]
    fn socket_is_seekable_unlinked_and_bounded() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let limit = Instant::now() + Duration::from_secs(1);
        let stop = AtomicBool::new(false);
        let (mut file, size) = seekable(input(b"alpha"), &dir, 5, limit, &stop).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(size, 5);
        for _ in 0..2 {
            let mut buf = String::new();
            file.read_to_string(&mut buf).unwrap();
            assert_eq!(buf, "alpha");
            file.rewind().unwrap()
        }
        assert_eq!(
            seekable(input(b"longer"), &dir, 5, limit, &stop)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        let (_w, r) = UnixStream::pair().unwrap();
        assert_eq!(
            seekable(
                File::from(OwnedFd::from(r)),
                &dir,
                5,
                Instant::now() + Duration::from_millis(8),
                &stop
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
        stop.store(true, Ordering::Release);
        assert_eq!(
            seekable(input(b"ok"), &dir, 5, limit, &stop)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        std::fs::remove_dir(dir).unwrap();
    }
}
