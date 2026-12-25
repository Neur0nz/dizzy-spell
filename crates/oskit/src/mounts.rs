//! What is mounted where: `/proc/self/mountinfo`.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub point: PathBuf,
    /// Which folder of the file system is there.
    pub root: PathBuf,
    /// The type of file system.
    pub kind: String,
    /// What is mounted: a device's path, a share, or a word such as `tmpfs`.
    pub source: String,
    /// The device number, `major:minor`.
    pub device: String,
}

/// Every mount, in the order they were made: a later one hides an earlier one at its place.
pub fn read() -> io::Result<Vec<Mount>> {
    Ok(parse(&std::fs::read("/proc/self/mountinfo")?))
}

/// The mounts in the text of `/proc/self/mountinfo`: bytes, as a mount point's name may be
/// any.
pub fn parse(info: &[u8]) -> Vec<Mount> {
    info.split(|&b| b == b'\n').filter_map(mount).collect()
}

/// `id parent major:minor root mount-point options [optional fields] - type source options`.
fn mount(line: &[u8]) -> Option<Mount> {
    let mut fields = line.split(|&b| b == b' ');
    let device = text(fields.nth(2)?);
    let root = path(fields.next()?);
    let point = path(fields.next()?);
    let mut rest = fields.skip_while(|f| *f != b"-").skip(1);
    Some(Mount {
        point,
        root,
        kind: text(rest.next().unwrap_or_default()),
        source: text(rest.next().unwrap_or_default()),
        device,
    })
}

fn text(field: &[u8]) -> String {
    String::from_utf8_lossy(&unescape(field)).into_owned()
}

fn path(field: &[u8]) -> PathBuf {
    OsString::from_vec(unescape(field)).into()
}

/// A space, a tab, a line break and a backslash are written as `\` and three octal digits.
fn unescape(mut field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    while let Some((&b, after)) = field.split_first() {
        let code = after.first_chunk::<3>().filter(|_| b == b'\\');
        let code = code.and_then(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 8).ok());
        out.push(code.unwrap_or(b));
        field = if code.is_some() { &after[3..] } else { after };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn mountinfo_lines_are_read() {
        let info = b"22 1 0:21 / /proc rw,nosuid - proc proc rw\n\
            24 1 8:1 / / rw shared:7 master:2 - ext4 /dev/sda1 rw\n\
            25 1 0:30 /@home /mnt/a\\040b rw - btrfs /dev/my\\040disk rw\n\
            26 1 0:31 / /mnt/tab\\011line\\012back\\134slash\\09 rw - cifs //nas/x rw\n\
            27 1 0:32 / /mnt/\xff\xfe rw - tmpfs tmpfs rw\n\
            28 1 0:33 / /cut/short rw\n\
            29 1\n";
        let all = parse(info);
        let of = |n: usize| {
            let m: &Mount = &all[n];
            (m.point.as_os_str().as_bytes(), &*m.kind, &*m.source)
        };
        assert_eq!(all.len(), 6);
        assert_eq!(of(0), (&b"/proc"[..], "proc", "proc"));
        assert_eq!(of(1), (&b"/"[..], "ext4", "/dev/sda1"));
        assert_eq!(all[1].device, "8:1");
        assert_eq!(of(2), (&b"/mnt/a b"[..], "btrfs", "/dev/my disk"));
        assert_eq!(all[2].root, PathBuf::from("/@home"));
        let odd = &b"/mnt/tab\tline\nback\\slash\\09"[..];
        assert_eq!(of(3), (odd, "cifs", "//nas/x"));
        assert_eq!(of(4).0, b"/mnt/\xff\xfe");
        assert_eq!(of(5), (&b"/cut/short"[..], "", ""));
        assert!(read().unwrap().iter().any(|m| m.point.is_absolute()));
    }
}
