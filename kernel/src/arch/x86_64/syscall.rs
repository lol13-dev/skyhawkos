use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::gdt::{ring0_stack_top, KERNEL_CS};
use super::memory::{
    alloc_zeroed_frame, free_frame, map_page, phys_to_virt, unmap_page, PageFlags, PAGE_SIZE,
};
use super::security::{copy_from_user, USER_ADDR_LIMIT};
use super::{
    skyhawk_exit_ring3, skyhawk_rdmsr_raw, skyhawk_run_ring3, skyhawk_syscall_entry,
    skyhawk_wrmsr_raw, SyscallFrame,
};

const MSR_EFER: u32 = 0xC000_0080;
const MSR_STAR: u32 = 0xC000_0081;
const MSR_LSTAR: u32 = 0xC000_0082;
const MSR_FMASK: u32 = 0xC000_0084;
const EFER_SCE: u64 = 1 << 0;
const SYSCALL_RFLAGS_MASK: u64 = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 18);

pub const SYS_WRITE: u64 = 1;
pub const SYS_UPTIME: u64 = 2;
pub const SYS_EXIT: u64 = 60;

const USER_CODE_VA: u64 = 0x0000_0080_0000_0000;
const USER_STACK_VA: u64 = 0x0000_0080_0001_0000;
pub const RING3_FAULT_FLAG: u64 = 0x8000_0000;

static RING3_STDOUT: Mutex<String> = Mutex::new(String::new());

pub fn init() {
    let star: u64 = ((0x0013u64) << 48) | ((KERNEL_CS as u64) << 32);
    let lstar: u64 = skyhawk_syscall_entry as *const () as usize as u64;

    unsafe {
        let efer = skyhawk_rdmsr_raw(MSR_EFER);
        skyhawk_wrmsr_raw(MSR_EFER, efer | EFER_SCE);
        skyhawk_wrmsr_raw(MSR_STAR, star);
        skyhawk_wrmsr_raw(MSR_LSTAR, lstar);
        skyhawk_wrmsr_raw(MSR_FMASK, SYSCALL_RFLAGS_MASK);
    }

    crate::serial_println!(
        "[SYS ] SYSCALL/SYSRET armed (STAR=0x{:016X}, LSTAR=0x{:016X})",
        star,
        lstar
    );
}

#[no_mangle]
pub extern "C" fn skyhawk_syscall_dispatch(frame: &mut SyscallFrame) {
    if frame.rcx >= USER_ADDR_LIMIT {
        crate::serial_println!(
            "[SEC ] Blocked non-canonical SYSRET RIP=0x{:016X}",
            frame.rcx
        );
        unsafe { skyhawk_exit_ring3(RING3_FAULT_FLAG | 13) };
    }

    match frame.rax {
        SYS_WRITE => {
            let user_ptr = frame.rdi;
            let len = (frame.rsi as usize).min(256);
            let mut kbuf = [0u8; 256];
            match copy_from_user(user_ptr, &mut kbuf[..len]) {
                Ok(n) => {
                    if let Ok(text) = core::str::from_utf8(&kbuf[..n]) {
                        crate::serial_println!("[RING3] {}", text);
                        RING3_STDOUT.lock().push_str(text);
                    }
                    frame.rax = n as u64;
                }
                Err(()) => {
                    crate::serial_println!(
                        "[SEC ] SYS_WRITE rejected invalid user ptr 0x{:016X} (len={})",
                        user_ptr,
                        len
                    );
                    frame.rax = u64::MAX;
                }
            }
        }
        SYS_UPTIME => {
            frame.rax = super::pic::ticks();
        }
        SYS_EXIT => {
            unsafe { skyhawk_exit_ring3(frame.rdi) };
        }
        unknown => {
            crate::serial_println!("[SYS ] Unknown syscall #{} from Ring-3", unknown);
            frame.rax = u64::MAX;
        }
    }
}

pub struct Ring3Outcome {
    pub exit_code: u64,
    pub fault_vector: Option<u64>,
    pub output: String,
}

pub fn run_ring3_test(attack_mode: bool) -> Result<Ring3Outcome, &'static str> {
    RING3_STDOUT.lock().clear();

    let code_phys = alloc_zeroed_frame().ok_or("OOM allocating user code frame")?;
    let stack_phys = match alloc_zeroed_frame() {
        Some(p) => p,
        None => {
            free_frame(code_phys);
            return Err("OOM allocating user stack frame");
        }
    };

    const MSG: &[u8] = b"Hello from Ring 3 (CPL=3) via SYSCALL/SYSRET!";
    const MSG_OFFSET: usize = 0x80;

    let mut payload: Vec<u8> = Vec::with_capacity(64);
    if attack_mode {
        payload.push(0xFA);
        payload.extend_from_slice(&[0xB8, 0x3C, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&[0xBF, 0x01, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&[0x0F, 0x05]);
    } else {
        payload.extend_from_slice(&[0xB8, 0x01, 0x00, 0x00, 0x00]);
        let next_rip = payload.len() + 7;
        let disp = (MSG_OFFSET as i32) - (next_rip as i32);
        payload.extend_from_slice(&[0x48, 0x8D, 0x3D]);
        payload.extend_from_slice(&disp.to_le_bytes());
        payload.push(0xBE);
        payload.extend_from_slice(&(MSG.len() as u32).to_le_bytes());
        payload.extend_from_slice(&[0x0F, 0x05]);
        payload.extend_from_slice(&[0x49, 0x89, 0xC4]);
        payload.extend_from_slice(&[0xB8, 0x02, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&[0x0F, 0x05]);
        payload.extend_from_slice(&[0x4C, 0x89, 0xE7]);
        payload.extend_from_slice(&[0xB8, 0x3C, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&[0x0F, 0x05]);
        payload.extend_from_slice(&[0xEB, 0xFE]);
    }

    unsafe {
        let dst = phys_to_virt(code_phys);
        core::ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len());
        if !attack_mode {
            core::ptr::copy_nonoverlapping(MSG.as_ptr(), dst.add(MSG_OFFSET), MSG.len());
        }
    }

    let code_flags = PageFlags::PRESENT | PageFlags::USER;
    let stack_flags =
        PageFlags::PRESENT | PageFlags::USER | PageFlags::WRITABLE | PageFlags::NO_EXECUTE;

    if map_page(USER_CODE_VA, code_phys, code_flags).is_err() {
        free_frame(code_phys);
        free_frame(stack_phys);
        return Err("Failed to map Ring-3 code page");
    }
    if map_page(USER_STACK_VA, stack_phys, stack_flags).is_err() {
        let _ = unmap_page(USER_CODE_VA);
        free_frame(code_phys);
        free_frame(stack_phys);
        return Err("Failed to map Ring-3 stack page");
    }

    let user_rsp = USER_STACK_VA + (PAGE_SIZE as u64) - 16;
    let kstack = ring0_stack_top();
    let raw_exit = unsafe { skyhawk_run_ring3(USER_CODE_VA, user_rsp, kstack) };

    let _ = unmap_page(USER_CODE_VA);
    let _ = unmap_page(USER_STACK_VA);
    free_frame(code_phys);
    free_frame(stack_phys);

    let output = core::mem::take(&mut *RING3_STDOUT.lock());
    let fault_vector = if (raw_exit & RING3_FAULT_FLAG) != 0 {
        Some(raw_exit & 0xFF)
    } else {
        None
    };

    Ok(Ring3Outcome {
        exit_code: raw_exit,
        fault_vector,
        output,
    })
}
