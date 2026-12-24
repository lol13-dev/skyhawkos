use core::mem::{align_of, size_of};
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use super::{
    skyhawk_cpuid, skyhawk_fpu_init_hw, skyhawk_fpu_save, skyhawk_read_cr0, skyhawk_read_cr4,
    skyhawk_write_cr0, skyhawk_write_cr4, CpuidResult,
};

const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
const CR0_NE: u64 = 1 << 5;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct FxSaveArea {
    pub bytes: [u8; 512],
}

const _: () = assert!(size_of::<FxSaveArea>() == 512);
const _: () = assert!(align_of::<FxSaveArea>() == 16);

impl FxSaveArea {
    pub const fn default_clean() -> Self {
        let mut bytes = [0u8; 512];
        bytes[0] = 0x7F;
        bytes[1] = 0x03;
        bytes[24] = 0x80;
        bytes[25] = 0x1F;
        Self { bytes }
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.bytes.as_ptr()
    }

    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.bytes.as_mut_ptr()
    }

    #[inline]
    pub fn fcw(&self) -> u16 {
        u16::from_le_bytes([self.bytes[0], self.bytes[1]])
    }

    #[inline]
    pub fn mxcsr(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[24],
            self.bytes[25],
            self.bytes[26],
            self.bytes[27],
        ])
    }
}

#[derive(Clone, Copy, Default)]
pub struct FpuStatus {
    pub fxsr_supported: bool,
    pub sse_supported: bool,
    pub sse2_supported: bool,
    pub enabled: bool,
    pub fcw: u16,
    pub mxcsr: u32,
}

static FPU_ENABLED: AtomicBool = AtomicBool::new(false);
static FPU_STATUS: Mutex<FpuStatus> = Mutex::new(FpuStatus {
    fxsr_supported: false,
    sse_supported: false,
    sse2_supported: false,
    enabled: false,
    fcw: 0,
    mxcsr: 0,
});
static CLEAN_TEMPLATE: Mutex<FxSaveArea> = Mutex::new(FxSaveArea::default_clean());

#[inline]
pub fn is_enabled() -> bool {
    FPU_ENABLED.load(Ordering::Acquire)
}

pub fn status() -> FpuStatus {
    *FPU_STATUS.lock()
}

pub fn clean_area() -> FxSaveArea {
    *CLEAN_TEMPLATE.lock()
}

pub fn init() -> FpuStatus {
    let mut leaf1 = CpuidResult::default();
    unsafe {
        skyhawk_cpuid(1, 0, &mut leaf1);
    }

    let has_fxsr = (leaf1.edx & (1 << 24)) != 0;
    let has_sse = (leaf1.edx & (1 << 25)) != 0;
    let has_sse2 = (leaf1.edx & (1 << 26)) != 0;

    if !(has_fxsr && has_sse) {
        let st = FpuStatus {
            fxsr_supported: has_fxsr,
            sse_supported: has_sse,
            sse2_supported: has_sse2,
            enabled: false,
            fcw: 0,
            mxcsr: 0,
        };
        *FPU_STATUS.lock() = st;
        crate::serial_println!("[FPU ] FXSR/SSE unavailable on this CPU; FPU context disabled.");
        return st;
    }

    let mut probe = FxSaveArea::default_clean();
    unsafe {
        let cr0 = skyhawk_read_cr0();
        let new_cr0 = (cr0 & !(CR0_EM | CR0_TS)) | CR0_MP | CR0_NE;
        skyhawk_write_cr0(new_cr0);

        let cr4 = skyhawk_read_cr4();
        skyhawk_write_cr4(cr4 | CR4_OSFXSR | CR4_OSXMMEXCPT);

        skyhawk_fpu_init_hw();
        skyhawk_fpu_save(probe.as_mut_ptr());
    }

    let fcw = probe.fcw();
    let mxcsr = probe.mxcsr();
    *CLEAN_TEMPLATE.lock() = probe;
    FPU_ENABLED.store(true, Ordering::Release);

    let st = FpuStatus {
        fxsr_supported: has_fxsr,
        sse_supported: has_sse,
        sse2_supported: has_sse2,
        enabled: true,
        fcw,
        mxcsr,
    };
    *FPU_STATUS.lock() = st;

    crate::serial_println!(
        "[FPU ] SSE/SSE2 + FXSAVE64 online: FXSR=ON SSE=ON SSE2={} (FCW=0x{:04X} MXCSR=0x{:04X})",
        if has_sse2 { "ON" } else { "OFF" },
        fcw,
        mxcsr
    );

    st
}
