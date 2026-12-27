use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use crate::arch::x86_64::memory::{
    alloc_zeroed_frame, free_frame, map_page, unmap_page, PageFlags, PAGE_SIZE,
};
use crate::arch::x86_64::sched;
use crate::arch::x86_64::security::{copy_from_user, copy_to_user};
use crate::drivers::keyboard::{self, KeyEvent};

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
pub const SYS_WIN32_VIRTUAL_FREE: u32 = 110;
pub const SYS_WIN32_HEAP_ALLOC: u32 = 111;
pub const SYS_WIN32_HEAP_FREE: u32 = 112;
pub const SYS_WIN32_READ_FILE: u32 = 113;
pub const SYS_WIN32_CREATE_FILE_A: u32 = 114;
pub const SYS_WIN32_CLOSE_HANDLE: u32 = 115;
pub const SYS_WIN32_GET_FILE_SIZE: u32 = 116;

const HANDLE_FILE_BASE: u64 = 0x0000_0000_0000_2000;
const MAX_OPEN_FILES: usize = 16;

const GENERIC_WRITE: u32 = 0x4000_0000;
const CREATE_NEW: u32 = 1;
const CREATE_ALWAYS: u32 = 2;
const OPEN_EXISTING: u32 = 3;
const OPEN_ALWAYS: u32 = 4;
const TRUNCATE_EXISTING: u32 = 5;

struct OpenFile {
    handle: u64,
    name: String,
    writable: bool,
    dirty: bool,
    data: Vec<u8>,
    pos: usize,
}

static OPEN_FILES: Mutex<Vec<OpenFile>> = Mutex::new(Vec::new());
static NEXT_FILE_HANDLE: AtomicU64 = AtomicU64::new(HANDLE_FILE_BASE);

const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const MEM_DECOMMIT: u32 = 0x0000_4000;
const MEM_RELEASE: u32 = 0x0000_8000;
const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;

/// Per-process lower-half region for Ring-3 `VirtualAlloc`.
const USER_VALLOC_BASE: u64 = 0x0000_0080_1000_0000;
const USER_VALLOC_LIMIT: u64 = 0x0000_0080_2000_0000;
const MAX_SINGLE_VALLOC: usize = 4 * 1024 * 1024;

const USER_HEAP_BASE: u64 = 0x0000_0080_3000_0000;
const USER_HEAP_LIMIT: u64 = 0x0000_0080_3010_0000;
const MAX_SINGLE_HEAP_ALLOC: usize = 512 * 1024;

struct HeapBlock {
    addr: u64,
    size: usize,
    free: bool,
}

struct UserHeap {
    mapped_end: u64,
    bump_end: u64,
    blocks: Vec<HeapBlock>,
}

