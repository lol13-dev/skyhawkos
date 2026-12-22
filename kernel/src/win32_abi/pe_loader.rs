use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;
use core::ptr;
use core::slice;

use crate::arch::x86_64::memory::{
    alloc_zeroed_frame, free_frame, map_page, phys_to_virt, unmap_page, PageFlags, PAGE_SIZE,
};
use crate::ffi_cpp::{skyhawk_rdmsr_safe, skyhawk_wrmsr_safe, SHIM_OK};

use super::syscalls;

// Architectural x86_64 IA32_GS_BASE MSR (holds Windows x64 TEB pointer)
const MSR_IA32_GS_BASE: u32 = 0xC000_0101;

// PE32+ signature & machine constants
const DOS_MAGIC: u16 = 0x5A4D;          // "MZ"
const PE_SIGNATURE: u32 = 0x0000_4550;  // "PE\0\0"
const MACHINE_AMD64: u16 = 0x8664;
const OPT_MAGIC_PE32_PLUS: u16 = 0x020B;

// PE Data Directory indices
const DIR_IMPORT: usize = 1;
const DIR_BASERELOC: usize = 5;

// Base relocation types
const IMAGE_REL_BASED_ABSOLUTE: u16 = 0;
const IMAGE_REL_BASED_DIR64: u16 = 10;

// Section permission flags
const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

/// Default higher-half load base for kernel-sandbox PE32+ verification (PML4 index 320).
pub const SANDBOX_IMAGE_BASE: u64 = 0xFFFF_A000_0000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeLoadError {
    BufferTooSmall,
    InvalidDosMagic,
    InvalidPeSignature,
    UnsupportedMachine(u16),
    NotPe32Plus(u16),
    InvalidSectionTable,
    OutOfMemory,
    VmmMapFailed,
    UnresolvedImport,
    InvalidRelocation,
    GsBaseMsrFailed,
}

/// Minimal Windows x64 Process Environment Block (PEB) with ABI-exact offsets.
#[repr(C, align(16))]
pub struct Peb64 {
    pub inherited_address_space: u8,
    pub read_image_file_exec_options: u8,
    pub being_debugged: u8,
    pub bit_field: u8,
    pub _pad0: u32,
    pub mutant: u64,
    pub image_base_address: u64, // +0x10
    pub ldr: u64,
    pub process_parameters: u64,
    pub sub_system_data: u64,
    pub process_heap: u64,       // +0x30
}

const _: () = assert!(offset_of!(Peb64, image_base_address) == 0x10);
const _: () = assert!(offset_of!(Peb64, process_heap) == 0x30);

/// Minimal Windows x64 Thread Environment Block (TEB) pointed to by `GS_BASE`.
#[repr(C, align(16))]
pub struct Teb64 {
    pub exception_list: u64,           // +0x00
    pub stack_base: u64,               // +0x08
    pub stack_limit: u64,              // +0x10
    pub sub_system_tib: u64,           // +0x18
    pub fiber_data: u64,               // +0x20
    pub arbitrary_user_pointer: u64,   // +0x28
    pub self_ptr: u64,                 // +0x30 (GS:[0x30])
    pub environment_pointer: u64,      // +0x38
    pub unique_process: u64,           // +0x40 (ClientId.UniqueProcess)
    pub unique_thread: u64,            // +0x48 (ClientId.UniqueThread)
    pub active_rpc_handle: u64,        // +0x50
    pub tls_array_ptr: u64,            // +0x58
    pub peb_ptr: u64,                  // +0x60 (GS:[0x60])
    pub last_error_value: u32,         // +0x68
    pub _pad: u32,
}

const _: () = assert!(offset_of!(Teb64, self_ptr) == 0x30);
const _: () = assert!(offset_of!(Teb64, peb_ptr) == 0x60);

#[allow(dead_code)]
pub struct LoadedPeImage {
    pub load_base: u64,
    pub preferred_base: u64,
    pub entry_point: u64,
    pub size_of_image: usize,
    pub section_count: usize,
    pub relocs_applied: usize,
    pub imports_resolved: usize,
    pub frames: Vec<u64>,
    pub peb: Box<Peb64>,
    pub teb: Box<Teb64>,
}

