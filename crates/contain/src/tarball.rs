//! A small tar writer and reader: how a job's snapshot goes into its
//! source volume and how its output comes back.
//!
//! The writer makes POSIX ustar with a PAX record for a name or link
//! target too long for the header. The reader takes what engines export
//! (ustar, PAX and GNU long names) and is careful with what it returns,
//! because a job's output volume holds whatever the job's code wrote:
//! [`member_path`] refuses an absolute name, a drive name, `..` and empty
//! names, and the caller only ever writes plain files (links, devices and
//! hard links are reported, never made).

use std::io::{self, Read, Write};

const BLOCK: usize = 512;

/// What a member is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    HardLink,
    /// A device, a FIFO, or a type this reader does not know.
    Other,
}

/// One member as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The name as the archive spells it.
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub mode: u32,
}

fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    let bytes = text.as_bytes();
    let start = bytes.len().saturating_sub(width);
    field[..width].copy_from_slice(&bytes[start..]);
    field[width] = 0;
}

fn put(field: &mut [u8], text: &[u8]) {
    let n = text.len().min(field.len());
    field[..n].copy_from_slice(&text[..n]);
}

/// Writes a tar stream.
pub struct Writer<W: Write> {
    out: W,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Self {
        Writer { out }
    }

    fn header(&mut self, name: &str, kind: u8, size: u64, mode: u32, link: &str) -> io::Result<()> {
        // Names and targets that do not fit go first in a PAX record.
        let (short_name, prefix) = split_name(name);
        let mut pax = String::new();
        if short_name.is_none() {
            pax.push_str(&pax_record("path", name));
        }
        if link.len() > 100 {
            pax.push_str(&pax_record("linkpath", link));
        }
        if !pax.is_empty() {
            self.raw_header("././@PaxHeader", "", b'x', pax.len() as u64, 0o644, "")?;
            self.out.write_all(pax.as_bytes())?;
            self.pad(pax.len() as u64)?;
        }
        let (n, p) = match short_name {
            Some(n) => (n, prefix),
            None => (truncate(name, 100), ""),
        };
        self.raw_header(n, p, kind, size, mode, truncate(link, 100))
    }

    fn raw_header(
        &mut self,
        name: &str,
        prefix: &str,
        kind: u8,
        size: u64,
        mode: u32,
        link: &str,
    ) -> io::Result<()> {
        let mut h = [0u8; BLOCK];
        put(&mut h[0..100], name.as_bytes());
        octal(&mut h[100..108], u64::from(mode));
        octal(&mut h[108..116], 0);
        octal(&mut h[116..124], 0);
        octal(&mut h[124..136], size);
        octal(&mut h[136..148], 0);
        h[156] = kind;
        put(&mut h[157..257], link.as_bytes());
        put(&mut h[257..263], b"ustar\0");
        put(&mut h[263..265], b"00");
        put(&mut h[345..500], prefix.as_bytes());
        h[148..156].copy_from_slice(b"        ");
        let sum: u64 = h.iter().map(|b| u64::from(*b)).sum();
        octal(&mut h[148..155], sum);
        h[155] = b' ';
        self.out.write_all(&h)
    }

    fn pad(&mut self, size: u64) -> io::Result<()> {
        let rem = (size % BLOCK as u64) as usize;
        if rem != 0 {
            self.out.write_all(&[0u8; BLOCK][..BLOCK - rem])?;
        }
        Ok(())
    }

    /// A plain file with `data` as its content.
    pub fn file(&mut self, name: &str, executable: bool, data: &[u8]) -> io::Result<()> {
        let mode = if executable { 0o755 } else { 0o644 };
        self.header(name, b'0', data.len() as u64, mode, "")?;
        self.out.write_all(data)?;
        self.pad(data.len() as u64)
    }

    /// A symbolic link.
    pub fn link(&mut self, name: &str, target: &str) -> io::Result<()> {
        self.header(name, b'2', 0, 0o777, target)
    }

