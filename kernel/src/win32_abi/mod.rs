pub mod pe_loader;
pub mod syscalls;

use pe_loader::{build_selftest_pe32plus, load_pe32_plus, SANDBOX_IMAGE_BASE};

#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
pub struct Win32AbiReport {
    pub ready: bool,
    pub relocs_applied: usize,
    pub imports_resolved: usize,
    pub bytes_written: u32,
}

/// Initialize the Win32 PE32+ subsystem and execute the embedded `skyhawk_probe.exe`
/// self-test to prove W^X mapping, `.reloc` patching, IAT resolution, and `GS_BASE` TEB/PEB.
pub fn init() -> Win32AbiReport {
    syscalls::clear_stdout_capture();

    let (raw_exe, expected_len) = build_selftest_pe32plus();
    let mut loaded = match load_pe32_plus(&raw_exe, SANDBOX_IMAGE_BASE, false) {
        Ok(img) => img,
        Err(err) => {
            crate::serial_println!("[WIN32] PE32+ loader self-test FAILED: {:?}", err);
            return Win32AbiReport::default();
        }
    };

    let relocs = loaded.relocs_applied;
    let imports = loaded.imports_resolved;
    let entry = loaded.entry_point;

    crate::serial_println!(
        "[WIN32] PE32+ mapped at 0x{:016X} (entry=0x{:016X}, {} sections, {} relocs, {} IAT imports)",
        loaded.load_base,
        entry,
        loaded.section_count,
        relocs,
        imports
    );

    let result = loaded.execute_win64_entry();
    loaded.unload();

    let captured = syscalls::take_stdout_capture();

    match result {
        Ok(written) if written as usize == expected_len && !captured.is_empty() => {
            crate::serial_println!(
                "[WIN32] Self-test PASS: .exe returned {} bytes via kernel32!WriteFile (pages cleanly unloaded)",
                written
            );
            Win32AbiReport {
                ready: true,
                relocs_applied: relocs,
                imports_resolved: imports,
                bytes_written: written,
            }
        }
        Ok(code) => {
            crate::serial_println!(
                "[WIN32] Self-test unexpected exit code: 0x{:X} (expected {})",
                code,
                expected_len
            );
            Win32AbiReport::default()
        }
        Err(err) => {
            crate::serial_println!("[WIN32] PE32+ execution error: {:?}", err);
            Win32AbiReport::default()
        }
    }
}