impl LoadedPeImage {
    /// Execute the PE32+ entry point under Microsoft x64 ABI with `IA32_GS_BASE` bound to `TEB`.
    pub fn execute_win64_entry(&mut self) -> Result<u32, PeLoadError> {
        let teb_addr = (&*self.teb as *const Teb64) as u64;
        let peb_addr = (&*self.peb as *const Peb64) as u64;
        self.teb.self_ptr = teb_addr;
        self.teb.peb_ptr = peb_addr;

        let mut saved_gs_base: u64 = 0;
        // SAFETY: `MSR_IA32_GS_BASE` (0xC000_0101) is architectural on all x86_64 CPUs.
        unsafe {
            if skyhawk_rdmsr_safe(MSR_IA32_GS_BASE, &mut saved_gs_base) != SHIM_OK {
                return Err(PeLoadError::GsBaseMsrFailed);
            }
            if skyhawk_wrmsr_safe(MSR_IA32_GS_BASE, teb_addr) != SHIM_OK {
                return Err(PeLoadError::GsBaseMsrFailed);
            }
        }

        // SAFETY: `self.entry_point` points to verified, relocated R-X Win64 PE32+ code.
        let exit_code = unsafe {
            let entry_fn: extern "win64" fn() -> u32 =
                core::mem::transmute(self.entry_point as usize);
            entry_fn()
        };

        // Restore previous kernel GS_BASE cleanly after execution.
        unsafe {
            let _ = skyhawk_wrmsr_safe(MSR_IA32_GS_BASE, saved_gs_base);
        }

        Ok(exit_code)
    }

    /// Unmap all VMM pages and return every physical frame back to the PMM.
    pub fn unload(mut self) {
        for (idx, phys) in self.frames.drain(..).enumerate() {
            let virt = self.load_base + (idx * PAGE_SIZE) as u64;
            let _ = unmap_page(virt);
            free_frame(phys);
        }
    }
}

// ============================================================================
// Safe Unaligned Binary Readers & Frame-Backed Image Accessors
// ============================================================================