    /// The end of the archive.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&[0u8; BLOCK * 2])?;
        self.out.flush()?;
        Ok(self.out)
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `name` as ustar's name and prefix fields, when it fits.
fn split_name(name: &str) -> (Option<&str>, &str) {
    if name.len() <= 100 {
        return (Some(name), "");
    }
    for (i, _) in name.match_indices('/') {
        let (p, n) = (&name[..i], &name[i + 1..]);
        if p.len() <= 155 && n.len() <= 100 && !n.is_empty() {
            return (Some(n), p);
        }
    }
    (None, "")
}

fn pax_record(key: &str, value: &str) -> String {
    // "<len> <key>=<value>\n", where <len> counts itself.
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    loop {
        let total = len.to_string().len() + body.len();
        if total == len {
            return format!("{len}{body}");
        }
        len = total;
    }
}

fn parse_octal(field: &[u8]) -> io::Result<u64> {
    // GNU base-256 for large values.
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let mut v: u64 = u64::from(field[0] & 0x7f);
        for b in &field[1..] {
            v = v
                .checked_mul(256)
                .and_then(|v| v.checked_add(u64::from(*b)))
                .ok_or_else(|| io::Error::other("a size in the archive is too large"))?;
        }
        return Ok(v);
    }
    let text: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| io::Error::other("a header field is not octal"))
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn read_block(r: &mut dyn Read, buf: &mut [u8; BLOCK]) -> io::Result<bool> {
    let mut got = 0;
    while got < BLOCK {
        let n = r.read(&mut buf[got..])?;
        if n == 0 {
            return if got == 0 {
                Ok(false)
            } else {
                Err(io::Error::other("the archive ends inside a header"))
            };
        }
        got += n;
    }
    Ok(true)
}

fn skip(r: &mut dyn Read, n: u64) -> io::Result<()> {
    let copied = io::copy(&mut r.take(n), &mut io::sink())?;
    if copied != n {
        return Err(io::Error::other("the archive ends inside a member"));
    }
    Ok(())
}

fn padded(size: u64) -> u64 {
    size.div_ceil(BLOCK as u64) * BLOCK as u64
}

/// The most a PAX or long-name record may be.
const MAX_META: u64 = 64 * 1024;

/// Read every member of the archive in `r`; `on` gets each one with a
/// reader over exactly its content (it may read part or none of it).
pub fn read(
    r: &mut dyn Read,
    on: &mut dyn FnMut(&Member, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let mut buf = [0u8; BLOCK];
    let mut long_name: Option<String> = None;
    let mut long_link: Option<String> = None;
    loop {
        if !read_block(r, &mut buf)? {
            return Ok(());
        }
        if buf.iter().all(|b| *b == 0) {
            // The end marker; whatever follows is padding.
            let _ = io::copy(r, &mut io::sink());
            return Ok(());
        }
        let stored: u64 = parse_octal(&buf[148..156])?;
        let mut sum: u64 = buf.iter().map(|b| u64::from(*b)).sum();
        sum -= buf[148..156].iter().map(|b| u64::from(*b)).sum::<u64>();
        sum += 8 * u64::from(b' ');
        if sum != stored {
            return Err(io::Error::other("a header's checksum does not match"));
        }
        let size = parse_octal(&buf[124..136])?;
        let flag = buf[156];
        match flag {
            b'x' | b'L' | b'K' => {
                if size > MAX_META {
                    return Err(io::Error::other("an extended header is too large"));
                }
                let mut data = vec![0u8; size as usize];
                r.read_exact(&mut data)?;
                skip(r, padded(size) - size)?;
                if flag == b'x' {
                    for (k, v) in parse_pax(&data) {
                        match k.as_str() {
                            "path" => long_name = Some(v),
                            "linkpath" => long_link = Some(v),
                            _ => {}
                        }
                    }
                } else {
                    let text = cstr(&data);
                    if flag == b'L' {
                        long_name = Some(text);
                    } else {
                        long_link = Some(text);
                    }
                }
                continue;
            }
            b'g' => {
                skip(r, padded(size))?;
                continue;
            }
            _ => {}
        }
        let name = long_name.take().unwrap_or_else(|| {
            let n = cstr(&buf[0..100]);
            let magic = &buf[257..262];
            let p = if magic == b"ustar" {
                cstr(&buf[345..500])
            } else {
                String::new()
            };
            if p.is_empty() {
                n
            } else {
                format!("{p}/{n}")
            }
        });
        let _ = long_link.take();
        let kind = match flag {
            b'0' | 0 | b'7' => Kind::File,
            b'5' => Kind::Dir,
            b'2' => Kind::Symlink,
            b'1' => Kind::HardLink,
            _ => Kind::Other,
        };
        // Only a file's content follows its header (a link's size is 0,
        // a directory's ignored).
        let content = if kind == Kind::File || kind == Kind::Other {
            size
        } else {
            0
        };
        let member = Member {
            name,
            kind,
            size: content,
            mode: parse_octal(&buf[100..108]).unwrap_or(0) as u32,
        };
        let mut limited = (&mut *r).take(content);
        on(&member, &mut limited)?;
        let rest = limited.limit();
        skip(r, rest + (padded(content) - content))?;
    }
}

fn parse_pax(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let Some(space) = data[at..].iter().position(|b| *b == b' ') else {
            break;
        };
        let Ok(len) = std::str::from_utf8(&data[at..at + space])
            .unwrap_or("")
            .parse::<usize>()
        else {
            break;
        };
        if len == 0 || at + len > data.len() {
            break;
        }
        let rec = &data[at + space + 1..at + len];
        let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
        if let Some(eq) = rec.iter().position(|b| *b == b'=') {
            out.push((
                String::from_utf8_lossy(&rec[..eq]).into_owned(),
                String::from_utf8_lossy(&rec[eq + 1..]).into_owned(),
            ));
        }
        at += len;
    }
    out
}

