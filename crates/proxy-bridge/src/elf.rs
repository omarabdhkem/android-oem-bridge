//! Minimal ARM64 ELF shared-library loader.
//!
//! Supported input: little-endian ELF64, `ET_DYN`, `EM_AARCH64`, with at
//! least one `PT_LOAD` segment and a dynamic symbol table (`.dynsym` /
//! `.dynstr`, located through `PT_DYNAMIC` or section headers). Relocations,
//! TLS, constructors, and dependency resolution are not implemented: the
//! guest image is treated as data and never executed directly.
//!
//! The loaded image lives in ordinary anonymous Rust memory (read/write,
//! never executable), preserving W^X. Translated code is the only executable
//! memory and is produced by [`translation_core`].

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// ELF machine identifier for AArch64 (`EM_AARCH64`).
pub const EM_AARCH64: u16 = 183;
/// ELF type for shared objects (`ET_DYN`).
pub const ET_DYN: u16 = 3;

const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELF_HEADER_LEN: usize = 64;
const PROGRAM_HEADER_LEN: usize = 56;
const SECTION_HEADER_LEN: usize = 64;
const DYNAMIC_ENTRY_LEN: usize = 16;
const SYMBOL_ENTRY_LEN: usize = 24;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_DYNSYM: u32 = 11;
const SHN_UNDEF: u16 = 0;

const DT_NULL: i64 = 0;
const DT_HASH: i64 = 4;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_STRSZ: i64 = 10;
const DT_SYMENT: i64 = 11;

/// Upper bound for a mapped guest image. Loaded libraries are untrusted input.
const MAX_IMAGE_SIZE: usize = 256 * 1024 * 1024;

/// Errors returned while loading or inspecting a guest ELF image.
#[derive(Debug, Error)]
pub enum ElfError {
    /// The ELF file could not be read from disk.
    #[error("failed to read {path}: {source}")]
    Io {
        /// Path that failed to read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The file is structurally invalid for the supported ELF subset.
    #[error("invalid ELF image: {0}")]
    Malformed(String),
    /// The file is a valid ELF but outside the supported subset.
    #[error("unsupported ELF image: {0}")]
    Unsupported(String),
    /// The requested symbol was not found in the dynamic symbol table.
    #[error("symbol `{0}` was not found")]
    SymbolNotFound(String),
    /// The symbol exists but does not have a usable code size.
    #[error("symbol `{0}` has no usable code size")]
    SymbolWithoutCode(String),
}

/// One resolved function symbol from the guest image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// Symbol name as recorded in the dynamic string table.
    pub name: String,
    /// Absolute host-mapped address of the symbol in the loaded image.
    pub address: u64,
    /// Symbol size in bytes, as recorded by ELF metadata.
    pub size: u64,
}

/// A loaded ARM64 shared object, owned by the bridge.
///
/// The image is mapped into ordinary anonymous memory (not executable). It is
/// used as a source for symbol lookup and code bytes for translation.
pub struct LoadedLibrary {
    image: Box<[u8]>,
    base: u64,
    symbol_table: usize,
    string_table: usize,
    string_table_size: usize,
    symbol_count: usize,
}

impl std::fmt::Debug for LoadedLibrary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LoadedLibrary")
            .field("base", &format_args!("0x{:x}", self.base))
            .field("image_len", &self.image.len())
            .field("symbol_count", &self.symbol_count)
            .finish()
    }
}

