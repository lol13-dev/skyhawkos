use alloc::string::String;
use alloc::vec::Vec;
use core::slice;
use limine::file::File;
use spin::Mutex;

pub mod fat32;

#[derive(Clone)]
pub struct InitrdEntry {
    pub name: String,
    pub data: &'static [u8],
}

static VFS_FILES: Mutex<Vec<InitrdEntry>> = Mutex::new(Vec::new());

fn parse_octal(field: &[u8]) -> usize {
    let mut val = 0usize;
    for &b in field {
        if b == 0 || b == b' ' {
            if val > 0 {
                break;
            }
            continue;
        }
        if (b'0'..=b'7').contains(&b) {
            val = (val << 3) | ((b - b'0') as usize);
        } else {
            break;
        }
    }
    val
}

fn parse_ustar_archive(archive: &'static [u8], out: &mut Vec<InitrdEntry>) -> usize {
    let mut off = 0usize;
    let mut count = 0usize;

    while off + 512 <= archive.len() {
        let hdr = &archive[off..off + 512];

        // Two zero blocks mark end-of-archive.
        if hdr[0] == 0 {
            break;
        }
        if &hdr[257..262] != b"ustar" {
            break;
        }

        let size = parse_octal(&hdr[124..136]);
        let typeflag = hdr[156];
        let data_start = off + 512;
        let data_end = match data_start.checked_add(size) {
            Some(end) if end <= archive.len() => end,
            _ => break,
        };

        // Regular files only (typeflag '\0' or '0')
        if typeflag == 0 || typeflag == b'0' {
            let raw_name = &hdr[0..100];
            let name_len = raw_name.iter().position(|&b| b == 0).unwrap_or(100);
            if let Ok(mut name_str) = core::str::from_utf8(&raw_name[..name_len]) {
                while let Some(stripped) = name_str.strip_prefix("./") {
                    name_str = stripped;
                }
                name_str = name_str.trim_start_matches('/');
                if !name_str.is_empty() {
                    out.push(InitrdEntry {
                        name: String::from(name_str),
                        data: &archive[data_start..data_end],
                    });
                    count += 1;
                }
            }
        }

        let padded = (size + 511) & !511;
        off = match data_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }

    count
}

/// Scan Limine boot modules for a USTAR `initrd.tar` archive and mount its files read-only.
pub fn init(modules: &[&File]) -> usize {
    let mut files = VFS_FILES.lock();
    files.clear();

    let mut mounted = 0usize;
    for module in modules {
        let size = module.size() as usize;
        if size < 512 {
            continue;
        }
        // SAFETY: Limine maps boot modules into permanent HHDM memory untouched by PMM.
        let raw: &'static [u8] = unsafe { slice::from_raw_parts(module.addr(), size) };
        if &raw[257..262] == b"ustar" {
            mounted += parse_ustar_archive(raw, &mut files);
        }
    }

    crate::serial_println!(
        "[FS  ] Initrd USTAR VFS online: {} files mounted ({} Limine module(s))",
        mounted,
        modules.len()
    );
    for f in files.iter() {
        crate::serial_println!("[FS  ]   /initrd/{} ({} bytes)", f.name, f.data.len());
    }

    mounted
}

/// Return a snapshot list of `(filename, byte_len)` for `ls`.
pub fn list() -> Vec<(String, usize)> {
    VFS_FILES
        .lock()
        .iter()
        .map(|f| (f.name.clone(), f.data.len()))
        .collect()
}

/// Look up a file by name (case-insensitive fallback for `.exe` convenience).
pub fn read(name: &str) -> Option<&'static [u8]> {
    let clean = name
        .trim()
        .trim_start_matches('/')
        .trim_start_matches("initrd/");
    let guard = VFS_FILES.lock();
    if let Some(exact) = guard.iter().find(|f| f.name == clean) {
        return Some(exact.data);
    }
    guard
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(clean))
        .map(|f| f.data)
}

/// Read a file from `/disk` (FAT32) or `/initrd` (USTAR).
pub fn read_any(path: &str) -> Option<(&'static str, Vec<u8>)> {
    let trimmed = path.trim();
    if let Some(rest) = trimmed
        .strip_prefix("/disk/")
        .or_else(|| trimmed.strip_prefix("disk/"))
    {
        return fat32::read(rest).map(|b| ("/disk", b));
    }
    if let Some(rest) = trimmed
        .strip_prefix("/initrd/")
        .or_else(|| trimmed.strip_prefix("initrd/"))
    {
        return read(rest).map(|b| ("/initrd", b.to_vec()));
    }
    if let Some(bytes) = fat32::read(trimmed) {
        return Some(("/disk", bytes));
    }
    read(trimmed).map(|b| ("/initrd", b.to_vec()))
}
