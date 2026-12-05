//! Generic TIFF / IFD container reader.

pub(crate) const MAX_IFDS: usize = 16;
pub(crate) const MAX_IFD_ENTRIES: usize = 512;
pub(crate) const MAX_SUBIFDS: usize = 32;

pub(crate) const TAG_COMPRESSION: u16 = 0x0103;
pub(crate) const TAG_ORIENTATION: u16 = 0x0112;
pub(crate) const TAG_STRIP_OFFSETS: u16 = 0x0111;
pub(crate) const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
pub(crate) const TAG_SUB_IFDS: u16 = 0x014A;
pub(crate) const TAG_JPEG_INTERCHANGE_FORMAT: u16 = 0x0201;
pub(crate) const TAG_JPEG_INTERCHANGE_FORMAT_LENGTH: u16 = 0x0202;
pub(crate) const TAG_EXIF_IFD: u16 = 0x8769;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Endian {
    Little,
    Big,
}

impl Endian {
    pub(crate) fn read_u16(self, bytes: &[u8]) -> Option<u16> {
        let b: [u8; 2] = bytes.get(0..2)?.try_into().ok()?;
        Some(match self {
            Self::Little => u16::from_le_bytes(b),
            Self::Big => u16::from_be_bytes(b),
        })
    }

    pub(crate) fn read_u32(self, bytes: &[u8]) -> Option<u32> {
        let b: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
        Some(match self {
            Self::Little => u32::from_le_bytes(b),
            Self::Big => u32::from_be_bytes(b),
        })
    }
}

pub(crate) struct TiffReader<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) endian: Endian,
    pub(crate) ifd0_offset: u32,
}

pub(crate) struct IfdEntry<'a> {
    pub(crate) tag: u16,
    pub(crate) field_type: u16,
    pub(crate) count: u32,
    pub(crate) value_or_offset: &'a [u8],
}