impl LoadedLibrary {
    /// Read and map an ARM64 shared object from disk.
    ///
    /// # Errors
    ///
    /// Returns [`ElfError`] when the file cannot be read or is not a supported
    /// ARM64 shared object.
    pub fn load(path: &Path) -> Result<Self, ElfError> {
        let bytes = fs::read(path).map_err(|source| ElfError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_bytes(&bytes)
    }

    /// Map an in-memory ARM64 shared object.
    ///
    /// # Errors
    ///
    /// Returns [`ElfError`] when the bytes are malformed or outside the
    /// supported ARM64 shared-object subset.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ElfError> {
        let header = Header::parse(bytes)?;

        let mut loads = Vec::new();
        let mut dynamic = None;
        for index in 0..header.program_header_count {
            let entry_offset = index
                .checked_mul(header.program_header_entry_size)
                .ok_or_else(|| ElfError::Malformed("program header offset overflow".into()))?;
            let offset = header
                .program_header_offset
                .checked_add(entry_offset)
                .ok_or_else(|| ElfError::Malformed("program header offset overflow".into()))?;
            let entry = bytes
                .get(offset..offset + PROGRAM_HEADER_LEN)
                .ok_or_else(|| ElfError::Malformed("program header is outside the file".into()))?;
            let kind = u32_at(entry, 0)?;
            match kind {
                PT_LOAD => {
                    let file_offset = usize_at(entry, 8)?;
                    let virtual_address = u64_at(entry, 16)?;
                    let file_size = usize_at(entry, 32)?;
                    let memory_size = usize_at(entry, 40)?;
                    let alignment = u64_at(entry, 48)?;
                    loads.push(LoadSegment {
                        file_offset,
                        virtual_address,
                        file_size,
                        memory_size,
                        alignment,
                    });
                }
                PT_DYNAMIC => {
                    dynamic = Some(LoadSegment {
                        file_offset: usize_at(entry, 8)?,
                        virtual_address: u64_at(entry, 16)?,
                        file_size: usize_at(entry, 32)?,
                        memory_size: usize_at(entry, 40)?,
                        alignment: u64_at(entry, 48)?,
                    });
                }
                _ => {}
            }
        }

        if loads.is_empty() {
            return Err(ElfError::Unsupported("no PT_LOAD segments".into()));
        }

        let mut image_len = 0usize;
        for segment in &loads {
            if segment.file_size > segment.memory_size {
                return Err(ElfError::Malformed(
                    "PT_LOAD file size exceeds memory size".into(),
                ));
            }
            let file_end = segment
                .file_offset
                .checked_add(segment.file_size)
                .ok_or_else(|| ElfError::Malformed("PT_LOAD file range overflow".into()))?;
            if file_end > bytes.len() {
                return Err(ElfError::Malformed(
                    "PT_LOAD file range is outside the file".into(),
                ));
            }
            if segment.alignment > 1
                && segment.virtual_address % segment.alignment
                    != segment.file_offset as u64 % segment.alignment
            {
                return Err(ElfError::Malformed(
                    "PT_LOAD offset and address are not congruent modulo alignment".into(),
                ));
            }
            let memory_end = usize::try_from(segment.virtual_address)
                .ok()
                .and_then(|start| start.checked_add(segment.memory_size))
                .ok_or_else(|| ElfError::Unsupported("PT_LOAD address is too large".into()))?;
            image_len = image_len.max(memory_end);
        }
        if image_len > MAX_IMAGE_SIZE {
            return Err(ElfError::Unsupported(format!(
                "guest image of {image_len} bytes exceeds the {MAX_IMAGE_SIZE}-byte limit"
            )));
        }

        let mut image = vec![0u8; image_len];
        for segment in &loads {
            let start = usize::try_from(segment.virtual_address)
                .map_err(|_| ElfError::Unsupported("PT_LOAD address is too large".into()))?;
            image[start..start + segment.file_size].copy_from_slice(
                &bytes[segment.file_offset..segment.file_offset + segment.file_size],
            );
        }
        let base = image.as_ptr() as u64;

        let dynamic_entries = match dynamic {
            Some(segment) => DynamicEntries::parse(bytes, &segment)?,
            None => DynamicEntries::default(),
        };
        let sections = SectionHeaders::parse(bytes, &header)?;

        let symbol_table = dynamic_entries
            .symbol_table
            .or(sections.dynamic_symbol_table)
            .ok_or_else(|| {
                ElfError::Unsupported(
                    "no dynamic symbol table (DT_SYMTAB or .dynsym) was found".into(),
                )
            })?;
        let string_table = dynamic_entries
            .string_table
            .or(sections.dynamic_string_table)
            .ok_or_else(|| {
                ElfError::Unsupported(
                    "no dynamic string table (DT_STRTAB or .dynstr) was found".into(),
                )
            })?;
        let string_table_size = dynamic_entries
            .string_table_size
            .or(sections.dynamic_string_table_size)
            .ok_or_else(|| ElfError::Unsupported("dynamic string table size is unknown".into()))?;
        let symbol_count = match dynamic_entries.hash_table {
            Some(hash_address) => {
                let offset = guest_address_to_offset(hash_address, &image)?;
                // SysV hash header: nbucket (u32), nchain (u32). nchain is
                // the number of dynamic symbols.
                u32_at(&image, offset + 4)? as usize
            }
            None => sections.dynamic_symbol_count.ok_or_else(|| {
                ElfError::Unsupported(
                    "dynamic symbol count is unknown (no DT_HASH and no .dynsym section)".into(),
                )
            })?,
        };

        let symbol_table = guest_address_to_offset(symbol_table, &image)?;
        let string_table = guest_address_to_offset(string_table, &image)?;
        let symbol_table_bytes = symbol_count
            .checked_mul(SYMBOL_ENTRY_LEN)
            .ok_or_else(|| ElfError::Malformed("symbol table size overflow".into()))?;
        let symbol_table_end = symbol_table
            .checked_add(symbol_table_bytes)
            .ok_or_else(|| ElfError::Malformed("symbol table range overflow".into()))?;
        if symbol_table_end > image.len() {
            return Err(ElfError::Malformed(
                "dynamic symbol table is outside the loaded image".into(),
            ));
        }
        let string_table_end = string_table
            .checked_add(string_table_size)
            .ok_or_else(|| ElfError::Malformed("string table range overflow".into()))?;
        if string_table_end > image.len() {
            return Err(ElfError::Malformed(
                "dynamic string table is outside the loaded image".into(),
            ));
        }

        Ok(Self {
            image: image.into_boxed_slice(),
            base,
            symbol_table,
            string_table,
            string_table_size,
            symbol_count,
        })
    }

