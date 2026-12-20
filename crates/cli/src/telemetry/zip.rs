//! The classic deflated ZIP writer of `packages/coding-agent/src/utils/zip.ts`, used for bug-report archives.

/// Local wall-clock time stamped on every entry (the TypeScript uses `new Date()` in the local time zone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// MS-DOS (time, date) words; years before 1980 clamp to 1980.
fn dos_date_time(at: LocalDateTime) -> (u16, u16) {
    let time = (u16::from(at.hour) << 11) | (u16::from(at.minute) << 5) | (u16::from(at.second) >> 1);
    let day = ((at.year.max(1980) - 1980) << 9) | (u16::from(at.month) << 5) | u16::from(at.day);
    (time, day)
}

/// Emits a valid RFC 1951 raw deflate stream using stored blocks (BTYPE=00).
fn deflate_raw(data: &[u8]) -> Vec<u8> {
    const MAX_BLOCK: usize = 65_535;
    if data.is_empty() {
        return vec![0x01, 0x00, 0x00, 0xff, 0xff];
    }
    let mut out = Vec::with_capacity(data.len() + (data.len() / MAX_BLOCK + 1) * 5);
    let mut offset = 0;
    while offset < data.len() {
        let remaining = data.len() - offset;
        let len = remaining.min(MAX_BLOCK);
        let is_final = offset + len == data.len();
        let len_u16 = len as u16;
        out.push(u8::from(is_final));
        out.extend_from_slice(&len_u16.to_le_bytes());
        out.extend_from_slice(&(!len_u16).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + len]);
        offset += len;
    }
    out
}

fn u32_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

fn u16_len(len: usize) -> u16 {
    u16::try_from(len).unwrap_or(u16::MAX)
}

/// One zip with each `(name, data)` entry deflated, UTF-8 names flagged, and a central directory.
pub fn create_zip_archive(entries: &[(&str, &[u8])], at: LocalDateTime) -> Vec<u8> {
    let (time, day) = dos_date_time(at);
    let mut files = Vec::new();
    let mut directory = Vec::new();
    for (name, data) in entries {
        let compressed = deflate_raw(data);
        let checksum = ultron_hash::crc32(data);
        let name = name.as_bytes();
        let name_len = u16_len(name.len());
        let offset = u32_len(files.len());

        files.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        for word in [20u16, 0x0800, 8, time, day] {
            files.extend_from_slice(&word.to_le_bytes());
        }
        for long in [checksum, u32_len(compressed.len()), u32_len(data.len())] {
            files.extend_from_slice(&long.to_le_bytes());
        }
        files.extend_from_slice(&name_len.to_le_bytes());
        files.extend_from_slice(&0u16.to_le_bytes());
        files.extend_from_slice(name);
        files.extend_from_slice(&compressed);

        directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        for word in [20u16, 20, 0x0800, 8, time, day] {
            directory.extend_from_slice(&word.to_le_bytes());
        }
        for long in [checksum, u32_len(compressed.len()), u32_len(data.len())] {
            directory.extend_from_slice(&long.to_le_bytes());
        }
        directory.extend_from_slice(&name_len.to_le_bytes());
        directory.extend_from_slice(&[0; 12]);
        directory.extend_from_slice(&offset.to_le_bytes());
        directory.extend_from_slice(name);
    }
    let count = u16_len(entries.len());
    let central_offset = u32_len(files.len());
    let central_len = u32_len(directory.len());
    files.extend_from_slice(&directory);
    files.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    files.extend_from_slice(&[0; 4]);
    files.extend_from_slice(&count.to_le_bytes());
    files.extend_from_slice(&count.to_le_bytes());
    files.extend_from_slice(&central_len.to_le_bytes());
    files.extend_from_slice(&central_offset.to_le_bytes());
    files.extend_from_slice(&[0; 2]);
    files
}
