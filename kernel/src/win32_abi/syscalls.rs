use alloc::string::String;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use crate::arch::x86_64::memory::{
    alloc_zeroed_frame, free_frame, map_page, unmap_page, PageFlags, PAGE_SIZE,
};
use crate::arch::x86_64::security::{copy_from_user, copy_to_user};

// Standard Win32 console handle constants
pub const STD_INPUT_HANDLE: i32 = -10;
pub const STD_OUTPUT_HANDLE: i32 = -11;
pub const STD_ERROR_HANDLE: i32 = -12;

pub const HANDLE_STDIN: u64 = 0x0000_0000_0000_1000;
pub const HANDLE_STDOUT: u64 = 0x0000_0000_0000_1001;
pub const HANDLE_STDERR: u64 = 0x0000_0000_0000_1002;
pub const INVALID_HANDLE_VALUE: u64 = u64::MAX;

// skyhawkOS Ring-3 Win32 SYSCALL ABI numbers
pub const SYS_WIN32_GET_STD_HANDLE: u32 = 100;
pub const SYS_WIN32_WRITE_FILE: u32 = 101;
pub const SYS_WIN32_GET_PID: u32 = 102;
pub const SYS_WIN32_GET_TID: u32 = 103;
pub const SYS_WIN32_GET_LAST_ERROR: u32 = 104;
pub const SYS_WIN32_SET_LAST_ERROR: u32 = 105;
pub const SYS_WIN32_EXIT_PROCESS: u32 = 106;
pub const SYS_WIN32_GET_PROC_HEAP: u32 = 107;
pub const SYS_WIN32_GET_TICK_COUNT64: u32 = 108;
pub const SYS_WIN32_VIRTUAL_ALLOC: u32 = 109;

const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;

/// Per-process lower-half region for Ring-3 `VirtualAlloc`.
const USER_VALLOC_BASE: u64 = 0x0000_0080_1000_0000;
const USER_VALLOC_LIMIT: u64 = 0x0000_0080_2000_0000;
const MAX_SINGLE_VALLOC: usize = 4 * 1024 * 1024;

const PROCESS_HEAP_HANDLE: u64 = 0x0000_0000_534B_4850; // "SKHP"

static LAST_ERROR: AtomicU32 = AtomicU32::new(0);
static LAST_EXIT_CODE: AtomicU32 = AtomicU32::new(0);
static STDOUT_CAPTURE: Mutex<String> = Mutex::new(String::new());
static NEXT_USER_VALLOC: AtomicU64 = AtomicU64::new(USER_VALLOC_BASE);

pub fn reset_process_valloc() {
    NEXT_USER_VALLOC.store(USER_VALLOC_BASE, Ordering::Release);
}

pub fn clear_stdout_capture() {
    STDOUT_CAPTURE.lock().clear();
}

pub fn take_stdout_capture() -> String {
    let mut guard = STDOUT_CAPTURE.lock();
    let out = guard.clone();
    guard.clear();
    out
}

// ============================================================================
// Core kernel32.dll Handlers (Invoked Exclusively via Ring-3 SYSCALL Dispatch)
// ============================================================================

pub extern "win64" fn win32_get_std_handle(std_handle: i32) -> u64 {
    match std_handle {
        STD_INPUT_HANDLE => HANDLE_STDIN,
        STD_OUTPUT_HANDLE => HANDLE_STDOUT,
        STD_ERROR_HANDLE => HANDLE_STDERR,
        _ => {
            LAST_ERROR.store(6, Ordering::Relaxed); // ERROR_INVALID_HANDLE
            INVALID_HANDLE_VALUE
        }
    }
}

pub extern "win64" fn win32_get_current_process_id() -> u32 {
    1001
}

pub extern "win64" fn win32_get_current_thread_id() -> u32 {
    1
}

pub extern "win64" fn win32_get_last_error() -> u32 {
    LAST_ERROR.load(Ordering::Relaxed)
}

pub extern "win64" fn win32_set_last_error(code: u32) {
    LAST_ERROR.store(code, Ordering::Relaxed);
}

pub extern "win64" fn win32_exit_process(exit_code: u32) {
    LAST_EXIT_CODE.store(exit_code, Ordering::Release);
    crate::serial_println!("[WIN32] ExitProcess({}) invoked", exit_code);
}

pub extern "win64" fn win32_get_process_heap() -> u64 {
    PROCESS_HEAP_HANDLE
}

