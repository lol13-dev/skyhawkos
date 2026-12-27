use std::fs;
use std::path::{Path, PathBuf};

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(root_path_name: *const u16) -> u32;
}

#[cfg(windows)]
const DRIVE_REMOVABLE: u32 = 2;

#[derive(Clone, Debug)]
pub struct PayloadCheck {
    pub root: PathBuf,
    pub bootx64_ok: bool,
    pub kernel_ok: bool,
    pub initrd_ok: bool,
    pub config_ok: bool,
    pub bootx64_bytes: u64,
    pub kernel_bytes: u64,
    pub initrd_bytes: u64,
    pub summary: String,
}

impl PayloadCheck {
    pub fn all_ok(&self) -> bool {
        self.bootx64_ok && self.kernel_ok && self.initrd_ok && self.config_ok
    }
}

#[derive(Clone, Debug)]
pub struct DriveTarget {
    pub label: String,
    pub root_path: PathBuf,
    pub is_removable: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StageOutcome {
    pub finished: bool,
    pub success: bool,
    pub target_root: PathBuf,
    pub files_written: usize,
    pub total_bytes: u64,
    pub logs: Vec<String>,
}

/// Compute the FIPS 180-4 SHA-256 digest and return it as 64 uppercase hex digits.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    // Step 1: append the SHA-256 marker, zero-pad to 56 mod 64, then append input length.
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        // Step 2: decode each 512-bit block and expand its 16 words into the 64-word schedule.
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        // Step 3: run 64 compression rounds, then add the working state back into the digest.
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    // Step 4: serialize the eight state words as uppercase hexadecimal.
    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(hex, "{:08X}", word);
    }
    hex
}

/// Locate the staged `payload/` folder next to `skyhawk-setup.exe` (or fallback to `build/iso_root`).
pub fn detect_payload_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("payload");
            if beside.exists() {
                return beside;
            }
            let parent_iso = dir.join("..").join("iso_root");
            if parent_iso.exists() {
                return parent_iso;
            }
        }
    }

    let local_iso = PathBuf::from("build").join("iso_root");
    if local_iso.exists() {
        return local_iso;
    }

    PathBuf::from("payload")
}

/// Validate the UEFI bootloader, kernel, USTAR initrd, and Limine configuration.
pub fn validate_payload(root: &Path) -> PayloadCheck {
    let bootx64_path = root.join("EFI").join("BOOT").join("BOOTX64.EFI");
    let kernel_path = root.join("boot").join("skyhawk-kernel");
    let initrd_path = root.join("boot").join("initrd.tar");
    let config_path = root.join("boot").join("limine").join("limine.conf");

    let (bootx64_ok, bootx64_bytes) = match fs::read(&bootx64_path) {
        Ok(data) => (data.len() >= 2 && &data[0..2] == b"MZ", data.len() as u64),
        Err(_) => (false, 0),
    };

    let (kernel_ok, kernel_bytes) = match fs::read(&kernel_path) {
        Ok(data) => (
            data.len() >= 4 && &data[0..4] == b"\x7FELF",
            data.len() as u64,
        ),
        Err(_) => (false, 0),
    };

    let (initrd_ok, initrd_bytes) = match fs::read(&initrd_path) {
        Ok(data) => (
            data.len() >= 512 && &data[257..262] == b"ustar",
            data.len() as u64,
        ),
        Err(_) => (false, 0),
    };

    let config_ok = match fs::read_to_string(&config_path) {
        Ok(text) => text.contains("skyhawk-kernel"),
        Err(_) => false,
    };

    let summary = if bootx64_ok && kernel_ok && initrd_ok && config_ok {
        format!(
            "All B001 UEFI binaries verified (BOOTX64: {} KiB, kernel: {} KiB, initrd: {} KiB)",
            bootx64_bytes / 1024,
            kernel_bytes / 1024,
            initrd_bytes / 1024
        )
    } else {
        "Missing or invalid payload files. Run `make installer` in WSL first.".to_string()
    };

    PayloadCheck {
        root: root.to_path_buf(),
        bootx64_ok,
        kernel_ok,
        initrd_ok,
        config_ok,
        bootx64_bytes,
        kernel_bytes,
        initrd_bytes,
        summary,
    }
}

/// Enumerate safe staging targets: a local dry-run folder plus verified Windows `DRIVE_REMOVABLE` USBs.
pub fn scan_targets() -> Vec<DriveTarget> {
    let mut targets = Vec::new();

    #[cfg(windows)]
    let preview_path = PathBuf::from(r"C:\skyhawkOS\stage-B001");
    #[cfg(not(windows))]
    let preview_path = PathBuf::from("build/stage-B001");

    targets.push(DriveTarget {
        label: format!(
            "Local Dry-Run Preview  ({})  [100% Safe Test]",
            preview_path.display()
        ),
        root_path: preview_path,
        is_removable: false,
    });

    #[cfg(windows)]
    {
        // SAFETY: Win32 GetLogicalDrives / GetDriveTypeW are read-only kernel32 queries.
        let mask = unsafe { GetLogicalDrives() };
        for bit in 0..26u32 {
            if (mask & (1 << bit)) == 0 {
                continue;
            }
            let letter = (b'A' + bit as u8) as char;
            let root_str = format!("{}:\\", letter);
            let mut wide: Vec<u16> = root_str.encode_utf16().collect();
            wide.push(0);

            let dtype = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if dtype == DRIVE_REMOVABLE {
                targets.push(DriveTarget {
                    label: format!(
                        "Removable USB Drive  ({})  [FAT32 UEFI ESP Target]",
                        root_str
                    ),
                    root_path: PathBuf::from(root_str),
                    is_removable: true,
                });
            }
        }
    }

    targets
}

