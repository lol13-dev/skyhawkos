use core::sync::atomic::{AtomicBool, Ordering};

use super::memory::{is_user_accessible, PAGE_SIZE};
use super::{
    skyhawk_clac, skyhawk_cpuid, skyhawk_read_cr0, skyhawk_read_cr4, skyhawk_stac,
    skyhawk_write_cr0, skyhawk_write_cr4, CpuidResult,
};

const CR0_WP: u64 = 1 << 16;
const CR4_UMIP: u64 = 1 << 11;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;

pub const USER_ADDR_LIMIT: u64 = 0x0000_8000_0000_0000;

static SMAP_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Default)]
pub struct SecurityStatus {
    pub wp_enabled: bool,
    pub smep_enabled: bool,
    pub smap_enabled: bool,
    pub umip_enabled: bool,
}

pub fn init() -> SecurityStatus {
    let mut leaf0 = CpuidResult::default();
    unsafe {
        skyhawk_cpuid(0, 0, &mut leaf0);
    }

    let (has_smep, has_smap, has_umip) = if leaf0.eax >= 7 {
        let mut leaf7 = CpuidResult::default();
        unsafe {
            skyhawk_cpuid(7, 0, &mut leaf7);
        }
        (
            (leaf7.ebx & (1 << 7)) != 0,
            (leaf7.ebx & (1 << 20)) != 0,
            (leaf7.ecx & (1 << 2)) != 0,
        )
    } else {
        (false, false, false)
    };

    unsafe {
        let cr0 = skyhawk_read_cr0();
        skyhawk_write_cr0(cr0 | CR0_WP);
    }

    let mut cr4_bits = 0;
    if has_smep {
        cr4_bits |= CR4_SMEP;
    }
    if has_smap {
        cr4_bits |= CR4_SMAP;
    }
    if has_umip {
        cr4_bits |= CR4_UMIP;
    }

    if cr4_bits != 0 {
        unsafe {
            let cr4 = skyhawk_read_cr4();
            skyhawk_write_cr4(cr4 | cr4_bits);
        }
    }

    SMAP_ACTIVE.store(has_smap, Ordering::Release);

    let status = SecurityStatus {
        wp_enabled: true,
        smep_enabled: has_smep,
        smap_enabled: has_smap,
        umip_enabled: has_umip,
    };

    crate::serial_println!(
        "[SEC ] Hardware mitigations: WP=ON SMEP={} SMAP={} UMIP={}",
        if status.smep_enabled { "ON" } else { "N/A" },
        if status.smap_enabled { "ON" } else { "N/A" },
        if status.umip_enabled { "ON" } else { "N/A" }
    );

    status
}

fn check_user_range(user_ptr: u64, len: usize, require_write: bool) -> Result<(), ()> {
    if len == 0 {
        return Ok(());
    }
    if user_ptr == 0 {
        return Err(());
    }
    let end = user_ptr.checked_add(len as u64).ok_or(())?;
    if end > USER_ADDR_LIMIT {
        return Err(());
    }

    let first_page = user_ptr & !(PAGE_SIZE as u64 - 1);
    let last_page = (end - 1) & !(PAGE_SIZE as u64 - 1);
    let mut page = first_page;
    loop {
        if !is_user_accessible(page, require_write) {
            return Err(());
        }
        if page == last_page {
            break;
        }
        page += PAGE_SIZE as u64;
    }
    Ok(())
}

/// Safely copy bytes from a Ring-3 user pointer into a kernel buffer.
pub fn copy_from_user(user_ptr: u64, dst: &mut [u8]) -> Result<usize, ()> {
    if dst.is_empty() {
        return Ok(0);
    }
    check_user_range(user_ptr, dst.len(), false)?;

    let smap = SMAP_ACTIVE.load(Ordering::Acquire);
    // SAFETY: Range is canonical lower-half, verified PRESENT|USER, and SMAP-bracketed.
    unsafe {
        if smap {
            skyhawk_stac();
        }
        core::ptr::copy_nonoverlapping(user_ptr as *const u8, dst.as_mut_ptr(), dst.len());
        if smap {
            skyhawk_clac();
        }
    }

    Ok(dst.len())
}

/// Safely copy bytes from a kernel buffer into a writable Ring-3 user pointer.
pub fn copy_to_user(user_ptr: u64, src: &[u8]) -> Result<usize, ()> {
    if src.is_empty() {
        return Ok(0);
    }
    check_user_range(user_ptr, src.len(), true)?;

    let smap = SMAP_ACTIVE.load(Ordering::Acquire);
    // SAFETY: Range is canonical lower-half, verified PRESENT|USER|WRITABLE, and SMAP-bracketed.
    unsafe {
        if smap {
            skyhawk_stac();
        }
        core::ptr::copy_nonoverlapping(src.as_ptr(), user_ptr as *mut u8, src.len());
        if smap {
            skyhawk_clac();
        }
    }

    Ok(src.len())
}
