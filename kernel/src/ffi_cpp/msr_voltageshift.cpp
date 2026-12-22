#include "hardware_shim.hpp"

namespace skyhawk::hw {

// Intel architectural & power-management MSR addresses
inline constexpr uint32_t MSR_OC_MAILBOX       = 0x00000150U;
inline constexpr uint32_t MSR_FLEX_RATIO       = 0x00000194U;
inline constexpr uint32_t MSR_RAPL_POWER_UNIT  = 0x00000606U;
inline constexpr uint32_t MSR_PKG_POWER_LIMIT  = 0x00000610U;
inline constexpr uint32_t MSR_PKG_ENERGY_STAT  = 0x00000611U;
inline constexpr uint32_t MSR_PKG_POWER_INFO   = 0x00000614U;

// MSR 0x610 (MSR_PKG_POWER_LIMIT) bit masks
inline constexpr uint64_t PL_POWER_MASK        = 0x0000000000007FFFULL; // bits [14:0]
inline constexpr uint64_t PL1_ENABLE_BIT       = (1ULL << 15);
inline constexpr uint64_t PL1_CLAMP_BIT        = (1ULL << 16);
inline constexpr uint64_t PL2_SHIFT            = 32ULL;
inline constexpr uint64_t PL2_ENABLE_BIT       = (1ULL << 47);
inline constexpr uint64_t PL2_CLAMP_BIT        = (1ULL << 48);
inline constexpr uint64_t PL_LOCK_BIT          = (1ULL << 63);

// MSR 0x194 (MSR_FLEX_RATIO) overclocking/undervolt lock bit
inline constexpr uint64_t FLEX_OC_LOCK_BIT     = (1ULL << 20);

// MSR 0x150 (OC Mailbox) command encoding
inline constexpr uint64_t OC_CMD_RUN_BUSY      = (1ULL << 63);
inline constexpr uint64_t OC_CMD_READ_VOLTAGE  = 0x10ULL;
inline constexpr uint64_t OC_CMD_WRITE_VOLTAGE = 0x11ULL;
inline constexpr uint32_t OC_POLL_LIMIT        = 2048U;

// PreXure hard safety rails (prevents dangerous overvolts or unbootable clamps)
inline constexpr int16_t  UV_MIN_SAFE_MV       = -150;
inline constexpr int16_t  UV_MAX_SAFE_MV       = 0;
inline constexpr uint32_t PL_MIN_SAFE_MW       = 2000U;   // 2.0 W floor
inline constexpr uint32_t PL_MAX_SAFE_MW       = 125000U; // 125.0 W ceiling

inline void cpu_pause() noexcept {
    asm volatile("pause" ::: "memory");
}

inline bool is_vendor_power_msr(uint32_t msr) noexcept {
    return msr == MSR_OC_MAILBOX
        || msr == MSR_FLEX_RATIO
        || msr == MSR_RAPL_POWER_UNIT
        || msr == MSR_PKG_POWER_LIMIT
        || msr == MSR_PKG_ENERGY_STAT
        || msr == MSR_PKG_POWER_INFO;
}

inline bool probe_intel_bare_metal(CpuIdentity& id) noexcept {
    if (skyhawk_cpu_probe(&id) != SHIM_OK) {
        return false;
    }
    return (id.is_intel == 1U)
        && (id.has_msr == 1U)
        && (id.is_hypervisor == 0U)
        && (id.family == 6U);
}

inline int32_t validate_power_msr_access() noexcept {
    CpuIdentity id{};
    skyhawk_cpu_probe(&id);

    if (id.is_intel == 0U || id.has_msr == 0U || id.family != 6U) {
        return SHIM_ERR_UNSUPPORTED_CPU;
    }
    if (id.is_hypervisor != 0U) {
        return SHIM_ERR_HYPERVISOR_BLOCKED;
    }
    return SHIM_OK;
}

/// Convert raw RAPL power field to milliwatts: (raw * 1000) / 2^shift
constexpr uint32_t rapl_raw_to_mw(uint64_t raw_field, uint8_t shift) noexcept {
    if (shift >= 32U) {
        return 0U;
    }
    const uint64_t scaled = (raw_field & PL_POWER_MASK) * 1000ULL;
    return static_cast<uint32_t>(scaled >> shift);
}

/// Convert milliwatts to rounded 15-bit RAPL power field: round((mw * 2^shift) / 1000)
constexpr uint64_t rapl_mw_to_raw(uint32_t mw, uint8_t shift) noexcept {
    if (shift >= 32U) {
        return 0ULL;
    }
    const uint64_t raw = ((static_cast<uint64_t>(mw) << shift) + 500ULL) / 1000ULL;
    return raw & PL_POWER_MASK;
}

/// Pack signed millivolts (<= 0) into Intel's 11-bit 1/1024 V offset at bits [31:21].
/// Matches VoltageShift encoding: round(mv * 1.024) shifted left by 21 bits.
constexpr uint32_t pack_oc_voltage_offset(int16_t offset_mv) noexcept {
    const int32_t mv = static_cast<int32_t>(offset_mv);
    const int32_t steps = (mv < 0)
        ? ((mv * 1024 - 500) / 1000)
        : ((mv * 1024 + 500) / 1000);
    const uint32_t eleven_bit = static_cast<uint32_t>(steps) & 0x7FFU;
    return eleven_bit << 21U;
}

/// Unpack Intel's 11-bit 1/1024 V signed offset at bits [31:21] back to millivolts.
constexpr int16_t unpack_oc_voltage_offset(uint64_t msr_value) noexcept {
    // Arithmetic right shift of top 11 bits of the low 32-bit dword sign-extends cleanly.
    const int32_t raw_low = static_cast<int32_t>(static_cast<uint32_t>(msr_value));
    const int32_t steps = raw_low >> 21;
    const int32_t mv = (steps < 0)
        ? ((steps * 1000 - 512) / 1024)
        : ((steps * 1000 + 512) / 1024);
    return static_cast<int16_t>(mv);
}

inline int32_t wait_oc_mailbox_ready(uint64_t& response_out) noexcept {
    for (uint32_t i = 0; i < OC_POLL_LIMIT; ++i) {
        const uint64_t val = skyhawk_rdmsr_raw(MSR_OC_MAILBOX);
        if ((val & OC_CMD_RUN_BUSY) == 0ULL) {
            response_out = val;
            return SHIM_OK;
        }
        cpu_pause();
    }
    return SHIM_ERR_MAILBOX_BUSY;
}

} // namespace skyhawk::hw

