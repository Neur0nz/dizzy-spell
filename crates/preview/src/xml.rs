//! Reading the XML parts of zip-based documents (Office Open XML, OpenDocument).

use std::io::{Read, Seek};

use quick_xml::events::BytesStart;

use crate::{Error, Result, MAX_INFLATE};

/// One part of the zip, whole, inflated to at most [`MAX_INFLATE`] bytes. `None` when the part
/// is not there.
pub(crate) fn part<R: Read + Seek>(
    z: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Option<Vec<u8>>> {
    let f = match z.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::with_capacity(f.size().min(1 << 20) as usize);
    f.take(MAX_INFLATE + 1).read_to_end(&mut out)?;
    if out.len() as u64 > MAX_INFLATE {
        return Err(Error::TooBig);
    }
    Ok(Some(out))
}

/// Whether a part inflates past `cap` bytes.
pub(crate) fn inflates_past<R: Read + Seek>(
    z: &mut zip::ZipArchive<R>,
    index: usize,
    cap: u64,
) -> Result<bool> {
    /// Deflate makes at most this many bytes of one.
    const MOST_RATIO: u64 = 1032;
    let f = z.by_index(index)?;
    if f.compressed_size().saturating_mul(MOST_RATIO) <= cap {
        return Ok(false);
    }
    // What the zip says of its size may be a lie, but not in its favour. A damaged part is for
    // its reader to tell.
    let past = |n: u64| n > cap;
    let copied = |f| std::io::copy(&mut Read::take(f, cap + 1), &mut std::io::sink());
    Ok(past(f.size()) || copied(f).is_ok_and(past))
}

/// An attribute's value by its local name (no namespace prefix), unescaped.
pub(crate) fn attr(e: &BytesStart<'_>, local: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        (a.key.local_name().as_ref() == local)
            .then(|| {
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .ok()
                    .map(|v| v.into_owned())
            })
            .flatten()
    })
}

/// Whether an attribute is there and on (`w:val` missing, "1", "true" or "on" all count).
pub(crate) fn on(e: &BytesStart<'_>) -> bool {
    match attr(e, "val").as_deref() {
        None => true,
        Some(v) => matches!(v, "1" | "true" | "on"),
    }
}

pub(crate) fn broken(e: impl std::fmt::Display) -> Error {
    Error::Broken(e.to_string())
}