/// Copy the B001 UEFI payload to `dest_root` and verify every file via read-back FNV-1a checksum.
pub fn stage_uefi_payload(
    payload_root: &Path,
    dest_root: &Path,
    is_removable: bool,
) -> StageOutcome {
    let mut logs = Vec::new();
    let mut files_written = 0usize;
    let mut total_bytes = 0u64;

    // Hard safety barrier: never write directly to Windows system root C:\
    let norm = dest_root.to_string_lossy().to_ascii_uppercase();
    if norm == r"C:\" || norm == "C:" {
        logs.push("[BLOCK] Refusing to stage directly to system drive C:\\.".to_string());
        return StageOutcome {
            finished: true,
            success: false,
            target_root: dest_root.to_path_buf(),
            files_written: 0,
            total_bytes: 0,
            logs,
        };
    }

    let mode = if is_removable {
        "REMOVABLE USB (UEFI ESP)"
    } else {
        "LOCAL DRY-RUN PREVIEW"
    };
    logs.push(format!("[INIT ] Mode   : {}", mode));
    logs.push(format!("[INIT ] Source : {}", payload_root.display()));
    logs.push(format!("[INIT ] Target : {}", dest_root.display()));

    let files: [(&str, &str); 4] = [
        ("EFI/BOOT/BOOTX64.EFI", "Limine x86_64 UEFI Bootloader"),
        (
            "boot/skyhawk-kernel",
            "skyhawkOS B001 Kernel (90% Rust + 10% C++23)",
        ),
        (
            "boot/initrd.tar",
            "skyhawkOS B001 Initrd USTAR VFS (6 files incl. filetest.exe)",
        ),
        ("boot/limine/limine.conf", "Limine Boot Configuration"),
    ];

    let mut manifest = String::from(
        "skyhawkOS B001 (Beta 1 — SHA-256 Verified) — UEFI Boot-Bridge Manifest\r\n\
         ==============================================================\r\n",
    );

    for (rel, desc) in files {
        let src = payload_root.join(rel);
        let dst = dest_root.join(rel);

        let src_bytes = match fs::read(&src) {
            Ok(b) => b,
            Err(e) => {
                logs.push(format!("[FAIL ] Could not read {}: {}", src.display(), e));
                return StageOutcome {
                    finished: true,
                    success: false,
                    target_root: dest_root.to_path_buf(),
                    files_written,
                    total_bytes,
                    logs,
                };
            }
        };

        if let Some(parent) = dst.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                logs.push(format!(
                    "[FAIL ] Could not create folder {}: {}",
                    parent.display(),
                    e
                ));
                return StageOutcome {
                    finished: true,
                    success: false,
                    target_root: dest_root.to_path_buf(),
                    files_written,
                    total_bytes,
                    logs,
                };
            }
        }

        if let Err(e) = fs::write(&dst, &src_bytes) {
            logs.push(format!("[FAIL ] Write failed for {}: {}", dst.display(), e));
            return StageOutcome {
                finished: true,
                success: false,
                target_root: dest_root.to_path_buf(),
                files_written,
                total_bytes,
                logs,
            };
        }

        // Read back from the destination and hash both copies to verify exact staged bytes.
        let verify_bytes = match fs::read(&dst) {
            Ok(b) => b,
            Err(e) => {
                logs.push(format!(
                    "[FAIL ] Read-back failed for {}: {}",
                    dst.display(),
                    e
                ));
                return StageOutcome {
                    finished: true,
                    success: false,
                    target_root: dest_root.to_path_buf(),
                    files_written,
                    total_bytes,
                    logs,
                };
            }
        };

        let src_hash = sha256_hex(&src_bytes);
        let dst_hash = sha256_hex(&verify_bytes);
        if src_bytes.len() != verify_bytes.len() || src_hash != dst_hash {
            logs.push(format!(
                "[FAIL ] SHA-256 mismatch on {} (src={} != dst={})",
                rel,
                &src_hash[..16],
                &dst_hash[..16]
            ));
            return StageOutcome {
                finished: true,
                success: false,
                target_root: dest_root.to_path_buf(),
                files_written,
                total_bytes,
                logs,
            };
        }

        files_written += 1;
        total_bytes += src_bytes.len() as u64;
        logs.push(format!(
            "[OK   ] {} ({} bytes, SHA256={}...)",
            rel,
            src_bytes.len(),
            &dst_hash[..16]
        ));
        manifest.push_str(&format!(
            "{} | {} | {} bytes | SHA256={}\r\n",
            rel,
            desc,
            src_bytes.len(),
            dst_hash
        ));
    }

    manifest.push_str(
        "\r\nIntel MacBook Pro (A1707) Bare-Metal Boot Steps:\r\n\
         1. Safely eject the FAT32 USB drive.\r\n\
         2. Plug into the MacBook Pro and power on while holding Option (Alt).\r\n\
         3. Select 'EFI Boot' -> Limine boots skyhawkOS B001 without touching macOS.\r\n",
    );

    let manifest_path = dest_root.join("skyhawk-manifest.txt");
    match fs::write(&manifest_path, manifest.as_bytes()) {
        Ok(()) => logs.push(format!("[OK   ] Wrote {}", manifest_path.display())),
        Err(e) => logs.push(format!("[WARN ] Manifest skipped: {}", e)),
    }

    logs.push(format!(
        "[DONE ] Staged & verified {} UEFI files ({} KiB total).",
        files_written,
        total_bytes / 1024
    ));

    StageOutcome {
        finished: true,
        success: true,
        target_root: dest_root.to_path_buf(),
        files_written,
        total_bytes,
        logs,
    }
}

#[cfg(test)]
mod sha256_tests {
    use super::sha256_hex;

    #[test]
    fn matches_standard_sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
    }
}