#[inline]
fn read_u16(buf: &[u8], off: usize) -> Result<u16, PeLoadError> {
    let end = off.checked_add(2).ok_or(PeLoadError::BufferTooSmall)?;
    let bytes: [u8; 2] = buf
        .get(off..end)
        .ok_or(PeLoadError::BufferTooSmall)?
        .try_into()
        .map_err(|_| PeLoadError::BufferTooSmall)?;
    Ok(u16::from_le_bytes(bytes))
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> Result<u32, PeLoadError> {
    let end = off.checked_add(4).ok_or(PeLoadError::BufferTooSmall)?;
    let bytes: [u8; 4] = buf
        .get(off..end)
        .ok_or(PeLoadError::BufferTooSmall)?
        .try_into()
        .map_err(|_| PeLoadError::BufferTooSmall)?;
    Ok(u32::from_le_bytes(bytes))
}

#[inline]
fn read_u64(buf: &[u8], off: usize) -> Result<u64, PeLoadError> {
    let end = off.checked_add(8).ok_or(PeLoadError::BufferTooSmall)?;
    let bytes: [u8; 8] = buf
        .get(off..end)
        .ok_or(PeLoadError::BufferTooSmall)?
        .try_into()
        .map_err(|_| PeLoadError::BufferTooSmall)?;
    Ok(u64::from_le_bytes(bytes))
}

fn write_frames(frames: &[u64], rva: usize, src: &[u8]) -> Result<(), PeLoadError> {
    let total_size = frames.len() * PAGE_SIZE;
    if rva.checked_add(src.len()).ok_or(PeLoadError::BufferTooSmall)? > total_size {
        return Err(PeLoadError::BufferTooSmall);
    }

    let mut written = 0usize;
    while written < src.len() {
        let cur = rva + written;
        let page_idx = cur / PAGE_SIZE;
        let page_off = cur % PAGE_SIZE;
        let chunk = (PAGE_SIZE - page_off).min(src.len() - written);

        // SAFETY: Physical frame is exclusively owned by the loader and HHDM-mapped RW.
        unsafe {
            let dst = phys_to_virt(frames[page_idx]).add(page_off);
            ptr::copy_nonoverlapping(src.as_ptr().add(written), dst, chunk);
        }
        written += chunk;
    }
    Ok(())
}

fn read_frames(frames: &[u64], rva: usize, dst: &mut [u8]) -> Result<(), PeLoadError> {
    let total_size = frames.len() * PAGE_SIZE;
    if rva.checked_add(dst.len()).ok_or(PeLoadError::BufferTooSmall)? > total_size {
        return Err(PeLoadError::BufferTooSmall);
    }

    let mut copied = 0usize;
    while copied < dst.len() {
        let cur = rva + copied;
        let page_idx = cur / PAGE_SIZE;
        let page_off = cur % PAGE_SIZE;
        let chunk = (PAGE_SIZE - page_off).min(dst.len() - copied);

        // SAFETY: Physical frame is exclusively owned by the loader and HHDM-mapped RW.
        unsafe {
            let src = phys_to_virt(frames[page_idx]).add(page_off);
            ptr::copy_nonoverlapping(src, dst.as_mut_ptr().add(copied), chunk);
        }
        copied += chunk;
    }
    Ok(())
}

fn read_frame_u16(frames: &[u64], rva: usize) -> Result<u16, PeLoadError> {
    let mut b = [0u8; 2];
    read_frames(frames, rva, &mut b)?;
    Ok(u16::from_le_bytes(b))
}

fn read_frame_u32(frames: &[u64], rva: usize) -> Result<u32, PeLoadError> {
    let mut b = [0u8; 4];
    read_frames(frames, rva, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_frame_u64(frames: &[u64], rva: usize) -> Result<u64, PeLoadError> {
    let mut b = [0u8; 8];
    read_frames(frames, rva, &mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn write_frame_u64(frames: &[u64], rva: usize, val: u64) -> Result<(), PeLoadError> {
    write_frames(frames, rva, &val.to_le_bytes())
}

fn read_frame_cstr(frames: &[u64], rva: usize) -> Result<Vec<u8>, PeLoadError> {
    let total_size = frames.len() * PAGE_SIZE;
    let mut out = Vec::new();
    let mut cur = rva;
    while cur < total_size && out.len() < 128 {
        let mut byte = [0u8; 1];
        read_frames(frames, cur, &mut byte)?;
        if byte[0] == 0 {
            return Ok(out);
        }
        out.push(byte[0]);
        cur += 1;
    }
    Err(PeLoadError::BufferTooSmall)
}

fn free_all(frames: &mut Vec<u64>) {
    for phys in frames.drain(..) {
        free_frame(phys);
    }
}

// ============================================================================
// PE32+ Loader: Headers -> Sections -> .reloc -> IAT -> Strict W^X VMM Map
// ============================================================================

pub fn load_pe32_plus(
    raw_pe: &[u8],
    load_base: u64,
    user_mode: bool,
) -> Result<LoadedPeImage, PeLoadError> {
    if raw_pe.len() < 0x80 {
        return Err(PeLoadError::BufferTooSmall);
    }
    if read_u16(raw_pe, 0)? != DOS_MAGIC {
        return Err(PeLoadError::InvalidDosMagic);
    }

    let pe_off = read_u32(raw_pe, 0x3C)? as usize;
    if read_u32(raw_pe, pe_off)? != PE_SIGNATURE {
        return Err(PeLoadError::InvalidPeSignature);
    }

    // COFF File Header (20 bytes at pe_off + 4)
    let coff_off = pe_off + 4;
    let machine = read_u16(raw_pe, coff_off)?;
    if machine != MACHINE_AMD64 {
        return Err(PeLoadError::UnsupportedMachine(machine));
    }
    let num_sections = read_u16(raw_pe, coff_off + 2)? as usize;
    let opt_header_size = read_u16(raw_pe, coff_off + 16)? as usize;

    // PE32+ Optional Header (starts at coff_off + 20)
    let opt_off = coff_off + 20;
    let opt_magic = read_u16(raw_pe, opt_off)?;
    if opt_magic != OPT_MAGIC_PE32_PLUS {
        return Err(PeLoadError::NotPe32Plus(opt_magic));
    }

    let entry_rva = read_u32(raw_pe, opt_off + 16)? as u64;
    let preferred_base = read_u64(raw_pe, opt_off + 24)?;
    let size_of_image = read_u32(raw_pe, opt_off + 56)? as usize;
    let size_of_headers = read_u32(raw_pe, opt_off + 60)? as usize;
    let num_data_dirs = read_u32(raw_pe, opt_off + 108)? as usize;
    let data_dir_off = opt_off + 112;

    let read_data_dir = |index: usize| -> Result<(usize, usize), PeLoadError> {
        if index >= num_data_dirs {
            return Ok((0, 0));
        }
        let off = data_dir_off + index * 8;
        Ok((read_u32(raw_pe, off)? as usize, read_u32(raw_pe, off + 4)? as usize))
    };

    let (import_rva, import_size) = read_data_dir(DIR_IMPORT)?;
    let (reloc_rva, reloc_size) = read_data_dir(DIR_BASERELOC)?;

    let num_pages = (size_of_image + PAGE_SIZE - 1) / PAGE_SIZE;
    if num_pages == 0 {
        return Err(PeLoadError::BufferTooSmall);
    }

    // 1. Allocate zeroed physical frames & track per-page W^X protection flags.
    let mut frames = Vec::with_capacity(num_pages);
    for _ in 0..num_pages {
        match alloc_zeroed_frame() {
            Some(phys) => frames.push(phys),
            None => {
                free_all(&mut frames);
                return Err(PeLoadError::OutOfMemory);
            }
        }
    }

    let base_ro_flags = if user_mode {
        PageFlags::PRESENT | PageFlags::USER | PageFlags::NO_EXECUTE
    } else {
        PageFlags::PRESENT | PageFlags::NO_EXECUTE
    };
    let mut page_flags = vec![base_ro_flags; num_pages];

    // 2. Copy PE headers into frame 0.
    let hdr_copy_len = size_of_headers.min(raw_pe.len()).min(num_pages * PAGE_SIZE);
    if let Err(e) = write_frames(&frames, 0, &raw_pe[..hdr_copy_len]) {
        free_all(&mut frames);
        return Err(e);
    }

    // 3. Copy each section into its target RVA and record W^X page permissions.
    let sec_table_off = opt_off + opt_header_size;
    for i in 0..num_sections {
        let s_off = sec_table_off + i * 40;
        if s_off + 40 > raw_pe.len() {
            free_all(&mut frames);
            return Err(PeLoadError::InvalidSectionTable);
        }

        let virtual_size = read_u32(raw_pe, s_off + 8)? as usize;
        let virtual_addr = read_u32(raw_pe, s_off + 12)? as usize;
        let raw_size = read_u32(raw_pe, s_off + 16)? as usize;
        let raw_ptr = read_u32(raw_pe, s_off + 20)? as usize;
        let characteristics = read_u32(raw_pe, s_off + 36)?;

        if raw_size > 0 {
            let src_end = raw_ptr
                .checked_add(raw_size)
                .ok_or(PeLoadError::InvalidSectionTable)?;
            let src = raw_pe
                .get(raw_ptr..src_end)
                .ok_or(PeLoadError::InvalidSectionTable)?;
            if let Err(e) = write_frames(&frames, virtual_addr, src) {
                free_all(&mut frames);
                return Err(e);
            }
        }

        let span = virtual_size.max(raw_size);
        let first_page = virtual_addr / PAGE_SIZE;
        let last_page = (virtual_addr + span + PAGE_SIZE - 1) / PAGE_SIZE;

        let mut flags = PageFlags::PRESENT;
        if user_mode {
            flags |= PageFlags::USER;
        }
        if (characteristics & IMAGE_SCN_MEM_WRITE) != 0 {
            flags |= PageFlags::WRITABLE;
        }
        if (characteristics & IMAGE_SCN_MEM_EXECUTE) == 0 {
            flags |= PageFlags::NO_EXECUTE;
        }

        for p in first_page..last_page.min(num_pages) {
            page_flags[p] = flags;
        }
    }

    // 4. Apply .reloc (Base Relocation Table) if load_base != preferred_base.
    let delta = load_base.wrapping_sub(preferred_base);
    let mut relocs_applied = 0usize;
    if delta != 0 && reloc_rva != 0 && reloc_size >= 8 {
        let mut cursor = reloc_rva;
        let reloc_end = reloc_rva.saturating_add(reloc_size);
        while cursor + 8 <= reloc_end {
            let block_va = read_frame_u32(&frames, cursor)? as usize;
            let block_size = read_frame_u32(&frames, cursor + 4)? as usize;
            if block_size < 8 || cursor + block_size > reloc_end {
                break;
            }
            let entry_count = (block_size - 8) / 2;
            for j in 0..entry_count {
                let raw_entry = read_frame_u16(&frames, cursor + 8 + j * 2)?;
                let rel_type = raw_entry >> 12;
                let rel_off = (raw_entry & 0x0FFF) as usize;
                match rel_type {
                    IMAGE_REL_BASED_ABSOLUTE => {}
                    IMAGE_REL_BASED_DIR64 => {
                        let target_rva = block_va + rel_off;
                        let original = read_frame_u64(&frames, target_rva)?;
                        write_frame_u64(&frames, target_rva, original.wrapping_add(delta))?;
                        relocs_applied += 1;
                    }
                    _ => {
                        free_all(&mut frames);
                        return Err(PeLoadError::InvalidRelocation);
                    }
                }
            }
            cursor += block_size;
        }
    }

    // 5. Resolve Import Directory Table (IAT patching against kernel32.dll / ntdll.dll shims).
    let mut imports_resolved = 0usize;
    if import_rva != 0 && import_size >= 20 {
        let mut desc_off = import_rva;
        loop {
            let ilt_rva = read_frame_u32(&frames, desc_off)? as usize;
            let name_rva = read_frame_u32(&frames, desc_off + 12)? as usize;
            let iat_rva = read_frame_u32(&frames, desc_off + 16)? as usize;
            if ilt_rva == 0 && name_rva == 0 && iat_rva == 0 {
                break;
            }

            let dll_bytes = read_frame_cstr(&frames, name_rva)?;
            let dll_name = core::str::from_utf8(&dll_bytes).map_err(|_| PeLoadError::UnresolvedImport)?;

            let lookup_base = if ilt_rva != 0 { ilt_rva } else { iat_rva };
            let mut thunk_idx = 0usize;
            loop {
                let thunk = read_frame_u64(&frames, lookup_base + thunk_idx * 8)?;
                if thunk == 0 {
                    break;
                }
                // Ordinal imports (bit 63 set) are rejected cleanly in A001.
                if (thunk & (1u64 << 63)) != 0 {
                    free_all(&mut frames);
                    return Err(PeLoadError::UnresolvedImport);
                }

                // IMAGE_IMPORT_BY_NAME: 2-byte Hint followed by null-terminated ASCII name.
                let sym_rva = (thunk as usize) + 2;
                let sym_bytes = read_frame_cstr(&frames, sym_rva)?;
                let sym_name =
                    core::str::from_utf8(&sym_bytes).map_err(|_| PeLoadError::UnresolvedImport)?;

                let Some(fn_addr) = syscalls::resolve_import(dll_name, sym_name) else {
                    free_all(&mut frames);
                    return Err(PeLoadError::UnresolvedImport);
                };

                write_frame_u64(&frames, iat_rva + thunk_idx * 8, fn_addr)?;
                imports_resolved += 1;
                thunk_idx += 1;
            }

            desc_off += 20;
        }
    }

    // 6. Map all frames into the active 4-level VMM with strict per-section W^X permissions.
    for (idx, (&phys, &flags)) in frames.iter().zip(page_flags.iter()).enumerate() {
        let virt = load_base + (idx * PAGE_SIZE) as u64;
        if map_page(virt, phys, flags).is_err() {
            for undo in 0..idx {
                let _ = unmap_page(load_base + (undo * PAGE_SIZE) as u64);
            }
            free_all(&mut frames);
            return Err(PeLoadError::VmmMapFailed);
        }
    }

    // 7. Build Windows x64 PEB + TEB structures (bound to GS_BASE during execution).
    let peb = Box::new(Peb64 {
        inherited_address_space: 0,
        read_image_file_exec_options: 0,
        being_debugged: 0,
        bit_field: 0,
        _pad0: 0,
        mutant: 0,
        image_base_address: load_base,
        ldr: 0,
        process_parameters: 0,
        sub_system_data: 0,
        process_heap: syscalls::win32_get_process_heap(),
    });

    let teb = Box::new(Teb64 {
        exception_list: u64::MAX,
        stack_base: 0,
        stack_limit: 0,
        sub_system_tib: 0,
        fiber_data: 0,
        arbitrary_user_pointer: 0,
        self_ptr: 0,
        environment_pointer: 0,
        unique_process: syscalls::win32_get_current_process_id() as u64,
        unique_thread: syscalls::win32_get_current_thread_id() as u64,
        active_rpc_handle: 0,
        tls_array_ptr: 0,
        peb_ptr: 0,
        last_error_value: 0,
        _pad: 0,
    });

    Ok(LoadedPeImage {
        load_base,
        preferred_base,
        entry_point: load_base.wrapping_add(entry_rva),
        size_of_image,
        section_count: num_sections,
        relocs_applied,
        imports_resolved,
        frames,
        peb,
        teb,
    })
}

// ============================================================================
// Self-Test PE32+ (.exe) Image Builder (Verifies .reloc + IAT + GS:[0x60] PEB)
// ============================================================================

/// Synthesize a valid 2 KiB Windows x64 PE32+ executable (`skyhawk_probe.exe`) that:
///   1. Reads `GS:[0x60]` to confirm the Windows x64 TEB -> PEB chain is live
///   2. Calls `KERNEL32.dll!GetStdHandle(-11)` via the patched IAT
///   3. Loads a `.reloc`-patched 64-bit string pointer (`IMAGE_REL_BASED_DIR64`)
///   4. Calls `KERNEL32.dll!WriteFile(...)` and returns bytes written in `EAX`
pub fn build_selftest_pe32plus() -> (Vec<u8>, usize) {
    const PREFERRED_BASE: u64 = 0x0000_0001_4000_0000;
    const TEXT_RVA: u32 = 0x1000;
    const RDATA_RVA: u32 = 0x2000;
    const RELOC_RVA: u32 = 0x3000;

    const IMPORT_DESC_RVA: u32 = RDATA_RVA + 0x00;
    const DLL_NAME_RVA: u32 = RDATA_RVA + 0x30;
    const ILT_RVA: u32 = RDATA_RVA + 0x40;
    const IAT_RVA: u32 = RDATA_RVA + 0x60;
    const SYM_GET_STD_RVA: u32 = RDATA_RVA + 0x80;
    const SYM_WRITE_FILE_RVA: u32 = RDATA_RVA + 0x94;
    const MSG_RVA: u32 = RDATA_RVA + 0x100;

    const MSG: &[u8] = b"PE32+ (.exe) Win64 ABI OK [GS:PEB + .reloc + IAT]\n";

    // Assemble x86_64 Win64 machine code for `.text`
    let mut code: Vec<u8> = Vec::with_capacity(128);
    // sub rsp, 0x38 (32B shadow space + 5th arg + local DWORD + 16B alignment)
    code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x38]);
    // mov rax, qword ptr gs:[0x60] (verify TEB -> PEB pointer)
    code.extend_from_slice(&[0x65, 0x48, 0x8B, 0x04, 0x25, 0x60, 0x00, 0x00, 0x00]);
    // test rax, rax ; jnz +10
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x75, 0x0A]);
    // Failure return: mov eax, 0xDEAD ; add rsp, 0x38 ; ret (10 bytes)
    code.extend_from_slice(&[0xB8, 0xAD, 0xDE, 0x00, 0x00]);
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x38, 0xC3]);

    // mov ecx, -11 (STD_OUTPUT_HANDLE)
    code.extend_from_slice(&[0xB9, 0xF5, 0xFF, 0xFF, 0xFF]);
    // call qword ptr [rip + disp32] -> IAT[0] (GetStdHandle)
    let next_rip_0 = TEXT_RVA + code.len() as u32 + 6;
    let disp_0 = (IAT_RVA as i32).wrapping_sub(next_rip_0 as i32);
    code.extend_from_slice(&[0xFF, 0x15]);
    code.extend_from_slice(&disp_0.to_le_bytes());

    // mov rcx, rax (hStdOut)
    code.extend_from_slice(&[0x48, 0x89, 0xC1]);
    // movabs rdx, PREFERRED_BASE + MSG_RVA (patched by .reloc DIR64!)
    code.extend_from_slice(&[0x48, 0xBA]);
    let reloc_imm_rva = TEXT_RVA + code.len() as u32;
    code.extend_from_slice(&(PREFERRED_BASE + MSG_RVA as u64).to_le_bytes());

    // mov r8d, MSG.len()
    code.extend_from_slice(&[0x41, 0xB8]);
    code.extend_from_slice(&(MSG.len() as u32).to_le_bytes());
    // lea r9, [rsp + 0x28] (&bytes_written)
    code.extend_from_slice(&[0x4C, 0x8D, 0x4C, 0x24, 0x28]);
    // mov qword ptr [rsp + 0x20], 0 (lpOverlapped = NULL)
    code.extend_from_slice(&[0x48, 0xC7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x00, 0x00]);

    // call qword ptr [rip + disp32] -> IAT[1] (WriteFile)
    let next_rip_1 = TEXT_RVA + code.len() as u32 + 6;
    let disp_1 = ((IAT_RVA + 8) as i32).wrapping_sub(next_rip_1 as i32);
    code.extend_from_slice(&[0xFF, 0x15]);
    code.extend_from_slice(&disp_1.to_le_bytes());

    // mov eax, dword ptr [rsp + 0x28] ; add rsp, 0x38 ; ret
    code.extend_from_slice(&[0x8B, 0x44, 0x24, 0x28]);
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x38, 0xC3]);

    // 4 file sectors (0x800 bytes total): Headers (0x000), .text (0x200), .rdata (0x400), .reloc (0x600)
    let mut img = vec![0u8; 0x800];

    let put_u16 = |buf: &mut [u8], off: usize, v: u16| {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    };
    let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    };
    let put_u64 = |buf: &mut [u8], off: usize, v: u64| {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    };

    // DOS Header
    put_u16(&mut img, 0x00, DOS_MAGIC);
    put_u32(&mut img, 0x3C, 0x80);

    // PE Signature + COFF Header at 0x80
    put_u32(&mut img, 0x80, PE_SIGNATURE);
    let coff = 0x84;
    put_u16(&mut img, coff + 0, MACHINE_AMD64);
    put_u16(&mut img, coff + 2, 3);     // NumberOfSections
    put_u16(&mut img, coff + 16, 0xF0); // SizeOfOptionalHeader (240 bytes)
    put_u16(&mut img, coff + 18, 0x22); // EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE

    // PE32+ Optional Header at 0x98
    let opt = coff + 20;
    put_u16(&mut img, opt + 0, OPT_MAGIC_PE32_PLUS);
    put_u32(&mut img, opt + 16, TEXT_RVA);
    put_u64(&mut img, opt + 24, PREFERRED_BASE);
    put_u32(&mut img, opt + 32, 0x1000); // SectionAlignment
    put_u32(&mut img, opt + 36, 0x0200); // FileAlignment
    put_u32(&mut img, opt + 56, 0x4000); // SizeOfImage
    put_u32(&mut img, opt + 60, 0x0200); // SizeOfHeaders
    put_u16(&mut img, opt + 68, 3);      // IMAGE_SUBSYSTEM_WINDOWS_CUI
    put_u32(&mut img, opt + 108, 16);    // NumberOfRvaAndSizes

    // Data Directory [1]: Import Table
    put_u32(&mut img, opt + 112 + DIR_IMPORT * 8, IMPORT_DESC_RVA);
    put_u32(&mut img, opt + 112 + DIR_IMPORT * 8 + 4, 40);
    // Data Directory [5]: Base Relocation Table
    put_u32(&mut img, opt + 112 + DIR_BASERELOC * 8, RELOC_RVA);
    put_u32(&mut img, opt + 112 + DIR_BASERELOC * 8 + 4, 12);

    // Section Table at opt + 0xF0 (0x188)
    let write_section =
        |buf: &mut [u8], idx: usize, name: &[u8; 8], va: u32, raw_ptr: u32, chars: u32| {
            let off = opt + 0xF0 + idx * 40;
            buf[off..off + 8].copy_from_slice(name);
            put_u32(buf, off + 8, 0x0200);
            put_u32(buf, off + 12, va);
            put_u32(buf, off + 16, 0x0200);
            put_u32(buf, off + 20, raw_ptr);
            put_u32(buf, off + 36, chars);
        };

    write_section(
        &mut img,
        0,
        b".text\0\0\0",
        TEXT_RVA,
        0x200,
        0x0000_0020 | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ,
    );
    write_section(
        &mut img,
        1,
        b".rdata\0\0",
        RDATA_RVA,
        0x400,
        0x0000_0040 | IMAGE_SCN_MEM_READ,
    );
    write_section(
        &mut img,
        2,
        b".reloc\0\0",
        RELOC_RVA,
        0x600,
        0x0200_0040 | IMAGE_SCN_MEM_READ,
    );

    // Populate `.text` at file offset 0x200
    img[0x200..0x200 + code.len()].copy_from_slice(&code);

    // Populate `.rdata` at file offset 0x400
    let rdata = 0x400usize;
    put_u32(&mut img, rdata + 0x00, ILT_RVA);
    put_u32(&mut img, rdata + 0x0C, DLL_NAME_RVA);
    put_u32(&mut img, rdata + 0x10, IAT_RVA);

    let dll = b"KERNEL32.dll\0";
    img[rdata + 0x30..rdata + 0x30 + dll.len()].copy_from_slice(dll);

    // ILT & initial IAT
    put_u64(&mut img, rdata + 0x40, SYM_GET_STD_RVA as u64);
    put_u64(&mut img, rdata + 0x48, SYM_WRITE_FILE_RVA as u64);
    put_u64(&mut img, rdata + 0x60, SYM_GET_STD_RVA as u64);
    put_u64(&mut img, rdata + 0x68, SYM_WRITE_FILE_RVA as u64);

    // IMAGE_IMPORT_BY_NAME entries (2-byte Hint + ASCII name)
    let s0 = b"\0\0GetStdHandle\0";
    img[rdata + 0x80..rdata + 0x80 + s0.len()].copy_from_slice(s0);
    let s1 = b"\0\0WriteFile\0";
    img[rdata + 0x94..rdata + 0x94 + s1.len()].copy_from_slice(s1);

    // Relocated message payload
    img[rdata + 0x100..rdata + 0x100 + MSG.len()].copy_from_slice(MSG);

    // Populate `.reloc` at file offset 0x600 (1 DIR64 entry + 1 ABSOLUTE pad = 12 bytes)
    let reloc = 0x600usize;
    put_u32(&mut img, reloc + 0, TEXT_RVA);
    put_u32(&mut img, reloc + 4, 12);
    let reloc_entry = (IMAGE_REL_BASED_DIR64 << 12) | ((reloc_imm_rva - TEXT_RVA) as u16);
    put_u16(&mut img, reloc + 8, reloc_entry);
    put_u16(&mut img, reloc + 10, 0);

    let _ = slice::from_ref(&img[0]);
    (img, MSG.len())
}