/// Ring-3-safe `KERNEL32.dll!WriteFile` handler invoked from `SYSCALL` dispatch.
/// Validates both user-space buffer (`copy_from_user`) and `bytes_written_out` (`copy_to_user`).
pub fn syscall_write_file(
    handle: u64,
    user_buf: u64,
    bytes_to_write: u32,
    user_written_out: u64,
    _user_overlapped: u64,
) -> i32 {
    if user_buf == 0 || (handle != HANDLE_STDOUT && handle != HANDLE_STDERR) {
        LAST_ERROR.store(6, Ordering::Relaxed); // ERROR_INVALID_HANDLE
        return 0;
    }

    let total = (bytes_to_write as usize).min(4096);
    let mut done = 0usize;
    let mut kbuf = [0u8; 256];

    while done < total {
        let chunk = (total - done).min(kbuf.len());
        let src_va = match user_buf.checked_add(done as u64) {
            Some(v) => v,
            None => {
                LAST_ERROR.store(998, Ordering::Relaxed); // ERROR_NOACCESS
                return 0;
            }
        };

        if copy_from_user(src_va, &mut kbuf[..chunk]).is_err() {
            crate::serial_println!(
                "[SEC ] Win32 WriteFile rejected invalid user ptr 0x{:016X} (len={})",
                src_va,
                chunk
            );
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }

        if let Ok(text) = core::str::from_utf8(&kbuf[..chunk]) {
            crate::serial_print!("[EXE ] {}", text);
            let mut cap = STDOUT_CAPTURE.lock();
            if cap.len() + text.len() <= 512 {
                cap.push_str(text);
            }
        } else {
            crate::serial_println!("[EXE ] <binary write: {} bytes>", chunk);
        }

        done += chunk;
    }

    if user_written_out != 0 {
        let written_bytes = (done as u32).to_le_bytes();
        if copy_to_user(user_written_out, &written_bytes).is_err() {
            crate::serial_println!(
                "[SEC ] Win32 WriteFile rejected invalid lpNumberOfBytesWritten ptr 0x{:016X}",
                user_written_out
            );
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
    }

    LAST_ERROR.store(0, Ordering::Relaxed);
    1 // TRUE
}

/// Ring-3 `KERNEL32.dll!GetTickCount64` returns milliseconds since boot.
pub fn syscall_get_tick_count64() -> u64 {
    crate::arch::x86_64::pic::ticks().saturating_mul(10)
}

/// Ring-3 `KERNEL32.dll!VirtualAlloc` maps strict-W^X pages in the active private CR3.
pub fn syscall_virtual_alloc(
    _requested_addr: u64,
    size: usize,
    _alloc_type: u32,
    protect: u32,
) -> u64 {
    if size == 0 || size > MAX_SINGLE_VALLOC {
        LAST_ERROR.store(87, Ordering::Relaxed);
        return 0;
    }

    let flags = match protect {
        PAGE_READONLY => PageFlags::PRESENT | PageFlags::USER | PageFlags::NO_EXECUTE,
        PAGE_READWRITE => {
            PageFlags::PRESENT | PageFlags::USER | PageFlags::WRITABLE | PageFlags::NO_EXECUTE
        }
        _ => {
            LAST_ERROR.store(5, Ordering::Relaxed);
            return 0;
        }
    };

    let pages = (size + PAGE_SIZE - 1) / PAGE_SIZE;
    let total_bytes = (pages * PAGE_SIZE) as u64;
    let base = NEXT_USER_VALLOC.fetch_add(total_bytes, Ordering::SeqCst);

    if base.checked_add(total_bytes).map_or(true, |end| end > USER_VALLOC_LIMIT) {
        LAST_ERROR.store(8, Ordering::Relaxed);
        return 0;
    }

    for i in 0..pages {
        let virt = base + (i * PAGE_SIZE) as u64;
        let Some(phys) = alloc_zeroed_frame() else {
            for undo in 0..i {
                if let Ok(p) = unmap_page(base + (undo * PAGE_SIZE) as u64) {
                    free_frame(p);
                }
            }
            LAST_ERROR.store(8, Ordering::Relaxed);
            return 0;
        };
        if map_page(virt, phys, flags).is_err() {
            free_frame(phys);
            for undo in 0..i {
                if let Ok(p) = unmap_page(base + (undo * PAGE_SIZE) as u64) {
                    free_frame(p);
                }
            }
            LAST_ERROR.store(8, Ordering::Relaxed);
            return 0;
        }
    }

    LAST_ERROR.store(0, Ordering::Relaxed);
    base
}

/// Resolve a `KERNEL32.dll` import into `(syscall_number, win64_arg_count)` so the PE32+
/// loader emits a Ring-3 `SYSCALL` thunk instead of patching a Ring-0 address into the IAT.
pub fn resolve_import_syscall(dll_name: &str, symbol_name: &str) -> Option<(u32, usize)> {
    if !dll_name.eq_ignore_ascii_case("kernel32.dll") {
        return None;
    }

    match symbol_name {
        "GetStdHandle" => Some((SYS_WIN32_GET_STD_HANDLE, 1)),
        "WriteFile" => Some((SYS_WIN32_WRITE_FILE, 5)),
        "GetCurrentProcessId" => Some((SYS_WIN32_GET_PID, 0)),
        "GetCurrentThreadId" => Some((SYS_WIN32_GET_TID, 0)),
        "GetLastError" => Some((SYS_WIN32_GET_LAST_ERROR, 0)),
        "SetLastError" => Some((SYS_WIN32_SET_LAST_ERROR, 1)),
        "ExitProcess" => Some((SYS_WIN32_EXIT_PROCESS, 1)),
        "GetProcessHeap" => Some((SYS_WIN32_GET_PROC_HEAP, 0)),
        "GetTickCount64" => Some((SYS_WIN32_GET_TICK_COUNT64, 0)),
        "VirtualAlloc" => Some((SYS_WIN32_VIRTUAL_ALLOC, 4)),
        _ => None,
    }
}