    /// Base address of the mapped image in host memory.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Look up an exported function symbol by name.
    ///
    /// # Errors
    ///
    /// Returns [`ElfError::SymbolNotFound`] when no matching defined dynamic
    /// symbol exists.
    pub fn symbol(&self, name: &str) -> Result<Symbol, ElfError> {
        for index in 0..self.symbol_count {
            let entry = self.symbol_table + index * SYMBOL_ENTRY_LEN;
            let name_offset = u32_at(&self.image, entry)? as usize;
            if name_offset == 0 {
                continue;
            }
            let candidate = c_string_at(
                &self.image,
                self.string_table,
                self.string_table_size,
                name_offset,
            )?;
            if candidate != name.as_bytes() {
                continue;
            }
            let section = u16_at(&self.image, entry + 6)?;
            if section == SHN_UNDEF {
                continue;
            }
            let address = u64_at(&self.image, entry + 8)?;
            let size = u64_at(&self.image, entry + 16)?;
            let address = self.base.checked_add(address).ok_or_else(|| {
                ElfError::Malformed("symbol address overflows the address space".into())
            })?;
            return Ok(Symbol {
                name: name.to_owned(),
                address,
                size,
            });
        }
        Err(ElfError::SymbolNotFound(name.to_owned()))
    }

    /// Return the ARM64 code bytes for a resolved symbol.
    ///
    /// # Errors
    ///
    /// Returns [`ElfError`] when the symbol has no usable size or its range is
    /// outside the loaded image.
    pub fn code_for(&self, symbol: &Symbol) -> Result<&[u8], ElfError> {
        if symbol.size == 0 {
            return Err(ElfError::SymbolWithoutCode(symbol.name.clone()));
        }
        let offset = symbol
            .address
            .checked_sub(self.base)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or_else(|| ElfError::Malformed("symbol address is outside the image".into()))?;
        let size = usize::try_from(symbol.size)
            .map_err(|_| ElfError::Malformed("symbol size is too large".into()))?;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| ElfError::Malformed("symbol range overflow".into()))?;
        self.image
            .get(offset..end)
            .ok_or_else(|| ElfError::Malformed("symbol code is outside the image".into()))
    }
}

/// Cheap check used by `isSupported`: does `path` look like an ARM64 ELF
/// shared object? Reads only the ELF header.
pub fn is_supported(path: &Path) -> bool {
    let mut header = [0u8; ELF_HEADER_LEN];
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    use std::io::Read;
    match file.read_exact(&mut header) {
        Ok(()) => Header::parse(&header).is_ok(),
        Err(_) => false,
    }
}

struct LoadSegment {
    file_offset: usize,
    virtual_address: u64,
    file_size: usize,
    memory_size: usize,
    alignment: u64,
}

struct Header {
    program_header_offset: usize,
    program_header_entry_size: usize,
    program_header_count: usize,
    section_header_offset: usize,
    section_header_entry_size: usize,
    section_header_count: usize,
}

