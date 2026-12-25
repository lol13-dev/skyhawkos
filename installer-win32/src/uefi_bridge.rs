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

/// 64-bit FNV-1a checksum used for read-back integrity verification.
pub fn fnv1a_64(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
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
            "All A007 UEFI binaries verified (BOOTX64: {} KiB, kernel: {} KiB, initrd: {} KiB)",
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
    let preview_path = PathBuf::from(r"C:\skyhawkOS\stage-A007");
    #[cfg(not(windows))]
    let preview_path = PathBuf::from("build/stage-A007");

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

/// Copy the A007 UEFI payload to `dest_root` and verify every file via read-back FNV-1a checksum.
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
            "skyhawkOS A007 Kernel (90% Rust + 10% C++23)",
        ),
        (
            "boot/initrd.tar",
            "skyhawkOS A007 Initrd USTAR VFS (hello/sysinfo/sse_test/interact.exe)",
        ),
        ("boot/limine/limine.conf", "Limine Boot Configuration"),
    ];

    let mut manifest = String::from(
        "skyhawkOS A007 (Alpha ACPI, USB xHCI & Bare-Metal Bring-Up) — UEFI Boot-Bridge Manifest\r\n\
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

        // Read back from destination medium and confirm exact length + 64-bit FNV-1a hash
        let verify_bytes = match fs::read(&dst) {
            Ok(b) => b,
            Err(e) => {
                logs.push(format!("[FAIL ] Read-back failed for {}: {}", dst.display(), e));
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

        let src_hash = fnv1a_64(&src_bytes);
        let dst_hash = fnv1a_64(&verify_bytes);
        if src_bytes.len() != verify_bytes.len() || src_hash != dst_hash {
            logs.push(format!(
                "[FAIL ] Hash mismatch on {} (src={:016X} != dst={:016X})",
                rel, src_hash, dst_hash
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
            "[OK   ] {} ({} bytes, FNV1a={:016X})",
            rel,
            src_bytes.len(),
            dst_hash
        ));
        manifest.push_str(&format!(
            "{} | {} | {} bytes | FNV1a={:016X}\r\n",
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
         3. Select 'EFI Boot' -> Limine boots skyhawkOS A007 without touching macOS.\r\n",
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