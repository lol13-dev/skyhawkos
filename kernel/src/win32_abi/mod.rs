pub mod pe_loader;
pub mod syscalls;

use crate::arch::x86_64::memory::free_frame_count;
use crate::arch::x86_64::syscall::RING3_FAULT_FLAG;
use pe_loader::{build_selftest_pe32plus, load_pe32_plus_ring3, USER_PE_IMAGE_BASE};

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

/// Initialize the Win32 PE32+ subsystem and execute the embedded `skyhawk_probe.exe`
/// self-test to prove W^X mapping, `.reloc` patching, IAT resolution, and `GS_BASE` TEB/PEB.
pub fn init() -> Win32AbiReport {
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