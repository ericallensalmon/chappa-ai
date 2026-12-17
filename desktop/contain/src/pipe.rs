//! Copying both ways between two connected streams.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

/// A stream that can be split for two copy threads and half-closed.
pub trait Duplex: Read + Write + Send + 'static {
    fn split(&self) -> io::Result<Self>
    where
        Self: Sized;
    fn close_write(&self);
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
}

impl Duplex for TcpStream {
    fn split(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, timeout)
    }
}

#[cfg(unix)]
impl Duplex for UnixStream {
    fn split(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        UnixStream::set_read_timeout(self, timeout)
    }
}

/// Copy `a` ⇄ `b` until both directions end; `first` is written to `b`
/// before anything else (bytes already read past a header).
pub fn join<A: Duplex, B: Duplex>(a: A, mut b: B, first: &[u8]) -> io::Result<()> {
    if !first.is_empty() {
        b.write_all(first)?;
    }
    let mut a_read = a.split()?;
    let b_write = b.split()?;
    let up = thread::spawn(move || {
        let mut b_write = b_write;
        let _ = io::copy(&mut a_read, &mut b_write);
        b_write.close_write();
    });
    let mut a_write = a;
    let _ = io::copy(&mut b, &mut a_write);
    a_write.close_write();
    let _ = up.join();
    Ok(())
}

/// Read one `\n`-ended line of at most `max` bytes, byte by byte (nothing
/// past the line is consumed).
pub fn read_line<R: Read>(r: &mut R, max: usize) -> io::Result<String> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if r.read(&mut byte)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
        }
        if byte[0] == b'\n' {
            break;
        }
        out.push(byte[0]);
        if out.len() > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
    }
    String::from_utf8(out).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not text"))
}