impl Header {
    fn parse(bytes: &[u8]) -> Result<Self, ElfError> {
        if bytes.len() < ELF_HEADER_LEN {
            return Err(ElfError::Malformed("ELF header is truncated".into()));
        }
        if bytes[..4] != ELF_MAGIC {
            return Err(ElfError::Malformed("bad ELF magic".into()));
        }
        if bytes[4] != ELFCLASS64 {
            return Err(ElfError::Unsupported("only ELF64 is supported".into()));
        }
        if bytes[5] != ELFDATA2LSB {
            return Err(ElfError::Unsupported(
                "only little-endian ELF is supported".into(),
            ));
        }
        let kind = u16_at(bytes, 16)?;
        if kind != ET_DYN {
            return Err(ElfError::Unsupported(format!(
                "only ET_DYN shared objects are supported (e_type = {kind})"
            )));
        }
        let machine = u16_at(bytes, 18)?;
        if machine != EM_AARCH64 {
            return Err(ElfError::Unsupported(format!(
                "only EM_AARCH64 is supported (e_machine = {machine})"
            )));
        }
        let program_header_entry_size = u16_at(bytes, 54)? as usize;
        if program_header_entry_size < PROGRAM_HEADER_LEN {
            return Err(ElfError::Malformed(
                "program header entries are too small".into(),
            ));
        }
        Ok(Self {
            program_header_offset: usize_at(bytes, 32)?,
            program_header_entry_size,
            program_header_count: u16_at(bytes, 56)? as usize,
            section_header_offset: usize_at(bytes, 40)?,
            section_header_entry_size: u16_at(bytes, 58)? as usize,
            section_header_count: u16_at(bytes, 60)? as usize,
        })
    }
}

#[derive(Default)]
struct DynamicEntries {
    symbol_table: Option<u64>,
    string_table: Option<u64>,
    string_table_size: Option<usize>,
    hash_table: Option<u64>,
}

impl DynamicEntries {
    fn parse(bytes: &[u8], segment: &LoadSegment) -> Result<Self, ElfError> {
        let mut entries = Self::default();
        let end = segment
            .file_offset
            .checked_add(segment.file_size)
            .ok_or_else(|| ElfError::Malformed("PT_DYNAMIC range overflow".into()))?;
        if end > bytes.len() {
            return Err(ElfError::Malformed("PT_DYNAMIC is outside the file".into()));
        }
        let mut offset = segment.file_offset;
        while offset + DYNAMIC_ENTRY_LEN <= end {
            let tag = i64_at(bytes, offset)?;
            let value = u64_at(bytes, offset + 8)?;
            match tag {
                DT_NULL => break,
                DT_SYMTAB => entries.symbol_table = Some(value),
                DT_STRTAB => entries.string_table = Some(value),
                DT_STRSZ => {
                    entries.string_table_size = Some(usize::try_from(value).map_err(|_| {
                        ElfError::Malformed("DT_STRSZ does not fit in usize".into())
                    })?)
                }
                DT_SYMENT => {
                    if value as usize != SYMBOL_ENTRY_LEN {
                        return Err(ElfError::Unsupported(format!(
                            "DT_SYMENT of {value} is not {SYMBOL_ENTRY_LEN}"
                        )));
                    }
                }
                DT_HASH => entries.hash_table = Some(value),
                _ => {}
            }
            offset += DYNAMIC_ENTRY_LEN;
        }
        Ok(entries)
    }
}

#[derive(Default)]
struct SectionHeaders {
    dynamic_symbol_table: Option<u64>,
    dynamic_symbol_count: Option<usize>,
    dynamic_string_table: Option<u64>,
    dynamic_string_table_size: Option<usize>,
}

impl SectionHeaders {
    fn parse(bytes: &[u8], header: &Header) -> Result<Self, ElfError> {
        let mut sections = Self::default();
        if header.section_header_offset == 0
            || header.section_header_count == 0
            || header.section_header_entry_size < SECTION_HEADER_LEN
        {
            return Ok(sections);
        }

        let mut string_table_section = None;
        for index in 0..header.section_header_count {
            let entry_offset = index
                .checked_mul(header.section_header_entry_size)
                .ok_or_else(|| ElfError::Malformed("section header offset overflow".into()))?;
            let offset = header
                .section_header_offset
                .checked_add(entry_offset)
                .ok_or_else(|| ElfError::Malformed("section header offset overflow".into()))?;
            let entry = bytes
                .get(offset..offset + SECTION_HEADER_LEN)
                .ok_or_else(|| ElfError::Malformed("section header is outside the file".into()))?;
            let kind = u32_at(entry, 4)?;
            if kind == SHT_DYNSYM {
                sections.dynamic_symbol_table = Some(u64_at(entry, 16)?);
                let size = usize_at(entry, 32)?;
                sections.dynamic_symbol_count = Some(size / SYMBOL_ENTRY_LEN);
                string_table_section = Some(u32_at(entry, 40)? as usize);
            }
        }

        if let Some(index) = string_table_section {
            let entry_offset = index
                .checked_mul(header.section_header_entry_size)
                .ok_or_else(|| ElfError::Malformed("section header offset overflow".into()))?;
            let offset = header
                .section_header_offset
                .checked_add(entry_offset)
                .ok_or_else(|| ElfError::Malformed("section header offset overflow".into()))?;
            let entry = bytes
                .get(offset..offset + SECTION_HEADER_LEN)
                .ok_or_else(|| ElfError::Malformed("section header is outside the file".into()))?;
            if u32_at(entry, 4)? == SHT_STRTAB {
                sections.dynamic_string_table = Some(u64_at(entry, 16)?);
                sections.dynamic_string_table_size = Some(usize_at(entry, 32)?);
            }
        }
        Ok(sections)
    }
}

