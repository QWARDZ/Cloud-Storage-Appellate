use std::{
    fs::File,
    io::{self, Seek},
};

use axum::{body::Body, http::StatusCode};
use futures_util::StreamExt;
use rawzip::{ReaderAt, ZipArchive, MAX_CENTRAL_DIRECTORY_RECORD_SIZE};
use time::{OffsetDateTime, UtcOffset};
use tokio_util::io::ReaderStream;

use crate::access::ApiError;

const MAX_PATCHES: usize = 1_000_000;
const FILETIME_EPOCH_SECONDS: u64 = 11_644_473_600;
const ARCHIVE_ERROR: &str =
    "This ZIP’s dates could not be updated. Use Manage → Download original ZIP to save the uploaded copy.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Field {
    Dos,
    Unix,
    Ntfs,
}

#[derive(Debug, Eq, PartialEq)]
struct Patch {
    offset: u64,
    field: Field,
}

#[derive(Clone, Copy)]
struct Timestamps {
    dos: [u8; 4],
    unix: [u8; 4],
    ntfs: [u8; 8],
}

impl Timestamps {
    fn new(utc: OffsetDateTime, offset: UtcOffset) -> io::Result<Self> {
        let unix = u32::try_from(utc.unix_timestamp()).map_err(|_| invalid())?;
        let local = utc.to_offset(offset);
        let year = local.year() - 1980;
        if !(0..=127).contains(&year) {
            return Err(invalid());
        }
        let time = (u32::from(local.hour()) << 11)
            | (u32::from(local.minute()) << 5)
            | (u32::from(local.second()) / 2);
        let date = ((year as u32) << 9)
            | (u32::from(u8::from(local.month())) << 5)
            | u32::from(local.day());
        let filetime = (u64::from(unix) + FILETIME_EPOCH_SECONDS) * 10_000_000;
        Ok(Self {
            dos: ((date << 16) | time).to_le_bytes(),
            unix: unix.to_le_bytes(),
            ntfs: filetime.to_le_bytes(),
        })
    }

    fn bytes(&self, field: Field) -> &[u8] {
        match field {
            Field::Dos => &self.dos,
            Field::Unix => &self.unix,
            Field::Ntfs => &self.ntfs,
        }
    }
}

pub(crate) fn offset(minutes: i16) -> Result<UtcOffset, ApiError> {
    UtcOffset::from_whole_seconds(-i32::from(minutes) * 60)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid browser time zone."))
}