impl UserHeap {
    const fn new() -> Self {
        Self {
            mapped_end: USER_HEAP_BASE,
            bump_end: USER_HEAP_BASE,
            blocks: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.mapped_end = USER_HEAP_BASE;
        self.bump_end = USER_HEAP_BASE;
        self.blocks.clear();
    }
}

struct LiveConsole {
    ctx: *mut (),
    print_fn: fn(*mut (), &str),
    bs_fn: fn(*mut ()),
}

unsafe impl Send for LiveConsole {}

const PROCESS_HEAP_HANDLE: u64 = 0x0000_0000_534B_4850; // "SKHP"

static LAST_ERROR: AtomicU32 = AtomicU32::new(0);
static LAST_EXIT_CODE: AtomicU32 = AtomicU32::new(0);
static STDOUT_CAPTURE: Mutex<String> = Mutex::new(String::new());
static NEXT_USER_VALLOC: AtomicU64 = AtomicU64::new(USER_VALLOC_BASE);
static USER_VALLOC_REGIONS: Mutex<BTreeMap<u64, usize>> = Mutex::new(BTreeMap::new());
static USER_HEAP: Mutex<UserHeap> = Mutex::new(UserHeap::new());
static LIVE_CONSOLE: Mutex<Option<LiveConsole>> = Mutex::new(None);

pub fn reset_process_valloc() {
    NEXT_USER_VALLOC.store(USER_VALLOC_BASE, Ordering::Release);
    USER_VALLOC_REGIONS.lock().clear();
    USER_HEAP.lock().reset();
    OPEN_FILES.lock().clear();
    NEXT_FILE_HANDLE.store(HANDLE_FILE_BASE, Ordering::Release);
}

pub fn set_live_console(ctx: *mut (), print_fn: fn(*mut (), &str), bs_fn: fn(*mut ())) {
    *LIVE_CONSOLE.lock() = Some(LiveConsole {
        ctx,
        print_fn,
        bs_fn,
    });
}

pub fn clear_live_console() {
    *LIVE_CONSOLE.lock() = None;
}

fn live_print(text: &str) {
    let sink = {
        let guard = LIVE_CONSOLE.lock();
        guard.as_ref().map(|lc| (lc.ctx, lc.print_fn))
    };
    if let Some((ctx, f)) = sink {
        f(ctx, text);
    }
}

fn live_backspace() {
    let sink = {
        let guard = LIVE_CONSOLE.lock();
        guard.as_ref().map(|lc| (lc.ctx, lc.bs_fn))
    };
    if let Some((ctx, f)) = sink {
        f(ctx);
    }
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
    if handle >= HANDLE_FILE_BASE {
        if user_buf == 0 {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
        let total = (bytes_to_write as usize).min(65_536);
        let mut buf = alloc::vec![0u8; total];
        if total > 0 && copy_from_user(user_buf, &mut buf).is_err() {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }

        let flush_payload = {
            let mut table = OPEN_FILES.lock();
            let Some(file) = table.iter_mut().find(|f| f.handle == handle) else {
                LAST_ERROR.store(6, Ordering::Relaxed);
                return 0;
            };
            if !file.writable {
                LAST_ERROR.store(5, Ordering::Relaxed);
                return 0;
            }
            let end = file.pos.saturating_add(total);
            if end > file.data.len() {
                file.data.resize(end, 0);
            }
            file.data[file.pos..end].copy_from_slice(&buf);
            file.pos = end;
            file.dirty = true;
            (file.name.clone(), file.data.clone())
        };

        if crate::fs::fat32::write(&flush_payload.0, &flush_payload.1).is_err() {
            LAST_ERROR.store(29, Ordering::Relaxed);
            return 0;
        }
        if let Some(file) = OPEN_FILES.lock().iter_mut().find(|f| f.handle == handle) {
            file.dirty = false;
        }
        if user_written_out != 0
            && copy_to_user(user_written_out, &(total as u32).to_le_bytes()).is_err()
        {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
        LAST_ERROR.store(0, Ordering::Relaxed);
        return 1;
    }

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
            live_print(text);
            let mut cap = STDOUT_CAPTURE.lock();
            if cap.len() + text.len() <= 2048 {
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

pub fn syscall_read_file(
    handle: u64,
    user_buf: u64,
    bytes_to_read: u32,
    user_read_out: u64,
    _user_overlapped: u64,
) -> i32 {
    if handle >= HANDLE_FILE_BASE {
        if user_buf == 0 {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
        let max_req = (bytes_to_read as usize).min(65_536);
        let chunk = {
            let mut table = OPEN_FILES.lock();
            let Some(file) = table.iter_mut().find(|f| f.handle == handle) else {
                LAST_ERROR.store(6, Ordering::Relaxed);
                return 0;
            };
            let avail = file.data.len().saturating_sub(file.pos);
            let n = max_req.min(avail);
            let slice = file.data[file.pos..file.pos + n].to_vec();
            file.pos += n;
            slice
        };

        if !chunk.is_empty() && copy_to_user(user_buf, &chunk).is_err() {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
        if user_read_out != 0
            && copy_to_user(user_read_out, &(chunk.len() as u32).to_le_bytes()).is_err()
        {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
        LAST_ERROR.store(0, Ordering::Relaxed);
        return 1;
    }

    if user_buf == 0 || handle != HANDLE_STDIN {
        LAST_ERROR.store(6, Ordering::Relaxed);
        return 0;
    }

    let max_len = (bytes_to_read as usize).min(256);
    if max_len == 0 {
        if user_read_out != 0 && copy_to_user(user_read_out, &0u32.to_le_bytes()).is_err() {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return 0;
        }
        LAST_ERROR.store(0, Ordering::Relaxed);
        return 1;
    }

    let mut line: Vec<u8> = Vec::with_capacity(max_len.min(128));
    sched::preempt_disable();
    x86_64::instructions::interrupts::enable();

    'read_loop: loop {
        while let Some(ev) = keyboard::poll_event() {
            match ev {
                KeyEvent::Char(ch) => {
                    if ch.is_ascii() && !ch.is_ascii_control() && line.len() + 1 < max_len {
                        line.push(ch as u8);
                        let mut sbuf = [0u8; 1];
                        sbuf[0] = ch as u8;
                        if let Ok(s) = core::str::from_utf8(&sbuf) {
                            crate::serial_print!("{}", s);
                            live_print(s);
                        }
                    }
                }
                KeyEvent::Backspace => {
                    if line.pop().is_some() {
                        crate::serial_print!("\x08 \x08");
                        live_backspace();
                    }
                }
                KeyEvent::Enter => {
                    if line.len() < max_len {
                        line.push(b'\n');
                    }
                    crate::serial_println!();
                    live_print("\n");
                    break 'read_loop;
                }
                KeyEvent::Escape => {
                    crate::serial_println!("^D");
                    live_print("^D\n");
                    break 'read_loop;
                }
                KeyEvent::Tab => {}
            }
        }
        x86_64::instructions::hlt();
    }

    x86_64::instructions::interrupts::disable();
    sched::preempt_enable();

    if !line.is_empty() && copy_to_user(user_buf, &line).is_err() {
        LAST_ERROR.store(998, Ordering::Relaxed);
        return 0;
    }
    if user_read_out != 0
        && copy_to_user(user_read_out, &(line.len() as u32).to_le_bytes()).is_err()
    {
        LAST_ERROR.store(998, Ordering::Relaxed);
        return 0;
    }

    LAST_ERROR.store(0, Ordering::Relaxed);
    1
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

    if base
        .checked_add(total_bytes)
        .map_or(true, |end| end > USER_VALLOC_LIMIT)
    {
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

    USER_VALLOC_REGIONS.lock().insert(base, pages);
    LAST_ERROR.store(0, Ordering::Relaxed);
    base
}

pub fn syscall_virtual_free(addr: u64, size: usize, free_type: u32) -> i32 {
    if addr == 0 || (addr & (PAGE_SIZE as u64 - 1)) != 0 {
        LAST_ERROR.store(87, Ordering::Relaxed);
        return 0;
    }
    if free_type == MEM_RELEASE && size != 0 {
        LAST_ERROR.store(87, Ordering::Relaxed);
        return 0;
    }
    if free_type != MEM_RELEASE && free_type != MEM_DECOMMIT {
        LAST_ERROR.store(87, Ordering::Relaxed);
        return 0;
    }

    let Some(pages) = USER_VALLOC_REGIONS.lock().remove(&addr) else {
        LAST_ERROR.store(487, Ordering::Relaxed);
        return 0;
    };
    for i in 0..pages {
        let virt = addr + (i * PAGE_SIZE) as u64;
        if let Ok(phys) = unmap_page(virt) {
            free_frame(phys);
        }
    }
    LAST_ERROR.store(0, Ordering::Relaxed);
    1
}

fn zero_user_memory(mut user_ptr: u64, mut remaining: usize) -> Result<(), ()> {
    const ZEROS: [u8; 256] = [0u8; 256];
    while remaining > 0 {
        let chunk = remaining.min(ZEROS.len());
        copy_to_user(user_ptr, &ZEROS[..chunk])?;
        user_ptr += chunk as u64;
        remaining -= chunk;
    }
    Ok(())
}

pub fn syscall_heap_alloc(heap: u64, flags: u32, size: usize) -> u64 {
    if heap != PROCESS_HEAP_HANDLE || size == 0 || size > MAX_SINGLE_HEAP_ALLOC {
        LAST_ERROR.store(87, Ordering::Relaxed);
        return 0;
    }

    let aligned_size = (size + 15) & !15;
    let mut need_zero = (flags & HEAP_ZERO_MEMORY) != 0;
    let allocated_addr: Option<u64> = {
        let mut h = USER_HEAP.lock();
        let mut reused = None;

        for i in 0..h.blocks.len() {
            if h.blocks[i].free && h.blocks[i].size >= aligned_size {
                let addr = h.blocks[i].addr;
                let leftover = h.blocks[i].size - aligned_size;
                h.blocks[i].free = false;
                if leftover >= 32 {
                    h.blocks[i].size = aligned_size;
                    h.blocks.insert(
                        i + 1,
                        HeapBlock {
                            addr: addr + aligned_size as u64,
                            size: leftover,
                            free: true,
                        },
                    );
                }
                reused = Some(addr);
                break;
            }
        }

        if let Some(addr) = reused {
            Some(addr)
        } else {
            let addr = h.bump_end;
            let new_end = match addr.checked_add(aligned_size as u64) {
                Some(e) if e <= USER_HEAP_LIMIT => e,
                _ => {
                    LAST_ERROR.store(8, Ordering::Relaxed);
                    return 0;
                }
            };

            let rw_user =
                PageFlags::PRESENT | PageFlags::USER | PageFlags::WRITABLE | PageFlags::NO_EXECUTE;
            let mut cur_mapped = h.mapped_end;
            let newly_mapped_start = cur_mapped;
            let mut map_failed = false;

            while cur_mapped < new_end {
                let Some(phys) = alloc_zeroed_frame() else {
                    map_failed = true;
                    break;
                };
                if map_page(cur_mapped, phys, rw_user).is_err() {
                    free_frame(phys);
                    map_failed = true;
                    break;
                }
                cur_mapped += PAGE_SIZE as u64;
            }

            if map_failed {
                let mut undo = newly_mapped_start;
                while undo < cur_mapped {
                    if let Ok(p) = unmap_page(undo) {
                        free_frame(p);
                    }
                    undo += PAGE_SIZE as u64;
                }
                LAST_ERROR.store(8, Ordering::Relaxed);
                return 0;
            }

            h.mapped_end = cur_mapped;
            h.bump_end = new_end;
            h.blocks.push(HeapBlock {
                addr,
                size: aligned_size,
                free: false,
            });
            need_zero = false;
            Some(addr)
        }
    };

    let Some(addr) = allocated_addr else {
        return 0;
    };
    if need_zero && zero_user_memory(addr, aligned_size).is_err() {
        LAST_ERROR.store(998, Ordering::Relaxed);
        return 0;
    }
    LAST_ERROR.store(0, Ordering::Relaxed);
    addr
}

pub fn syscall_heap_free(heap: u64, _flags: u32, ptr: u64) -> i32 {
    if heap != PROCESS_HEAP_HANDLE {
        LAST_ERROR.store(6, Ordering::Relaxed);
        return 0;
    }
    if ptr == 0 {
        LAST_ERROR.store(0, Ordering::Relaxed);
        return 1;
    }

    let mut h = USER_HEAP.lock();
    let Some(idx) = h.blocks.iter().position(|b| b.addr == ptr && !b.free) else {
        LAST_ERROR.store(87, Ordering::Relaxed);
        return 0;
    };
    h.blocks[idx].free = true;

    if idx + 1 < h.blocks.len() && h.blocks[idx + 1].free {
        let next_size = h.blocks[idx + 1].size;
        h.blocks[idx].size += next_size;
        h.blocks.remove(idx + 1);
    }
    if idx > 0 && h.blocks[idx - 1].free {
        let cur_size = h.blocks[idx].size;
        h.blocks[idx - 1].size += cur_size;
        h.blocks.remove(idx);
    }
    LAST_ERROR.store(0, Ordering::Relaxed);
    1
}

fn read_user_cstr(user_ptr: u64, max_len: usize) -> Option<String> {
    if user_ptr == 0 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut one = [0u8; 1];
    for i in 0..max_len {
        let va = user_ptr.checked_add(i as u64)?;
        if copy_from_user(va, &mut one).is_err() {
            return None;
        }
        if one[0] == 0 {
            return core::str::from_utf8(&bytes).ok().map(String::from);
        }
        bytes.push(one[0]);
    }
    None
}

fn normalize_win32_path(raw: &str) -> String {
    let mut s = raw.trim();
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        s = &s[2..];
    }
    s = s.trim_start_matches(|c| c == '\\' || c == '/');
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push(if ch == '\\' { '/' } else { ch });
    }
    out
}

pub fn syscall_create_file_a(
    lp_file_name: u64,
    desired_access: u32,
    _share_mode: u32,
    _security_attrs: u64,
    creation_disp: u32,
    _flags_attrs: u32,
) -> u64 {
    let Some(raw_path) = read_user_cstr(lp_file_name, 128) else {
        LAST_ERROR.store(998, Ordering::Relaxed);
        return INVALID_HANDLE_VALUE;
    };
    let norm = normalize_win32_path(&raw_path);
    if norm.is_empty() {
        LAST_ERROR.store(123, Ordering::Relaxed);
        return INVALID_HANDLE_VALUE;
    }

    let writable = (desired_access & GENERIC_WRITE) != 0;
    let fat_name = norm.strip_prefix("disk/").unwrap_or(norm.as_str());

    let data: Vec<u8> = match creation_disp {
        CREATE_NEW => {
            if crate::fs::fat32::read(fat_name).is_some() {
                LAST_ERROR.store(80, Ordering::Relaxed);
                return INVALID_HANDLE_VALUE;
            }
            if crate::fs::fat32::write(fat_name, &[]).is_err() {
                LAST_ERROR.store(5, Ordering::Relaxed);
                return INVALID_HANDLE_VALUE;
            }
            Vec::new()
        }
        CREATE_ALWAYS => {
            if crate::fs::fat32::write(fat_name, &[]).is_err() {
                LAST_ERROR.store(5, Ordering::Relaxed);
                return INVALID_HANDLE_VALUE;
            }
            Vec::new()
        }
        OPEN_EXISTING => {
            if writable {
                match crate::fs::fat32::read(fat_name) {
                    Some(buf) => buf,
                    None => {
                        LAST_ERROR.store(2, Ordering::Relaxed);
                        return INVALID_HANDLE_VALUE;
                    }
                }
            } else {
                match crate::fs::read_any(&norm) {
                    Some((_, buf)) => buf,
                    None => {
                        LAST_ERROR.store(2, Ordering::Relaxed);
                        return INVALID_HANDLE_VALUE;
                    }
                }
            }
        }
        OPEN_ALWAYS => {
            if let Some(buf) = crate::fs::fat32::read(fat_name) {
                buf
            } else if !writable {
                if let Some((_, buf)) = crate::fs::read_any(&norm) {
                    buf
                } else {
                    LAST_ERROR.store(2, Ordering::Relaxed);
                    return INVALID_HANDLE_VALUE;
                }
            } else {
                if crate::fs::fat32::write(fat_name, &[]).is_err() {
                    LAST_ERROR.store(5, Ordering::Relaxed);
                    return INVALID_HANDLE_VALUE;
                }
                Vec::new()
            }
        }
        TRUNCATE_EXISTING => {
            if crate::fs::fat32::read(fat_name).is_none() {
                LAST_ERROR.store(2, Ordering::Relaxed);
                return INVALID_HANDLE_VALUE;
            }
            if crate::fs::fat32::write(fat_name, &[]).is_err() {
                LAST_ERROR.store(5, Ordering::Relaxed);
                return INVALID_HANDLE_VALUE;
            }
            Vec::new()
        }
        _ => {
            LAST_ERROR.store(87, Ordering::Relaxed);
            return INVALID_HANDLE_VALUE;
        }
    };

    let mut table = OPEN_FILES.lock();
    if table.len() >= MAX_OPEN_FILES {
        LAST_ERROR.store(4, Ordering::Relaxed);
        return INVALID_HANDLE_VALUE;
    }
    let handle = NEXT_FILE_HANDLE.fetch_add(1, Ordering::SeqCst);
    table.push(OpenFile {
        handle,
        name: String::from(fat_name),
        writable,
        dirty: false,
        data,
        pos: 0,
    });
    LAST_ERROR.store(0, Ordering::Relaxed);
    handle
}

pub fn syscall_close_handle(handle: u64) -> i32 {
    if handle == HANDLE_STDIN || handle == HANDLE_STDOUT || handle == HANDLE_STDERR {
        LAST_ERROR.store(0, Ordering::Relaxed);
        return 1;
    }
    let removed = {
        let mut table = OPEN_FILES.lock();
        table
            .iter()
            .position(|f| f.handle == handle)
            .map(|idx| table.remove(idx))
    };
    let Some(file) = removed else {
        LAST_ERROR.store(6, Ordering::Relaxed);
        return 0;
    };
    if file.writable && file.dirty {
        if crate::fs::fat32::write(&file.name, &file.data).is_err() {
            LAST_ERROR.store(29, Ordering::Relaxed);
            return 0;
        }
    }
    LAST_ERROR.store(0, Ordering::Relaxed);
    1
}

pub fn syscall_get_file_size(handle: u64, lp_size_high: u64) -> u32 {
    let size = {
        let table = OPEN_FILES.lock();
        table
            .iter()
            .find(|f| f.handle == handle)
            .map(|f| f.data.len())
    };
    let Some(len) = size else {
        LAST_ERROR.store(6, Ordering::Relaxed);
        return u32::MAX;
    };
    if lp_size_high != 0 {
        let hi = ((len as u64) >> 32) as u32;
        if copy_to_user(lp_size_high, &hi.to_le_bytes()).is_err() {
            LAST_ERROR.store(998, Ordering::Relaxed);
            return u32::MAX;
        }
    }
    LAST_ERROR.store(0, Ordering::Relaxed);
    (len as u64 & 0xFFFF_FFFF) as u32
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
        "ReadFile" => Some((SYS_WIN32_READ_FILE, 5)),
        "CreateFileA" => Some((SYS_WIN32_CREATE_FILE_A, 6)),
        "CloseHandle" => Some((SYS_WIN32_CLOSE_HANDLE, 1)),
        "GetFileSize" => Some((SYS_WIN32_GET_FILE_SIZE, 2)),
        "GetCurrentProcessId" => Some((SYS_WIN32_GET_PID, 0)),
        "GetCurrentThreadId" => Some((SYS_WIN32_GET_TID, 0)),
        "GetLastError" => Some((SYS_WIN32_GET_LAST_ERROR, 0)),
        "SetLastError" => Some((SYS_WIN32_SET_LAST_ERROR, 1)),
        "ExitProcess" => Some((SYS_WIN32_EXIT_PROCESS, 1)),
        "GetProcessHeap" => Some((SYS_WIN32_GET_PROC_HEAP, 0)),
        "GetTickCount64" => Some((SYS_WIN32_GET_TICK_COUNT64, 0)),
        "VirtualAlloc" => Some((SYS_WIN32_VIRTUAL_ALLOC, 4)),
        "VirtualFree" => Some((SYS_WIN32_VIRTUAL_FREE, 3)),
        "HeapAlloc" => Some((SYS_WIN32_HEAP_ALLOC, 3)),
        "HeapFree" => Some((SYS_WIN32_HEAP_FREE, 3)),
        _ => None,
    }
}
