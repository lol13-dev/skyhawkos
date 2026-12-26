pub mod pe_loader;
pub mod syscalls;

use alloc::string::String;

use crate::arch::x86_64::memory::free_frame_count;
use crate::arch::x86_64::syscall::RING3_FAULT_FLAG;
use pe_loader::{build_selftest_pe32plus, load_pe32_plus_ring3, PeLoadError, USER_PE_IMAGE_BASE};

#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
pub struct Win32AbiReport {
    pub ready: bool,
    pub ring3: bool,
    pub cr3_phys: u64,
    pub relocs_applied: usize,
    pub imports_resolved: usize,
    pub bytes_written: u32,
    pub leaked_frames: isize,
}

#[allow(dead_code)]
pub struct RunExeOutcome {
    pub cr3_phys: u64,
    pub load_base: u64,
    pub entry_point: u64,
    pub section_count: usize,
    pub relocs_applied: usize,
    pub imports_resolved: usize,
    pub exit_code: u64,
    pub fault_vector: Option<u64>,
    pub leaked_frames: isize,
    pub stdout: String,
}

/// Load and execute a PE32+ `.exe` byte slice inside an isolated Ring-3 private CR3.
pub fn run_pe32_plus(name: &str, raw_pe: &[u8]) -> Result<RunExeOutcome, PeLoadError> {
    syscalls::clear_stdout_capture();
    syscalls::reset_process_valloc();

    let free_before = free_frame_count();
    let mut loaded = load_pe32_plus_ring3(raw_pe, USER_PE_IMAGE_BASE)?;

    let cr3_phys = loaded.cr3_phys;
    let load_base = loaded.load_base;
    let entry_point = loaded.entry_point;
    let section_count = loaded.section_count;
    let relocs_applied = loaded.relocs_applied;
    let imports_resolved = loaded.imports_resolved;

    crate::serial_println!(
        "[WIN32] Exec '{}' at 0x{:016X} (CR3=0x{:012X}, entry=0x{:016X}, {} sections, {} relocs, {} SYSCALL IAT thunks)",
        name, load_base, cr3_phys, entry_point, section_count, relocs_applied, imports_resolved
    );

    let result = loaded.execute_ring3();
    loaded.unload();

    let free_after = free_frame_count();
    let leaked_frames = (free_before as isize) - (free_after as isize);
    let stdout = syscalls::take_stdout_capture();
    let raw_exit = result?;
    let fault_vector = if (raw_exit & RING3_FAULT_FLAG) != 0 {
        Some(raw_exit & 0xFF)
    } else {
        None
    };

    Ok(RunExeOutcome {
        cr3_phys,
        load_base,
        entry_point,
        section_count,
        relocs_applied,
        imports_resolved,
        exit_code: raw_exit,
        fault_vector,
        leaked_frames,
        stdout,
    })
}

/// Initialize the Win32 PE32+ subsystem and execute the embedded `skyhawk_probe.exe`
/// self-test to prove W^X mapping, `.reloc` patching, IAT resolution, and `GS_BASE` TEB/PEB.
pub fn init() -> Win32AbiReport {
    syscalls::reset_process_valloc();
    syscalls::clear_stdout_capture();

    let free_before = free_frame_count();
    let (raw_exe, expected_len) = build_selftest_pe32plus();
    let mut loaded = match load_pe32_plus_ring3(&raw_exe, USER_PE_IMAGE_BASE) {
        Ok(img) => img,
        Err(err) => {
            crate::serial_println!("[WIN32] Ring-3 PE32+ loader FAILED: {:?}", err);
            return Win32AbiReport::default();
        }
    };

    let cr3_phys = loaded.cr3_phys;
    let relocs = loaded.relocs_applied;
    let imports = loaded.imports_resolved;
    let entry = loaded.entry_point;

    crate::serial_println!(
        "[WIN32] Ring-3 PE32+ mapped at 0x{:016X} (CR3=0x{:012X}, entry=0x{:016X}, {} sections, {} relocs, {} SYSCALL IAT thunks)",
        loaded.load_base,
        cr3_phys,
        entry,
        loaded.section_count,
        relocs,
        imports
    );

    let result = loaded.execute_ring3();
    loaded.unload();

    let free_after = free_frame_count();
    let leaked_frames = (free_before as isize) - (free_after as isize);
    let captured = syscalls::take_stdout_capture();

    match result {
        Ok(raw_exit) if (raw_exit & RING3_FAULT_FLAG) != 0 => {
            crate::serial_println!(
                "[WIN32] Ring-3 PE32+ trapped fault vector {} (CR3=0x{:012X}, leaked={} frames)",
                raw_exit & 0xFF,
                cr3_phys,
                leaked_frames
            );
            Win32AbiReport::default()
        }
        Ok(written)
            if written as usize == expected_len && !captured.is_empty() && leaked_frames == 0 =>
        {
            crate::serial_println!(
                "[WIN32] Ring-3 self-test PASS: .exe ran at CPL=3 CR3=0x{:012X}, returned {} bytes via SYSCALL WriteFile (leaked={} frames)",
                cr3_phys,
                written,
                leaked_frames
            );
            Win32AbiReport {
                ready: true,
                ring3: true,
                cr3_phys,
                relocs_applied: relocs,
                imports_resolved: imports,
                bytes_written: written as u32,
                leaked_frames,
            }
        }
        Ok(code) => {
            crate::serial_println!(
                "[WIN32] Ring-3 self-test unexpected exit=0x{:X} (expected {}, leaked={})",
                code,
                expected_len,
                leaked_frames
            );
            Win32AbiReport::default()
        }
        Err(err) => {
            crate::serial_println!("[WIN32] Ring-3 PE32+ execution error: {:?}", err);
            Win32AbiReport::default()
        }
    }
}