pub(crate) async fn download(
    file: tokio::fs::File,
    size: u64,
    offset: UtcOffset,
) -> Result<Body, ApiError> {
    let times = Timestamps::new(OffsetDateTime::now_utc(), offset).map_err(archive_error)?;
    let mut file = file.into_std().await;
    let (file, patches) = tokio::task::spawn_blocking(move || {
        if file.metadata()?.len() != size {
            return Err(io::Error::other(
                "Stored ZIP size does not match its record",
            ));
        }
        let patches = plan(&mut file, size)?;
        let mut end = 0;
        for patch in &patches {
            if patch.offset < end {
                return Err(invalid());
            }
            end = patch.offset + times.bytes(patch.field).len() as u64;
            if end > size {
                return Err(invalid());
            }
        }
        Ok((file, patches))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(archive_error)?;
    Ok(stream(tokio::fs::File::from_std(file), patches, times))
}

fn plan(file: &mut File, size: u64) -> io::Result<Vec<Patch>> {
    let mut directory = vec![0; MAX_CENTRAL_DIRECTORY_RECORD_SIZE];
    let mut local = vec![0; 2 * usize::from(u16::MAX)];
    let archive =
        ZipArchive::from_file(file.try_clone()?, &mut directory).map_err(|_| invalid())?;
    let mut entries = archive.entries(&mut directory);
    let mut patches = Vec::new();
    let after_entries = loop {
        let record_start = entries.next_offset();
        let Some(header) = entries.next_entry().map_err(|_| invalid())? else {
            break record_start;
        };
        let entry = archive
            .get_entry(header.wayfinder())
            .map_err(|_| invalid())?;
        let local_header = entry.local_header(&mut local).map_err(|_| invalid())?;
        if header.flags().is_encrypted() || local_header.flags().is_encrypted() {
            return Err(protected());
        }
        if entry.compressed_data_range().1 > archive.directory_offset() {
            return Err(invalid());
        }

        // PKWARE APPNOTE 4.3.7 and 4.3.12 give the two DOS mtime offsets.
        let central_start = header.central_directory_offset();
        let local_start = header.local_header_offset();
        push(&mut patches, central_start + 12, Field::Dos)?;
        push(&mut patches, local_start + 10, Field::Dos)?;
        extra_fields(
            &mut patches,
            central_start + 46 + header.file_path().as_ref().len() as u64,
            header.extra_fields().remaining_bytes(),
        )?;
        extra_fields(
            &mut patches,
            local_start + 30 + local_header.file_path().as_ref().len() as u64,
            local_header.extra_fields().remaining_bytes(),
        )?;
    };
    if after_entries <= size.saturating_sub(4) {
        let mut signature = [0; 4];
        archive
            .get_ref()
            .read_exact_at(&mut signature, after_entries)?;
        if signature == *b"PK\x05\x05" {
            return Err(protected());
        }
    }
    patches.sort_unstable_by_key(|patch| patch.offset);
    patches.dedup();
    file.rewind()?;
    Ok(patches)
}

fn extra_fields(patches: &mut Vec<Patch>, mut offset: u64, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let (tag, data) = field(bytes)?;
        let data_start = offset + 4;
        match tag {
            // Info-ZIP extended timestamp. The first flag indicates an included mtime.
            0x5455 => {
                if data.first().ok_or_else(invalid)? & 1 != 0 {
                    if data.len() < 5 {
                        return Err(invalid());
                    }
                    push(patches, data_start + 1, Field::Unix)?;
                }
            }
            // PKWARE NTFS attributes. Tag 1 contains three FILETIMEs, starting with mtime.
            0x000a => {
                let mut attributes = data.get(4..).ok_or_else(invalid)?;
                let mut start = data_start + 4;
                while !attributes.is_empty() {
                    let (id, value) = field(attributes)?;
                    if id == 1 {
                        if value.len() != 24 {
                            return Err(invalid());
                        }
                        push(patches, start + 4, Field::Ntfs)?;
                    }
                    let length = 4 + value.len();
                    start += length as u64;
                    attributes = &attributes[length..];
                }
            }
            0x000d | 0x5855 if data.len() >= 8 => push(patches, data_start + 4, Field::Unix)?,
            0x0014..=0x0017 | 0x9901 => return Err(protected()),
            _ => {}
        }
        let length = 4 + data.len();
        offset += length as u64;
        bytes = &bytes[length..];
    }
    Ok(())
}

fn field(bytes: &[u8]) -> io::Result<(u16, &[u8])> {
    let header = bytes.first_chunk::<4>().ok_or_else(invalid)?;
    let tag = u16::from_le_bytes([header[0], header[1]]);
    let length = usize::from(u16::from_le_bytes([header[2], header[3]]));
    let data = bytes.get(4..4 + length).ok_or_else(invalid)?;
    Ok((tag, data))
}

fn push(patches: &mut Vec<Patch>, offset: u64, field: Field) -> io::Result<()> {
    if patches.len() == MAX_PATCHES {
        return Err(invalid());
    }
    patches.push(Patch { offset, field });
    Ok(())
}

fn stream(file: tokio::fs::File, patches: Vec<Patch>, times: Timestamps) -> Body {
    let mut patches = patches.into_iter().peekable();
    let mut offset = 0;
    Body::from_stream(
        ReaderStream::with_capacity(file, 64 * 1024).map(move |chunk| {
            let chunk = chunk?;
            let start = offset;
            offset += chunk.len() as u64;
            if patches.peek().is_none_or(|patch| patch.offset >= offset) {
                return Ok::<_, io::Error>(chunk);
            }
            let mut chunk = chunk
                .try_into_mut()
                .unwrap_or_else(|bytes| bytes.as_ref().into());
            while let Some(patch) = patches.peek().filter(|patch| patch.offset < offset) {
                let bytes = times.bytes(patch.field);
                let end = patch.offset + bytes.len() as u64;
                let from = patch.offset.max(start);
                let to = end.min(offset);
                chunk[(from - start) as usize..(to - start) as usize].copy_from_slice(
                    &bytes[(from - patch.offset) as usize..(to - patch.offset) as usize],
                );
                if end > offset {
                    break;
                }
                patches.next();
            }
            Ok(chunk.freeze())
        }),
    )
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, ARCHIVE_ERROR)
}

