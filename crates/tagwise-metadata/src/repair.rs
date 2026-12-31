use super::*;

fn syncsafe(bytes: &[u8]) -> Result<usize, MetadataError> {
    if bytes.iter().any(|byte| byte & 0x80 != 0) {
        return Err(unsupported());
    }
    Ok(bytes
        .iter()
        .fold(0, |size, byte| (size << 7) | usize::from(*byte)))
}

fn unsupported() -> MetadataError {
    MetadataError::InvalidEdit("ID3 tag layout requires manual repair".into())
}

/// Remove one named frame from a plain ID3v2.3 or ID3v2.4 tag. Preserve all
/// other frames, the tag size, and every byte after the tag.
pub fn stage_id3_frame_removal(
    source: &mut File,
    target: &mut File,
    frame: &str,
) -> Result<(), MetadataError> {
    source.rewind()?;
    let mut header = [0; 10];
    source.read_exact(&mut header)?;
    if &header[..3] != b"ID3" || !matches!(header[3], 3 | 4) || header[5] != 0 {
        return Err(unsupported());
    }
    let size = syncsafe(&header[6..])?;
    if size > 64 * 1024 * 1024 || size as u64 + 10 >= source.metadata()?.len() {
        return Err(unsupported());
    }
    let mut tag = vec![0; size];
    source.read_exact(&mut tag)?;
    let mut offset = 0;
    let mut found = None;
    let mut legacy = None;
    let mut duplicate_legacy = false;
    while offset < size && tag[offset] != 0 {
        let frame_header = tag.get(offset..offset + 10).ok_or_else(unsupported)?;
        if !frame_header[..4]
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            return Err(unsupported());
        }
        let length = if header[3] == 4 {
            syncsafe(&frame_header[4..8])?
        } else {
            u32::from_be_bytes(frame_header[4..8].try_into().map_err(|_| unsupported())?) as usize
        };
        let end = offset
            .checked_add(10 + length)
            .filter(|end| *end <= size)
            .ok_or_else(unsupported)?;
        let id = &frame_header[..4];
        if id == frame.as_bytes() && found.replace(offset..end).is_some() {
            return Err(unsupported());
        }
        // Lofty reports some v2.3 frames under their modern names.
        if header[3] == 3
            && matches!((frame, id), ("TIPL", b"IPLS") | ("TDRC", b"TYER"))
            && legacy.replace(offset..end).is_some()
        {
            duplicate_legacy = true;
        }
        offset = end;
    }
    if tag[offset..].iter().any(|byte| *byte != 0) {
        return Err(unsupported());
    }
    let range = found
        .or_else(|| legacy.filter(|_| !duplicate_legacy))
        .ok_or_else(unsupported)?;
    let padding_start = size - range.len();
    tag.copy_within(range.end.., range.start);
    tag[padding_start..].fill(0);
    target.write_all(&header)?;
    target.write_all(&tag)?;
    io::copy(source, target)?;
    target.rewind()?;
    LoftyMetadata.read_summary(target)?;
    Ok(())
}