impl<'a> TiffReader<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> Result<Self, String> {
        let header = data
            .get(0..8)
            .ok_or_else(|| "TIFF buffer too short for 8-byte header".to_string())?;
        let endian = match header.get(0..2) {
            Some(b"II") => Endian::Little,
            Some(b"MM") => Endian::Big,
            _ => return Err("Invalid TIFF byte-order marker".to_string()),
        };
        let magic = endian
            .read_u16(header.get(2..4).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read TIFF magic".to_string())?;
        if !matches!(magic, 0x002A | 0x4F52 | 0x5352) {
            return Err(format!("Invalid TIFF magic: 0x{magic:04X}"));
        }
        let ifd0_offset = endian
            .read_u32(header.get(4..8).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read IFD0 offset".to_string())?;

        Ok(Self {
            data,
            endian,
            ifd0_offset,
        })
    }

    pub(crate) fn read_ifd(&self, offset: u32) -> Result<(Vec<IfdEntry<'a>>, u32), String> {
        let base = offset as usize;
        let count_bytes = self
            .data
            .get(base..base.saturating_add(2))
            .ok_or_else(|| format!("IFD offset {offset} out of bounds"))?;
        let count = self
            .endian
            .read_u16(count_bytes)
            .ok_or_else(|| "Failed to read IFD entry count".to_string())? as usize;
        if count > MAX_IFD_ENTRIES {
            return Err(format!(
                "IFD entry count {count} exceeds limit {MAX_IFD_ENTRIES}"
            ));
        }

        let entries_start = base
            .checked_add(2)
            .ok_or_else(|| "IFD offset overflow".to_string())?;
        let entries_bytes_len = count
            .checked_mul(12)
            .ok_or_else(|| "IFD entries size overflow".to_string())?;
        let entries_end = entries_start
            .checked_add(entries_bytes_len)
            .ok_or_else(|| "IFD entries end overflow".to_string())?;
        let next_end = entries_end
            .checked_add(4)
            .ok_or_else(|| "IFD next pointer overflow".to_string())?;

        if next_end > self.data.len() {
            return Err(format!(
                "IFD at {offset} with {count} entries extends past buffer end"
            ));
        }

        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let entry_off = entries_start + i * 12;
            let raw = self
                .data
                .get(entry_off..entry_off + 12)
                .ok_or_else(|| "IFD entry out of bounds".to_string())?;
            let tag = self
                .endian
                .read_u16(raw.get(0..2).unwrap_or(&[]))
                .ok_or_else(|| "Failed to read IFD tag".to_string())?;
            let field_type = self
                .endian
                .read_u16(raw.get(2..4).unwrap_or(&[]))
                .ok_or_else(|| "Failed to read IFD field type".to_string())?;
            let val_count = self
                .endian
                .read_u32(raw.get(4..8).unwrap_or(&[]))
                .ok_or_else(|| "Failed to read IFD value count".to_string())?;
            let value_or_offset = raw
                .get(8..12)
                .ok_or_else(|| "Failed to read IFD value/offset".to_string())?;

            entries.push(IfdEntry {
                tag,
                field_type,
                count: val_count,
                value_or_offset,
            });
        }

        let next_ifd = self
            .endian
            .read_u32(self.data.get(entries_end..next_end).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read next IFD offset".to_string())?;

        Ok((entries, next_ifd))
    }

    pub(crate) fn type_size(field_type: u16) -> Option<usize> {
        match field_type {
            1 | 2 | 6 | 7 => Some(1),
            3 | 8 => Some(2),
            4 | 9 | 11 | 13 => Some(4),
            5 | 10 | 12 => Some(8),
            _ => None,
        }
    }

    pub(crate) fn entry_bytes(&self, entry: &IfdEntry<'a>) -> Option<&'a [u8]> {
        let elem_size = Self::type_size(entry.field_type)?;
        let total = (entry.count as usize).checked_mul(elem_size)?;
        if total <= 4 {
            entry.value_or_offset.get(0..total)
        } else {
            let offset = self.endian.read_u32(entry.value_or_offset)? as usize;
            let end = offset.checked_add(total)?;
            self.data.get(offset..end)
        }
    }

    pub(crate) fn entry_offset_and_available_bytes(
        &self,
        entry: &IfdEntry<'a>,
    ) -> Option<(usize, &'a [u8])> {
        let elem_size = Self::type_size(entry.field_type)?;
        let total = (entry.count as usize).checked_mul(elem_size)?;
        if total == 0 || total <= 4 {
            return None;
        }
        let offset = self.endian.read_u32(entry.value_or_offset)? as usize;
        if offset >= self.data.len() {
            return None;
        }
        let end = self.data.len().min(offset.saturating_add(total));
        let slice = self.data.get(offset..end)?;
        if slice.is_empty() {
            return None;
        }
        Some((offset, slice))
    }

    pub(crate) fn entry_u16(&self, entry: &IfdEntry<'a>) -> Option<u16> {
        if entry.field_type != 3 || entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        self.endian.read_u16(bytes.get(0..2)?)
    }

    pub(crate) fn entry_u32(&self, entry: &IfdEntry<'a>) -> Option<u32> {
        if entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        match entry.field_type {
            3 => self.endian.read_u16(bytes.get(0..2)?).map(u32::from),
            4 | 13 => self.endian.read_u32(bytes.get(0..4)?),
            _ => None,
        }
    }

    pub(crate) fn entry_u32_list(&self, entry: &IfdEntry<'a>, max_items: usize) -> Option<Vec<u32>> {
        if entry.field_type != 4 && entry.field_type != 13 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let n = (entry.count as usize).min(max_items);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let start = i.checked_mul(4)?;
            let end = start.checked_add(4)?;
            let val = self.endian.read_u32(bytes.get(start..end)?)?;
            out.push(val);
        }
        Some(out)
    }

    pub(crate) fn entry_u16_list(&self, entry: &IfdEntry<'a>, max_items: usize) -> Option<Vec<u16>> {
        if entry.field_type != 3 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let n = (entry.count as usize).min(max_items);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let start = i.checked_mul(2)?;
            let end = start.checked_add(2)?;
            let val = self.endian.read_u16(bytes.get(start..end)?)?;
            out.push(val);
        }
        Some(out)
    }

    pub(crate) fn entry_rational_list(
        &self,
        entry: &IfdEntry<'a>,
        max_items: usize,
    ) -> Option<Vec<(u32, u32)>> {
        if entry.field_type != 5 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let n = (entry.count as usize).min(max_items);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let start = i.checked_mul(8)?;
            let num = self.endian.read_u32(bytes.get(start..start + 4)?)?;
            let den = self.endian.read_u32(bytes.get(start + 4..start + 8)?)?;
            out.push((num, den));
        }
        Some(out)
    }

    pub(crate) fn entry_rational(&self, entry: &IfdEntry<'a>) -> Option<(u32, u32)> {
        if entry.field_type != 5 || entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let num = self.endian.read_u32(bytes.get(0..4)?)?;
        let den = self.endian.read_u32(bytes.get(4..8)?)?;
        Some((num, den))
    }

    pub(crate) fn entry_ascii(&self, entry: &IfdEntry<'a>) -> Option<String> {
        if entry.field_type != 2 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let before_nul = match bytes.iter().position(|&b| b == 0) {
            Some(idx) => bytes.get(0..idx)?,
            None => bytes,
        };
        let s = String::from_utf8_lossy(before_nul).trim().to_string();
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use crate::meta::exif::parse_nikon_metadata;
    use crate::meta::preview::extract_largest_jpeg;
    use crate::meta::test_util::build_ifd;

    #[test]
    fn test_malformed_and_truncated_buffers() {
        assert!(parse_nikon_metadata(&[]).is_err());
        assert_eq!(extract_largest_jpeg(&[]), None);

        assert!(parse_nikon_metadata(b"II\x2A").is_err());
        assert_eq!(extract_largest_jpeg(b"II\x2A"), None);

        assert!(parse_nikon_metadata(b"XX\x2A\x00\x08\x00\x00\x00").is_err());
        assert_eq!(extract_largest_jpeg(b"XX\x2A\x00\x08\x00\x00\x00"), None);

        // Valid TIFF header, IFD0 offset out of bounds
        assert!(parse_nikon_metadata(b"II\x2A\x00\xFF\x00\x00\x00").is_err());
        assert_eq!(extract_largest_jpeg(b"II\x2A\x00\xFF\x00\x00\x00"), None);

        // Truncated IFD0 claiming 10 entries
        let mut trunc_ifd = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        trunc_ifd.extend_from_slice(&10u16.to_le_bytes());
        assert!(parse_nikon_metadata(&trunc_ifd).is_err());
        assert_eq!(extract_largest_jpeg(&trunc_ifd), None);

        // Self-referential NextIFD cycle must terminate cleanly
        let mut cycle = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        build_ifd(&mut cycle, &[], 8, true, 0);
        assert!(parse_nikon_metadata(&cycle).is_ok());
        assert_eq!(extract_largest_jpeg(&cycle), None);
    }
}