fn guest_address_to_offset(address: u64, image: &[u8]) -> Result<usize, ElfError> {
    // The image is mapped at guest virtual address 0, so a guest address is
    // also its offset into the image. The host base pointer is only used to
    // turn st_value entries into absolute Symbol addresses.
    let offset = usize::try_from(address)
        .map_err(|_| ElfError::Malformed("guest address is too large".into()))?;
    if offset >= image.len() {
        return Err(ElfError::Malformed(
            "guest address is outside the loaded image".into(),
        ));
    }
    Ok(offset)
}

fn c_string_at(
    image: &[u8],
    table: usize,
    table_size: usize,
    offset: usize,
) -> Result<&[u8], ElfError> {
    if offset >= table_size {
        return Err(ElfError::Malformed(
            "symbol name offset is outside the string table".into(),
        ));
    }
    let start = table
        .checked_add(offset)
        .ok_or_else(|| ElfError::Malformed("string table offset overflow".into()))?;
    let end = table
        .checked_add(table_size)
        .ok_or_else(|| ElfError::Malformed("string table range overflow".into()))?;
    let bytes = image
        .get(start..end)
        .ok_or_else(|| ElfError::Malformed("string table is outside the image".into()))?;
    let terminator = bytes
        .iter()
        .position(|&byte| byte == 0)
        .ok_or_else(|| ElfError::Malformed("symbol name is not NUL-terminated".into()))?;
    Ok(&bytes[..terminator])
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, ElfError> {
    let bytes = field(bytes, offset, 2)?;
    Ok(u16::from_le_bytes(
        bytes.try_into().expect("two-byte field"),
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, ElfError> {
    let bytes = field(bytes, offset, 4)?;
    Ok(u32::from_le_bytes(
        bytes.try_into().expect("four-byte field"),
    ))
}

fn u64_at(bytes: &[u8], offset: usize) -> Result<u64, ElfError> {
    let bytes = field(bytes, offset, 8)?;
    Ok(u64::from_le_bytes(
        bytes.try_into().expect("eight-byte field"),
    ))
}

fn i64_at(bytes: &[u8], offset: usize) -> Result<i64, ElfError> {
    let bytes = field(bytes, offset, 8)?;
    Ok(i64::from_le_bytes(
        bytes.try_into().expect("eight-byte field"),
    ))
}

fn usize_at(bytes: &[u8], offset: usize) -> Result<usize, ElfError> {
    usize::try_from(u64_at(bytes, offset)?)
        .map_err(|_| ElfError::Malformed("value does not fit in usize".into()))
}

fn field(bytes: &[u8], offset: usize, len: usize) -> Result<&[u8], ElfError> {
    let end = offset
        .checked_add(len)
        .ok_or_else(|| ElfError::Malformed("field offset overflow".into()))?;
    bytes
        .get(offset..end)
        .ok_or_else(|| ElfError::Malformed("field is outside the file".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_elf_input() {
        let error = LoadedLibrary::from_bytes(b"not an elf").unwrap_err();
        assert!(matches!(error, ElfError::Malformed(_)));
    }

    #[test]
    fn rejects_wrong_machine() {
        let mut header = [0u8; ELF_HEADER_LEN];
        header[..4].copy_from_slice(&ELF_MAGIC);
        header[4] = ELFCLASS64;
        header[5] = ELFDATA2LSB;
        header[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        header[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        header[54..56].copy_from_slice(&(PROGRAM_HEADER_LEN as u16).to_le_bytes());
        let error = LoadedLibrary::from_bytes(&header).unwrap_err();
        assert!(matches!(error, ElfError::Unsupported(_)));
    }

    #[test]
    fn is_supported_rejects_missing_files() {
        assert!(!is_supported(Path::new("/nonexistent/library.so")));
    }
}
