//! Streaming ZIP32 writer. Payloads are stored and checksummed in one pass.
use crystal_sys::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

const UTF8_DESCRIPTOR: u16 = (1 << 11) | (1 << 3);
const MAX_CENTRAL_BYTES: usize = 2 * 1024 * 1024;

pub fn compress(source: &Path) -> io::Result<()> {
    let candidate = source.with_extension("zip");
    let destination = super::files::unique_destination(
        source.parent().ok_or(io::ErrorKind::InvalidInput)?,
        candidate.file_name().ok_or(io::ErrorKind::InvalidInput)?,
    );
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&destination)?;
    let result = (|| {
        let mut archive = Archive {
            file,
            offset: 0,
            central: Vec::new(),
            count: 0,
        };
        archive.add(source, super::view::basename(source), 0)?;
        archive.finish()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&destination);
    }
    result
}

struct Archive {
    file: File,
    offset: u32,
    central: Vec<u8>,
    count: u16,
}

impl Archive {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.offset = self
            .offset
            .checked_add(u32::try_from(data.len()).map_err(|_| too_large())?)
            .ok_or_else(too_large)?;
        self.file.write_all(data)
    }

    fn add(&mut self, path: &Path, mut name: String, depth: usize) -> io::Result<()> {
        if depth > 64 {
            return Err(too_large());
        }
        let meta = fs::symlink_metadata(path)?;
        let dir = meta.is_dir();
        if !dir && !meta.is_file() {
            return Err(io::Error::other("ZIP supports files and directories"));
        }
        if dir {
            name.push('/');
        }
        // ZIP readers treat backslash as a path separator on some platforms.
        if name.contains('\\') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Backslash in ZIP entry name",
            ));
        }
        let name_len = u16::try_from(name.len()).map_err(|_| too_large())?;
        self.count = self.count.checked_add(1).ok_or_else(too_large)?;
        if self.central.len() + 46 + name.len() > MAX_CENTRAL_BYTES {
            return Err(too_large());
        }

        let offset = self.offset;
        let flags = if dir { 1 << 11 } else { UTF8_DESCRIPTOR };
        // Version, flags, method (stored), time and DOS date (1980-01-01).
        let common = [20u16, flags, 0, 0, 33];
        self.write(&0x0403_4b50u32.to_le_bytes())?;
        for value in common {
            self.write(&value.to_le_bytes())?;
        }
        self.write(&[0; 12])?;
        self.write(&name_len.to_le_bytes())?;
        self.write(&[0; 2])?;
        self.write(name.as_bytes())?;

        let (crc, size) = if dir {
            (0, 0)
        } else {
            let mut file = File::open(path)?;
            let data_start = self.offset;
            let mut crc = !0u32;
            let mut buffer = [0; 32 * 1024];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                for &byte in &buffer[..n] {
                    crc = (crc >> 8) ^ CRC_TABLE[((crc as u8) ^ byte) as usize];
                }
                self.write(&buffer[..n])?;
            }
            let size = self.offset - data_start;
            let crc = !crc;
            for value in [0x0807_4b50, crc, size, size] {
                self.write(&value.to_le_bytes())?;
            }
            (crc, size)
        };

        let central = &mut self.central;
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes());
        for value in common {
            central.extend(value.to_le_bytes());
        }
        for value in [crc, size, size] {
            central.extend(value.to_le_bytes());
        }
        central.extend(name_len.to_le_bytes());
        central.extend([0; 8]);
        central.extend(if dir { 16u32 } else { 0 }.to_le_bytes());
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
        if dir {
            for child in fs::read_dir(path)? {
                let child = child?;
                let filename = child.file_name();
                let filename = filename.to_str().ok_or(io::ErrorKind::InvalidData)?;
                self.add(&child.path(), format!("{name}{filename}"), depth + 1)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        let offset = self.offset;
        let central = std::mem::take(&mut self.central);
        self.write(&central)?;
        self.write(&0x0605_4b50u32.to_le_bytes())?;
        self.write(&[0; 4])?;
        self.write(&self.count.to_le_bytes())?;
        self.write(&self.count.to_le_bytes())?;
        self.write(&(central.len() as u32).to_le_bytes())?;
        self.write(&offset.to_le_bytes())?;
        self.write(&[0; 2])
    }
}

fn too_large() -> io::Error {
    io::Error::other("ZIP32 archive exceeds size or entry limits")
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_payload_and_matching_crc_in_zip_directory() {
        let directory =
            std::env::temp_dir().join(format!("crystal-lattice-zip-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("notes.txt");
        fs::write(&source, b"123456789").unwrap();
        compress(&source).unwrap();
        let zip = fs::read(directory.join("notes.zip")).unwrap();
        assert_eq!(&zip[..4], b"PK\x03\x04");
        assert_eq!(&zip[30..39], b"notes.txt");
        assert_eq!(&zip[39..48], b"123456789");
        assert_eq!(&zip[52..56], &0xcbf4_3926u32.to_le_bytes());
        assert_eq!(&zip[64..68], b"PK\x01\x02");
        assert_eq!(&zip[80..84], &0xcbf4_3926u32.to_le_bytes());
        assert_eq!(&zip[zip.len() - 22..zip.len() - 18], b"PK\x05\x06");
        fs::remove_dir_all(directory).unwrap();
    }
}