/// A member's name as a relative path to write under a folder of the
/// app's: `/`-separated parts, `.` dropped; `None` for an absolute name,
/// a drive name, a `..` part, a part with a `:` or a control character,
/// or nothing left.
pub fn member_path(name: &str) -> Option<Vec<String>> {
    if name.starts_with(['/', '\\']) {
        return None;
    }
    let mut parts = Vec::new();
    for p in name.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." => return None,
            p if p.contains(':') || p.chars().any(|c| c.is_control()) => return None,
            p => parts.push(p.to_owned()),
        }
    }
    (!parts.is_empty()).then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_writer_makes_the_reader_reads_back() {
        let long = format!("{}/{}", "d".repeat(150), "f".repeat(90));
        let longer = "x".repeat(300);
        let mut w = Writer::new(Vec::new());
        w.file("a/b.txt", false, b"hello").unwrap();
        w.file(&long, true, b"long").unwrap();
        w.file(&longer, false, &vec![7u8; 1000]).unwrap();
        w.link("l", "a/b.txt").unwrap();
        let bytes = w.finish().unwrap();
        let mut got = Vec::new();
        read(&mut bytes.as_slice(), &mut |m, r| {
            let mut data = Vec::new();
            r.read_to_end(&mut data)?;
            got.push((m.name.clone(), m.kind, data.len(), m.mode));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            got,
            vec![
                ("a/b.txt".to_owned(), Kind::File, 5, 0o644),
                (long.clone(), Kind::File, 4, 0o755),
                (longer.clone(), Kind::File, 1000, 0o644),
                ("l".to_owned(), Kind::Symlink, 0, 0o777),
            ]
        );
        // A reader that reads nothing still lands on the next header.
        let mut names = Vec::new();
        read(&mut bytes.as_slice(), &mut |m, _| {
            names.push(m.name.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(names.len(), 4);
    }

    /// A member name that would land outside the folder it is written to
    /// is refused.
    #[test]
    fn a_member_name_that_leaves_its_folder_is_refused() {
        for bad in [
            "/etc/passwd",
            "../x",
            "a/../../x",
            "C:/x",
            r"\\srv\x",
            "",
            "./",
            "a/\u{7}",
        ] {
            assert_eq!(member_path(bad), None, "{bad:?}");
        }
        assert_eq!(
            member_path("./bin/app.dll"),
            Some(vec!["bin".to_owned(), "app.dll".to_owned()])
        );
    }

    #[test]
    fn a_bad_checksum_is_an_error() {
        let mut w = Writer::new(Vec::new());
        w.file("a", false, b"x").unwrap();
        let mut bytes = w.finish().unwrap();
        bytes[0] = b'b';
        assert!(read(&mut bytes.as_slice(), &mut |_, _| Ok(())).is_err());
    }
}
