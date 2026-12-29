#include <windows.h>

#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <shared_mutex>
#include <unordered_map>
#include <vector>

// Only the diagnostic report reads the totals. In normal play these
// counters serve as once flags. Avoid a shared locked RMW per guest fault.
namespace sandy_lab {
inline std::atomic<bool> profile{false};
inline bool first(std::atomic<uint64_t>& count) noexcept {
    if (!profile.load(std::memory_order_relaxed) &&
        count.load(std::memory_order_relaxed) != 0) return false;
    return count.fetch_add(1, std::memory_order_relaxed) == 0;
}
}
#include "isa_jit_patch.h"

namespace {
struct Mapping {
    std::size_t references = 1;
    uint32_t size = 0;
    void* isa_stubs = nullptr;
    void* count_stubs = nullptr;
};

std::shared_mutex mappings_mutex;
std::unordered_map<uint8_t*, Mapping> mappings;

constexpr std::size_t kMaxGuestRanges = 64;
struct AtomicGuestRange {
    std::atomic<uintptr_t> base{0};
    std::atomic<uint32_t> size{0};
};
AtomicGuestRange guest_ranges[kMaxGuestRanges];
std::atomic<std::size_t> guest_range_count{0};

bool lockfree_veh_enabled() noexcept {
    static const bool on = []() {
        const char* v = std::getenv("SANDY_LOCKFREE_VEH");
        return !(v && v[0] == '0' && v[1] == '\0');
    }();
    return on;
}

void publish_guest_range(uint8_t* base, uint32_t size) noexcept {
    const auto addr = reinterpret_cast<uintptr_t>(base);
    const std::size_t n = guest_range_count.load(std::memory_order_relaxed);
    for (std::size_t i = 0; i < n; ++i) {
        if (guest_ranges[i].base.load(std::memory_order_relaxed) == addr) {
            guest_ranges[i].size.store(size, std::memory_order_release);
            return;
        }
    }
    if (n < kMaxGuestRanges) {
        guest_ranges[n].base.store(addr, std::memory_order_relaxed);
        guest_ranges[n].size.store(size, std::memory_order_release);
        guest_range_count.store(n + 1, std::memory_order_release);
    }
}

void retract_guest_range(uint8_t* base) noexcept {
    const auto addr = reinterpret_cast<uintptr_t>(base);
    const std::size_t n = guest_range_count.load(std::memory_order_relaxed);
    for (std::size_t i = 0; i < n; ++i) {
        if (guest_ranges[i].base.load(std::memory_order_relaxed) == addr) {
            guest_ranges[i].size.store(0, std::memory_order_release);
            return;
        }
    }
}

constexpr std::size_t kUdSlots = 8192;
struct alignas(32) UdSlot {
    std::atomic<uint64_t> rip{0};
    std::atomic<uint64_t> hits{0};
    uint32_t rva = 0;
    uint32_t img_size = 0;
    uint8_t bytes[8]{};
};

UdSlot ud_slots[kUdSlots];
std::atomic<uint64_t> ud_total{0};
std::atomic<uint64_t> ud_overflow{0};
std::atomic<ULONGLONG> ud_last_report_ms{0};
std::atomic<ULONGLONG> ud_start_ms{0};
// Always-on lightweight VEH trap counter (zero allocation, relaxed atomic on handled #UD only).
std::atomic<uint64_t> veh_hits{0};
std::atomic<uint64_t> veh_last_hits{0};
std::atomic<ULONGLONG> veh_last_log_ms{0};

void note_veh_hit(bool force) noexcept {
    const uint64_t total = force ? veh_hits.load(std::memory_order_relaxed)
                                 : veh_hits.fetch_add(1, std::memory_order_relaxed) + 1;
    if (total == 0) return;
    if (!force && (total & 0xFFFu) != 0) return;
    const ULONGLONG now = GetTickCount64();
    ULONGLONG prev_ms = veh_last_log_ms.load(std::memory_order_relaxed);
    if (prev_ms == 0) {
        veh_last_log_ms.compare_exchange_strong(prev_ms, now, std::memory_order_relaxed);
        if (!force) return;
        prev_ms = now;
    }
    if (!force) {
        if (now - prev_ms < 60000) return;
        if (!veh_last_log_ms.compare_exchange_strong(prev_ms, now, std::memory_order_acq_rel)) return;
    }
    const uint64_t prev_hits = veh_last_hits.exchange(total, std::memory_order_relaxed);
    const uint64_t delta = total - prev_hits;
    if (delta == 0 && !force) return;
    const double secs = (now > prev_ms ? (now - prev_ms) : 1) / 1000.0;
    std::fprintf(stderr, "[rt] cpu: VEH emulation total=%llu delta=%llu (%.1f/s)\n",
        static_cast<unsigned long long>(total),
        static_cast<unsigned long long>(delta),
        force ? 0.0 : delta / secs);
    std::fflush(stderr);
}

bool ud_profile_enabled() noexcept {
    static const bool enabled = []() {
        const char* v = std::getenv("SANDY_UD_PROFILE");
        return v && v[0] == '1' && v[1] == '\0';
    }();
    return enabled;
}

void dump_ud_profile(bool force) noexcept {
    const ULONGLONG now = GetTickCount64();
    ULONGLONG expected_start = 0;
    ud_start_ms.compare_exchange_strong(expected_start, now, std::memory_order_relaxed);
    const ULONGLONG start = ud_start_ms.load(std::memory_order_relaxed);
    ULONGLONG prev = ud_last_report_ms.load(std::memory_order_relaxed);
    if (prev == 0) {
        ud_last_report_ms.compare_exchange_strong(prev, now, std::memory_order_relaxed);
        if (!force) return;
    }
    if (!force) {
        if (now - prev < 5000) return;
        if (!ud_last_report_ms.compare_exchange_strong(prev, now, std::memory_order_acq_rel)) return;
    }

    const uint64_t total = ud_total.load(std::memory_order_relaxed);
    if (total == 0) return;
    const uint64_t avx2_cnt = rt::avx2_emulation::count(rt::avx2_emulation::Category::avx2).load(std::memory_order_relaxed);
    const uint64_t fma3_cnt = rt::avx2_emulation::count(rt::avx2_emulation::Category::fma3).load(std::memory_order_relaxed);
    const uint64_t f16c_cnt = rt::avx2_emulation::count(rt::avx2_emulation::Category::f16c).load(std::memory_order_relaxed);

    struct Entry {
        uint64_t hits;
        uint32_t rva;
        uint32_t img_size;
        uint8_t bytes[8];
    };
    std::vector<Entry> top;
    top.reserve(256);
    for (const auto& s : ud_slots) {
        if (s.rip.load(std::memory_order_acquire) == 0) continue;
        const uint64_t h = s.hits.load(std::memory_order_relaxed);
        if (h == 0) continue;
        Entry e{};
        e.hits = h;
        e.rva = s.rva;
        e.img_size = s.img_size;
        std::memcpy(e.bytes, s.bytes, sizeof(e.bytes));
        top.push_back(e);
    }
    std::sort(top.begin(), top.end(), [](const Entry& a, const Entry& b) { return a.hits > b.hits; });
    if (top.size() > 16) top.resize(16);

    const ULONGLONG elapsed_ms = now > start ? (now - start) : 1;
    std::fprintf(stderr,
        "[ud-prof] elapsed=%.1fs total=%llu (%.0f/s) ovf=%llu | avx2=%llu fma3=%llu f16c=%llu",
        elapsed_ms / 1000.0,
        static_cast<unsigned long long>(total),
        total * 1000.0 / elapsed_ms,
        static_cast<unsigned long long>(ud_overflow.load(std::memory_order_relaxed)),
        static_cast<unsigned long long>(avx2_cnt),
        static_cast<unsigned long long>(fma3_cnt),
        static_cast<unsigned long long>(f16c_cnt));
    for (uint8_t op = 1; op <= static_cast<uint8_t>(rt::bmi_emulation::Op::lzcnt); ++op) {
        const auto bop = static_cast<rt::bmi_emulation::Op>(op);
        const uint64_t c = rt::bmi_emulation::count(bop).load(std::memory_order_relaxed);
        if (c > 0) {
            const char* tag = (bop == rt::bmi_emulation::Op::movbe_load) ? "MOVBE_LD"
                            : (bop == rt::bmi_emulation::Op::movbe_store) ? "MOVBE_ST"
                            : rt::bmi_emulation::name(bop);
            std::fprintf(stderr, " %s=%llu", tag, static_cast<unsigned long long>(c));
        }
    }
    std::fprintf(stderr, "\n");
    for (std::size_t i = 0; i < top.size(); ++i) {
        const auto& e = top[i];
        std::fprintf(stderr,
            "[ud-prof]   #%zu img=0x%x rva=0x%x hits=%llu (%.1f%%) bytes=%02X %02X %02X %02X %02X %02X %02X %02X\n",
            i + 1, e.img_size, e.rva, static_cast<unsigned long long>(e.hits),
            100.0 * e.hits / total,
            e.bytes[0], e.bytes[1], e.bytes[2], e.bytes[3], e.bytes[4], e.bytes[5], e.bytes[6], e.bytes[7]);
    }
    std::fflush(stderr);
}

void record_ud_site(uint64_t rip, uint32_t rva, uint32_t img_size) noexcept {
    const uint64_t n = ud_total.fetch_add(1, std::memory_order_relaxed) + 1;
    uint64_t idx = ((rip >> 2) ^ (rip >> 13)) & (kUdSlots - 1);
    bool recorded = false;
    for (std::size_t probe = 0; probe < 32; ++probe) {
        UdSlot& s = ud_slots[(idx + probe) & (kUdSlots - 1)];
        uint64_t cur = s.rip.load(std::memory_order_acquire);
        if (cur == rip) {
            s.hits.fetch_add(1, std::memory_order_relaxed);
            recorded = true;
            break;
        }
        if (cur == 0) {
            uint64_t expected = 0;
            if (s.rip.compare_exchange_strong(expected, ~uint64_t(0), std::memory_order_acq_rel)) {
                s.rva = rva;
                s.img_size = img_size;
                rt::avx2_emulation::detail::safe_read(rip, s.bytes, sizeof(s.bytes), nullptr);
                s.rip.store(rip, std::memory_order_release);
                s.hits.fetch_add(1, std::memory_order_relaxed);
                recorded = true;
                break;
            }
            cur = s.rip.load(std::memory_order_acquire);
            if (cur == rip) {
                s.hits.fetch_add(1, std::memory_order_relaxed);
                recorded = true;
                break;
            }
        }
    }
    if (!recorded) ud_overflow.fetch_add(1, std::memory_order_relaxed);
    if ((n & 0x3FFFu) == 0) dump_ud_profile(false);
}

LONG CALLBACK emulate_guest(EXCEPTION_POINTERS* info) {
    auto* record = info->ExceptionRecord;
    if (record->ExceptionCode != STATUS_ILLEGAL_INSTRUCTION) return EXCEPTION_CONTINUE_SEARCH;
    const auto rip = static_cast<uintptr_t>(info->ContextRecord->Rip);
    uint32_t hit_rva = 0;
    uint32_t hit_size = 0;
    if (lockfree_veh_enabled()) {
        const std::size_t n = guest_range_count.load(std::memory_order_acquire);
        for (std::size_t i = 0; i < n; ++i) {
            const uintptr_t b = guest_ranges[i].base.load(std::memory_order_relaxed);
            const uint32_t sz = guest_ranges[i].size.load(std::memory_order_acquire);
            if (sz != 0 && rip - b < sz) {
                hit_rva = static_cast<uint32_t>(rip - b);
                hit_size = sz;
                break;
            }
        }
        if (hit_size == 0) return EXCEPTION_CONTINUE_SEARCH;
    } else {
        std::shared_lock lock(mappings_mutex);
        for (const auto& entry : mappings) {
            const auto off = rip - reinterpret_cast<uintptr_t>(entry.first);
            if (off < entry.second.size) {
                hit_rva = static_cast<uint32_t>(off);
                hit_size = entry.second.size;
                break;
            }
        }
        if (hit_size == 0) return EXCEPTION_CONTINUE_SEARCH;
    }

    LONG result = rt::avx2_emulation::handler(info);
    if (result == EXCEPTION_CONTINUE_SEARCH && record->ExceptionCode == STATUS_ILLEGAL_INSTRUCTION) {
        result = rt::bmi_emulation::handler(info);
    }
    if (result == EXCEPTION_CONTINUE_EXECUTION) {
        note_veh_hit(false);
        if (ud_profile_enabled()) {
            record_ud_site(rip, hit_rva, hit_size);
        }
    }
    return result;
}

struct CodeProtection {
    void* address;
    SIZE_T size;
    DWORD original;
};

struct WritableCode {
    std::vector<CodeProtection> ranges;
    bool restore() noexcept {
        bool ok = true;
        for (auto it = ranges.rbegin(); it != ranges.rend(); ++it) {
            DWORD previous = 0;
            if (!VirtualProtect(it->address, it->size, it->original, &previous)) ok = false;
        }
        ranges.clear();
        return ok;
    }
    ~WritableCode() { restore(); }
};

void release_mapping(uint8_t* base, const Mapping& mapping) {
    auto& table = rt::bmi_emulation::detail::ud2_table();
    {
        std::unique_lock lock(table.mutex);
        const auto lo = reinterpret_cast<uintptr_t>(base);
        std::erase_if(table.entries, [&](const auto& entry) {
            return entry.va >= lo && entry.va - lo < mapping.size;
        });
    }
    if (mapping.isa_stubs) VirtualFree(mapping.isa_stubs, 0, MEM_RELEASE);
    if (mapping.count_stubs) VirtualFree(mapping.count_stubs, 0, MEM_RELEASE);
}
}  // namespace