extern "C" {

void skyhawk_cpuid(uint32_t leaf, uint32_t subleaf, CpuidResult* out) {
    if (out == nullptr) {
        return;
    }

    uint32_t eax = 0U;
    uint32_t ebx = 0U;
    uint32_t ecx = 0U;
    uint32_t edx = 0U;

    asm volatile(
        "cpuid"
        : "=a"(eax), "=b"(ebx), "=c"(ecx), "=d"(edx)
        : "a"(leaf), "c"(subleaf)
    );

    out->eax = eax;
    out->ebx = ebx;
    out->ecx = ecx;
    out->edx = edx;
}

int32_t skyhawk_cpu_probe(CpuIdentity* out) {
    if (out == nullptr) {
        return SHIM_ERR_NULL_PTR;
    }

    *out = CpuIdentity{};

    CpuidResult leaf0{};
    skyhawk_cpuid(0U, 0U, &leaf0);
    out->max_basic_leaf = leaf0.eax;

    // Vendor string order: EBX, EDX, ECX (12 ASCII bytes)
    auto copy_u32 = [](char* dst, uint32_t reg) noexcept {
        dst[0] = static_cast<char>((reg >> 0U)  & 0xFFU);
        dst[1] = static_cast<char>((reg >> 8U)  & 0xFFU);
        dst[2] = static_cast<char>((reg >> 16U) & 0xFFU);
        dst[3] = static_cast<char>((reg >> 24U) & 0xFFU);
    };

    copy_u32(&out->vendor[0], leaf0.ebx);
    copy_u32(&out->vendor[4], leaf0.edx);
    copy_u32(&out->vendor[8], leaf0.ecx);
    out->vendor[12] = '\0';

    // "GenuineIntel" == EBX:0x756e6547, EDX:0x49656e69, ECX:0x6c65746e
    out->is_intel = (leaf0.ebx == 0x756E6547U
                  && leaf0.edx == 0x49656E69U
                  && leaf0.ecx == 0x6C65746EU) ? 1U : 0U;

    if (out->max_basic_leaf >= 1U) {
        CpuidResult leaf1{};
        skyhawk_cpuid(1U, 0U, &leaf1);

        const uint32_t base_family = (leaf1.eax >> 8U) & 0x0FU;
        const uint32_t ext_family  = (leaf1.eax >> 20U) & 0xFFU;
        const uint32_t base_model  = (leaf1.eax >> 4U) & 0x0FU;
        const uint32_t ext_model   = (leaf1.eax >> 16U) & 0x0FU;

        out->stepping = leaf1.eax & 0x0FU;
        out->family   = (base_family == 0x0FU) ? (base_family + ext_family) : base_family;
        out->model    = (base_family == 0x06U || base_family == 0x0FU)
                        ? ((ext_model << 4U) | base_model)
                        : base_model;

        out->has_msr       = ((leaf1.edx & (1U << 5U)) != 0U) ? 1U : 0U;
        out->is_hypervisor = ((leaf1.ecx & (1U << 31U)) != 0U) ? 1U : 0U;
    }

    // Intel Thermal & Power Management leaf (HWP / Speed Shift)
    if (out->is_intel != 0U && out->max_basic_leaf >= 6U) {
        CpuidResult leaf6{};
        skyhawk_cpuid(6U, 0U, &leaf6);
        out->has_hwp = ((leaf6.eax & (1U << 7U)) != 0U) ? 1U : 0U;
    }

    // Processor Frequency Information leaf (Skylake/Kaby Lake+)
    if (out->is_intel != 0U && out->max_basic_leaf >= 0x16U) {
        CpuidResult leaf16{};
        skyhawk_cpuid(0x16U, 0U, &leaf16);
        out->base_mhz = leaf16.eax & 0xFFFFU;
        out->max_mhz  = leaf16.ebx & 0xFFFFU;
    }

    return SHIM_OK;
}

uint64_t skyhawk_rdmsr_raw(uint32_t msr) {
    uint32_t low = 0U;
    uint32_t high = 0U;

    asm volatile(
        "rdmsr"
        : "=a"(low), "=d"(high)
        : "c"(msr)
    );

    return (static_cast<uint64_t>(high) << 32ULL) | static_cast<uint64_t>(low);
}

void skyhawk_wrmsr_raw(uint32_t msr, uint64_t value) {
    const uint32_t low  = static_cast<uint32_t>(value & 0xFFFFFFFFULL);
    const uint32_t high = static_cast<uint32_t>(value >> 32ULL);

    asm volatile(
        "wrmsr"
        :
        : "c"(msr), "a"(low), "d"(high)
        : "memory"
    );
}

int32_t skyhawk_rdmsr_safe(uint32_t msr, uint64_t* out_value) {
    if (out_value == nullptr) {
        return SHIM_ERR_NULL_PTR;
    }

    CpuIdentity id{};
    skyhawk_cpu_probe(&id);

    if (id.has_msr == 0U) {
        return SHIM_ERR_UNSUPPORTED_CPU;
    }

    if (skyhawk::hw::is_vendor_power_msr(msr)) {
        if (id.is_intel == 0U || id.family != 6U) {
            return SHIM_ERR_UNSUPPORTED_CPU;
        }
        if (id.is_hypervisor != 0U) {
            return SHIM_ERR_HYPERVISOR_BLOCKED;
        }
    }

    *out_value = skyhawk_rdmsr_raw(msr);
    return SHIM_OK;
}

int32_t skyhawk_wrmsr_safe(uint32_t msr, uint64_t value) {
    CpuIdentity id{};
    skyhawk_cpu_probe(&id);

    if (id.has_msr == 0U) {
        return SHIM_ERR_UNSUPPORTED_CPU;
    }

    if (skyhawk::hw::is_vendor_power_msr(msr)) {
        if (id.is_intel == 0U || id.family != 6U) {
            return SHIM_ERR_UNSUPPORTED_CPU;
        }
        if (id.is_hypervisor != 0U) {
            return SHIM_ERR_HYPERVISOR_BLOCKED;
        }
    }

    skyhawk_wrmsr_raw(msr, value);
    return SHIM_OK;
}

int32_t skyhawk_rapl_read(RaplStatus* out) {
    if (out == nullptr) {
        return SHIM_ERR_NULL_PTR;
    }

    *out = RaplStatus{};

    const int32_t status = skyhawk::hw::validate_power_msr_access();
    if (status != SHIM_OK) {
        return status;
    }

    const uint64_t unit_msr   = skyhawk_rdmsr_raw(skyhawk::hw::MSR_RAPL_POWER_UNIT);
    const uint64_t limit_msr  = skyhawk_rdmsr_raw(skyhawk::hw::MSR_PKG_POWER_LIMIT);
    const uint64_t energy_msr = skyhawk_rdmsr_raw(skyhawk::hw::MSR_PKG_ENERGY_STAT);
    const uint64_t info_msr   = skyhawk_rdmsr_raw(skyhawk::hw::MSR_PKG_POWER_INFO);

    const uint8_t p_shift = static_cast<uint8_t>(unit_msr & 0x0FULL);
    const uint8_t e_shift = static_cast<uint8_t>((unit_msr >> 8ULL) & 0x1FULL);

    out->supported         = 1U;
    out->locked            = ((limit_msr & skyhawk::hw::PL_LOCK_BIT) != 0ULL) ? 1U : 0U;
    out->pl1_enabled       = ((limit_msr & skyhawk::hw::PL1_ENABLE_BIT) != 0ULL) ? 1U : 0U;
    out->pl1_clamped       = ((limit_msr & skyhawk::hw::PL1_CLAMP_BIT) != 0ULL) ? 1U : 0U;
    out->pl2_enabled       = ((limit_msr & skyhawk::hw::PL2_ENABLE_BIT) != 0ULL) ? 1U : 0U;
    out->pl2_clamped       = ((limit_msr & skyhawk::hw::PL2_CLAMP_BIT) != 0ULL) ? 1U : 0U;
    out->power_unit_shift  = p_shift;
    out->energy_unit_shift = e_shift;
    out->pl1_mw            = skyhawk::hw::rapl_raw_to_mw(limit_msr, p_shift);
    out->pl2_mw            = skyhawk::hw::rapl_raw_to_mw(limit_msr >> skyhawk::hw::PL2_SHIFT, p_shift);
    out->tdp_mw            = skyhawk::hw::rapl_raw_to_mw(info_msr, p_shift);
    out->energy_raw        = static_cast<uint32_t>(energy_msr & 0xFFFFFFFFULL);

    return SHIM_OK;
}

int32_t skyhawk_rapl_clamp(uint32_t pl1_mw, uint32_t pl2_mw, uint8_t enable_clamp) {
    if (pl1_mw < skyhawk::hw::PL_MIN_SAFE_MW
        || pl1_mw > skyhawk::hw::PL_MAX_SAFE_MW
        || pl2_mw < pl1_mw
        || pl2_mw > skyhawk::hw::PL_MAX_SAFE_MW) {
        return SHIM_ERR_OUT_OF_RANGE;
    }

    const int32_t status = skyhawk::hw::validate_power_msr_access();
    if (status != SHIM_OK) {
        return status;
    }

    const uint64_t limit_msr = skyhawk_rdmsr_raw(skyhawk::hw::MSR_PKG_POWER_LIMIT);
    if ((limit_msr & skyhawk::hw::PL_LOCK_BIT) != 0ULL) {
        return SHIM_ERR_MSR_LOCKED;
    }

    const uint64_t unit_msr = skyhawk_rdmsr_raw(skyhawk::hw::MSR_RAPL_POWER_UNIT);
    const uint8_t p_shift   = static_cast<uint8_t>(unit_msr & 0x0FULL);

    const uint64_t pl1_raw = skyhawk::hw::rapl_mw_to_raw(pl1_mw, p_shift);
    const uint64_t pl2_raw = skyhawk::hw::rapl_mw_to_raw(pl2_mw, p_shift);

    // Preserve OEM time windows (bits [23:17], [55:49]) and reserved bits via RMW.
    constexpr uint64_t CLEAR_MASK =
          skyhawk::hw::PL_POWER_MASK
        | skyhawk::hw::PL1_ENABLE_BIT
        | skyhawk::hw::PL1_CLAMP_BIT
        | (skyhawk::hw::PL_POWER_MASK << skyhawk::hw::PL2_SHIFT)
        | skyhawk::hw::PL2_ENABLE_BIT
        | skyhawk::hw::PL2_CLAMP_BIT;

    uint64_t updated = limit_msr & ~CLEAR_MASK;
    updated |= pl1_raw | skyhawk::hw::PL1_ENABLE_BIT;
    updated |= (pl2_raw << skyhawk::hw::PL2_SHIFT) | skyhawk::hw::PL2_ENABLE_BIT;

    if (enable_clamp != 0U) {
        updated |= skyhawk::hw::PL1_CLAMP_BIT | skyhawk::hw::PL2_CLAMP_BIT;
    }

    skyhawk_wrmsr_raw(skyhawk::hw::MSR_PKG_POWER_LIMIT, updated);
    return SHIM_OK;
}

uint32_t skyhawk_rapl_delta_mw(
    uint32_t energy_start,
    uint32_t energy_end,
    uint32_t elapsed_ms,
    uint8_t  energy_unit_shift
) {
    if (elapsed_ms == 0U || energy_unit_shift >= 32U) {
        return 0U;
    }

    // Unsigned 32-bit subtraction naturally handles counter wrap-around.
    const uint32_t delta_ticks = energy_end - energy_start;

    // microjoules = (delta_ticks * 1_000_000) / 2^energy_unit_shift
    // milliwatts  = microjoules / elapsed_ms
    const uint64_t energy_uj = (static_cast<uint64_t>(delta_ticks) * 1000000ULL) >> energy_unit_shift;
    return static_cast<uint32_t>(energy_uj / static_cast<uint64_t>(elapsed_ms));
}

int32_t skyhawk_oc_read_voltage_mv(uint8_t plane, int16_t* out_mv) {
    if (out_mv == nullptr) {
        return SHIM_ERR_NULL_PTR;
    }
    if (plane > static_cast<uint8_t>(PLANE_ANALOG_IO)) {
        return SHIM_ERR_OUT_OF_RANGE;
    }

    const int32_t status = skyhawk::hw::validate_power_msr_access();
    if (status != SHIM_OK) {
        return status;
    }

    const uint64_t cmd = skyhawk::hw::OC_CMD_RUN_BUSY
                       | (static_cast<uint64_t>(plane) << 40ULL)
                       | (skyhawk::hw::OC_CMD_READ_VOLTAGE << 32ULL);

    skyhawk_wrmsr_raw(skyhawk::hw::MSR_OC_MAILBOX, cmd);

    uint64_t resp = 0ULL;
    const int32_t poll_status = skyhawk::hw::wait_oc_mailbox_ready(resp);
    if (poll_status != SHIM_OK) {
        return poll_status;
    }

    *out_mv = skyhawk::hw::unpack_oc_voltage_offset(resp);
    return SHIM_OK;
}

int32_t skyhawk_oc_set_voltage_mv(uint8_t plane, int16_t offset_mv) {
    if (plane > static_cast<uint8_t>(PLANE_ANALOG_IO)) {
        return SHIM_ERR_OUT_OF_RANGE;
    }
    if (offset_mv < skyhawk::hw::UV_MIN_SAFE_MV || offset_mv > skyhawk::hw::UV_MAX_SAFE_MV) {
        return SHIM_ERR_OUT_OF_RANGE;
    }

    const int32_t status = skyhawk::hw::validate_power_msr_access();
    if (status != SHIM_OK) {
        return status;
    }

    // Respect firmware Plundervolt / OC_LOCK (MSR 0x194 bit 20)
    const uint64_t flex_ratio = skyhawk_rdmsr_raw(skyhawk::hw::MSR_FLEX_RATIO);
    if ((flex_ratio & skyhawk::hw::FLEX_OC_LOCK_BIT) != 0ULL) {
        return SHIM_ERR_MSR_LOCKED;
    }

    const uint32_t packed_offset = skyhawk::hw::pack_oc_voltage_offset(offset_mv);
    const uint64_t cmd = skyhawk::hw::OC_CMD_RUN_BUSY
                       | (static_cast<uint64_t>(plane) << 40ULL)
                       | (skyhawk::hw::OC_CMD_WRITE_VOLTAGE << 32ULL)
                       | static_cast<uint64_t>(packed_offset);

    skyhawk_wrmsr_raw(skyhawk::hw::MSR_OC_MAILBOX, cmd);

    uint64_t resp = 0ULL;
    return skyhawk::hw::wait_oc_mailbox_ready(resp);
}

} // extern "C"