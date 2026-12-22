use alloc::alloc::{alloc, alloc_zeroed, dealloc};
use alloc::collections::BTreeMap;
use alloc::string::String;
use core::alloc::Layout;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use crate::arch::x86_64::memory::{alloc_zeroed_frame, map_page, PageFlags, PAGE_SIZE};

// Standard Win32 console handle constants
pub const STD_INPUT_HANDLE: i32 = -10;
pub const STD_OUTPUT_HANDLE: i32 = -11;
pub const STD_ERROR_HANDLE: i32 = -12;

pub const HANDLE_STDIN: u64 = 0x0000_0000_0000_1000;
pub const HANDLE_STDOUT: u64 = 0x0000_0000_0000_1001;
pub const HANDLE_STDERR: u64 = 0x0000_0000_0000_1002;
pub const INVALID_HANDLE_VALUE: u64 = u64::MAX;

const PROCESS_HEAP_HANDLE: u64 = 0x0000_0000_534B_4850; // "SKHP"
const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_READONLY: u32 = 0x02;

/// Higher-half region reserved for Win32 `VirtualAlloc` allocations (PML4 index 336).
const WIN32_VALLOC_BASE: u64 = 0xFFFF_A800_0000_0000;

static LAST_ERROR: AtomicU32 = AtomicU32::new(0);
static LAST_EXIT_CODE: AtomicU32 = AtomicU32::new(0);
static NEXT_VALLOC_ADDR: AtomicU64 = AtomicU64::new(WIN32_VALLOC_BASE);

static HEAP_TRACKER: Mutex<BTreeMap<usize, Layout>> = Mutex::new(BTreeMap::new());
static STDOUT_CAPTURE: Mutex<String> = Mutex::new(String::new());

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
// Core kernel32.dll & ntdll.dll Microsoft x64 (`extern "win64"`) Shims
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