fn protected() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "This ZIP is encrypted or signed. Use Manage → Download original ZIP to save it.",
    )
}

fn archive_error(error: io::Error) -> ApiError {
    if error.kind() == io::ErrorKind::InvalidData {
        ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error.to_string())
    } else {
        ApiError::internal(error)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use rawzip::{extra_fields::ExtraFieldId, time::UtcDateTime, Header, ZipArchiveWriter};
    use time::{Date, Month};

    use super::*;

    #[tokio::test]
    async fn updates_both_headers_in_the_browsers_time_zone() {
        let utc = Date::from_calendar_date(2026, Month::December, 3)
            .unwrap()
            .with_hms(19, 20, 22)
            .unwrap()
            .assume_utc();
        let today = Timestamps::new(utc, offset(-480).unwrap()).unwrap();
        assert_eq!(u16::from_le_bytes([today.dos[2], today.dos[3]]) & 31, 4);

        let yesterday = utc - time::Duration::days(1);
        let previous = Timestamps::new(yesterday, UtcOffset::UTC).unwrap();
        let mut unix = [1, 0, 0, 0, 0];
        unix[1..].copy_from_slice(&previous.unix);
        let mut ntfs = [0u8; 32];
        ntfs[4..8].copy_from_slice(&[1, 0, 24, 0]);
        ntfs[8..16].copy_from_slice(&previous.ntfs);
        let mut archive = ZipArchiveWriter::new(Vec::new());
        let (mut entry, config) = archive
            .new_file("folder/notes.txt")
            .last_modified(UtcDateTime::from_unix(yesterday.unix_timestamp()))
            .extra_field(ExtraFieldId::EXTENDED_TIMESTAMP, &unix, Header::LOCAL)
            .unwrap()
            .extra_field(ExtraFieldId::NTFS, &ntfs, Header::LOCAL | Header::CENTRAL)
            .unwrap()
            .start()
            .unwrap();
        let mut writer = config.wrap(&mut entry);
        writer
            .write_all(b"The document content is preserved.")
            .unwrap();
        let (_, descriptor) = writer.finish().unwrap();
        entry.finish(descriptor).unwrap();
        let original = archive.finish().unwrap();

        let mut source = tempfile::tempfile().unwrap();
        source.write_all(&original).unwrap();
        source.rewind().unwrap();
        let size = original.len();
        let patches = plan(&mut source, size as u64).unwrap();
        for field in [Field::Dos, Field::Unix, Field::Ntfs] {
            assert_eq!(
                patches.iter().filter(|patch| patch.field == field).count(),
                2
            );
        }
        let mut expected = original.clone();
        for patch in &patches {
            let start = patch.offset as usize;
            let value = today.bytes(patch.field);
            expected[start..start + value.len()].copy_from_slice(value);
        }
        let body = stream(tokio::fs::File::from_std(source), patches, today);
        let updated = axum::body::to_bytes(body, size).await.unwrap();
        assert_eq!(updated.as_ref(), expected.as_slice());
    }
}
