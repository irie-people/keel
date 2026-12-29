//! Reading one of a folder's files, and nothing that is not one.

use std::io::Read;
use std::path::Path;

/// Far more than a skill, command or agent needs.
const MAX_BYTES: u64 = 256 * 1024;

/// The text of `file`, which has to be a regular file that stays inside
/// `folder` once every link is followed: a link must not hand over a file
/// from elsewhere. A pipe is refused before it is opened.
pub(super) fn inside(file: &Path, folder: &Path) -> Result<String, String> {
    let real = std::fs::canonicalize(file).map_err(|e| e.to_string())?;
    let home = std::fs::canonicalize(folder).map_err(|e| e.to_string())?;
    if !real.starts_with(&home) {
        return Err("links to a file outside its folder".to_string());
    }
    if !std::fs::metadata(&real)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("not a file".to_string());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&real)
        .and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("is larger than 256 KiB".to_string());
    }
    let text = String::from_utf8(bytes).map_err(|_| "is not text".to_string())?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}
