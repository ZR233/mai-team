use std::io::{Cursor, Read};

use crate::ActionsLogError;

pub(crate) fn expand(bytes: Vec<u8>, limit: usize) -> Result<String, ActionsLogError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    if archive.len() > 4096 {
        return Err(ActionsLogError::TooManyFiles);
    }
    let mut output = Vec::new();
    let mut names = std::collections::HashSet::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name()?.into_owned();
        if entry.enclosed_name().is_none() || name.contains(['\\', '\n', '\r']) {
            return Err(ActionsLogError::ArchiveEntry);
        }
        if entry.is_dir() {
            continue;
        }
        if !entry.is_file() || !names.insert(name.clone()) {
            return Err(ActionsLogError::ArchiveEntry);
        }
        let heading = format!("===== {name} =====\n");
        let remaining = limit.saturating_sub(output.len());
        if heading.len() >= remaining || entry.size() > (remaining - heading.len() - 1) as u64 {
            return Err(ActionsLogError::TooLarge { limit });
        }
        output.extend_from_slice(heading.as_bytes());
        let mut buffer = [0; 32 * 1024];
        loop {
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            if count >= limit.saturating_sub(output.len()) {
                return Err(ActionsLogError::TooLarge { limit });
            }
            output.extend_from_slice(&buffer[..count]);
        }
        output.push(b'\n');
    }
    Ok(String::from_utf8(output)?)
}
