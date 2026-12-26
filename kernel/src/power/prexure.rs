use crate::ffi_cpp::{
    self, CpuIdentity, RaplStatus, PLANE_CPU_CACHE, PLANE_CPU_CORE, PLANE_INTEL_GPU, SHIM_OK,
};

use super::applesmc::SmcTelemetry;

// Intel Speed Shift (HWP) MSRs (Skylake / Kaby Lake+ including MacBook Pro A1707)
const MSR_IA32_PM_ENABLE: u32 = 0x770;
const MSR_IA32_HWP_CAPABILITIES: u32 = 0x771;
const MSR_IA32_HWP_REQUEST: u32 = 0x774;

// PreXure closed-loop whole-system power target (8.5 W = 8500 mW -> 6.5-8.5h+ battery)
pub const TARGET_SYSTEM_MW: u32 = 8_500;
const HYSTERESIS_HIGH_MW: u32 = 8_900;
const HYSTERESIS_LOW_MW: u32 = 7_800;

const PL1_FLOOR_MW: u32 = 3_000; // Never starve the CPU below 3.0 W sustained
const PL1_STEP_MW: u32 = 250; // 0.25 W closed-loop adjustment step

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrexureProfile {
    Eco85W,
    Balanced,
    Performance,
}

impl PrexureProfile {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Eco85W => "ECO-8.5W",
            Self::Balanced => "BALANCED",
            Self::Performance => "PERF",
        }
    }

    pub const fn target_pl1_mw(self) -> u32 {
        match self {
            Self::Eco85W => 4_500,
            Self::Balanced => 10_000,
            Self::Performance => 25_000,
        }
    }

    pub const fn target_pl2_mw(self) -> u32 {
        match self {
            Self::Eco85W => 12_000,
            Self::Balanced => 22_000,
            Self::Performance => 45_000,
        }
    }

    pub const fn target_core_uv_mv(self) -> i16 {
        match self {
            Self::Eco85W => -80,
            Self::Balanced => -65,
            Self::Performance => -50,
        }
    }

    pub const fn target_igpu_uv_mv(self) -> i16 {
        match self {
            Self::Eco85W => -40,
            Self::Balanced => -30,
            Self::Performance => -20,
        }
    }

    /// Intel HWP Energy Performance Preference (0x00 = max perf, 0xFF = max power saving).
    pub const fn hwp_epp(self) -> u8 {
        match self {
            Self::Eco85W => 0xC0,
            Self::Balanced => 0x80,
            Self::Performance => 0x20,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
pub struct PrexureState {
    pub active: bool,
    pub profile: &'static str,
    pub rapl: RaplStatus,
    pub rapl_rc: i32,
    pub clamp_rc: i32,
    pub core_uv_mv: i16,
    pub uv_rc: i32,
    pub hwp_active: bool,
    pub hwp_epp: u8,
    pub active_pl1_mw: u32,
    pub active_pl2_mw: u32,
}

#[allow(dead_code)]
pub struct PrexureGovernor {
    profile: PrexureProfile,
    active_pl1_mw: u32,
    active_pl2_mw: u32,
    bare_metal_intel: bool,
    has_hwp: bool,
}

impl PrexureGovernor {
    pub const fn new(profile: PrexureProfile) -> Self {
        Self {
            profile,
            active_pl1_mw: profile.target_pl1_mw(),
            active_pl2_mw: profile.target_pl2_mw(),
            bare_metal_intel: false,
            has_hwp: false,
        }
    }

    /// Configure Intel Speed Shift (HWP) EPP on bare-metal Intel CPUs with HWP support.
    fn configure_hwp(&self) -> (bool, u8) {
        if !self.bare_metal_intel || !self.has_hwp {
            return (false, 0);
        }

        let epp = self.profile.hwp_epp();

        // SAFETY: Guarded by bare_metal_intel && has_hwp (CPUID.06H:EAX[7] == 1).
        unsafe {
            let mut pm_en: u64 = 0;
            if ffi_cpp::skyhawk_rdmsr_safe(MSR_IA32_PM_ENABLE, &mut pm_en) != SHIM_OK {
                return (false, 0);
            }
            if (pm_en & 1) == 0 {
                let _ = ffi_cpp::skyhawk_wrmsr_safe(MSR_IA32_PM_ENABLE, pm_en | 1);
            }

            let mut caps: u64 = 0;
            if ffi_cpp::skyhawk_rdmsr_safe(MSR_IA32_HWP_CAPABILITIES, &mut caps) != SHIM_OK {
                return (false, 0);
            }

            let lowest_perf = (caps >> 24) & 0xFF;
            let guaranteed_perf = (caps >> 8) & 0xFF;
            let highest_perf = caps & 0xFF;

            // Eco85W caps peak HWP ratio near guaranteed base clock to stop turbo spikes.
            let max_perf = match self.profile {
                PrexureProfile::Eco85W => guaranteed_perf.max(lowest_perf),
                PrexureProfile::Balanced | PrexureProfile::Performance => highest_perf,
            };

            // IA32_HWP_REQUEST: [7:0] Min, [15:8] Max, [23:16] Desired (0 = HW autonomous), [31:24] EPP
            let req = lowest_perf | (max_perf << 8) | ((epp as u64) << 24);
            if ffi_cpp::skyhawk_wrmsr_safe(MSR_IA32_HWP_REQUEST, req) == SHIM_OK {
                return (true, epp);
            }
        }

        (false, 0)
    }

    /// Initialize PreXure silicon governance from CPUID and AppleSMC probes.
    pub fn engage(&mut self, cpu: &CpuIdentity, smc: &SmcTelemetry) -> PrexureState {
        self.bare_metal_intel =
            cpu.is_intel == 1 && cpu.has_msr == 1 && cpu.is_hypervisor == 0 && cpu.family == 6;
        self.has_hwp = cpu.has_hwp == 1;

        let mut rapl = RaplStatus::default();
        let mut core_uv_mv: i16 = 0;

        // SAFETY: Pointers reference valid stack repr(C) structs; C++23 shim guards hypervisors.
        let (rapl_rc, clamp_rc, uv_rc) = unsafe {
            let r_rc = ffi_cpp::skyhawk_rapl_read(&mut rapl);

            let c_rc = if r_rc == SHIM_OK && rapl.locked == 0 {
                let rc = ffi_cpp::skyhawk_rapl_clamp(self.active_pl1_mw, self.active_pl2_mw, 1);
                if rc == SHIM_OK {
                    let _ = ffi_cpp::skyhawk_rapl_read(&mut rapl);
                }
                rc
            } else {
                r_rc
            };

            // Apply safe VoltageShift undervolt on unlocked bare-metal Intel silicon
            let mut u_rc = ffi_cpp::skyhawk_oc_read_voltage_mv(PLANE_CPU_CORE, &mut core_uv_mv);
            if u_rc == SHIM_OK && self.bare_metal_intel {
                let target_uv = self.profile.target_core_uv_mv();
                let set_core = ffi_cpp::skyhawk_oc_set_voltage_mv(PLANE_CPU_CORE, target_uv);
                let _ = ffi_cpp::skyhawk_oc_set_voltage_mv(PLANE_CPU_CACHE, target_uv);
                let _ = ffi_cpp::skyhawk_oc_set_voltage_mv(
                    PLANE_INTEL_GPU,
                    self.profile.target_igpu_uv_mv(),
                );
                if set_core == SHIM_OK {
                    u_rc = ffi_cpp::skyhawk_oc_read_voltage_mv(PLANE_CPU_CORE, &mut core_uv_mv);
                } else {
                    u_rc = set_core;
                }
            }

            (r_rc, c_rc, u_rc)
        };

        let (hwp_active, hwp_epp) = self.configure_hwp();

        // Run one immediate closed-loop check if live AppleSMC PSTR is already above budget
        if self.bare_metal_intel && smc.present && smc.pstr_mw > HYSTERESIS_HIGH_MW {
            let _ = self.step_closed_loop(smc);
        }

        PrexureState {
            active: rapl.supported != 0,
            profile: self.profile.name(),
            rapl,
            rapl_rc,
            clamp_rc,
            core_uv_mv,
            uv_rc,
            hwp_active,
            hwp_epp,
            active_pl1_mw: self.active_pl1_mw,
            active_pl2_mw: self.active_pl2_mw,
        }
    }

    /// Closed-loop governor tick: trims or relaxes PL1 to anchor whole-system draw near 8.5 W.
    #[allow(dead_code)]
    pub fn step_closed_loop(&mut self, smc: &SmcTelemetry) -> i32 {
        if !self.bare_metal_intel || !smc.present || smc.pstr_mw == 0 {
            return ffi_cpp::SHIM_ERR_HYPERVISOR_BLOCKED;
        }

        let ceiling = self.profile.target_pl1_mw();
        let next_pl1 = if smc.pstr_mw > HYSTERESIS_HIGH_MW {
            self.active_pl1_mw
                .saturating_sub(PL1_STEP_MW)
                .max(PL1_FLOOR_MW)
        } else if smc.pstr_mw < HYSTERESIS_LOW_MW {
            (self.active_pl1_mw + PL1_STEP_MW).min(ceiling)
        } else {
            self.active_pl1_mw
        };

        if next_pl1 == self.active_pl1_mw {
            return SHIM_OK;
        }

        self.active_pl1_mw = next_pl1;
        // SAFETY: Bare-metal Intel silicon verified during engage().
        unsafe { ffi_cpp::skyhawk_rapl_clamp(self.active_pl1_mw, self.active_pl2_mw, 1) }
    }
}