extern "C" int sandy_install() noexcept {
    if ((GetEnabledXStateFeatures() & XSTATE_MASK_AVX) == 0) return 0;
    static const auto cookie = []() {
        if (ud_profile_enabled()) {
            sandy_lab::profile.store(true, std::memory_order_relaxed);
            std::atexit([]() { dump_ud_profile(true); });
        }
        std::atexit([]() { note_veh_hit(true); });
        return AddVectoredExceptionHandler(1, emulate_guest);
    }();
    return cookie != nullptr;
}

static char last_isa_summary[512]{};

extern "C" int sandy_prepare(uint8_t* base, uint32_t size) noexcept {
    try {
        std::unique_lock lock(mappings_mutex);
        if (const auto it = mappings.find(base); it != mappings.end()) {
            ++it->second.references;
            return 1;
        }
        if (size < sizeof(IMAGE_DOS_HEADER)) return 0;
        const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(base);
        if (dos->e_magic != IMAGE_DOS_SIGNATURE || dos->e_lfanew <= 0 ||
            static_cast<uint64_t>(dos->e_lfanew) + sizeof(IMAGE_NT_HEADERS64) > size) return 0;
        const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(base + dos->e_lfanew);
        if (nt->Signature != IMAGE_NT_SIGNATURE || nt->OptionalHeader.Magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC)
            return 0;
        const auto* section = IMAGE_FIRST_SECTION(nt);
        if (reinterpret_cast<const uint8_t*>(section) - base +
            size_t(nt->FileHeader.NumberOfSections) * sizeof(*section) > size) return 0;

        WritableCode code;
        std::vector<std::pair<uint32_t, uint32_t>> executable;
        code.ranges.reserve(nt->FileHeader.NumberOfSections);
        executable.reserve(nt->FileHeader.NumberOfSections);
        for (unsigned i = 0; i < nt->FileHeader.NumberOfSections; ++i, ++section) {
            const auto rva = section->VirtualAddress;
            if (!(section->Characteristics & IMAGE_SCN_MEM_EXECUTE) || rva >= size) continue;
            const auto length = std::min(section->Misc.VirtualSize ? section->Misc.VirtualSize :
                section->SizeOfRawData, static_cast<DWORD>(size - rva));
            if (!length) continue;
            DWORD old = 0;
            if (!VirtualProtect(base + rva, length, PAGE_EXECUTE_WRITECOPY, &old)) return 0;
            code.ranges.push_back({base + rva, length, old});
            executable.emplace_back(rva, length);
        }
        const auto directory = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_EXCEPTION];
        const RUNTIME_FUNCTION* pdata = nullptr;
        uint32_t pdata_count = 0;
        if (directory.VirtualAddress && directory.VirtualAddress < size) {
            pdata = reinterpret_cast<const RUNTIME_FUNCTION*>(base + directory.VirtualAddress);
            pdata_count = std::min(directory.Size, static_cast<DWORD>(size - directory.VirtualAddress)) / sizeof(*pdata);
        }

        auto it = mappings.try_emplace(base, Mapping{1, size}).first;
        auto& mapping = it->second;
        bool ready = false;
        try {
            const auto isa = rt::isa_jit_patch::patch_image(base, size);
            mapping.isa_stubs = isa.stubs;
            const auto host = rt::bmi_emulation::detect_host();
            const auto counts = rt::bmi_emulation::patch_image(
                base, size, executable, pdata, pdata_count, !host.bmi1, !host.lzcnt);
            mapping.count_stubs = counts.stubs;
            const bool restored = code.restore();
            ready = restored && FlushInstructionCache(GetCurrentProcess(), base, size);
            char summary[512]{};
            std::snprintf(summary, sizeof(summary),
                "guest ISA: %zu in-place, %zu BMI (%zu dead-flags), %zu AVX2 (%zu 4B, %zu dead-reg), %zu FMA3 (%zu zero-spill, %zu dead-reg, %zu fused/%zu zsp), %zu F16C, %zu CNT4B; %zu TZCNT, %zu LZCNT",
                isa.inplace_sites, isa.bmi_stubs, isa.bmi_dead_flags, isa.avx2_stubs, isa.avx2_fused_4b,
                isa.avx2_dead_reg, isa.fma3_stubs, isa.fma3_zero_spill, isa.fma3_dead_reg,
                isa.fma3_leaf_funcs, isa.fma3_runs_zero_spill,
                isa.f16c_stubs, isa.cnt_fused_4b, counts.tzcnt_sites, counts.lzcnt_sites);
            std::fprintf(stderr, "%s\n", summary);
            {
                std::size_t n = std::strlen(summary);
                if (n >= sizeof(last_isa_summary)) n = sizeof(last_isa_summary) - 1;
                std::memcpy(last_isa_summary, summary, n);
                last_isa_summary[n] = '\0';
            }
        } catch (...) {
            ready = false;
        }
        if (ready) {
            publish_guest_range(base, size);
        } else {
            release_mapping(base, mapping);
            mappings.erase(it);
        }
        return ready;
    } catch (...) {
        return 0;
    }
}

