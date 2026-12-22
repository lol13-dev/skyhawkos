pub mod applesmc;
pub mod prexure;

use crate::ffi_cpp::CpuIdentity;
use applesmc::SmcTelemetry;
use prexure::{PrexureGovernor, PrexureProfile, PrexureState, TARGET_SYSTEM_MW};

const REFERENCE_BATTERY_MWH: u32 = 76_000;

#[derive(Clone, Copy, Default)]
pub struct PowerSnapshot {
    pub smc: SmcTelemetry,
    pub prexure: PrexureState,
    pub system_mw: u32,
    pub battery_tenths_hours: u32,
}

pub fn init(cpu: &CpuIdentity) -> PowerSnapshot {
    apply_profile(cpu, PrexureProfile::Eco85W)
}

pub fn apply_profile(cpu: &CpuIdentity, profile: PrexureProfile) -> PowerSnapshot {
    let smc = applesmc::probe_and_sample();

    if smc.present {
        crate::serial_println!(
            "[SMC ] AppleSMC online ({} keys): PSTR={}mW PCPC={}mW PCPG={}mW B0FC={}mAh F0Ac={}RPM",
            smc.key_count,
            smc.pstr_mw,
            smc.pcpc_mw,
            smc.pcpg_mw,
            smc.batt_full_mah,
            smc.fan0_actual_rpm
        );
    } else {
        crate::serial_println!(
            "[SMC ] AppleSMC not detected at 0x300/0x304 (standard PC / QEMU VM)"
        );
    }

    let mut governor = PrexureGovernor::new(profile);
    let prexure = governor.engage(cpu, &smc);

    if prexure.active {
        crate::serial_println!(
            "[PREX] Governor {} ACTIVE: PL1={}mW PL2={}mW TDP={}mW UV={}mV HWP={} (EPP=0x{:02X})",
            prexure.profile,
            prexure.rapl.pl1_mw,
            prexure.rapl.pl2_mw,
            prexure.rapl.tdp_mw,
            prexure.core_uv_mv,
            prexure.hwp_active,
            prexure.hwp_epp
        );
    } else {
        crate::serial_println!(
            "[PREX] Governor {} STANDBY: rc={} (guarded on VM / non-Intel silicon)",
            prexure.profile,
            prexure.rapl_rc
        );
    }

    let fallback_mw = match profile {
        PrexureProfile::Eco85W => TARGET_SYSTEM_MW,
        PrexureProfile::Balanced => 14_000,
        PrexureProfile::Performance => 29_000,
    };

    let system_mw = if smc.present && smc.pstr_mw > 0 {
        smc.pstr_mw
    } else if prexure.active {
        prexure.rapl.pl1_mw.saturating_add(4_000)
    } else {
        fallback_mw
    };

    let battery_mwh = smc.remaining_mwh().unwrap_or(REFERENCE_BATTERY_MWH);
    let battery_tenths_hours = (battery_mwh.saturating_mul(10)) / system_mw.max(1_000);

    PowerSnapshot {
        smc,
        prexure,
        system_mw,
        battery_tenths_hours,
    }
}