pub extern "win64" fn win32_write_file(
    handle: u64,
    buffer: *const u8,
    bytes_to_write: u32,
    bytes_written_out: *mut u32,
    _overlapped: *mut u8,
) -> i32 {
    if buffer.is_null() || (handle != HANDLE_STDOUT && handle != HANDLE_STDERR) {
        LAST_ERROR.store(6, Ordering::Relaxed);
        return 0;
    }

    let len = bytes_to_write as usize;
    // SAFETY: Caller passes a valid readable buffer of `bytes_to_write` bytes under Win32 ABI.
    let data = unsafe { slice::from_raw_parts(buffer, len) };

    if let Ok(text) = core::str::from_utf8(data) {
        crate::serial_print!("[EXE ] {}", text);
        let mut cap = STDOUT_CAPTURE.lock();
        if cap.len() + text.len() <= 512 {
            cap.push_str(text);
        }
    } else {
        crate::serial_println!("[EXE ] <binary write: {} bytes>", len);
    }

    if !bytes_written_out.is_null() {
        // SAFETY: Caller provided a writable DWORD pointer for `lpNumberOfBytesWritten`.
        unsafe {
            *bytes_written_out = bytes_to_write;
        }
    }

    LAST_ERROR.store(0, Ordering::Relaxed);
    1 // TRUE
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

pub extern "win64" fn win32_heap_alloc(heap: u64, flags: u32, size: usize) -> *mut u8 {
    if heap != PROCESS_HEAP_HANDLE || size == 0 {
        LAST_ERROR.store(87, Ordering::Relaxed); // ERROR_INVALID_PARAMETER
        return ptr::null_mut();
    }

    let layout = match Layout::from_size_align(size, 16) {
        Ok(l) => l,
        Err(_) => return ptr::null_mut(),
    };

    // SAFETY: `layout` has non-zero size and 16-byte alignment required by Win64 HeapAlloc.
    let ptr = unsafe {
        if (flags & HEAP_ZERO_MEMORY) != 0 {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };

    if ptr.is_null() {
        LAST_ERROR.store(8, Ordering::Relaxed); // ERROR_NOT_ENOUGH_MEMORY
        return ptr::null_mut();
    }

    HEAP_TRACKER.lock().insert(ptr as usize, layout);
    ptr
}

pub extern "win64" fn win32_heap_free(heap: u64, _flags: u32, mem: *mut u8) -> i32 {
    if heap != PROCESS_HEAP_HANDLE || mem.is_null() {
        return 0;
    }

    let layout = match HEAP_TRACKER.lock().remove(&(mem as usize)) {
        Some(l) => l,
        None => {
            LAST_ERROR.store(87, Ordering::Relaxed);
            return 0;
        }
    };

    // SAFETY: Pointer and layout were recorded by `win32_heap_alloc`.
    unsafe {
        dealloc(mem, layout);
    }
    1
}

pub extern "win64" fn win32_virtual_alloc(
    _requested_addr: u64,
    size: usize,
    _alloc_type: u32,
    protect: u32,
) -> *mut u8 {
    if size == 0 {
        return ptr::null_mut();
    }

    let pages = (size + PAGE_SIZE - 1) / PAGE_SIZE;
    let total_bytes = (pages * PAGE_SIZE) as u64;
    let base = NEXT_VALLOC_ADDR.fetch_add(total_bytes, Ordering::SeqCst);

    let mut flags = PageFlags::PRESENT;
    if protect != PAGE_READONLY && protect != PAGE_EXECUTE_READ {
        flags |= PageFlags::WRITABLE;
    }
    if protect != PAGE_EXECUTE_READ && protect != PAGE_EXECUTE_READWRITE {
        flags |= PageFlags::NO_EXECUTE;
    }

    for i in 0..pages {
        let Some(phys) = alloc_zeroed_frame() else {
            LAST_ERROR.store(8, Ordering::Relaxed);
            return ptr::null_mut();
        };
        if map_page(base + (i * PAGE_SIZE) as u64, phys, flags).is_err() {
            LAST_ERROR.store(8, Ordering::Relaxed);
            return ptr::null_mut();
        }
    }

    base as *mut u8
}

pub extern "win64" fn ntdll_rtl_zero_memory(dst: *mut u8, len: usize) {
    if !dst.is_null() && len > 0 {
        // SAFETY: Caller supplies a valid writable destination region.
        unsafe {
            ptr::write_bytes(dst, 0, len);
        }
    }
}

/// Resolve a `KERNEL32.dll` / `NTDLL.dll` import by DLL + symbol name into a Win64 ABI address.
pub fn resolve_import(dll_name: &str, symbol_name: &str) -> Option<u64> {
    if dll_name.eq_ignore_ascii_case("kernel32.dll") {
        let addr = match symbol_name {
            "GetStdHandle" => win32_get_std_handle as *const () as usize as u64,
            "WriteFile" => win32_write_file as *const () as usize as u64,
            "GetCurrentProcessId" => win32_get_current_process_id as *const () as usize as u64,
            "GetCurrentThreadId" => win32_get_current_thread_id as *const () as usize as u64,
            "GetLastError" => win32_get_last_error as *const () as usize as u64,
            "SetLastError" => win32_set_last_error as *const () as usize as u64,
            "ExitProcess" => win32_exit_process as *const () as usize as u64,
            "GetProcessHeap" => win32_get_process_heap as *const () as usize as u64,
            "HeapAlloc" => win32_heap_alloc as *const () as usize as u64,
            "HeapFree" => win32_heap_free as *const () as usize as u64,
            "VirtualAlloc" => win32_virtual_alloc as *const () as usize as u64,
            _ => return None,
        };
        return Some(addr);
    }

    if dll_name.eq_ignore_ascii_case("ntdll.dll") {
        let addr = match symbol_name {
            "RtlZeroMemory" => ntdll_rtl_zero_memory as *const () as usize as u64,
            _ => return None,
        };
        return Some(addr);
    }

    None
}