extern "C" void sandy_register_range(uint8_t* base, uint32_t size) noexcept {
    if (!base || size == 0) return;
    std::unique_lock lock(mappings_mutex);
    mappings.try_emplace(base, Mapping{1, size});
    publish_guest_range(base, size);
}

extern "C" uint64_t sandy_veh_hits() noexcept {
    return veh_hits.load(std::memory_order_relaxed);
}

extern "C" std::size_t sandy_isa_summary(char* out, std::size_t cap) noexcept {
    if (!out || cap == 0) return 0;
    std::unique_lock lock(mappings_mutex);
    std::size_t n = std::strlen(last_isa_summary);
    if (n >= cap) n = cap - 1;
    std::memcpy(out, last_isa_summary, n);
    out[n] = '\0';
    return n;
}

extern "C" void sandy_unmap(uint8_t* base) noexcept {
    std::unique_lock lock(mappings_mutex);
    const auto it = mappings.find(base);
    if (it != mappings.end() && --it->second.references == 0) {
        retract_guest_range(base);
        release_mapping(base, it->second);
        mappings.erase(it);
    }
}

// Live execution self-test for Sandy Bridge AOT dead-YMM, dead-EFLAGS, and zero-spill passes.
// Returns 0 on full pass, or a non-zero failing test code.
extern "C" int sandy_aot_selftest() noexcept {
    using namespace rt::isa_jit_patch::detail;
    const rt::bmi_emulation::Host no_bmi{false, false, false, false};
    const rt::avx2_emulation::Host no_avx2{false, false, false};

    auto exec_stub = [](const std::vector<uint8_t>& body, auto fn_call) -> bool {
        void* mem = VirtualAlloc(nullptr, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
        if (!mem) return false;
        std::memcpy(mem, body.data(), body.size());
        FlushInstructionCache(GetCurrentProcess(), mem, body.size());
        const bool ok = fn_call(mem);
        VirtualFree(mem, 0, MEM_RELEASE);
        return ok;
    };

    // Test 1: vfmadd231ps xmm0, xmm1, xmm2 (C4 E2 71 B8 C2) with dead YMM3 -> ZERO stack ops, exact math, YMM4 untouched.
    {
        const uint8_t code[] = {
            0xC4, 0xE2, 0x71, 0xB8, 0xC2,  // vfmadd231ps xmm0, xmm1, xmm2
            0xC5, 0xE4, 0x57, 0xDB,        // vxorps ymm3, ymm3, ymm3 (kills ymm3!)
            0xC3                           // ret
        };
        struct Ins { uint32_t pos; uint8_t ilen; uint8_t tz_lz; };
        const std::vector<Ins> insns = {{0, 5, 0}, {5, 4, 0}, {9, 1, 0}};
        const uint16_t dead = find_dead_ymms_after(code, insns, 1);
        if ((dead & (1u << 3)) == 0) return 101;
        if ((dead & (1u << 4)) != 0) return 102;
        const auto d = rt::avx2_emulation::decode(code, 5);
        std::vector<uint8_t> stub;
        if (!emit_avx2_fma_body(stub, d, 0x1000, 0x2000, no_avx2, dead, false)) return 103;
        // Must contain NO lea rsp (0x48 0x8D 0x64 0x24)!
        for (std::size_t i = 0; i + 3 < stub.size(); ++i) {
            if (stub[i] == 0x48 && stub[i + 1] == 0x8D && stub[i + 2] == 0x64 && stub[i + 3] == 0x24) return 104;
        }
        // Build callable wrapper: float* in RCX (a=xmm1, b=xmm2, c=xmm0 -> out=[rcx])
        std::vector<uint8_t> fn;
        // vmovups xmm0, [rcx]; vmovups xmm1, [rcx+16]; vmovups xmm2, [rcx+32]; vmovups xmm4, [rcx+48]
        fn.insert(fn.end(), {0xC5, 0xF8, 0x10, 0x01, 0xC5, 0xF8, 0x10, 0x49, 0x10,
                             0xC5, 0xF8, 0x10, 0x51, 0x20, 0xC5, 0xF8, 0x10, 0x61, 0x30});
        fn.insert(fn.end(), stub.begin(), stub.end());
        // vmovups [rcx], xmm0; vmovups [rcx+48], xmm4; vzeroupper; ret
        fn.insert(fn.end(), {0xC5, 0xF8, 0x11, 0x01, 0xC5, 0xF8, 0x11, 0x61, 0x30, 0xC5, 0xF8, 0x77, 0xC3});
        float buf[16] = {
            1.5f, -2.0f, 3.0f, 4.0f,    // c (xmm0)
            2.0f,  5.0f, -1.0f, 0.5f,   // a (xmm1)
            3.0f,  4.0f, 6.0f, 8.0f,    // b (xmm2)
            9.0f, 10.0f, 11.0f, 12.0f   // sentinel (xmm4)
        };
        const bool ok = exec_stub(fn, [&](void* p) {
            reinterpret_cast<void(*)(float*)>(p)(buf);
            return buf[0] == 7.5f && buf[1] == 18.0f && buf[2] == -3.0f && buf[3] == 8.0f &&
                   buf[12] == 9.0f && buf[13] == 10.0f && buf[14] == 11.0f && buf[15] == 12.0f;
        });
        if (!ok) return 105;
    }

    // Test 2: Live YMM3 (read before write) must NOT be marked dead!
    {
        const uint8_t code[] = {
            0xC4, 0xE2, 0x71, 0xB8, 0xC2,  // vfmadd231ps xmm0, xmm1, xmm2
            0xC5, 0xE0, 0x58, 0xDB,        // vaddps xmm3, xmm3, xmm3 (reads ymm3 first!)
            0xC3
        };
        struct Ins { uint32_t pos; uint8_t ilen; uint8_t tz_lz; };
        const std::vector<Ins> insns = {{0, 5, 0}, {5, 4, 0}, {9, 1, 0}};
        const uint16_t dead = find_dead_ymms_after(code, insns, 1);
        if ((dead & (1u << 3)) != 0) return 201;
    }

    // Test 3: RORX eax, ecx, 5 (C4 E3 7B F0 C1 05) with dead EFLAGS -> NO pushfq/popfq (0x9C/0x9D) & exact rotate!
    {
        const uint8_t code[] = {
            0xC4, 0xE3, 0x7B, 0xF0, 0xC1, 0x05,  // rorx eax, ecx, 5
            0x85, 0xC0,                          // test eax, eax (kills all arithmetic flags!)
            0xC3
        };
        struct Ins { uint32_t pos; uint8_t ilen; uint8_t tz_lz; };
        const std::vector<Ins> insns = {{0, 6, 0}, {6, 2, 0}, {8, 1, 0}};
        if (!are_flags_dead_after(code, insns, 1)) return 301;
        const auto bd = rt::bmi_emulation::decode(code, 6);
        std::vector<uint8_t> stub;
        if (!emit_bmi_body(stub, bd, 0x1000, 0x2000, no_bmi, true)) return 302;
        for (uint8_t b : stub) {
            if (b == 0x9C || b == 0x9D) return 303;  // must NOT emit pushfq/popfq
        }
        stub.push_back(0xC3);
        const bool ok = exec_stub(stub, [](void* p) {
            const uint32_t res = reinterpret_cast<uint32_t(*)(uint32_t)>(p)(0x12345678u);
            return res == ((0x12345678u >> 5) | (0x12345678u << 27));
        });
        if (!ok) return 304;
    }

    // Test 4: ADC reads CF -> flags must NOT be marked dead!
    {
        const uint8_t code[] = {
            0xC4, 0xE3, 0x7B, 0xF0, 0xC1, 0x05,  // rorx eax, ecx, 5
            0x11, 0xD0,                          // adc eax, edx (reads CF!)
            0xC3
        };
        struct Ins { uint32_t pos; uint8_t ilen; uint8_t tz_lz; };
        const std::vector<Ins> insns = {{0, 6, 0}, {6, 2, 0}, {8, 1, 0}};
        if (are_flags_dead_after(code, insns, 1)) return 401;
    }

    // Test 5: 256-bit vpaddd ymm0, ymm1, ymm2 (C5 F5 FE C2) with dead YMM3+YMM4 -> ZERO stack ops & exact 8x i32 sum!
    {
        const uint8_t code[] = {
            0xC5, 0xF5, 0xFE, 0xC2,        // vpaddd ymm0, ymm1, ymm2
            0xC5, 0xE4, 0x57, 0xDB,        // vxorps ymm3, ymm3, ymm3
            0xC5, 0xDC, 0x57, 0xE4,        // vxorps ymm4, ymm4, ymm4
            0xC3
        };
        struct Ins { uint32_t pos; uint8_t ilen; uint8_t tz_lz; };
        const std::vector<Ins> insns = {{0, 4, 0}, {4, 4, 0}, {8, 4, 0}, {12, 1, 0}};
        const uint16_t dead = find_dead_ymms_after(code, insns, 1);
        if ((dead & ((1u << 3) | (1u << 4))) != ((1u << 3) | (1u << 4))) return 501;
        const auto d = rt::avx2_emulation::decode(code, 4);
        std::vector<uint8_t> stub;
        if (!emit_avx2_fma_body(stub, d, 0x1000, 0x2000, no_avx2, dead, false)) return 502;
        for (std::size_t i = 0; i + 3 < stub.size(); ++i) {
            if (stub[i] == 0x48 && stub[i + 1] == 0x8D && stub[i + 2] == 0x64 && stub[i + 3] == 0x24) return 503;
        }
        std::vector<uint8_t> fn;
        // vmovdqu ymm1, [rcx]; vmovdqu ymm2, [rcx+32]
        fn.insert(fn.end(), {0xC5, 0xFE, 0x6F, 0x09, 0xC5, 0xFE, 0x6F, 0x51, 0x20});
        fn.insert(fn.end(), stub.begin(), stub.end());
        // vmovdqu [rcx+64], ymm0; vzeroupper; ret
        fn.insert(fn.end(), {0xC5, 0xFE, 0x7F, 0x41, 0x40, 0xC5, 0xF8, 0x77, 0xC3});
        alignas(32) int32_t buf[24] = {
            1, 2, 3, 4, 5, 6, 7, 8,
            10, 20, 30, 40, 50, 60, 70, 80,
            0, 0, 0, 0, 0, 0, 0, 0
        };
        const bool ok = exec_stub(fn, [&](void* p) {
            reinterpret_cast<void(*)(int32_t*)>(p)(buf);
            for (int k = 0; k < 8; ++k) {
                if (buf[16 + k] != buf[k] + buf[8 + k]) return false;
            }
            return true;
        });
        if (!ok) return 504;
    }

    // Test 6: 256-bit vpslld ymm1, ymm2, 3 (C5 F5 72 F2 03) with NO dead YMM -> only 32B stack (only_t0 skips t1!).
    {
        const uint8_t code[] = {0xC5, 0xF5, 0x72, 0xF2, 0x03};
        const auto d = rt::avx2_emulation::decode(code, 5);
        std::vector<uint8_t> stub;
        if (!emit_avx2_fma_body(stub, d, 0x1000, 0x2000, no_avx2, 0, false)) return 601;
        // Must have lea rsp, [rsp - 32] (0xE0), NOT -64 (0xC0)!
        bool found_neg32 = false;
        for (std::size_t i = 0; i + 4 < stub.size(); ++i) {
            if (stub[i] == 0x48 && stub[i + 1] == 0x8D && stub[i + 2] == 0x64 && stub[i + 3] == 0x24) {
                if (stub[i + 4] == 0xC0) return 602;
                if (stub[i + 4] == 0xE0) found_neg32 = true;
            }
        }
        if (!found_neg32) return 603;
    }

    return 0;
}
