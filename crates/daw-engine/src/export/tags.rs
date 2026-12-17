//! Text fields from the Export dialog, encoded without buffering or transcoding the audio.
use super::{ExportError, ExportMetadata};
use std::borrow::Cow;
use std::io::{Seek, SeekFrom, Write};

pub(super) struct Tag<'a> {
    pub name: &'static str,
    riff: [u8; 4],
    pub value: Cow<'a, str>,
}

/// Match the external encoders: drop embedded NULs, omit blank values,
/// and otherwise keep exactly what the musician entered.
pub(super) fn fields(metadata: Option<&ExportMetadata>) -> impl Iterator<Item = Tag<'_>> {
    metadata
        .into_iter()
        .flat_map(|m| {
            [
                ("title", *b"INAM", m.title.as_str()),
                ("artist", *b"IART", m.artist.as_str()),
                ("album", *b"IPRD", m.album.as_str()),
            ]
        })
        .filter_map(|(name, riff, value)| {
            let value = if value.contains('\0') {
                Cow::Owned(value.replace('\0', ""))
            } else {
                Cow::Borrowed(value)
            };
            (!value.trim().is_empty()).then_some(Tag { name, riff, value })
        })
}

fn too_large() -> ExportError {
    ExportError::Encode("The export and its tags exceed the container size limit.".into())
}

/// Append LIST/INFO to the finalized staged WAVE. Only the RIFF size changes:
/// the sample payload and its data-chunk length are not rewritten.
pub(super) fn write_wave(
    output: &mut (impl Write + Seek),
    metadata: Option<&ExportMetadata>,
) -> Result<(), ExportError> {
    let tags: Vec<_> = fields(metadata).collect();
    if tags.is_empty() {
        return Ok(());
    }
    let mut list_len = 4_u64; // "INFO" plus each child chunk, including padding.
    for tag in &tags {
        let len = u32::try_from(tag.value.len())
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or_else(too_large)?;
        list_len += 8 + u64::from(len) + u64::from(len % 2);
    }
    let list_len = u32::try_from(list_len).map_err(|_| too_large())?;
    let end = output.seek(SeekFrom::End(0))?;
    // A chunk header is eight bytes, so the new LIST header and the outer
    // RIFF header cancel when computing the RIFF payload length.
    let riff_len = wave_len_with_list(end, list_len).ok_or_else(too_large)?;
    if !end.is_multiple_of(2) {
        output.write_all(&[0])?;
    }
    output.write_all(b"LIST")?;
    output.write_all(&list_len.to_le_bytes())?;
    output.write_all(b"INFO")?;
    for tag in &tags {
        let len = tag.value.len() as u32 + 1; // verified above
        output.write_all(&tag.riff)?;
        output.write_all(&len.to_le_bytes())?;
        output.write_all(tag.value.as_bytes())?;
        output.write_all(&[0])?; // NUL belongs to the INFO string; any pad does not.
        if !len.is_multiple_of(2) {
            output.write_all(&[0])?;
        }
    }
    output.seek(SeekFrom::Start(4))?;
    output.write_all(&riff_len.to_le_bytes())?;
    Ok(())
}

/// STREAMINFO is mandatory and first. With tags it is followed by a final
/// VORBIS_COMMENT (RFC 9639 §8.6): a big-endian 24-bit block length but
/// little-endian string lengths and comment count inside the block.
pub(super) fn write_flac_header(
    output: &mut impl Write,
    metadata: Option<&ExportMetadata>,
) -> Result<(), ExportError> {
    const VENDOR: &[u8] = b"OverDAW";
    let tags: Vec<_> = fields(metadata).collect();
    let mut len = 8 + VENDOR.len(); // u32 vendor length, vendor, u32 field count
    for tag in &tags {
        len = len
            .checked_add(4 + tag.name.len() + 1)
            .and_then(|n| n.checked_add(tag.value.len()))
            .ok_or_else(too_large)?;
    }
    if len > 0x00ff_ffff {
        return Err(too_large());
    }
    output.write_all(b"fLaC")?;
    output.write_all(&[if tags.is_empty() { 0x80 } else { 0 }, 0, 0, 34])?;
    output.write_all(&[0; 34])?; // patched with frame statistics after encoding
    if tags.is_empty() {
        return Ok(());
    }
    output.write_all(&[0x84])?;
    output.write_all(&(len as u32).to_be_bytes()[1..])?;
    output.write_all(&(VENDOR.len() as u32).to_le_bytes())?;
    output.write_all(VENDOR)?;
    output.write_all(&(tags.len() as u32).to_le_bytes())?;
    for tag in &tags {
        let value_len = tag.name.len() + 1 + tag.value.len();
        output.write_all(&(value_len as u32).to_le_bytes())?;
        output.write_all(tag.name.as_bytes())?;
        output.write_all(b"=")?;
        output.write_all(tag.value.as_bytes())?;
    }
    Ok(())
}

/// RIFF stores its total length excluding its eight-byte header in a u32.
fn wave_len_with_list(end: u64, list_len: u32) -> Option<u32> {
    end.checked_add(end % 2)?
        .checked_add(u64::from(list_len))?
        .try_into()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_length_includes_word_padding_without_wrapping_at_four_gib() {
        assert_eq!(wave_len_with_list(45, 16), Some(62));
        assert_eq!(
            wave_len_with_list(u64::from(u32::MAX) - 17, 16),
            Some(u32::MAX - 1)
        );
        assert!(wave_len_with_list(u64::from(u32::MAX) - 16, 16).is_none());
    }

    #[test]
    fn flac_comment_too_large_does_not_write_a_wrapped_header() {
        let tags = ExportMetadata {
            title: "a".repeat(0x00ff_ffff),
            ..ExportMetadata::default()
        };
        let mut bytes = Vec::new();
        assert!(matches!(
            write_flac_header(&mut bytes, Some(&tags)),
            Err(ExportError::Encode(_))
        ));
        assert!(bytes.is_empty());
    }
}
