// meshemu d3d12.dll proxy: emulates mesh shader pipelines on GPUs without mesh shader support.
// ABI v7: the mesh shader runs as the vertex shader, the compute pass writes only indices (see docs/DESIGN.md).
#include <windows.h>
#include <d3d12.h>
#ifdef __MINGW32__
#include <dxguids/dxguids.h>  // __uuidof for MinGW (DirectX-Headers)
#endif
#include <algorithm>
#include <atomic>
#include <cctype>
#include <cstring>
#include <cstdarg>
#include <cstdio>
#include <condition_variable>
#include <deque>
#include <memory>
#include <mutex>
#include <shared_mutex>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <thread>
#include <vector>

#include <share.h>  // _SH_DENYWR (MinGW)
#include "nullvs.h"

// ---------------------------------------------------------------------------------------------
// Export forwarding
// ---------------------------------------------------------------------------------------------

extern "C" void* p_tbl[18];
extern "C" unsigned char X_DRED[256] = {};  // D3D12DeviceRemovedExtendedData is a data export

static const char* const kExports[18] = {
    MAKEINTRESOURCEA(99),
    "SetAppCompatStringPointer",
    "D3D12GetDebugInterface",
    "D3D12CoreCreateLayeredDevice",
    "D3D12CoreGetLayeredDeviceSize",
    "D3D12CoreRegisterLayers",
    "D3D12CreateRootSignatureDeserializer",
    "D3D12CreateVersionedRootSignatureDeserializer",
    "D3D12DeviceRemovedExtendedData",
    "D3D12EnableExperimentalFeatures",
    "D3D12GetInterface",
    "D3D12PIXEventsReplaceBlock",
    "D3D12PIXGetThreadInfo",
    "D3D12PIXNotifyWakeFromFenceSignal",
    "D3D12PIXReportCounter",
    "D3D12SerializeRootSignature",
    "D3D12SerializeVersionedRootSignature",
    "GetBehaviorValue",
};

static HMODULE g_real;
static PFN_D3D12_CREATE_DEVICE g_realCreateDevice;
static PFN_D3D12_CREATE_VERSIONED_ROOT_SIGNATURE_DESERIALIZER g_realCreateRsDeserializer;
static PFN_D3D12_SERIALIZE_VERSIONED_ROOT_SIGNATURE g_realSerializeRs;

// ---------------------------------------------------------------------------------------------
// Logging / paths
// ---------------------------------------------------------------------------------------------

static std::wstring g_dir;  // <dll dir>\meshemu\  .
static FILE* g_log;
static std::mutex g_logMu;

static void Log(const char* fmt, ...) {
    if (!g_log) return;
    std::lock_guard<std::mutex> lk(g_logMu);
    SYSTEMTIME t;
    GetLocalTime(&t);
    fprintf(g_log, "%02d:%02d:%02d.%03d [%5lu] ", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, GetCurrentThreadId());
    va_list ap;
    va_start(ap, fmt);
    vfprintf(g_log, fmt, ap);
    va_end(ap);
    fputc('\n', g_log);
    fflush(g_log);
}

// A counter that all recording threads write, alone on its cache line: next to it, a switch that every call reads would
// have to come from another core each time.
template <class T>
struct alignas(64) Apart : std::atomic<T> {
    using std::atomic<T>::atomic;
    using std::atomic<T>::operator=;
};

// Log the first `limit` occurrences of a message keyed by a static counter.
#define LOG_N(limit, ...)                                  \
    do {                                                   \
        static std::atomic<int> _n{0};                     \
        if (_n.fetch_add(1) < (limit)) Log(__VA_ARGS__);   \
    } while (0)

static bool ReadFileBytes(const std::wstring& path, std::vector<char>& out) {
    FILE* f = _wfopen(path.c_str(), L"rb");
    if (!f) return false;
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    out.resize(n);
    size_t got = fread(out.data(), 1, n, f);
    fclose(f);
    return got == (size_t)n;
}

// Writes the file unless it already exists; returns true if it was created.
static bool WriteFileBytes(const std::wstring& path, const void* data, size_t n) {
    if (GetFileAttributesW(path.c_str()) != INVALID_FILE_ATTRIBUTES) return false;
    FILE* f = _wfopen(path.c_str(), L"wb");
    if (!f) return false;
    fwrite(data, 1, n, f);
    fclose(f);
    return true;
}

static std::wstring Widen(const std::string& s) { return std::wstring(s.begin(), s.end()); }

// DXIL containers carry a 16-byte digest at offset 4; use it as the shader's identity.
static std::string ShaderId(const D3D12_SHADER_BYTECODE& bc) {
    static const char* hex = "0123456789abcdef";
    std::string s;
    const unsigned char* p = (const unsigned char*)bc.pShaderBytecode;
    if (!p || bc.BytecodeLength < 20) return "none";
    for (int i = 4; i < 20; i++) {
        s += hex[p[i] >> 4];
        s += hex[p[i] & 15];
    }
    return s;
}

// ---------------------------------------------------------------------------------------------
// Vtable hooking. A slot can be hooked on several distinct vtables (e.g. debug-layer wrappers),
// so originals are looked up by the object's vtable.
// Agility SDK 1.620 gives each command list a vtable of its own on the heap (the runtime fills it for the
// device: some slots go straight to the driver, DispatchMesh to an "unsupported" stub that fails the list's
// Close on a card without mesh shaders). Lists are made by the hundred, so vtables are not kept one by one:
// a vtable is noted by its kind (QueryInterface and GetType, slots 0 and 8, never hooked) and the slot's
// original, and one whose kind and original are already noted is hooked without a new entry. A vtable not
// found by address takes the original of its kind.
// ---------------------------------------------------------------------------------------------

constexpr int kVtMax = 64;

struct SlotTab {
    void** vt[kVtMax] = {};   // the first vtable seen of each kind
    void* qi[kVtMax] = {};    // its slot 0 (QueryInterface)
    void* type[kVtMax] = {};  // its slot 8 (GetType for command lists; another method for other objects)
    void* fn[kVtMax] = {};    // the slot's original
    std::atomic<int> n{0};
};

static std::mutex g_hookMu;

static void* OrigFor(SlotTab& t, void* self) {
    void** vt = *(void***)self;
    int n = t.n.load(std::memory_order_acquire);
    for (int i = 0; i < n; i++)
        if (t.vt[i] == vt) return t.fn[i];
    for (int i = 0; i < n; i++)
        if (t.qi[i] == vt[0] && t.type[i] == vt[8]) return t.fn[i];
    return t.fn[0];
}

// A vtable in a module is one for all objects of its kind, for good: it is noted by its address alone, and the original
// is what it held first. (By the methods it starts with, a bundle's would pass for a compute list's.)
static bool InModule(void** vt) {
    MEMORY_BASIC_INFORMATION m;
    return VirtualQuery(vt, &m, sizeof m) && m.Type == MEM_IMAGE;
}

static void HookSlot(SlotTab& t, void* obj, int slot, void* hook, bool fixed = false) {
    void** vt = *(void***)obj;
    std::lock_guard<std::mutex> lk(g_hookMu);
    if (vt[slot] == hook) return;
    int n = t.n.load();
    bool noted = false;
    for (int i = 0; i < n && !noted; i++)
        noted = t.vt[i] == vt || (!fixed && t.qi[i] == vt[0] && t.type[i] == vt[8] && t.fn[i] == vt[slot]);
    if (!noted) {
        if (n == kVtMax) {
            static std::atomic<bool> said{false};
            if (!said.exchange(true)) Log("vtable hooks: %d kinds noted, vtable %p slot %d left unhooked", kVtMax, vt, slot);
            return;
        }
        t.vt[n] = vt;
        t.qi[n] = vt[0];
        t.type[n] = vt[8];
        t.fn[n] = vt[slot];
    }
    DWORD old;
    VirtualProtect(&vt[slot], sizeof(void*), PAGE_EXECUTE_READWRITE, &old);
    vt[slot] = hook;
    VirtualProtect(&vt[slot], sizeof(void*), old, &old);
    if (!noted) t.n.store(n + 1, std::memory_order_release);
}

#define ORIG(tab, self, Type) ((Type)OrigFor(tab, self))

// A command list method's table, with the method's slot: OrigFor looks in the list's own row of originals first
// (ClState::orig).
template <int Slot>
struct ClTab : SlotTab {};

// The originals of one kind of command list, by slot, side by side. About 13,000 calls a frame come through the
// hooks, on threads whose caches everything else they do keeps filling: looked up by slot and vtable, an original
// took four cache lines of a table of its own, in the row it takes a part of one that all lists of the kind share.
constexpr int kClSlots = 96;
struct Origs {
    void* fn[kClSlots] = {};
};

// Slot indices (from the SDK headers, see vtidx.c).
enum DevSlot {
    kDevCreateCommandAllocator = 9,
    kDevCreateGraphicsPipelineState = 10,
    kDevCreateComputePipelineState = 11,
    kDevCreateCommandList = 12,
    kDevCheckFeatureSupport = 13,
    kDevCreateRootSignature = 16,
    kDevCreateCommandSignature = 41,
    kDevCreatePipelineLibrary = 44,
    kDevCreatePipelineState = 47,
    kDevCreateCommandList1 = 51,
};
enum ClSlot {
    kClClose = 9,
    kClReset = 10,
    kClClearState = 11,
    kClDrawInstanced = 12,
    kClDispatch = 14,
    kClCopyBufferRegion = 15,
    kClEndQuery = 53,
    kClResolveQueryData = 54,
    kClDrawIndexedInstanced = 13,
    kClIASetPrimitiveTopology = 20,
    kClIASetIndexBuffer = 43,
    kClResourceBarrier = 26,
    kClSetPipelineState = 25,
    kClSetComputeRootSignature = 29,
    kClSetGraphicsRootSignature = 30,
    kClSetComputeRootDescriptorTable = 31,
    kClSetGraphicsRootDescriptorTable = 32,
    kClSetComputeRoot32BitConstant = 33,
    kClSetGraphicsRoot32BitConstant = 34,
    kClSetComputeRoot32BitConstants = 35,
    kClSetGraphicsRoot32BitConstants = 36,
    kClSetComputeRootCbv = 37,
    kClSetGraphicsRootCbv = 38,
    kClSetComputeRootSrv = 39,
    kClSetGraphicsRootSrv = 40,
    kClSetComputeRootUav = 41,
    kClSetGraphicsRootUav = 42,
    kClExecuteIndirect = 59,
    kClDispatchMesh = 79,
};
enum { kAllocReset = 8 };
enum { kLibStorePipeline = 8, kLibLoadPipeline = 13 };

static SlotTab t_devCreateGraphicsPipelineState, t_devCreateComputePipelineState;
static SlotTab t_devCreateCommandAllocator, t_devCreateCommandList, t_devCheckFeatureSupport,
    t_devCreateRootSignature, t_devCreateCommandSignature, t_devCreatePipelineLibrary, t_devCreatePipelineState,
    t_devCreateCommandList1;
static SlotTab t_clSetRoot[12];
static ClTab<kClClose> t_clClose;
static ClTab<kClReset> t_clReset;
static ClTab<kClClearState> t_clClearState;
static ClTab<kClSetPipelineState> t_clSetPipelineState;
static ClTab<kClSetComputeRootSignature> t_clSetComputeRootSignature;
static ClTab<kClSetGraphicsRootSignature> t_clSetGraphicsRootSignature;
static ClTab<kClExecuteIndirect> t_clExecuteIndirect;
static ClTab<kClDispatchMesh> t_clDispatchMesh;
static ClTab<kClIASetPrimitiveTopology> t_clIASetPrimitiveTopology;
static ClTab<kClIASetIndexBuffer> t_clIASetIndexBuffer;
static SlotTab t_allocReset, t_libStorePipeline, t_libLoadPipeline;
// Whole-frame GPU profiler (meshemu\gpuprof.txt) and skip list (meshemu\skip.txt).
enum { kLibLoadGraphicsPipeline = 9, kLibLoadComputePipeline = 10, kClCopyTextureRegion = 16, kClCopyResource = 17,
       kClRSSetViewports = 21, kClRSSetScissorRects = 22, kClOMSetBlendFactor = 23, kClOMSetStencilRef = 24,
       kClOMSetFrontAndBackStencilRef = 81, kFlushMeshIndirect = 90 };
static SlotTab t_gen[kClSlots];  // mesh batching: the generic flush hooks (genhooks.S)
static ClTab<kClEndQuery> t_clEndQuery;
static ClTab<kClDrawInstanced> t_clDrawInstanced;
static ClTab<kClDrawIndexedInstanced> t_clDrawIndexedInstanced;
static ClTab<kClDispatch> t_clDispatch;
static ClTab<kClCopyBufferRegion> t_clCopyBufferRegion;
static ClTab<kClCopyTextureRegion> t_clCopyTextureRegion;
static ClTab<kClCopyResource> t_clCopyResource;
static ClTab<kClRSSetViewports> t_clRSSetViewports;
static SlotTab t_libLoadGraphicsPipeline, t_libLoadComputePipeline;

// ---------------------------------------------------------------------------------------------
// Root signatures
// ---------------------------------------------------------------------------------------------

constexpr UINT kEmuSpace = 999;
constexpr UINT kEmuOffDwords = 3;

struct RsInfo {
    UINT numParams = 0;   // as seen by the app
    int emuUav = -1;      // index of appended root UAV (u0, space 999)
    int emuArgs = -1;     // index of appended root SRV (t1, space 999): dispatch size {x, y, z} for the CS
    int emuSrv = -1;      // index of appended root SRV (t0, space 999): scratch as read by the VS
    int emuOff = -1;      // index of appended root constants (b0, space 999): group offset {ox, oy, oz} (ABI v10),
                          // or a window's first group in ox with its top bit set (ABI v12, EmulateIndirect)
    // Same parameter layout with mesh/ALL params visible to compute and other stage-only params turned into
    // placeholders, so graphics root arguments can be replayed by index for the mesh-as-compute dispatch.
    ID3D12RootSignature* compute = nullptr;
};

static std::shared_mutex g_rsMu;
static std::unordered_map<ID3D12RootSignature*, RsInfo> g_rs;

static RsInfo* FindRs(ID3D12RootSignature* rs) {
    std::shared_lock<std::shared_mutex> lk(g_rsMu);
    auto it = g_rs.find(rs);
    return it == g_rs.end() ? nullptr : &it->second;
}

static UINT RootCost(const D3D12_ROOT_PARAMETER1& p) {
    switch (p.ParameterType) {
    case D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE: return 1;
    case D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS: return p.Constants.Num32BitValues;
    default: return 2;
    }
}

static D3D12_SHADER_VISIBILITY RemapVis(D3D12_SHADER_VISIBILITY v, bool& changed) {
    if (v == D3D12_SHADER_VISIBILITY_MESH) { changed = true; return D3D12_SHADER_VISIBILITY_VERTEX; }
    if (v == D3D12_SHADER_VISIBILITY_AMPLIFICATION) { changed = true; return D3D12_SHADER_VISIBILITY_HULL; }
    return v;
}

constexpr UINT kPlaceholderSpace = 10000;

static ID3DBlob* Serialize(const D3D12_ROOT_SIGNATURE_DESC1& d) {
    D3D12_VERSIONED_ROOT_SIGNATURE_DESC nd = {};
    nd.Version = D3D_ROOT_SIGNATURE_VERSION_1_1;
    nd.Desc_1_1 = d;
    ID3DBlob* out = nullptr;
    ID3DBlob* err = nullptr;
    HRESULT hr = g_realSerializeRs(&nd, &out, &err);
    if (FAILED(hr)) {
        Log("root signature serialize failed %08x: %s", hr, err ? (const char*)err->GetBufferPointer() : "");
        if (err) err->Release();
        return nullptr;
    }
    return out;
}

// Returns rewritten serialized graphics and compute root signatures, or nullptr to use the original.
static ID3DBlob* RewriteRootSignature(const void* blob, SIZE_T len, RsInfo& info, ID3DBlob** computeBlob) {
    *computeBlob = nullptr;
    ID3D12VersionedRootSignatureDeserializer* des = nullptr;
    if (FAILED(g_realCreateRsDeserializer(blob, len, IID_PPV_ARGS(&des)))) return nullptr;
    const D3D12_VERSIONED_ROOT_SIGNATURE_DESC* vd = nullptr;
    if (FAILED(des->GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1, &vd))) {
        des->Release();
        return nullptr;
    }
    const D3D12_ROOT_SIGNATURE_DESC1& d = vd->Desc_1_1;
    info.numParams = d.NumParameters;
    if (d.Flags & D3D12_ROOT_SIGNATURE_FLAG_LOCAL_ROOT_SIGNATURE) {
        des->Release();
        return nullptr;
    }

    bool mesh = false;
    std::vector<D3D12_ROOT_PARAMETER1> params(d.pParameters, d.pParameters + d.NumParameters);
    std::vector<D3D12_STATIC_SAMPLER_DESC> samplers(d.pStaticSamplers, d.pStaticSamplers + d.NumStaticSamplers);

    // Compute variant (built from the original visibilities).
    std::vector<D3D12_ROOT_PARAMETER1> cparams(params);
    std::vector<D3D12_DESCRIPTOR_RANGE1> placeholderRanges(params.size());
    std::vector<D3D12_STATIC_SAMPLER_DESC> csamplers;
    for (UINT i = 0; i < cparams.size(); i++) {
        auto& p = cparams[i];
        if (p.ShaderVisibility == D3D12_SHADER_VISIBILITY_ALL || p.ShaderVisibility == D3D12_SHADER_VISIBILITY_MESH) {
            p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
            continue;
        }
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        switch (p.ParameterType) {
        case D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE: {
            auto& r = placeholderRanges[i];
            r = p.DescriptorTable.NumDescriptorRanges ? p.DescriptorTable.pDescriptorRanges[0] : D3D12_DESCRIPTOR_RANGE1{};
            r.NumDescriptors = 1;
            r.BaseShaderRegister = 0;
            r.RegisterSpace = kPlaceholderSpace + i;
            r.OffsetInDescriptorsFromTableStart = 0;
            p.DescriptorTable = {1, &r};
            break;
        }
        case D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS:
            p.Constants.ShaderRegister = 0;
            p.Constants.RegisterSpace = kPlaceholderSpace + i;
            break;
        default:
            p.Descriptor.ShaderRegister = 0;
            p.Descriptor.RegisterSpace = kPlaceholderSpace + i;
        }
    }
    for (auto& s : samplers)
        if (s.ShaderVisibility == D3D12_SHADER_VISIBILITY_ALL || s.ShaderVisibility == D3D12_SHADER_VISIBILITY_MESH) {
            csamplers.push_back(s);
            csamplers.back().ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        }

    UINT cost = 0;
    for (auto& p : params) {
        p.ShaderVisibility = RemapVis(p.ShaderVisibility, mesh);
        cost += RootCost(p);
    }
    for (auto& s : samplers) s.ShaderVisibility = RemapVis(s.ShaderVisibility, mesh);
    if (!mesh) {
        des->Release();
        return nullptr;
    }

    D3D12_ROOT_SIGNATURE_FLAGS flags = d.Flags & ~(D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS |
                                                   D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS);
    if (cost + 3 * 2 + kEmuOffDwords <= 64) {
        D3D12_ROOT_PARAMETER1 uav = {};
        uav.ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
        uav.Descriptor = {0, kEmuSpace, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE};
        uav.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        info.emuUav = (int)params.size();
        params.push_back(uav);
        cparams.push_back(uav);
        D3D12_ROOT_PARAMETER1 srv = uav;
        srv.ParameterType = D3D12_ROOT_PARAMETER_TYPE_SRV;
        info.emuSrv = (int)params.size();
        params.push_back(srv);
        cparams.push_back(srv);
        D3D12_ROOT_PARAMETER1 argsSrv = srv;
        argsSrv.Descriptor.ShaderRegister = 1;
        info.emuArgs = (int)params.size();
        params.push_back(argsSrv);
        cparams.push_back(argsSrv);
        D3D12_ROOT_PARAMETER1 off = {};
        off.ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        off.Constants = {0, kEmuSpace, kEmuOffDwords};
        off.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        info.emuOff = (int)params.size();
        params.push_back(off);
        cparams.push_back(off);
        D3D12_ROOT_SIGNATURE_FLAGS cflags = d.Flags & (D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED |
                                                        D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED);
        *computeBlob = Serialize({(UINT)cparams.size(), cparams.data(), (UINT)csamplers.size(), csamplers.data(), cflags});
    } else {
        Log("root signature too large for emulation params (%u dwords)", cost);
    }

    ID3DBlob* out = Serialize({(UINT)params.size(), params.data(), (UINT)samplers.size(), samplers.data(), flags});
    des->Release();
    return out;
}

static HRESULT STDMETHODCALLTYPE Hk_CreateRootSignature(ID3D12Device* self, UINT nodeMask, const void* blob,
                                                        SIZE_T len, REFIID riid, void** out) {
    auto orig = ORIG(t_devCreateRootSignature, self, decltype(&Hk_CreateRootSignature));
    RsInfo info;
    ID3DBlob* cb = nullptr;
    ID3DBlob* nb = RewriteRootSignature(blob, len, info, &cb);
    HRESULT hr = nb ? orig(self, nodeMask, nb->GetBufferPointer(), nb->GetBufferSize(), riid, out)
                    : orig(self, nodeMask, blob, len, riid, out);
    if (cb) {
        HRESULT chr = orig(self, nodeMask, cb->GetBufferPointer(), cb->GetBufferSize(), IID_PPV_ARGS(&info.compute));
        if (FAILED(chr)) {
            Log("compute variant root signature failed %08x", chr);
            info.compute = nullptr;
        }
        cb->Release();
    }
    if (nb) {
        LOG_N(50, "rewrote mesh root signature (%u params, emu uav %d srv %d args %d off %d, compute %p) -> %08x",
              info.numParams, info.emuUav, info.emuSrv, info.emuArgs, info.emuOff, info.compute, hr);
        nb->Release();
    }
    if (SUCCEEDED(hr) && out && *out) {
        ID3D12RootSignature* rs = nullptr;
        if (SUCCEEDED(((IUnknown*)*out)->QueryInterface(IID_PPV_ARGS(&rs)))) {
            std::unique_lock<std::shared_mutex> lk(g_rsMu);
            g_rs[rs] = info;
            rs->Release();
        }
    }
    return hr;
}

// ---------------------------------------------------------------------------------------------
// Pipeline state streams
// ---------------------------------------------------------------------------------------------

template <typename T>
struct alignas(void*) SubObj {
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE type;
    T inner;
};

static size_t SubObjSize(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE t) {
    switch (t) {
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE: return sizeof(SubObj<ID3D12RootSignature*>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS:
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS: return sizeof(SubObj<D3D12_SHADER_BYTECODE>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT: return sizeof(SubObj<D3D12_STREAM_OUTPUT_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND: return sizeof(SubObj<D3D12_BLEND_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK: return sizeof(SubObj<UINT>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER: return sizeof(SubObj<D3D12_RASTERIZER_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL: return sizeof(SubObj<D3D12_DEPTH_STENCIL_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT: return sizeof(SubObj<D3D12_INPUT_LAYOUT_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE: return sizeof(SubObj<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY: return sizeof(SubObj<D3D12_PRIMITIVE_TOPOLOGY_TYPE>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS: return sizeof(SubObj<D3D12_RT_FORMAT_ARRAY>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT: return sizeof(SubObj<DXGI_FORMAT>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC: return sizeof(SubObj<DXGI_SAMPLE_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK: return sizeof(SubObj<UINT>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO: return sizeof(SubObj<D3D12_CACHED_PIPELINE_STATE>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS: return sizeof(SubObj<D3D12_PIPELINE_STATE_FLAGS>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1: return sizeof(SubObj<D3D12_DEPTH_STENCIL_DESC1>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING: return sizeof(SubObj<D3D12_VIEW_INSTANCING_DESC>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2: return sizeof(SubObj<D3D12_DEPTH_STENCIL_DESC2>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1: return sizeof(SubObj<D3D12_RASTERIZER_DESC1>);
    case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2: return sizeof(SubObj<D3D12_RASTERIZER_DESC2>);
    default: return 0;
    }
}

struct StreamView {
    struct Item {
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE type;
        const char* ptr;
        size_t size;
    };
    std::vector<Item> items;
    bool ok = true;

    explicit StreamView(const D3D12_PIPELINE_STATE_STREAM_DESC* d) {
        const char* p = (const char*)d->pPipelineStateSubobjectStream;
        size_t off = 0;
        while (off < d->SizeInBytes) {
            auto t = *(const D3D12_PIPELINE_STATE_SUBOBJECT_TYPE*)(p + off);
            size_t sz = SubObjSize(t);
            if (!sz) {
                ok = false;
                return;
            }
            items.push_back({t, p + off, sz});
            off += sz;
        }
    }
    const Item* find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE t) const {
        for (auto& i : items)
            if (i.type == t) return &i;
        return nullptr;
    }
    const D3D12_SHADER_BYTECODE* shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE t) const {
        auto i = find(t);
        if (!i) return nullptr;
        auto bc = &((const SubObj<D3D12_SHADER_BYTECODE>*)i->ptr)->inner;
        return bc->pShaderBytecode && bc->BytecodeLength ? bc : nullptr;
    }
};

struct StreamBuilder {
    std::vector<char> buf;
    void raw(const char* p, size_t n) { buf.insert(buf.end(), p, p + n); }
    template <typename T>
    void add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE t, const T& v) {
        SubObj<T> s = {};
        s.type = t;
        s.inner = v;
        raw((const char*)&s, sizeof(s));
    }
    D3D12_PIPELINE_STATE_STREAM_DESC desc() { return {buf.size(), buf.data()}; }
};

// ---------------------------------------------------------------------------------------------
// Emulated mesh pipelines
// ---------------------------------------------------------------------------------------------

static ID3D12Device* g_emu_dev();

// The app always gets a null pipeline (placeholder VS, no PS) for a mesh PSO; the emulation uses its own
// cs/gfx pipelines, built as soon as converted shaders exist in the cache (possibly long after creation).
struct EmuPso {
    std::atomic<bool> ready{false};     // cs + gfx built
    std::atomic<bool> building{false};
    std::atomic<ULONGLONG> nextTry{0};
    std::atomic<bool> noPrecache{false};  // the precached conversion failed here: wait for the per-pair one
    std::atomic<bool> ownOnly{false};     // another pair's conversion did not do (ServingPair): only its own will
    std::atomic<int> asked{0};            // 1: the converter was asked for this pair, 2: for its own at any rate
    bool amplification = false;
    ID3D12PipelineState* cs = nullptr;  // converted mesh shader
    ID3D12PipelineState* gfx = nullptr; // generated VS + original PS
    ID3D12RootSignature* rs = nullptr;
    ID3D12RootSignature* computeRs = nullptr;  // compute variant of rs (see RsInfo)
    UINT maxPrims = 0;
    UINT maxGroups = 0;                 // groups that fit in scratch (see converter, ABI v2)
    UINT idxRegion = 0;                 // bytes of the index region at the start of scratch
    UINT idxBytes = 0, vtxBytes = 0;    // scratch bytes per group: indices (maxPrims*12), vertices (maxVerts*rowBytes)
    int emuUav = -1, emuSrv = -1, emuArgs = -1, emuOff = -1;  // root parameter indices in rs
    std::string ms, ps;
    std::vector<char> baseStream;       // app subobjects minus MS/AS/PS/VS/CACHED_PSO/topology
    std::vector<char> psBytes;
    // ABI v11 "corner" (meshemu\corner.txt): the mesh shader as a vertex shader per primitive corner, drawn
    // with DrawInstanced(cornerVerts, groups): no compute pass, no scratch, no barrier (see CornerReady).
    std::atomic<bool> cornerReady{false}, cornerBuilding{false}, cornerNo{false};
    std::atomic<ULONGLONG> cornerNextTry{0};
    ID3D12PipelineState* corner = nullptr;
    UINT cornerVerts = 0;
    // How the shader finds its triangles, if it is one of the known ways (the converter's recipe.rs), as its .meta11
    // says: the emulator can then write an index buffer for its draws and draw them indexed (Meshemu_Indexed).
    INT32 recipe[12] = {};
    bool indexed = false;
    // What kind of pipeline it is, for the corner statistics and filter (PsoClassOf): bit 0 a pixel shader,
    // 1-4 the depth function, 5 depth test on, 6 depth written, 7-10 render targets, 11-12 cull mode, 13 blending
    // on target 0, 14 stencil on.
    UINT cls = 0;
};

constexpr UINT kClsCount = 1u << 15;
alignas(64) static std::atomic<uint64_t> g_clsDraws[kClsCount][4];      // corner direct, corner indirect, v10 direct, v10 indirect
static std::atomic<UINT> g_cornerFilter{0};                 // meshemu\corner-filter.txt (CornerFiltered)
static std::atomic<ULONGLONG> g_clsNextLog{0};
// The title draws its main view's depth first with mesh shaders of their own (no pixel shader) and then colour
// with "greater or equal" against it (reversed depth). Two different shaders give positions that differ in their
// last bits once the driver compiles them (which multiply-adds it fuses depends on what else the shader holds:
// the corner vertex shader runs the mesh shader twice), and in world coordinates of kilometres a last bit is a
// millimetre: whole walls failed the test and stayed black (runs 2026-11-29). So the depth-only pipelines of the
// main view are pushed back by this many depth units, a few millimetres at arm's length; the colour pass then
// writes its own depth. meshemu\prepass-bias.txt: another count, 0 for none.
static std::atomic<int> g_cornerPrepassBias{131072};

// One draw in 16 (n counts the list's), for 16: these are written by all recording threads.
static void ClsCount(const EmuPso* e, int which, uint8_t& n) {
    if (e && !(n++ & 15)) g_clsDraws[e->cls & (kClsCount - 1)][which].fetch_add(16, std::memory_order_relaxed);
}

// corner-filter.txt, a number of bits: 1 no corner draws for pipelines with a pixel shader, 2 none for those
// without one, 4 none where the depth test is "equal", 8 none where depth is not written, 16 the bits before
// hold for indirect draws only, 32 none where depth is written.
static bool CornerFiltered(const EmuPso* e, bool indirect) {
    UINT f = g_cornerFilter.load(std::memory_order_relaxed);
    if (!f) return false;
    if ((f & 16) && !indirect) return false;
    bool ps = e->cls & 1, write = e->cls & 0x40;
    UINT func = (e->cls >> 1) & 15;
    return ((f & 1) && ps) || ((f & 2) && !ps) || ((f & 4) && func == D3D12_COMPARISON_FUNC_EQUAL) ||
           ((f & 8) && !write) || ((f & 32) && write);
}

static std::shared_mutex g_psoMu;
static std::unordered_map<ID3D12PipelineState*, EmuPso*> g_emuPso;
// One more after every change of what NoteOf looks up: the emulated pipelines above, the labels, the skip list and
// the switches it goes by.
static std::atomic<uint32_t> g_psoVer{1};
static void PsoTablesChanged() { g_psoVer.fetch_add(1, std::memory_order_release); }

static EmuPso* EmuOf(ID3D12PipelineState* pso);  // FindEmu by this thread's notes (NoteOf): while a list is recorded
static EmuPso* FindEmu(ID3D12PipelineState* pso) {
    if (!pso) return nullptr;
    std::shared_lock<std::shared_mutex> lk(g_psoMu);
    auto it = g_emuPso.find(pso);
    return it == g_emuPso.end() ? nullptr : it->second;
}

// ---------------------------------------------------------------------------------------------
// One conversion of a mesh shader for all its pipelines. In VS mode, and for corners, nothing in it comes from the
// pixel shader of the pair it was made with: the converter reads that one only to compare the two interfaces (694 mesh
// shaders of a title, each converted with two to dozens of pixel shaders: the same files to the byte). Asked for pair
// by pair, every surface not drawn before waited for the converter, which gets next to no processor time while a game
// loads (run 2026-12-22, GTX 1060: 921 pairs waiting, 99 made in six minutes; floors, walls and roads missing).
// ---------------------------------------------------------------------------------------------

static bool FileThere(const std::wstring& path) { return GetFileAttributesW(path.c_str()) != INVALID_FILE_ATTRIBUTES; }

// Mesh shader -> a converted pair of it in cache\, one with corners before one without.
static std::shared_mutex g_byMsMu;
static std::unordered_map<std::string, std::string> g_byMs;

// Reads the names in cache\ again: tens of thousands of files, some tens of milliseconds.
static void IndexConversions() {
    std::unordered_map<std::string, std::string> found;
    for (const wchar_t* ext : {L".meta11", L".vs12.dxil"}) {
        WIN32_FIND_DATAW fd;
        HANDLE h = FindFirstFileExW((g_dir + L"cache\\*" + ext).c_str(), FindExInfoBasic, &fd, FindExSearchNameMatch,
                                    nullptr, FIND_FIRST_EX_LARGE_FETCH);
        if (h == INVALID_HANDLE_VALUE) continue;
        do {
            std::string name;
            for (const wchar_t* p = fd.cFileName; *p; p++) name += (char)*p;
            if (name.size() <= wcslen(ext)) continue;
            name.resize(name.size() - wcslen(ext));
            size_t cut = name.find('_');
            if (cut != std::string::npos && name.find('_', cut + 1) == std::string::npos)
                found.emplace(name.substr(0, cut), name);
        } while (FindNextFileW(h, &fd));
        FindClose(h);
    }
    std::unique_lock<std::shared_mutex> lk(g_byMsMu);
    g_byMs.swap(found);
}

// The pair in cache\ whose files serve e, as corners or emulated: its own once converted, else another of its mesh
// shader (*other). A pair made for another pixel shader's interface, where the converter had to move outputs for it, is
// refused by the driver here: the builds then ask for e's own (ownOnly).
static std::string ServingPair(const EmuPso* e, bool corner, bool* other) {
    std::string own = e->ms + "_" + e->ps;
    std::wstring files = g_dir + L"cache\\" + Widen(own);
    *other = false;
    if (e->ownOnly.load() || FileThere(files + (corner ? L".meta11" : L".vs12.dxil")) ||
        (corner && FileThere(files + L".cv11.no")))
        return own;
    static std::once_flag once;
    std::call_once(once, IndexConversions);
    std::shared_lock<std::shared_mutex> lk(g_byMsMu);
    auto it = g_byMs.find(e->ms);
    if (it == g_byMs.end()) return own;
    *other = true;
    return it->second;
}

// Mesh pipelines by what they were at their creation, and how many of them another pair's conversion serves.
static std::atomic<uint64_t> g_madeCorner{0}, g_madeEmu{0}, g_madeEmpty{0}, g_byOther{0};

static void CountMade(bool corner, bool have) {
    (corner ? g_madeCorner : have ? g_madeEmu : g_madeEmpty).fetch_add(1);
    uint64_t c = g_madeCorner.load(), m = g_madeEmu.load(), n = g_madeEmpty.load(), all = c + m + n;
    if ((all >= 64 && (all & (all - 1)) == 0) || (all & 0x3ff) == 0)
        Log("mesh pipelines made: %llu corner, %llu emulated, %llu empty until converted; %llu with the conversion of "
            "another surface", (unsigned long long)c, (unsigned long long)m, (unsigned long long)n,
            (unsigned long long)g_byOther.load());
}

// ---------------------------------------------------------------------------------------------
// Background shader conversion: meshemu\tools\meshemu-conv.exe dump -> cache whenever a new
// pipeline is dumped, after a once-per-session precache of the game's pak (precache\).
// ---------------------------------------------------------------------------------------------

static std::mutex g_convMu;
static bool g_convRunning = false, g_convPending = false;

static bool HaveConvExe() {
    return GetFileAttributesW((g_dir + L"tools\\meshemu-conv.exe").c_str()) != INVALID_FILE_ATTRIBUTES;
}

// Runs the converter with output appended to convert.log: tools\meshemu-conv.exe <args>. Returns the exit code
// (~0u if it could not run). Not convert.py: that one still writes version 10, for 256 MB of scratch.
static DWORD RunConvertTool(const std::wstring& args, DWORD priority, void (*meanwhile)() = nullptr) {
    std::wstring tools = g_dir + L"tools\\";
    if (!HaveConvExe()) {
        LOG_N(1, "no tools\\meshemu-conv.exe next to the proxy; automatic conversion disabled");
        return ~0u;
    }
    std::wstring cmd = L"\"" + tools + L"meshemu-conv.exe\" " + args;
    SECURITY_ATTRIBUTES sa = {sizeof(sa), nullptr, TRUE};
    HANDLE logf = CreateFileW((g_dir + L"convert.log").c_str(), FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa,
                              OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    STARTUPINFOW si = {sizeof(si)};
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdOutput = si.hStdError = logf;
    PROCESS_INFORMATION pi = {};
    DWORD code = ~0u;
    if (CreateProcessW(nullptr, cmd.data(), nullptr, nullptr, TRUE, CREATE_NO_WINDOW | priority, nullptr, tools.c_str(),
                       &si, &pi)) {
        while (WaitForSingleObject(pi.hProcess, meanwhile ? 2000 : INFINITE) == WAIT_TIMEOUT) meanwhile();
        GetExitCodeProcess(pi.hProcess, &code);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    } else {
        Log("could not start the converter (%lu): %ls", GetLastError(), cmd.c_str());
    }
    if (logf != INVALID_HANDLE_VALUE) CloseHandle(logf);
    return code;
}

static void RunConverter() {
    ULONGLONG t0 = GetTickCount64();
    // Not below normal: beside a game that takes the whole processor it then stands still, and what it makes is what
    // the game is not drawing meanwhile. It has little to do: mesh shaders never seen (ServingPair).
    DWORD code = RunConvertTool(L"\"" + g_dir + L"dump\" \"" + g_dir + L"cache\"", NORMAL_PRIORITY_CLASS,
                                IndexConversions);
    if (code != ~0u)
        Log("converter finished (exit %lu, %llu ms)", code, (unsigned long long)(GetTickCount64() - t0));
    IndexConversions();
}

// --- Pipeline labels and the skip list ------------------------------------------------------------
// meshemu\gpuprof.txt turns on the whole-frame GPU profiler, which reports GPU time per pipeline, labelled by
// its shaders' ids. meshemu\skip.txt lists shader ids (or id prefixes, 8+ hex digits; '#' starts a comment):
// draws and dispatches with a pipeline using one of them are dropped, to measure or remove a pass.

static std::shared_mutex g_lblMu;
static std::unordered_map<ID3D12PipelineState*, int> g_psoLabel;  // pipeline -> label index
static std::unordered_map<std::string, int> g_labelIdx;
static std::vector<std::string> g_labelStr;
static std::unordered_set<ID3D12PipelineState*> g_skipPso;
static std::unordered_set<ID3D12PipelineState*> g_depthPso;  // graphics/mesh pipelines without a pixel shader
// meshemu\skip-shadows.txt: drop depth-only draws into square viewports (shadow maps).
static std::atomic<bool> g_skipShadows{false};
static Apart<uint64_t> g_shadowSkipped{0};
static std::vector<std::string> g_skipIds;
static std::once_flag g_skipOnce;
static std::atomic<bool> g_skipOn{false};
static std::atomic<bool> g_gpWanted{false};  // gpuprof.txt present (checked at device creation)
// meshemu\dumpids.txt: shader ids (or prefixes) whose DXIL is written to dump\gp\<id>.<stage>.dxil.
static std::vector<std::string> g_dumpIds;
static std::atomic<bool> g_dumpOn{false};
static std::atomic<bool> g_skipNN{false}, g_fastNN{false};  // meshemu\skip-nn.txt / fast-nn.txt (see UsesDot4)
static std::atomic<bool> g_batch{false};                    // meshemu\batch.txt (see FlushBatch)
static std::atomic<bool> g_corner{false};                   // meshemu\corner.txt (see CornerReady)
static std::atomic<bool> g_syncBuild{false};                // meshemu\sync-build.txt (see CornerReady)
static std::atomic<bool> g_cornerNoDirect{false};           // meshemu\corner-nodirect.txt: direct dispatches the v10 way
static std::atomic<int> g_cornerSync{0};                    // meshemu\corner-sync.txt: a wait before corner draws (test)
// meshemu\skip-slow.txt: draws of pipelines whose mesh shader only converts to the slow path (the whole
// group in a compute pass, vertices through scratch) are dropped; VS-mode conversions still draw.
static std::atomic<bool> g_skipSlow{false};
// batch.txt may hold "<arena MB> <draws per batch>": a batch's draws sit at scratch offsets up to the arena
// (a big title's groups write ~17 KB of vertices each), and a batch holds at most that many draws.
static UINT64 g_batchArena = 64ull << 20;
static UINT g_batchMax = 64;

static void ReadIdFile(const wchar_t* name, std::vector<std::string>& out) {
    FILE* f = _wfopen((g_dir + name).c_str(), L"r");
    if (!f) return;
    char line[512];
    while (fgets(line, sizeof line, f)) {
        if (char* c = strchr(line, '#')) *c = 0;
        for (char* tok = strtok(line, " \t\r\n,;"); tok; tok = strtok(nullptr, " \t\r\n,;")) {
            std::string s;
            bool hex = true;
            for (char* p = tok; *p; p++) {
                if (!isxdigit((unsigned char)*p)) { hex = false; break; }
                s += (char)tolower((unsigned char)*p);
            }
            if (hex && s.size() >= 8) out.push_back(s);
        }
    }
    fclose(f);
}

static void LoadSkipList() {
    ReadIdFile(L"skip.txt", g_skipIds);
    g_skipOn = !g_skipIds.empty();
    if (g_skipOn) Log("skip list: %zu shader ids from skip.txt", g_skipIds.size());
    ReadIdFile(L"dumpids.txt", g_dumpIds);
    g_dumpOn = !g_dumpIds.empty();
    if (g_dumpOn) Log("dump list: %zu shader ids from dumpids.txt", g_dumpIds.size());
    g_batch = GetFileAttributesW((g_dir + L"batch.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (g_batch) {
        if (FILE* f = _wfopen((g_dir + L"batch.txt").c_str(), L"rb")) {
            unsigned mb = 0, n = 0;
            int got = fscanf(f, "%u %u", &mb, &n);
            fclose(f);
            if (got >= 1 && mb >= 4 && mb <= 512) g_batchArena = (UINT64)mb << 20;
            if (got >= 2 && n >= 1 && n <= 1024) g_batchMax = n;
        }
        Log("mesh batching: ON (batch.txt): emulated mesh draws share one barrier per batch (%llu MB arena, "
            "up to %u draws)", (unsigned long long)(g_batchArena >> 20), g_batchMax);
    }
    g_corner = GetFileAttributesW((g_dir + L"corner.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    g_cornerNoDirect = GetFileAttributesW((g_dir + L"corner-nodirect.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    g_syncBuild = GetFileAttributesW((g_dir + L"sync-build.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (g_syncBuild) Log("late pipeline builds on the drawing thread (sync-build.txt)");
    if (g_corner && g_cornerNoDirect) Log("corner draws: not for direct dispatches (corner-nodirect.txt)");
    if (FILE* f = _wfopen((g_dir + L"corner-filter.txt").c_str(), L"rb")) {
        int v = 0;
        if (fscanf(f, "%d", &v) != 1) v = 0;
        fclose(f);
        g_cornerFilter = (UINT)v;
        Log("corner draws: filter %d (corner-filter.txt): 1 not for pipelines with a pixel shader, 2 not for those "
            "without, 4 not where the depth test is equal, 8 not where depth is not written, 32 not where it is, "
            "16 the filter for indirect draws only", v);
    }
    if (FILE* f = _wfopen((g_dir + L"prepass-bias.txt").c_str(), L"rb")) {
        int v = 0;
        if (fscanf(f, "%d", &v) != 1) v = 0;
        fclose(f);
        g_cornerPrepassBias = v < 0 ? 0 : v;
    }
    Log("the main view's depth-only mesh pipelines are pushed back by %d depth units (prepass-bias.txt)",
        g_cornerPrepassBias.load());
    if (FILE* f = _wfopen((g_dir + L"corner-sync.txt").c_str(), L"rb")) {
        int v = 1;
        if (fscanf(f, "%d", &v) != 1) v = 1;
        fclose(f);
        g_cornerSync = v;
        Log("corner draws: sync test %d (corner-sync.txt): 1 a wait for all unordered-access writes before each "
            "indirect corner draw, 2 before direct ones too", v);
    }
    if (g_corner)
        Log("corner draws: ON (corner.txt): a mesh shader with a corner conversion (cache\\*.cv11.dxil) is drawn "
            "in one step, DrawInstanced with no compute pass before it");
    g_skipSlow = GetFileAttributesW((g_dir + L"skip-slow.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (g_skipSlow) Log("slow-path mesh shaders: SKIPPED (skip-slow.txt): only VS-mode conversions draw");
    g_skipShadows = GetFileAttributesW((g_dir + L"skip-shadows.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (g_skipShadows) {
        g_skipOn = true;
        Log("shadow maps: SKIPPED (skip-shadows.txt): depth-only draws into square viewports are dropped");
    }
    g_skipNN = GetFileAttributesW((g_dir + L"skip-nn.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    g_fastNN = !g_skipNN.load() && GetFileAttributesW((g_dir + L"fast-nn.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (g_skipNN) {
        g_skipOn = true;  // the draw hooks drop the network's dispatches
        Log("neural-network layers: SKIPPED (skip-nn.txt)");
    } else if (g_fastNN) {
        Log("neural-network layers: rewritten as integer math (fast-nn.txt)");
    }
    // Pipelines are always labelled, so that the emulator's menu can turn the skips on and off in play
    // (Meshemu_Skips).
    g_skipOn = true;
    PsoTablesChanged();
}

// The skip list's draws dropped (skip.txt); the emulator's menu turns it off and on in play.
static std::atomic<bool> g_listLive{true};

// The emulator's F5 menu (VIctory, victory-gpu overlay.rs) turns these while the game runs. Bits: 0 shadow
// maps skipped, 1 the skip list's draws dropped, 2 a skip list was read. set < 0 only asks; otherwise bits 0
// and 1 of set are the new state (the skip list's from the next pipeline set on a list). Returns the state.
extern "C" int Meshemu_Skips(int set) {
    std::call_once(g_skipOnce, LoadSkipList);
    if (set >= 0) {
        bool shadows = (set & 1) != 0, list = (set & 2) != 0;
        if (shadows != g_skipShadows.load())
            Log("shadow maps: %s (the emulator's F5 menu)", shadows ? "SKIPPED" : "drawn");
        if (list != g_listLive.load())
            Log("skip list: %s (the emulator's F5 menu)", list ? "on" : "off, every mesh shader drawn");
        g_skipShadows = shadows;
        g_listLive = list;
        PsoTablesChanged();
    }
    return (g_skipShadows.load() ? 1 : 0) | (g_listLive.load() ? 2 : 0) | (g_skipIds.empty() ? 0 : 4);
}

static bool IdMatch(const std::vector<std::string>& ids, const std::string& id) {
    for (auto& s : ids)
        if (id.compare(0, s.size(), s) == 0) return true;
    return false;
}
static bool SkipMatch(const std::string& id) { return IdMatch(g_skipIds, id); }

static void MaybeDump(const std::string& id, const D3D12_SHADER_BYTECODE* bc, const char* stage) {
    if (!g_dumpOn.load() || id.empty() || !bc || !IdMatch(g_dumpIds, id)) return;
    CreateDirectoryW((g_dir + L"dump").c_str(), nullptr);
    CreateDirectoryW((g_dir + L"dump\\gp").c_str(), nullptr);
    if (WriteFileBytes(g_dir + L"dump\\gp\\" + Widen(id) + L"." + Widen(stage) + L".dxil", bc->pShaderBytecode,
                       bc->BytecodeLength))
        Log("dump list: wrote %s.%s.dxil (%zu bytes)", id.c_str(), stage, (size_t)bc->BytecodeLength);
}

// --- Neural-network layers (packed 8-bit dot products) ---------------------------------------------
// The console runs neural-network passes as compute shaders full of dx.op.dot4AddPacked, which a GTX 1070
// runs ~200x below its integer rate. meshemu\skip-nn.txt drops every dispatch of such a shader;
// meshemu\fast-nn.txt instead runs them with the dot products written out as integer math (meshemu-conv
// --opt, bit-exact, cached in cache\opt\). skip-nn wins if both are there.
static std::mutex g_nnMu;
static std::unordered_map<std::string, bool> g_nnOf;  // shader id -> uses dot4

static void PushBits(std::vector<uint8_t>& bits, uint32_t v, int w) {
    for (int i = 0; i < w; i++) bits.push_back((v >> i) & 1);
}

// The name as LLVM bitstream bits (LSB first): one VBR6 operand per character, as VIctory's writer spells
// names in unabbreviated records, or a char6 array, as LLVM's own writer does.
static std::vector<uint8_t> NameBits(const char* s, bool char6) {
    static const char* c6 = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._";
    std::vector<uint8_t> bits;
    for (const char* c = s; *c; c++) {
        if (char6) {
            PushBits(bits, (uint32_t)(strchr(c6, *c) - c6), 6);
            continue;
        }
        uint32_t v = (unsigned char)*c;
        for (;;) {
            uint32_t chunk = v & 31;
            v >>= 5;
            PushBits(bits, chunk | (v ? 32u : 0u), 6);
            if (!v) break;
        }
    }
    return bits;
}

static inline uint64_t BitsAt(const unsigned char* p, size_t n, size_t off) {
    size_t byte = off >> 3;
    unsigned sh = off & 7;
    unsigned char t[16] = {};
    if (byte < n) memcpy(t, p + byte, (std::min)((size_t)9, n - byte));
    uint64_t lo;
    memcpy(&lo, t, 8);
    return sh ? (lo >> sh) | ((uint64_t)t[8] << (64 - sh)) : lo;
}

static bool FindBits(const unsigned char* p, size_t n, const std::vector<uint8_t>& pat) {
    size_t L = pat.size();
    if (!L || n * 8 < L) return false;
    std::vector<uint64_t> want, mask;
    for (size_t i = 0; i < L; i += 64) {
        size_t len = (std::min)((size_t)64, L - i);
        uint64_t w = 0;
        for (size_t j = 0; j < len; j++) w |= (uint64_t)pat[i + j] << j;
        want.push_back(w);
        mask.push_back(len == 64 ? ~0ull : ((1ull << len) - 1));
    }
    for (size_t off = 0; off + L <= n * 8; off++) {
        if ((BitsAt(p, n, off) & mask[0]) != want[0]) continue;
        size_t k = 1;
        while (k < want.size() && (BitsAt(p, n, off + 64 * k) & mask[k]) == want[k]) k++;
        if (k == want.size()) return true;
    }
    return false;
}

static bool DxilBitcode(const D3D12_SHADER_BYTECODE& bc, const unsigned char** bits, size_t* size) {
    const unsigned char* p = (const unsigned char*)bc.pShaderBytecode;
    size_t n = bc.BytecodeLength;
    if (!p || n < 32 || memcmp(p, "DXBC", 4)) return false;
    uint32_t parts;
    memcpy(&parts, p + 28, 4);
    if (parts > 64 || 32 + (size_t)parts * 4 > n) return false;
    for (uint32_t i = 0; i < parts; i++) {
        uint32_t off, psz;
        memcpy(&off, p + 32 + i * 4, 4);
        if ((size_t)off + 8 > n || memcmp(p + off, "DXIL", 4)) continue;
        memcpy(&psz, p + off + 4, 4);
        size_t prog = (size_t)off + 8;  // program header: version, size; then the bitcode header
        if (prog + 24 > n || memcmp(p + prog + 8, "DXIL", 4)) return false;
        uint32_t bcOff, bcSize;
        memcpy(&bcOff, p + prog + 16, 4);
        memcpy(&bcSize, p + prog + 20, 4);
        size_t start = prog + 8 + bcOff;
        if (start + bcSize > n) return false;
        *bits = p + start;
        *size = bcSize;
        return true;
    }
    return false;
}

static bool UsesDot4(const D3D12_SHADER_BYTECODE& bc, const std::string& id) {
    {
        std::lock_guard<std::mutex> lk(g_nnMu);
        auto it = g_nnOf.find(id);
        if (it != g_nnOf.end()) return it->second;
    }
    static const std::vector<uint8_t> vbr = NameBits("dot4AddPacked", false), c6 = NameBits("dot4AddPacked", true);
    const unsigned char* bits = nullptr;
    size_t n = 0;
    bool r = DxilBitcode(bc, &bits, &n) && (FindBits(bits, n, vbr) || FindBits(bits, n, c6));
    std::lock_guard<std::mutex> lk(g_nnMu);
    g_nnOf[id] = r;
    return r;
}

static bool OptShader(const D3D12_SHADER_BYTECODE& bc, std::vector<char>& out);  // below, beside Lower16

static int LabelIndex(const std::string& label) {  // g_lblMu held exclusively
    auto it = g_labelIdx.find(label);
    if (it != g_labelIdx.end()) return it->second;
    int i = (int)g_labelStr.size();
    g_labelStr.push_back(label);
    g_labelIdx[label] = i;
    return i;
}

// "<size>KB", plus the thread group size for compute shaders when the container's PSV0 part has it
// (PSVRuntimeInfo2: NumThreadsX/Y/Z at offset 36 of the runtime info).
static std::string ShaderNote(const D3D12_SHADER_BYTECODE& bc, bool threads) {
    char buf[64];
    snprintf(buf, sizeof buf, "%zuKB", (size_t)((bc.BytecodeLength + 1023) / 1024));
    std::string out = buf;
    const unsigned char* p = (const unsigned char*)bc.pShaderBytecode;
    size_t n = bc.BytecodeLength;
    if (!threads || n < 32 || memcmp(p, "DXBC", 4)) return out;
    uint32_t parts;
    memcpy(&parts, p + 28, 4);
    if (parts > 64 || 32 + (size_t)parts * 4 > n) return out;
    for (uint32_t i = 0; i < parts; i++) {
        uint32_t off, psz, ri;
        memcpy(&off, p + 32 + i * 4, 4);
        if ((size_t)off + 12 > n || memcmp(p + off, "PSV0", 4)) continue;
        memcpy(&psz, p + off + 4, 4);
        memcpy(&ri, p + off + 8, 4);
        if (ri >= 48 && psz >= 52 && (size_t)off + 8 + 52 <= n) {
            uint32_t t[3];
            memcpy(t, p + off + 12 + 36, 12);
            snprintf(buf, sizeof buf, " %ux%ux%u", t[0], t[1], t[2]);
            out += buf;
        }
        break;
    }
    return out;
}

// A pipeline without a mesh shader was made: if a mesh pipeline had its address before, what is known of that one is
// not true of it.
static void NotMesh(void* obj) {
    ID3D12PipelineState* pso = nullptr;
    if (FAILED(((IUnknown*)obj)->QueryInterface(IID_PPV_ARGS(&pso)))) return;
    if (FindEmu(pso)) {
        {
            std::unique_lock<std::shared_mutex> lk(g_psoMu);
            g_emuPso.erase(pso);  // (its EmuPso stays: a list may be drawing with it)
        }
        PsoTablesChanged();
    }
    pso->Release();
}

static void RegisterPso(void* obj, const char* kind, const D3D12_SHADER_BYTECODE* a, const D3D12_SHADER_BYTECODE* b) {
    if (!obj) return;
    if (strcmp(kind, "mesh")) NotMesh(obj);
    std::call_once(g_skipOnce, LoadSkipList);
    if (!g_gpWanted.load() && !g_skipOn.load() && !g_dumpOn.load()) return;
    std::string ia = a && a->pShaderBytecode && a->BytecodeLength ? ShaderId(*a) : "";
    std::string ib = b && b->pShaderBytecode && b->BytecodeLength ? ShaderId(*b) : "";
    bool cs0 = !strcmp(kind, "cs"), mesh0 = !strcmp(kind, "mesh");
    MaybeDump(ia, a, cs0 ? "cs" : mesh0 ? "ms" : "vs");
    MaybeDump(ib, b, "ps");
    bool nn = cs0 && (g_skipNN.load() || g_fastNN.load()) && !ia.empty() && UsesDot4(*a, ia);
    if (nn) LOG_N(500, "neural-network layer %s (%s)", ia.c_str(), g_skipNN.load() ? "skipped" : "integer math");
    if (!g_gpWanted.load() && !g_skipOn.load()) return;
    ID3D12PipelineState* pso = nullptr;
    if (FAILED(((IUnknown*)obj)->QueryInterface(IID_PPV_ARGS(&pso)))) return;
    std::string label = kind;
    if (!ia.empty()) label += " " + ia.substr(0, 16);
    if (!ib.empty()) label += " " + ib.substr(0, 16);
    bool cs = !strcmp(kind, "cs");
    if (!ia.empty() && !ib.empty()) label += " (" + ShaderNote(*a, false) + ", " + ShaderNote(*b, false) + ")";
    else if (!ia.empty()) label += " (" + ShaderNote(*a, cs) + ")";
    else if (!ib.empty()) label += " (ps " + ShaderNote(*b, false) + ")";
    if (nn) label += g_skipNN.load() ? " NN skipped" : " NN int-math";
    bool depth = !cs0 && ib.empty();
    if (depth) label += " depth-only";
    bool skip = (nn && g_skipNN.load()) ||
                (g_skipOn.load() && ((!ia.empty() && SkipMatch(ia)) || (!ib.empty() && SkipMatch(ib))));
    {
        std::unique_lock<std::shared_mutex> lk(g_lblMu);
        g_psoLabel[pso] = LabelIndex(label);
        if (skip) g_skipPso.insert(pso);
        else g_skipPso.erase(pso);
        if (depth) g_depthPso.insert(pso);
        else g_depthPso.erase(pso);
    }
    PsoTablesChanged();
    if (skip) LOG_N(300, "skip list: pipeline %s is skipped", label.c_str());
    pso->Release();
}

static void RegisterStream(void* obj, const StreamView& sv) {
    if (auto cs = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS)) RegisterPso(obj, "cs", cs, nullptr);
    else if (auto ms = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS))
        RegisterPso(obj, "mesh", ms, sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS));
    else RegisterPso(obj, "gfx", sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS), sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS));
}

static void PsoInfo(ID3D12PipelineState* pso, int* label, bool* skip, bool* depth) {
    *label = -1;
    *skip = false;
    *depth = false;
    if (!pso || (!g_gpWanted.load() && !g_skipOn.load())) return;
    std::shared_lock<std::shared_mutex> lk(g_lblMu);
    auto it = g_psoLabel.find(pso);
    if (it != g_psoLabel.end()) *label = it->second;
    *skip = g_skipOn.load() && g_listLive.load(std::memory_order_relaxed) && g_skipPso.count(pso);
    *depth = g_depthPso.count(pso) != 0;
}

// --- Native 16-bit lowering for the game's own shaders -------------------------------------------
// GPUs without Native16BitShaderOps (e.g. Pascal) reject pipelines whose shaders use 16-bit types. The game's
// use is limited to 16-bit-float typed loads, which convert.py --lower16 rewrites as 32-bit loads. Lowered
// shaders are cached in cache\lower16\<id>.dxil.

static UINT64 ShaderFeatureFlags(const D3D12_SHADER_BYTECODE& bc);

constexpr UINT64 kNeedsNative16 = 0x40000;  // D3D_SHADER_REQUIRES_NATIVE_16BIT_OPS
constexpr UINT64 kNeedsBarycentrics = 0x20000;  // D3D_SHADER_REQUIRES_BARYCENTRICS
static std::atomic<int> g_native16{-1};       // device support (-1 unknown)
static std::atomic<int> g_bary{-1};           // device support for SV_Barycentrics (-1 unknown)
static std::mutex g_lower16Mu;

// Shaders that meshemu-conv --lower16 rewrites: native 16-bit ops (always lowered when a pipeline fails), and
// barycentrics on GPUs without them (the converter interpolates the per-corner inputs in hardware instead).
static bool Needs16(const D3D12_SHADER_BYTECODE* bc) {
    if (!bc || !bc->pShaderBytecode || !bc->BytecodeLength) return false;
    UINT64 f = ShaderFeatureFlags(*bc);
    return (f & kNeedsNative16) || ((f & kNeedsBarycentrics) && g_bary.load() == 0);
}

// Up front, for the pixel shader of an emulated mesh pipeline: only what this GPU actually lacks.
static bool LacksFeatureFor(const D3D12_SHADER_BYTECODE* bc) {
    if (!bc || !bc->pShaderBytecode || !bc->BytecodeLength) return false;
    UINT64 f = ShaderFeatureFlags(*bc);
    return ((f & kNeedsNative16) && g_native16.load() == 0) || ((f & kNeedsBarycentrics) && g_bary.load() == 0);
}

static bool Lower16(const D3D12_SHADER_BYTECODE& bc, std::vector<char>& out) {
    std::lock_guard<std::mutex> lk(g_lower16Mu);
    std::string id = ShaderId(bc);
    if (ReadFileBytes(g_dir + L"precache\\lower16\\" + Widen(id) + L".dxil", out)) return true;
    std::wstring dst = g_dir + L"cache\\lower16\\" + Widen(id) + L".dxil";
    if (ReadFileBytes(dst, out)) return true;
    CreateDirectoryW((g_dir + L"cache\\lower16").c_str(), nullptr);
    CreateDirectoryW((g_dir + L"dump\\lower16").c_str(), nullptr);
    std::wstring src = g_dir + L"dump\\lower16\\" + Widen(id) + L".dxil";
    WriteFileBytes(src, bc.pShaderBytecode, bc.BytecodeLength);
    ULONGLONG t0 = GetTickCount64();
    bool ok = RunConvertTool(L"--lower16 \"" + src + L"\" \"" + dst + L"\"", NORMAL_PRIORITY_CLASS) == 0 &&
              ReadFileBytes(dst, out);
    Log("lowered shader %s (16-bit/barycentrics, flags %llx): %s (%llu ms)", id.c_str(),
        (unsigned long long)ShaderFeatureFlags(bc), ok ? "ok" : "FAILED, see convert.log",
        (unsigned long long)(GetTickCount64() - t0));
    return ok;
}

// meshemu-conv --opt: the network layer with its dot products written out; cached in cache\opt\<id>.dxil.
static std::mutex g_optMu;
static bool OptShader(const D3D12_SHADER_BYTECODE& bc, std::vector<char>& out) {
    std::string id = ShaderId(bc);
    std::wstring dst = g_dir + L"cache\\opt\\" + Widen(id) + L".dxil";
    if (ReadFileBytes(dst, out)) return true;
    std::lock_guard<std::mutex> lk(g_optMu);
    if (ReadFileBytes(dst, out)) return true;
    static std::atomic<int> failures{0};
    if (failures.load() > 20 || !HaveConvExe()) return false;
    CreateDirectoryW((g_dir + L"cache").c_str(), nullptr);
    CreateDirectoryW((g_dir + L"cache\\opt").c_str(), nullptr);
    CreateDirectoryW((g_dir + L"dump").c_str(), nullptr);
    CreateDirectoryW((g_dir + L"dump\\opt").c_str(), nullptr);
    std::wstring src = g_dir + L"dump\\opt\\" + Widen(id) + L".dxil";
    WriteFileBytes(src, bc.pShaderBytecode, bc.BytecodeLength);
    ULONGLONG t0 = GetTickCount64();
    bool ok = RunConvertTool(L"--opt \"" + src + L"\" \"" + dst + L"\"", NORMAL_PRIORITY_CLASS) == 0 &&
              ReadFileBytes(dst, out);
    if (!ok) failures++;
    Log("network layer %s rewritten with integer-math dot products: %s (%llu ms)", id.c_str(),
        ok ? "ok" : "FAILED, see convert.log", (unsigned long long)(GetTickCount64() - t0));
    return ok;
}

// Precache (meshemu-conv.exe only): every mesh shader in the game's pak that runs in VS mode is converted
// ahead of time into precache\<ms>.cs12.dxil/.vs12.dxil/.meta12, which do not depend on the pixel shader, so
// BuildEmu finds pipelines the game has never created before. --lower16 on GPUs without native 16-bit ops
// also fills precache\lower16\. The exe skips the scan when the pak and the exe are unchanged (stamp.txt).
static void RunPrecache() {
    if (!HaveConvExe()) return;
    ULONGLONG t0 = GetTickCount64();
    std::wstring meshemu = g_dir.substr(0, g_dir.size() - 1);  // no trailing '\' before the quote; the exe walks up
    DWORD code = RunConvertTool(L"precache \"" + meshemu + L"\" \"" + g_dir + L"precache\"" +
                                    (g_native16.load() == 0 ? L" --lower16" : L""),
                                BELOW_NORMAL_PRIORITY_CLASS);
    if (code != ~0u)
        Log("precache finished (exit %lu, %llu ms)", code, (unsigned long long)(GetTickCount64() - t0));
}

static void RequestConvert() {
    std::lock_guard<std::mutex> lk(g_convMu);
    if (g_convRunning) {
        g_convPending = true;
        return;
    }
    g_convRunning = true;
    std::thread([] {
        static std::once_flag precache;
        std::call_once(precache, RunPrecache);
        for (;;) {
            RunConverter();
            std::lock_guard<std::mutex> lk(g_convMu);
            if (!g_convPending) {
                g_convRunning = false;
                return;
            }
            g_convPending = false;
        }
    }).detach();
}

static void DumpMeshPipeline(const StreamView& sv, const std::string& ms, const std::string& ps, const std::string& as) {
    std::wstring dump = g_dir + L"dump\\";
    auto save = [&](D3D12_PIPELINE_STATE_SUBOBJECT_TYPE t, const std::string& id, const wchar_t* ext) {
        if (auto bc = sv.shader(t)) WriteFileBytes(dump + Widen(id) + ext, bc->pShaderBytecode, bc->BytecodeLength);
    };
    save(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms, L".ms.dxil");
    save(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps, L".ps.dxil");
    save(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS, as, L".as.dxil");
    // The pair itself is asked for once nothing serves it (AskConversion). With an amplification shader: only noted.
    if (as != "none") WriteFileBytes(dump + Widen(ms + "_" + ps + "_" + as) + L".pair", "", 0);
}

// Has the converter make e's pair, before the ones asked for earlier. A pair that is to be made though another of its
// mesh shader has a conversion says so in its file: the converter makes one pair of a mesh shader otherwise. Also for
// a file an earlier session left behind: nothing else would have it made.
static void AskConversion(EmuPso* e) {
    int level = e->ownOnly.load() || e->noPrecache.load() ? 2 : 1, before = e->asked.load();
    while (before < level && !e->asked.compare_exchange_weak(before, level)) {}
    if (before >= level) return;
    HANDLE h = CreateFileW((g_dir + L"dump\\" + Widen(e->ms + "_" + e->ps) + L".pair").c_str(), GENERIC_WRITE,
                           FILE_SHARE_READ, nullptr, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (h != INVALID_HANDLE_VALUE) {
        DWORD wrote = 0;
        if (level == 2) WriteFile(h, "own\n", 4, &wrote, nullptr);
        FILETIME now;
        GetSystemTimeAsFileTime(&now);
        SetFileTime(h, nullptr, nullptr, &now);
        CloseHandle(h);
    }
    RequestConvert();
}

// Build the emulation pipelines for e from the cache. Returns false (with reason) if not possible yet.
static int PrepassBias(const EmuPso* e);
static void BiasStream(std::vector<char>& buf, int bias);
static bool BuildEmu(EmuPso* e, ID3D12Device2* dev, const char** why) {
    std::vector<char> csBytes, vsBytes, metaBytes;
    std::wstring cache = g_dir + L"cache\\";
    if (e->amplification) { *why = "amplification shader"; return false; }
    bool other = false;
    std::wstring pair = cache + Widen(ServingPair(e, false, &other)), pre = g_dir + L"precache\\" + Widen(e->ms);
    bool precached = false;
    if (!ReadFileBytes(pair + L".cs12.dxil", csBytes) || !ReadFileBytes(pair + L".vs12.dxil", vsBytes) ||
        !ReadFileBytes(pair + L".meta12", metaBytes)) {
        // No per-pair conversion (yet): the precached one for the mesh shader (.vs12 is written last).
        if (e->noPrecache || !ReadFileBytes(pre + L".vs12.dxil", vsBytes) || !ReadFileBytes(pre + L".cs12.dxil", csBytes) ||
            !ReadFileBytes(pre + L".meta12", metaBytes)) {
            AskConversion(e);
            *why = "not converted";
            return false;
        }
        precached = true;
    }
    // A conversion made without this pixel shader skips the converter's check of the two interfaces; if its pipeline
    // fails, convert the pair.
    auto precacheFailed = [&] {
        if (!precached && !other) return;
        e->noPrecache = true;
        e->ownOnly = true;
        AskConversion(e);
    };
    RsInfo* ri = e->rs ? FindRs(e->rs) : nullptr;
    if (!ri || ri->emuUav < 0 || !ri->compute) { *why = "root signature has no emulation params"; return false; }
    unsigned mv = 0, mp = 0, rowBytes = 0, maxGroups = 0, idxRegion = 0;
    metaBytes.push_back(0);
    if (sscanf(metaBytes.data(), "%u %u %u %u %u", &mv, &mp, &rowBytes, &maxGroups, &idxRegion) != 5 || !maxGroups) {
        *why = "bad meta";
        return false;
    }
    // Through scratch the vertices are laid out as the pixel shader reads them: another pair's will not do.
    if (other && !precached && rowBytes) {
        precacheFailed();
        *why = "not converted";
        return false;
    }
    // Vertices through scratch (rowBytes > 0): the slow path. skip-slow.txt drops it for good (no retries).
    if (rowBytes && g_skipSlow.load()) {
        e->nextTry = ~0ull;
        LOG_N(200, "ms=%s ps=%s: slow path, its draws dropped (skip-slow.txt)", e->ms.c_str(), e->ps.c_str());
        *why = "slow path (skip-slow.txt)";
        return false;
    }

    D3D12_COMPUTE_PIPELINE_STATE_DESC cd = {};
    cd.pRootSignature = ri->compute;
    cd.CS = {csBytes.data(), csBytes.size()};
    ID3D12PipelineState *cs = nullptr, *gfx = nullptr;
    HRESULT hr = dev->CreateComputePipelineState(&cd, IID_PPV_ARGS(&cs));
    if (FAILED(hr)) {
        Log("CreateComputePipelineState for ms=%s%s failed %08x", e->ms.c_str(), precached ? " (precached)" : "", hr);
        precacheFailed();
        *why = "compute PSO failed";
        return false;
    }
    StreamBuilder b;
    b.raw(e->baseStream.data(), e->baseStream.size());
    // As the corner pipeline: a colour pass drawn as corners tests against this one's depth too.
    if (int bias = PrepassBias(e)) BiasStream(b.buf, -bias);
    if (!e->psBytes.empty())
        b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_SHADER_BYTECODE{e->psBytes.data(), e->psBytes.size()});
    b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_SHADER_BYTECODE{vsBytes.data(), vsBytes.size()});
    b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE);
    auto nd = b.desc();
    hr = ORIG(t_devCreatePipelineState, dev, HRESULT(STDMETHODCALLTYPE*)(ID3D12Device2*, const D3D12_PIPELINE_STATE_STREAM_DESC*,
                                                                       REFIID, void**))(dev, &nd, IID_PPV_ARGS(&gfx));
    if (FAILED(hr)) {
        Log("emulated graphics PSO for ms=%s ps=%s%s failed %08x", e->ms.c_str(), e->ps.c_str(),
            precached ? " (precached)" : "", hr);
        cs->Release();
        precacheFailed();
        *why = "graphics PSO failed";
        return false;
    }
    if (precached) LOG_N(50, "ms=%s ps=%s: precached conversion", e->ms.c_str(), e->ps.c_str());
    e->maxPrims = mp;
    e->maxGroups = maxGroups;
    e->idxRegion = idxRegion;
    e->idxBytes = mp * 12;
    e->vtxBytes = mv * rowBytes;
    e->emuSrv = ri->emuSrv;
    e->emuUav = ri->emuUav;
    e->emuArgs = ri->emuArgs;
    e->emuOff = ri->emuOff;
    e->computeRs = ri->compute;
    e->cs = cs;
    e->gfx = gfx;
    e->ready.store(true, std::memory_order_release);
    return true;
}

// ABI v11 "corner": the pipeline of e's corner conversion (cache\<ms>_<ps>.cv11.dxil + .meta11, written by
// meshemu-conv's corner pass). It needs nothing of the v10 emulation: no compute pipeline, no scratch buffer,
// no emulation root parameters. False (quietly) while the files are not there; cornerNo once they never
// will be (.cv11.no) or the driver refuses the pipeline.
// The units e's pipeline is pushed back by (g_cornerPrepassBias): a depth-only pipeline that writes depth under
// a "greater" test, which is the main view's depth pass (shadow maps test "less": left as they are).
static int PrepassBias(const EmuPso* e) {
    int bias = g_cornerPrepassBias.load(std::memory_order_relaxed);
    UINT func = (e->cls >> 1) & 15;
    bool greater = func == D3D12_COMPARISON_FUNC_GREATER || func == D3D12_COMPARISON_FUNC_GREATER_EQUAL;
    return bias > 0 && !(e->cls & 1) && (e->cls & 0x40) && greater ? bias : 0;
}

// The depth bias of a pipeline stream set to `bias` units (a rasterizer state is added if it has none).
static void BiasStream(std::vector<char>& buf, int bias) {
    size_t off = 0;
    while (off + sizeof(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE) <= buf.size()) {
        auto t = *(const D3D12_PIPELINE_STATE_SUBOBJECT_TYPE*)(buf.data() + off);
        size_t sz = SubObjSize(t);
        if (!sz || off + sz > buf.size()) return;
        if (t == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER) {
            ((SubObj<D3D12_RASTERIZER_DESC>*)(buf.data() + off))->inner.DepthBias = bias;
            return;
        }
        if (t == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1) {
            ((SubObj<D3D12_RASTERIZER_DESC1>*)(buf.data() + off))->inner.DepthBias = (FLOAT)bias;
            return;
        }
        if (t == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2) {
            ((SubObj<D3D12_RASTERIZER_DESC2>*)(buf.data() + off))->inner.DepthBias = (FLOAT)bias;
            return;
        }
        off += sz;
    }
    SubObj<D3D12_RASTERIZER_DESC> r = {};
    r.type = D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER;
    r.inner.FillMode = D3D12_FILL_MODE_SOLID;
    r.inner.CullMode = D3D12_CULL_MODE_BACK;
    r.inner.DepthClipEnable = TRUE;
    r.inner.DepthBias = bias;
    buf.insert(buf.end(), (const char*)&r, (const char*)&r + sizeof(r));
}

static std::atomic<uint64_t> g_cornerBuilt{0}, g_cornerRefused{0};
static std::atomic<ID3D12Device2*> g_cornerDev{nullptr};  // the device mesh pipelines are made on (kept)
static bool BuildCorner(EmuPso* e, ID3D12Device2* dev) {
    if (!g_cornerDev.load(std::memory_order_relaxed)) {
        ID3D12Device2* none = nullptr;
        dev->AddRef();
        if (!g_cornerDev.compare_exchange_strong(none, dev)) dev->Release();
    }
    if (e->amplification) {
        e->cornerNo = true;
        return false;
    }
    bool other = false;
    std::wstring pair = g_dir + L"cache\\" + Widen(ServingPair(e, true, &other));
    std::vector<char> vsBytes, metaBytes;
    if (!ReadFileBytes(pair + L".meta11", metaBytes) || !ReadFileBytes(pair + L".cv11.dxil", vsBytes)) {
        // Another pair's refusal holds here too, unless it was for its pixel shader.
        std::vector<char> no;
        if (ReadFileBytes(pair + L".cv11.no", no) &&
            (!other || std::string(no.begin(), no.end()).find("linkage") == std::string::npos))
            e->cornerNo = true;
        else
            AskConversion(e);
        return false;
    }
    metaBytes.push_back(0);
    unsigned verts = 0, threads = 0, prims = 0;
    if (sscanf(metaBytes.data(), "%u %u %u", &verts, &threads, &prims) != 3 || !verts || verts % 3) {
        e->cornerNo = true;
        return false;
    }
    StreamBuilder b;
    b.raw(e->baseStream.data(), e->baseStream.size());
    // The main view's depth-only pipelines are pushed back (g_cornerPrepassBias).
    if (int bias = PrepassBias(e)) BiasStream(b.buf, -bias);
    if (!e->psBytes.empty())
        b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_SHADER_BYTECODE{e->psBytes.data(), e->psBytes.size()});
    b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_SHADER_BYTECODE{vsBytes.data(), vsBytes.size()});
    b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE);
    auto nd = b.desc();
    ID3D12PipelineState* pso = nullptr;
    HRESULT hr = ORIG(t_devCreatePipelineState, dev, HRESULT(STDMETHODCALLTYPE*)(ID3D12Device2*, const D3D12_PIPELINE_STATE_STREAM_DESC*,
                                                                       REFIID, void**))(dev, &nd, IID_PPV_ARGS(&pso));
    if (FAILED(hr) && other) {  // two interfaces that do not meet, it may be: the pair's own conversion says
        e->ownOnly = true;
        AskConversion(e);
        return false;
    }
    if (FAILED(hr)) {
        e->cornerNo = true;
        g_cornerRefused.fetch_add(1);
        LOG_N(100, "corner pipeline for ms=%s ps=%s failed %08x: its draws stay on the compute path", e->ms.c_str(),
              e->ps.c_str(), hr);
        return false;
    }
    e->corner = pso;
    e->cornerVerts = verts;
    if (const char* ix = strstr(metaBytes.data(), " ix ")) {
        INT32* r = e->recipe;
        e->indexed = sscanf(ix, " ix %d %d %d %d %d %d %d %d %d %d %d %d", r, r + 1, r + 2, r + 3, r + 4, r + 5, r + 6,
                            r + 7, r + 8, r + 9, r + 10, r + 11) == 12;
    }
    e->cornerReady.store(true, std::memory_order_release);
    if (other) g_byOther.fetch_add(1);
    uint64_t n = g_cornerBuilt.fetch_add(1) + 1;
    if (n <= 5 || (n & 0x3ff) == 0)
        Log("corner pipelines: %llu built (last ms=%s ps=%s, %u vertices a group), %llu refused by the driver",
            (unsigned long long)n, e->ms.c_str(), e->ps.c_str(), verts, (unsigned long long)g_cornerRefused.load());
    return true;
}

// Late builds: a pipeline whose conversion was not there when it was created is built once the background
// converter has written it. Not on the thread that records draws: one build is a driver compile of tens to
// hundreds of milliseconds, and when the converter finishes many pipelines become ready in the same frame (the
// game froze for 3.5 s turning the camera and 8 s after loading, GTX 1080, 2026-12-08). One builder thread
// takes them in turn; the draws of a pipeline not built yet are dropped meanwhile, as before its conversion
// came. meshemu\sync-build.txt: built on the recording thread as before (to compare).
static bool BuildEmu(EmuPso* e, ID3D12Device2* dev, const char** why);
static std::atomic<uint64_t> g_lateCorner{0}, g_lateEmu{0};
static std::mutex g_buildMu;
static std::condition_variable g_buildCv;
static std::deque<std::pair<EmuPso*, bool>> g_buildQueue;  // (pipeline, corner)

static bool LateCorner(EmuPso* e) {
    bool ok = false;
    if (ID3D12Device2* d2 = g_cornerDev.load(std::memory_order_relaxed)) ok = BuildCorner(e, d2);
    if (ok) g_lateCorner.fetch_add(1, std::memory_order_relaxed);
    e->cornerBuilding = false;
    return ok;
}

static bool LateEmu(EmuPso* e) {
    bool ok = false;
    ID3D12Device2* d2 = nullptr;
    if (g_emu_dev() && SUCCEEDED(g_emu_dev()->QueryInterface(IID_PPV_ARGS(&d2)))) {
        const char* why = "";
        ok = BuildEmu(e, d2, &why);
        if (ok) {
            g_lateEmu.fetch_add(1, std::memory_order_relaxed);
            LOG_N(200, "late-built emulation for ms=%s ps=%s", e->ms.c_str(), e->ps.c_str());
        }
        d2->Release();
    }
    e->building = false;
    return ok;
}

static void BuildLater(EmuPso* e, bool corner) {
    static std::once_flag started;
    std::call_once(started, [] {
        std::thread([] {
            for (;;) {
                std::pair<EmuPso*, bool> job;
                {
                    std::unique_lock<std::mutex> lk(g_buildMu);
                    g_buildCv.wait(lk, [] { return !g_buildQueue.empty(); });
                    job = g_buildQueue.front();
                    g_buildQueue.pop_front();
                }
                ULONGLONG t0 = GetTickCount64();
                bool ok = job.second ? LateCorner(job.first) : LateEmu(job.first);
                ULONGLONG ms = GetTickCount64() - t0;
                if (ok && ms >= 50)
                    LOG_N(100, "late %s build for ms=%s ps=%s took %llu ms (off the drawing thread)",
                          job.second ? "corner" : "emulation", job.first->ms.c_str(), job.first->ps.c_str(),
                          (unsigned long long)ms);
            }
        }).detach();
    });
    {
        std::lock_guard<std::mutex> lk(g_buildMu);
        g_buildQueue.emplace_back(e, corner);
    }
    g_buildCv.notify_one();
}

// Whether e draws as corners now. Not yet: a build is asked of the builder thread, again every 2 s while the
// conversion is not there.
static bool CornerReady(EmuPso* e) {
    if (e->cornerReady.load(std::memory_order_acquire)) return true;
    if (!g_corner.load(std::memory_order_relaxed) || e->cornerNo.load(std::memory_order_relaxed)) return false;
    ULONGLONG now = GetTickCount64();
    if (now < e->cornerNextTry.load(std::memory_order_relaxed)) return false;
    bool expected = false;
    if (!e->cornerBuilding.compare_exchange_strong(expected, true)) return false;
    e->cornerNextTry = now + 2000;
    if (g_syncBuild.load(std::memory_order_relaxed)) return LateCorner(e);
    BuildLater(e, true);
    return false;
}

// The emulator asks before it records a mesh draw (VIctory, victory-gpu): the vertices a group of pso's
// corner draw, 0 if pso has none (yet). With a count in hand it records the draw itself, as
// ExecuteIndirect of a DRAW signature whose record is {vertices, groups, 0, 0}, with the mesh pipeline bound:
// Hk_ClExecuteIndirect puts the corner pipeline in its place.
extern "C" UINT Meshemu_Corner(ID3D12PipelineState* pso) {
    if (!g_corner.load(std::memory_order_relaxed)) return 0;
    EmuPso* e = EmuOf(pso);
    return e && !CornerFiltered(e, true) && CornerReady(e) ? e->cornerVerts : 0;
}

// For the emulator: pso's corner draw as an indexed one. Its vertex shader takes, besides the corners' numbers, those
// with bit 31 set: 0x80000000 | group << 7 | vertex, 32 bits, the instance then being nothing. Which three make a
// triangle is the emulator's to work out: writes the twelve numbers of the shader's recipe (the converter's
// recipe.rs) to out and returns the indices a group (three for each of its triangle slots), 0 if pso has no corner
// draw (yet) or its shader no recipe. The draw is an ExecuteIndirect of a DRAW_INDEXED signature with the mesh
// pipeline bound, the emulator's index buffer set.
extern "C" UINT Meshemu_Indexed(ID3D12PipelineState* pso, INT32* out, UINT n) {
    if (!g_corner.load(std::memory_order_relaxed)) return 0;
    EmuPso* e = EmuOf(pso);
    if (!e || CornerFiltered(e, true) || !CornerReady(e) || !e->indexed || n < _countof(e->recipe)) return 0;
    memcpy(out, e->recipe, sizeof(e->recipe));
    return e->cornerVerts;
}

// Called at draw time for pipelines that are not ready: a build is asked of the builder thread, again every
// 2 s (the background converter may have produced the shaders since).
static bool TryLateBuild(EmuPso* e) {
    ULONGLONG now = GetTickCount64();
    if (now < e->nextTry.load()) return false;
    bool expected = false;
    if (!e->building.compare_exchange_strong(expected, true)) return false;
    e->nextTry = now + 2000;
    if (g_syncBuild.load(std::memory_order_relaxed)) return LateEmu(e);
    BuildLater(e, false);
    return false;
}

// ---------------------------------------------------------------------------------------------
// Diagnostics: pipelines the game creates that the driver rejects (e.g. shaders needing a GPU feature the
// card lacks). Logged with each shader's required-feature flags; the shaders are saved to dump\failed\.
// ---------------------------------------------------------------------------------------------

// D3D_SHADER_REQUIRES_* flags from the container's SFI0 part (0 if absent).
static UINT64 ShaderFeatureFlags(const D3D12_SHADER_BYTECODE& bc) {
    const unsigned char* p = (const unsigned char*)bc.pShaderBytecode;
    if (!p || bc.BytecodeLength < 32 || memcmp(p, "DXBC", 4) != 0) return 0;
    UINT32 parts = *(const UINT32*)(p + 28);
    for (UINT32 i = 0; i < parts && 32 + 4 * (i + 1) <= bc.BytecodeLength; i++) {
        UINT32 off = *(const UINT32*)(p + 32 + 4 * i);
        if (off + 16 > bc.BytecodeLength) continue;
        if (memcmp(p + off, "SFI0", 4) == 0) return *(const UINT64*)(p + off + 8);
    }
    return 0;
}

static void ReportFailedShader(std::string& line, const char* stage, const D3D12_SHADER_BYTECODE* bc) {
    if (!bc || !bc->pShaderBytecode || !bc->BytecodeLength) return;
    std::string id = ShaderId(*bc);
    char buf[160];
    snprintf(buf, sizeof(buf), " %s=%s(flags %llx)", stage, id.c_str(), (unsigned long long)ShaderFeatureFlags(*bc));
    line += buf;
    std::wstring dir = g_dir + L"dump\\failed\\";
    CreateDirectoryW(dir.c_str(), nullptr);
    WriteFileBytes(dir + Widen(id) + L"." + Widen(stage) + L".dxil", bc->pShaderBytecode, bc->BytecodeLength);
}

static void ReportFailedStream(const StreamView& sv, HRESULT hr) {
    static const struct { D3D12_PIPELINE_STATE_SUBOBJECT_TYPE t; const char* name; } stages[] = {
        {D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, "vs"}, {D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS, "hs"},
        {D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS, "ds"}, {D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, "gs"},
        {D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, "ps"}, {D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS, "cs"}};
    std::string line;
    for (auto& s : stages) ReportFailedShader(line, s.name, sv.shader(s.t));
    LOG_N(300, "game pipeline creation failed %08x (stream):%s", hr, line.c_str());
}

// Copies the stream with every shader that needs native 16-bit ops replaced by its lowered version (kept alive
// in `keep`). Returns false if there was nothing to lower.
static bool LowerStream16(const StreamView& sv, StreamBuilder& b, std::vector<std::vector<char>>& keep) {
    bool any = false;
    keep.reserve(16);
    for (auto& it : sv.items) {
        switch (it.type) {
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS: case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS: case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS: case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS: {
            auto bc = &((const SubObj<D3D12_SHADER_BYTECODE>*)it.ptr)->inner;
            if (Needs16(bc)) {
                keep.emplace_back();
                if (Lower16(*bc, keep.back())) {
                    b.add(it.type, D3D12_SHADER_BYTECODE{keep.back().data(), keep.back().size()});
                    any = true;
                    continue;
                }
            }
            break;
        }
        default: break;
        }
        b.raw(it.ptr, it.size);
    }
    return any;
}

static HRESULT STDMETHODCALLTYPE Hk_CreateGraphicsPipelineState(ID3D12Device* self, const D3D12_GRAPHICS_PIPELINE_STATE_DESC* d,
                                                                REFIID riid, void** out) {
    auto orig = ORIG(t_devCreateGraphicsPipelineState, self, decltype(&Hk_CreateGraphicsPipelineState));
    HRESULT hr = orig(self, d, riid, out);
    if (SUCCEEDED(hr) && d && out) RegisterPso(*out, "gfx", &d->VS, &d->PS);
    if (FAILED(hr) && d) {
        D3D12_GRAPHICS_PIPELINE_STATE_DESC nd = *d;
        std::vector<char> low[5];
        D3D12_SHADER_BYTECODE* bcs[5] = {&nd.VS, &nd.HS, &nd.DS, &nd.GS, &nd.PS};
        bool any = false;
        for (int i = 0; i < 5; i++)
            if (Needs16(bcs[i]) && Lower16(*bcs[i], low[i])) {
                *bcs[i] = {low[i].data(), low[i].size()};
                any = true;
            }
        if (any) {
            hr = orig(self, &nd, riid, out);
            LOG_N(300, "game graphics pipeline retried with 16-bit-lowered shaders -> %08x", hr);
            if (SUCCEEDED(hr)) {
                if (out) RegisterPso(*out, "gfx", &d->VS, &d->PS);
                return hr;
            }
        }
        std::string line;
        ReportFailedShader(line, "vs", &d->VS);
        ReportFailedShader(line, "hs", &d->HS);
        ReportFailedShader(line, "ds", &d->DS);
        ReportFailedShader(line, "gs", &d->GS);
        ReportFailedShader(line, "ps", &d->PS);
        LOG_N(300, "game pipeline creation failed %08x (graphics):%s", hr, line.c_str());
    }
    return hr;
}

static HRESULT STDMETHODCALLTYPE Hk_CreateComputePipelineState(ID3D12Device* self, const D3D12_COMPUTE_PIPELINE_STATE_DESC* d,
                                                               REFIID riid, void** out) {
    auto orig = ORIG(t_devCreateComputePipelineState, self, decltype(&Hk_CreateComputePipelineState));
    if (d && g_fastNN.load() && d->CS.pShaderBytecode && UsesDot4(d->CS, ShaderId(d->CS))) {
        std::vector<char> fast;
        if (OptShader(d->CS, fast)) {
            D3D12_COMPUTE_PIPELINE_STATE_DESC nd = *d;
            nd.CS = {fast.data(), fast.size()};
            HRESULT hr = orig(self, &nd, riid, out);
            LOG_N(300, "network layer %s created with integer-math dot products -> %08x", ShaderId(d->CS).c_str(), hr);
            if (SUCCEEDED(hr)) {
                if (out) RegisterPso(*out, "cs", &d->CS, nullptr);
                return hr;
            }
        }
    }
    HRESULT hr = orig(self, d, riid, out);
    if (SUCCEEDED(hr) && d && out) RegisterPso(*out, "cs", &d->CS, nullptr);
    if (FAILED(hr) && d) {
        std::vector<char> low;
        if (Needs16(&d->CS) && Lower16(d->CS, low)) {
            D3D12_COMPUTE_PIPELINE_STATE_DESC nd = *d;
            nd.CS = {low.data(), low.size()};
            hr = orig(self, &nd, riid, out);
            LOG_N(300, "compute pipeline retried with a 16-bit-lowered shader -> %08x", hr);
            if (SUCCEEDED(hr)) {
                if (out) RegisterPso(*out, "cs", &d->CS, nullptr);
                return hr;
            }
        }
        std::string line;
        ReportFailedShader(line, "cs", &d->CS);
        LOG_N(300, "compute pipeline creation failed %08x:%s", hr, line.c_str());
    }
    return hr;
}

static UINT PsoClassOf(const StreamView& sv, bool ps) {
    UINT c = ps ? 1 : 0;
    // The three depth-stencil descriptions begin alike: enable, write mask, function, stencil enable.
    const StreamView::Item* ds = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL);
    if (!ds) ds = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1);
    if (!ds) ds = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2);
    if (ds) {
        const D3D12_DEPTH_STENCIL_DESC& d = ((const SubObj<D3D12_DEPTH_STENCIL_DESC>*)ds->ptr)->inner;
        c |= ((UINT)d.DepthFunc & 15) << 1;
        if (d.DepthEnable) c |= 0x20;
        if (d.DepthEnable && d.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL) c |= 0x40;
        if (d.StencilEnable) c |= 0x4000;
    } else {
        c |= (D3D12_COMPARISON_FUNC_LESS << 1) | 0x20 | 0x40;  // the default state
    }
    if (auto rt = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS))
        c |= (((const SubObj<D3D12_RT_FORMAT_ARRAY>*)rt->ptr)->inner.NumRenderTargets & 15) << 7;
    if (auto rs = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER))
        c |= ((UINT)((const SubObj<D3D12_RASTERIZER_DESC>*)rs->ptr)->inner.CullMode & 3) << 11;
    else
        c |= (UINT)D3D12_CULL_MODE_BACK << 11;
    if (auto bl = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND))
        if (((const SubObj<D3D12_BLEND_DESC>*)bl->ptr)->inner.RenderTarget[0].BlendEnable) c |= 0x2000;
    return c;
}

static void ClsLog() {
    static const char* kFunc[16] = {"?", "never", "less", "equal", "less-equal", "greater", "not-equal", "greater-equal",
                                    "always", "?", "?", "?", "?", "?", "?", "?"};
    static const char* kCull[4] = {"?", "none", "front", "back"};
    Log("mesh draws by kind of pipeline since the start (corner direct / corner indirect / two-step direct / two-step indirect):");
    for (UINT c = 0; c < kClsCount; c++) {
        uint64_t n[4];
        uint64_t all = 0;
        for (int i = 0; i < 4; i++) all += n[i] = g_clsDraws[c][i].load(std::memory_order_relaxed);
        if (!all) continue;
        Log("  kind %04x: %s, depth %s%s%s, %u targets, cull %s%s%s: %llu / %llu / %llu / %llu", c,
            (c & 1) ? "pixel shader" : "no pixel shader", (c & 0x20) ? kFunc[(c >> 1) & 15] : "off",
            (c & 0x40) ? " written" : " not written", (c & 0x4000) ? ", stencil" : "", (c >> 7) & 15, kCull[(c >> 11) & 3],
            (c & 0x2000) ? ", blended" : "", "", (unsigned long long)n[0],
            (unsigned long long)n[1], (unsigned long long)n[2], (unsigned long long)n[3]);
    }
}

static HRESULT STDMETHODCALLTYPE Hk_CreatePipelineState(ID3D12Device2* self, const D3D12_PIPELINE_STATE_STREAM_DESC* desc,
                                                        REFIID riid, void** out) {
    auto orig = ORIG(t_devCreatePipelineState, self, decltype(&Hk_CreatePipelineState));
    StreamView sv(desc);
    if (!sv.ok) {
        LOG_N(20, "CreatePipelineState: unknown subobject type, passing through");
        return orig(self, desc, riid, out);
    }
    auto msBc = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS);
    if (!msBc) {
        auto csBc = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS);
        if (csBc && g_fastNN.load() && UsesDot4(*csBc, ShaderId(*csBc))) {
            std::vector<char> fast;
            if (OptShader(*csBc, fast)) {
                StreamBuilder b;
                for (auto& it : sv.items) {
                    if (it.type == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS)
                        b.add(it.type, D3D12_SHADER_BYTECODE{fast.data(), fast.size()});
                    else
                        b.raw(it.ptr, it.size);
                }
                auto nd = b.desc();
                HRESULT hr = orig(self, &nd, riid, out);
                LOG_N(300, "network layer %s created with integer-math dot products -> %08x", ShaderId(*csBc).c_str(), hr);
                if (SUCCEEDED(hr)) {
                    if (out) RegisterStream(*out, sv);
                    return hr;
                }
            }
        }
        HRESULT hr = orig(self, desc, riid, out);
        if (SUCCEEDED(hr) && out) RegisterStream(*out, sv);
        if (FAILED(hr)) {
            StreamBuilder b;
            std::vector<std::vector<char>> keep;
            if (LowerStream16(sv, b, keep)) {
                auto nd = b.desc();
                HRESULT hr2 = orig(self, &nd, riid, out);
                LOG_N(300, "game pipeline retried with 16-bit-lowered shaders -> %08x", hr2);
                if (SUCCEEDED(hr2)) {
                    if (out) RegisterStream(*out, sv);
                    return hr2;
                }
            }
            ReportFailedStream(sv, hr);
        }
        return hr;
    }

    auto psBc = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS);
    auto asBc = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS);
    auto e = new EmuPso;
    e->ms = ShaderId(*msBc);
    e->ps = psBc ? ShaderId(*psBc) : "none";
    e->amplification = asBc != nullptr;
    std::string as = asBc ? ShaderId(*asBc) : "none";
    DumpMeshPipeline(sv, e->ms, e->ps, as);
    if (auto rsItem = sv.find(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE)) {
        e->rs = ((const SubObj<ID3D12RootSignature*>*)rsItem->ptr)->inner;
        if (e->rs) e->rs->AddRef();  // kept for late builds
    }
    if (psBc) e->psBytes.assign((const char*)psBc->pShaderBytecode, (const char*)psBc->pShaderBytecode + psBc->BytecodeLength);
    e->cls = PsoClassOf(sv, psBc != nullptr);
    if (psBc && LacksFeatureFor(psBc)) {
        std::vector<char> low;
        if (Lower16(*psBc, low)) e->psBytes = low;  // the emulated pipeline pairs it with our VS
    }

    // Null pipeline for the app; base stream kept for building the emulated one.
    StreamBuilder base;
    for (auto& it : sv.items) {
        switch (it.type) {
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO:
        case D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY:
            break;
        default:
            base.raw(it.ptr, it.size);
        }
    }
    e->baseStream = base.buf;
    StreamBuilder b;
    b.raw(base.buf.data(), base.buf.size());
    b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_SHADER_BYTECODE{kNullVs, sizeof(kNullVs)});
    b.add(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE);
    auto nd = b.desc();
    HRESULT hr = orig(self, &nd, riid, out);

    const char* why = "";
    // With a corner pipeline the compute + indexed pair is not built here: half the driver's work and memory.
    // A draw that still needs the pair (EmuReady) builds it then.
    bool corner = SUCCEEDED(hr) && g_corner.load() && BuildCorner(e, self);
    bool have = corner || (SUCCEEDED(hr) && BuildEmu(e, self, &why));
    if (have)
        LOG_N(100, "mesh PSO ms=%s ps=%s as=%s -> %s %08x", e->ms.c_str(), e->ps.c_str(), as.c_str(),
              corner ? "corner" : "emulated", hr);
    else
        LOG_N(1000, "mesh PSO ms=%s ps=%s as=%s -> null: %s %08x", e->ms.c_str(), e->ps.c_str(), as.c_str(), why, hr);
    CountMade(corner, have);
    if (SUCCEEDED(hr) && out && *out) {
        RegisterPso(*out, "mesh", msBc, psBc);
        ID3D12PipelineState* pso = nullptr;
        if (SUCCEEDED(((IUnknown*)*out)->QueryInterface(IID_PPV_ARGS(&pso)))) {
            std::unique_lock<std::shared_mutex> lk(g_psoMu);
            g_emuPso[pso] = e;
            lk.unlock();
            PsoTablesChanged();
            pso->Release();
        }
    } else {
        delete e;
    }
    return hr;
}

// ---------------------------------------------------------------------------------------------
// Pipeline libraries: never serve or store emulated mesh pipelines.
// ---------------------------------------------------------------------------------------------

static HRESULT STDMETHODCALLTYPE Hk_LibLoadPipeline(ID3D12PipelineLibrary1* self, LPCWSTR name,
                                                    const D3D12_PIPELINE_STATE_STREAM_DESC* desc, REFIID riid, void** out) {
    StreamView sv(desc);
    if (sv.ok && sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS)) return E_INVALIDARG;  // forced cache miss
    if (sv.ok && g_fastNN.load()) {
        auto cs = sv.shader(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS);
        if (cs && UsesDot4(*cs, ShaderId(*cs))) return E_INVALIDARG;  // made again with the fast layer
    }
    HRESULT hr = ORIG(t_libLoadPipeline, self, decltype(&Hk_LibLoadPipeline))(self, name, desc, riid, out);
    if (SUCCEEDED(hr) && sv.ok && out) RegisterStream(*out, sv);
    return hr;
}

static HRESULT STDMETHODCALLTYPE Hk_LibLoadGraphicsPipeline(ID3D12PipelineLibrary* self, LPCWSTR name,
                                                            const D3D12_GRAPHICS_PIPELINE_STATE_DESC* d, REFIID riid,
                                                            void** out) {
    HRESULT hr = ORIG(t_libLoadGraphicsPipeline, self, decltype(&Hk_LibLoadGraphicsPipeline))(self, name, d, riid, out);
    if (SUCCEEDED(hr) && d && out) RegisterPso(*out, "gfx", &d->VS, &d->PS);
    return hr;
}

static HRESULT STDMETHODCALLTYPE Hk_LibLoadComputePipeline(ID3D12PipelineLibrary* self, LPCWSTR name,
                                                           const D3D12_COMPUTE_PIPELINE_STATE_DESC* d, REFIID riid,
                                                           void** out) {
    if (d && g_fastNN.load() && d->CS.pShaderBytecode && UsesDot4(d->CS, ShaderId(d->CS))) return E_INVALIDARG;
    HRESULT hr = ORIG(t_libLoadComputePipeline, self, decltype(&Hk_LibLoadComputePipeline))(self, name, d, riid, out);
    if (SUCCEEDED(hr) && d && out) RegisterPso(*out, "cs", &d->CS, nullptr);
    return hr;
}

static HRESULT STDMETHODCALLTYPE Hk_LibStorePipeline(ID3D12PipelineLibrary* self, LPCWSTR name, ID3D12PipelineState* pso) {
    if (FindEmu(pso)) return S_OK;
    return ORIG(t_libStorePipeline, self, decltype(&Hk_LibStorePipeline))(self, name, pso);
}

static HRESULT STDMETHODCALLTYPE Hk_CreatePipelineLibrary(ID3D12Device1* self, const void* blob, SIZE_T len, REFIID riid,
                                                          void** out) {
    HRESULT hr = ORIG(t_devCreatePipelineLibrary, self, decltype(&Hk_CreatePipelineLibrary))(self, blob, len, riid, out);
    if (SUCCEEDED(hr) && out && *out) {
        ID3D12PipelineLibrary1* lib = nullptr;
        if (SUCCEEDED(((IUnknown*)*out)->QueryInterface(IID_PPV_ARGS(&lib)))) {
            HookSlot(t_libLoadPipeline, lib, kLibLoadPipeline, (void*)&Hk_LibLoadPipeline);
            HookSlot(t_libStorePipeline, lib, kLibStorePipeline, (void*)&Hk_LibStorePipeline);
            if (g_gpWanted.load() || g_skipOn.load() || g_dumpOn.load() || g_fastNN.load()) {
                HookSlot(t_libLoadGraphicsPipeline, lib, kLibLoadGraphicsPipeline, (void*)&Hk_LibLoadGraphicsPipeline);
                HookSlot(t_libLoadComputePipeline, lib, kLibLoadComputePipeline, (void*)&Hk_LibLoadComputePipeline);
            }
            lib->Release();
        }
    }
    return hr;
}

// ---------------------------------------------------------------------------------------------
// Command signatures
// ---------------------------------------------------------------------------------------------

static std::shared_mutex g_sigMu;
// Mesh command signatures -> argument stride; 0 = layout we cannot emulate (skip).
static std::unordered_map<ID3D12CommandSignature*, UINT> g_meshSigs;
static std::atomic<uint32_t> g_sigVer{1};  // one more after every change of g_meshSigs

static HRESULT STDMETHODCALLTYPE Hk_CreateCommandSignature(ID3D12Device* self, const D3D12_COMMAND_SIGNATURE_DESC* desc,
                                                           ID3D12RootSignature* rs, REFIID riid, void** out) {
    auto orig = ORIG(t_devCreateCommandSignature, self, decltype(&Hk_CreateCommandSignature));
    HRESULT hr = orig(self, desc, rs, riid, out);
    bool mesh = false;
    for (UINT i = 0; i < desc->NumArgumentDescs; i++)
        mesh |= desc->pArgumentDescs[i].Type == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH;
    if (mesh && FAILED(hr)) {
        // Runtimes or drivers without mesh shader support may reject DISPATCH_MESH. The signature is only a
        // key for Hk_ClExecuteIndirect and never executed, so stand in a DISPATCH one with the same layout.
        std::vector<D3D12_INDIRECT_ARGUMENT_DESC> args(desc->pArgumentDescs, desc->pArgumentDescs + desc->NumArgumentDescs);
        for (auto& a : args)
            if (a.Type == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH) a.Type = D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH;
        D3D12_COMMAND_SIGNATURE_DESC d2 = *desc;
        d2.pArgumentDescs = args.data();
        HRESULT hr2 = orig(self, &d2, rs, riid, out);
        LOG_N(5, "mesh command signature rejected (%08x); DISPATCH stand-in -> %08x", hr, hr2);
        hr = hr2;
    }
    if (mesh) {
        LOG_N(50, "mesh command signature: %u args, stride %u -> %08x", desc->NumArgumentDescs, desc->ByteStride, hr);
        if (SUCCEEDED(hr) && out && *out) {
            ID3D12CommandSignature* sig = nullptr;
            if (SUCCEEDED(((IUnknown*)*out)->QueryInterface(IID_PPV_ARGS(&sig)))) {
                bool simple = desc->NumArgumentDescs == 1;
                std::unique_lock<std::shared_mutex> lk(g_sigMu);
                g_meshSigs[sig] = simple ? desc->ByteStride : 0;
                lk.unlock();
                g_sigVer.fetch_add(1, std::memory_order_release);
                sig->Release();
            }
        }
    } else if (SUCCEEDED(hr) && out && *out) {  // at the address a mesh signature had, maybe
        ID3D12CommandSignature* sig = nullptr;
        if (SUCCEEDED(((IUnknown*)*out)->QueryInterface(IID_PPV_ARGS(&sig)))) {
            std::unique_lock<std::shared_mutex> lk(g_sigMu);
            const bool was = g_meshSigs.erase(sig) != 0;
            lk.unlock();
            if (was) g_sigVer.fetch_add(1, std::memory_order_release);
            sig->Release();
        }
    }
    return hr;
}

// ---------------------------------------------------------------------------------------------
// Command lists
// ---------------------------------------------------------------------------------------------

// A root argument as set; root constants are words [at, at + n) of the arguments' own store, with room for `room`.
struct RootArg {
    enum Kind : uint8_t { None, Table, Consts, Cbv, Srv, Uav } kind = None;
    uint8_t at = 0, n = 0, room = 0;
    UINT64 value = 0;  // GPU handle / GPU VA
};

// A root signature takes 64 words in all, and every argument one at least.
constexpr UINT kMaxArgs = 64, kMaxWords = 64;

// The arguments set since the root signature was: no allocation to set one and nothing to walk to forget them all.
struct BindState {
    ID3D12RootSignature* rs = nullptr;
    UINT n = 0;     // arguments [0, n) are valid
    UINT used = 0;  // words handed out
    RootArg args[kMaxArgs + 1];  // the last one takes what no root signature can have
    UINT words[2 * kMaxWords];
    void reset(ID3D12RootSignature* r) {
        rs = r;
        n = used = 0;
    }
    RootArg& at(UINT i) {
        if (i >= kMaxArgs) return args[kMaxArgs];
        while (n <= i) args[n++] = RootArg();
        return args[i];
    }
    // Words [off, off + count) of root constants i, to be written. Null for more than a root signature can hold.
    UINT* consts(UINT i, UINT off, UINT count) {
        if (i >= kMaxArgs || off > kMaxWords || count > kMaxWords - off) return nullptr;
        RootArg& a = at(i);
        a.kind = RootArg::Consts;
        const UINT size = off + count;
        if (size > a.room) {  // its first words, or more than it had: a place at the end
            if (used + size > 2 * kMaxWords) close();
            if (used + size > 2 * kMaxWords) return nullptr;
            memcpy(words + used, words + a.at, a.n * sizeof(UINT));
            a.at = (uint8_t)used;
            a.room = (uint8_t)size;
            used += size;
        }
        if (size > a.n) {
            memset(words + a.at + a.n, 0, (size - a.n) * sizeof(UINT));
            a.n = (uint8_t)size;
        }
        return words + a.at + off;
    }
private:
    // Closes the gaps arguments left behind that grew.
    void close() {
        UINT kept[2 * kMaxWords], k = 0;
        for (UINT i = 0; i < n; i++) {
            RootArg& a = args[i];
            if (a.kind != RootArg::Consts) a.n = 0;
            memcpy(kept + k, words + a.at, a.n * sizeof(UINT));
            a.at = (uint8_t)k;
            a.room = a.n;
            k += a.n;
        }
        memcpy(words, kept, k * sizeof(UINT));
        used = k;
    }
};

// Scratch, between two emulated draws and when a list ends. A recording starts from it as well: the list before it in the
// same ExecuteCommandLists leaves scratch so, and the first barrier then waits until its draws have read. At the start of
// an ExecuteCommandLists the buffer is COMMON, from where it goes into a state that only reads by itself.
static const D3D12_RESOURCE_STATES kScratchRead = D3D12_RESOURCE_STATE_INDEX_BUFFER |
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT |
    D3D12_RESOURCE_STATE_COPY_SOURCE;

struct alignas(64) ClState {
    // First what every hook reads, on one cache line.
    void* const list;             // a state is its list address's for good
    const Origs* orig = nullptr;  // the originals of the list's methods (null: OrigFor's tables)
    ID3D12PipelineState* pso = nullptr;
    struct EmuPso* emu = nullptr;  // pso's emulation, null for a pipeline without
    // The corner pipeline bound in place of pso (null: pso itself is). Nothing but a mesh draw reads the
    // pipeline while pso is a mesh pipeline, so it stays until the next pipeline call.
    ID3D12PipelineState* cornerBound = nullptr;
    UINT npend = 0;  // mesh draws waiting (pend)
    // gpuprof / skip list: the current pipeline's label and skip flag.
    int label = -1;
    D3D12_PRIMITIVE_TOPOLOGY topo = D3D_PRIMITIVE_TOPOLOGY_UNDEFINED;
    bool skip = false;
    bool depthOnly = false;
    bool inEmu = false;  // inside an emulated mesh command: its own calls go straight through
    // The list's topology is a triangle list for corner draws while topo, the game's, is another.
    bool cornerTopo = false;
    // Command signatures: the last one, and whether it is a mesh dispatch (SigOf).
    ID3D12CommandSignature* sig = nullptr;
    uint32_t sigVer = 0;
    UINT sigStride = 0;
    bool sigMesh = false;
    bool hasIb = false;
    uint8_t corners = 0, draws = 0;  // counted here first (CornerDrawn, ClsCount)
    D3D12_INDEX_BUFFER_VIEW ib = {};
    BindState gfx, cmp;
    explicit ClState(void* l) : list(l) {}
    // States of the emulation buffers in this command list (buffers decay to COMMON between submissions).
    D3D12_RESOURCE_STATES scratchState = kScratchRead;
    // gpuprof: the current viewport, and the timestamp blocks taken by this recording (all resolved at Close,
    // never inside a render pass).
    bool gpHave = false;
    UINT gpStart = 0, gpUsed = 0;
    UINT vpW = 0, vpH = 0;
    std::vector<std::pair<UINT, UINT>> gpPend;
    // Mesh batching (meshemu\batch.txt): emulated draws whose compute passes already ran, waiting to be drawn
    // after one barrier (see FlushBatch). pend keeps its storage; npend entries are live.
    struct PendingDraw {
        struct EmuPso* e;
        UINT64 base;
        UINT n[3], o[3];
        D3D12_GPU_VIRTUAL_ADDRESS dimsVA;
        ID3D12RootSignature* rs;
        std::vector<RootArg> args;
        std::vector<UINT> words;  // of root constants among them
        int ras;  // its snapshot in rasHist
    };
    std::vector<PendingDraw> pend;
    // Rasterizer/output-merger state that is not a root argument (viewports, scissors, stencil reference, blend
    // factor): the game's calls go through at once, each pending draw notes the snapshot it was recorded with,
    // and FlushBatch sets each draw's own before drawing it. A first setting (unknown before) flushes instead.
    struct Raster {
        UINT nvp = 0, nsc = 0;
        D3D12_VIEWPORT vp[D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE];
        D3D12_RECT sc[D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE];
        UINT stencil = 0;
        float blend[4] = {1, 1, 1, 1};
        bool stencilSet = false, blendSet = false;
    };
    Raster ras;
    std::vector<Raster> rasHist;
    int rasCur = -1;  // ras's snapshot in rasHist, -1 after a change
    UINT64 bCursor = 0;
    // Scratch ranges the batch's compute passes write: live (indices, vertices the draws read) or junk (the
    // DrawIndexed arguments the direct path ignores, and the TRASH slot of idle threads). Junk may meet junk.
    struct Span { UINT64 lo, hi; bool live; };
    std::vector<Span> spans;
    void gpClear() {
        gpHave = false;
        gpUsed = 0;
        gpPend.clear();
        vpW = vpH = 0;
    }
    void reset(ID3D12PipelineState* p) {
        pso = p;
        cornerBound = nullptr;
        cornerTopo = false;
        topo = D3D_PRIMITIVE_TOPOLOGY_UNDEFINED;
        hasIb = false;
        gfx.reset(nullptr);
        cmp.reset(nullptr);
        ras = Raster();
        rasHist.clear();
        rasCur = -1;
    }
};

static std::shared_mutex g_clMu;
static std::unordered_map<void*, ClState*> g_cl;

// States by a hash of their list's address: one cache line to find a state where a thread's own memory of the last
// list took three or four (the way to it included). States are never freed, so what is found can be looked at.
constexpr int kClFastBits = 12;
static std::atomic<ClState*> g_clFast[1 << kClFastBits];
static inline std::atomic<ClState*>& ClFast(void* list) {
    return g_clFast[((uint64_t)(uintptr_t)list * 0x9E3779B97F4A7C15ull) >> (64 - kClFastBits)];
}

static __declspec(noinline) ClState* ClSlow(void* list) {
    thread_local void* lastList = nullptr;
    thread_local ClState* lastState = nullptr;
    if (list == lastList) return lastState;  // two lists in use whose addresses hash alike
    ClState* s;
    {
        std::shared_lock<std::shared_mutex> lk(g_clMu);
        auto it = g_cl.find(list);
        s = it == g_cl.end() ? nullptr : it->second;
    }
    if (!s) {
        std::unique_lock<std::shared_mutex> lk(g_clMu);
        auto& slot = g_cl[list];
        if (!slot) slot = new ClState(list);
        s = slot;
    }
    ClState* none = nullptr;
    ClFast(list).compare_exchange_strong(none, s);
    lastList = list;
    lastState = s;
    return s;
}

static inline ClState* Cl(void* list) {
    ClState* s = ClFast(list).load(std::memory_order_acquire);
    return s && s->list == list ? s : ClSlow(list);
}

// The original of a list's method: from the list's own row, else from the slot's table.
static inline void* ClOrig(SlotTab& t, int slot, void* self) {
    const Origs* o = Cl(self)->orig;
    return o ? o->fn[slot] : OrigFor(t, self);
}
template <int Slot>
static inline void* OrigFor(ClTab<Slot>& t, void* self) { return ClOrig(t, Slot, self); }

// A kept row equal to o: there are as many as kinds of lists, a handful. Null once there are too many to be that.
static const Origs* KeepOrigs(const Origs& o) {
    static std::mutex mu;
    static std::vector<const Origs*> all;
    std::lock_guard<std::mutex> lk(mu);
    for (const Origs* k : all)
        if (!memcmp(k, &o, sizeof o)) return k;
    if (all.size() == 64) return nullptr;
    all.push_back(new Origs(o));
    Log("command lists: %zu kinds by their methods", all.size());
    return all.back();
}

// What the hooks go by for a pipeline.
struct PsoNote {
    ID3D12PipelineState* pso = nullptr;
    EmuPso* emu = nullptr;
    uint32_t ver = 0;
    int label = -1;
    bool skip = false, depth = false;
};

// A pipeline's note, from this thread's own store while the tables are as they were: read there, it took two locks
// that all recording threads share and four searches at every pipeline set.
static const PsoNote& NoteOf(ID3D12PipelineState* pso) {
    constexpr int kBits = 12;  // a frame uses a thousand pipelines and more; two that hash alike cost a search each time
    static thread_local PsoNote* notes = nullptr;
    if (!notes) {
        static thread_local std::unique_ptr<PsoNote[]> owner(new PsoNote[1 << kBits]);
        notes = owner.get();
    }
    const uint32_t ver = g_psoVer.load(std::memory_order_acquire);  // before the tables: a change meanwhile makes it old
    PsoNote& e = notes[((uint64_t)(uintptr_t)pso * 0x9E3779B97F4A7C15ull) >> (64 - kBits)];
    if (e.pso != pso || e.ver != ver) {
        PsoNote n;
        n.pso = pso;
        n.ver = ver;
        PsoInfo(pso, &n.label, &n.skip, &n.depth);
        n.emu = FindEmu(pso);
        e = n;
    }
    return e;
}

static EmuPso* EmuOf(ID3D12PipelineState* pso) { return NoteOf(pso).emu; }

static void NotePso(ClState* s, ID3D12PipelineState* pso) {
    const PsoNote& n = NoteOf(pso);
    s->emu = n.emu;
    s->label = n.label;
    s->skip = n.skip;
    s->depthOnly = n.depth;
}

using List = ID3D12GraphicsCommandList6;

// Mesh batching: why batches were flushed (a command-list vtable slot, or kFlushFull / kFlushRoom).
constexpr int kFlushFull = 96, kFlushRoom = 97, kFlushReasons = 98;
alignas(64) static std::atomic<uint64_t> g_flushBy[(kFlushReasons + 7) & ~7];  // whole cache lines
static void FlushBatch(List* self, ClState* s);
static inline void FlushIfPending(List* self, int why) {
    ClState* s = Cl(self);
    if (s->npend && !s->inEmu) {
        g_flushBy[why].fetch_add(1, std::memory_order_relaxed);
        FlushBatch(self, s);
    }
}

static HRESULT STDMETHODCALLTYPE Hk_ClReset(List* self, ID3D12CommandAllocator* alloc, ID3D12PipelineState* pso) {
    ClState* s = Cl(self);
    s->reset(pso);
    s->gpClear();
    s->npend = 0;  // flushed at Close
    s->scratchState = kScratchRead;  // (not in ClState::reset: ClearState does not change it)
    s->spans.clear();
    s->bCursor = 0;
    NotePso(s, pso);
    return ORIG(t_clReset, self, decltype(&Hk_ClReset))(self, alloc, pso);
}

static void STDMETHODCALLTYPE Hk_ClClearState(List* self, ID3D12PipelineState* pso) {
    FlushIfPending(self, 11);
    ClState* s = Cl(self);
    s->reset(pso);
    NotePso(s, pso);
    ORIG(t_clClearState, self, decltype(&Hk_ClClearState))(self, pso);
}

static void STDMETHODCALLTYPE Hk_ClSetPipelineState(List* self, ID3D12PipelineState* pso) {
    ClState* s = Cl(self);
    s->pso = pso;
    s->cornerBound = nullptr;
    if (s->cornerTopo && s->topo != D3D_PRIMITIVE_TOPOLOGY_UNDEFINED) {
        // The game's topology again before anything of another pipeline draws.
        s->cornerTopo = false;
        ORIG(t_clIASetPrimitiveTopology, self, void(STDMETHODCALLTYPE*)(List*, D3D12_PRIMITIVE_TOPOLOGY))(self, s->topo);
    }
    NotePso(s, pso);
    ORIG(t_clSetPipelineState, self, decltype(&Hk_ClSetPipelineState))(self, pso);
}

static void STDMETHODCALLTYPE Hk_ClSetComputeRootSignature(List* self, ID3D12RootSignature* rs) {
    ClState* s = Cl(self);
    if (s->cmp.rs != rs) s->cmp.reset(rs);  // the same one again leaves its arguments as they are
    ORIG(t_clSetComputeRootSignature, self, decltype(&Hk_ClSetComputeRootSignature))(self, rs);
}

static void STDMETHODCALLTYPE Hk_ClSetGraphicsRootSignature(List* self, ID3D12RootSignature* rs) {
    ClState* s = Cl(self);
    if (s->gfx.rs != rs) s->gfx.reset(rs);
    ORIG(t_clSetGraphicsRootSignature, self, decltype(&Hk_ClSetGraphicsRootSignature))(self, rs);
}

// Root argument setters: slot 31..42 alternate compute/graphics.
#define ROOT_SETTER(Name, slot, isGfx, Params, Record, Call)                                       \
    static void STDMETHODCALLTYPE Name Params {                                                    \
        BindState& bs = isGfx ? Cl(self)->gfx : Cl(self)->cmp;                                     \
        Record;                                                                                    \
        ((decltype(&Name))ClOrig(t_clSetRoot[slot - 31], 31 + (slot - 31), self))Call;                              \
    }

#define TABLE_REC { auto& a = bs.at(i); a.kind = RootArg::Table; a.value = h.ptr; }
#define C1_REC { if (UINT* w = bs.consts(i, off, 1)) *w = v; }
#define CN_REC { if (UINT* w = bs.consts(i, off, n)) memcpy(w, p, n * 4); }
#define VA_REC(K) { auto& a = bs.at(i); a.kind = RootArg::K; a.value = va; }

ROOT_SETTER(Hk_CSetTable, 31, false, (List* self, UINT i, D3D12_GPU_DESCRIPTOR_HANDLE h), TABLE_REC, (self, i, h))
ROOT_SETTER(Hk_GSetTable, 32, true, (List* self, UINT i, D3D12_GPU_DESCRIPTOR_HANDLE h), TABLE_REC, (self, i, h))
ROOT_SETTER(Hk_CSetC1, 33, false, (List* self, UINT i, UINT v, UINT off), C1_REC, (self, i, v, off))
ROOT_SETTER(Hk_GSetC1, 34, true, (List* self, UINT i, UINT v, UINT off), C1_REC, (self, i, v, off))
ROOT_SETTER(Hk_CSetCN, 35, false, (List* self, UINT i, UINT n, const void* p, UINT off), CN_REC, (self, i, n, p, off))
ROOT_SETTER(Hk_GSetCN, 36, true, (List* self, UINT i, UINT n, const void* p, UINT off), CN_REC, (self, i, n, p, off))
ROOT_SETTER(Hk_CSetCbv, 37, false, (List* self, UINT i, D3D12_GPU_VIRTUAL_ADDRESS va), VA_REC(Cbv), (self, i, va))
ROOT_SETTER(Hk_GSetCbv, 38, true, (List* self, UINT i, D3D12_GPU_VIRTUAL_ADDRESS va), VA_REC(Cbv), (self, i, va))
ROOT_SETTER(Hk_CSetSrv, 39, false, (List* self, UINT i, D3D12_GPU_VIRTUAL_ADDRESS va), VA_REC(Srv), (self, i, va))
ROOT_SETTER(Hk_GSetSrv, 40, true, (List* self, UINT i, D3D12_GPU_VIRTUAL_ADDRESS va), VA_REC(Srv), (self, i, va))
ROOT_SETTER(Hk_CSetUav, 41, false, (List* self, UINT i, D3D12_GPU_VIRTUAL_ADDRESS va), VA_REC(Uav), (self, i, va))
ROOT_SETTER(Hk_GSetUav, 42, true, (List* self, UINT i, D3D12_GPU_VIRTUAL_ADDRESS va), VA_REC(Uav), (self, i, va))

static void STDMETHODCALLTYPE Hk_ClIASetPrimitiveTopology(List* self, D3D12_PRIMITIVE_TOPOLOGY t) {
    Cl(self)->topo = t;
    Cl(self)->cornerTopo = false;
    ORIG(t_clIASetPrimitiveTopology, self, decltype(&Hk_ClIASetPrimitiveTopology))(self, t);
}

static void STDMETHODCALLTYPE Hk_ClIASetIndexBuffer(List* self, const D3D12_INDEX_BUFFER_VIEW* v) {
    ClState* s = Cl(self);
    s->hasIb = v != nullptr;
    if (v) s->ib = *v;
    ORIG(t_clIASetIndexBuffer, self, decltype(&Hk_ClIASetIndexBuffer))(self, v);
}

static void STDMETHODCALLTYPE Hk_ClExecuteIndirect(List* self, ID3D12CommandSignature* sig, UINT maxCount,
                                                   ID3D12Resource* args, UINT64 argsOff, ID3D12Resource* count,
                                                   UINT64 countOff);

// ---------------------------------------------------------------------------------------------
// Emulation resources (one set per process; the game has a single device)
// ---------------------------------------------------------------------------------------------

// Usable scratch (must match SCRATCH_CAP in conv/src/ir.rs); groups beyond it are dropped. 64 MB, a quarter of
// what the patch had: only shaders with no corner form come here (101 of 6,168 pairs of this title), and the
// memory is a 6 GB card's. The least any of them can draw at once is 2,016 groups of 128 triangles.
constexpr UINT64 kScratchCap = 64ull << 20;
constexpr UINT64 kScratchTrash = 1ull << 20;  // writes of dropped groups land here
constexpr UINT64 kDrawArgs = kScratchCap;    // DrawIndexed arguments written by the converted CS (ABI v3)
constexpr UINT kUploadSlots = 1u << 16;         // dispatch sizes for direct DispatchMesh calls (16 bytes each); a
                                               // frame has ~4000 mesh draws, so 65536 slots outlive several frames in flight
constexpr UINT kStatSlots = 1 << 15;           // draw-size samples (DrawIndexed args copied back)
constexpr UINT kProfQueries = 1 << 16;         // timestamp ring: 4 slots per emulated draw (3 used)
constexpr UINT kProfWindow = 8192;             // draws per profile report

struct EmuDev {
    std::mutex mu;
    bool tried = false, ok = false;
    ID3D12Device* dev = nullptr;
    ID3D12Resource* scratch = nullptr;
    D3D12_GPU_VIRTUAL_ADDRESS scratchVA = 0;
    ID3D12CommandSignature* dispatchSig = nullptr;     // {DISPATCH}, stride 12: the game's own arguments
    ID3D12CommandSignature* drawIndexedSig = nullptr;  // {DRAW_INDEXED}
    ID3D12Resource* upload = nullptr;                  // upload heap, persistently mapped
    UINT* uploadPtr = nullptr;
    std::atomic<UINT> uploadHead{0};
    ID3D12Resource* stats = nullptr;                   // readback heap
    const D3D12_DRAW_INDEXED_ARGUMENTS* statsPtr = nullptr;
    std::atomic<UINT> statsHead{0};
    UINT statsMaxPrims[kStatSlots] = {};
    UINT statsMaxGroups[kStatSlots] = {};
    // Profiling (meshemu\profile.txt): 3 timestamps per emulated draw: start, after cs, after draw.
    bool profile = false;
    ID3D12QueryHeap* qheap = nullptr;
    ID3D12Resource* qrb = nullptr;      // readback, 8 bytes per query
    const UINT64* qptr = nullptr;
    double ticksPerUs = 1000.0;
    std::atomic<UINT64> profDraws{0};
};
static EmuDev g_emu;
static ID3D12Device* g_emu_dev() { return g_emu.dev; }

static ID3D12Resource* MakeHeapBuffer(ID3D12Device* d, D3D12_HEAP_TYPE heap, UINT64 size, D3D12_RESOURCE_STATES state) {
    D3D12_HEAP_PROPERTIES hp = {heap};
    D3D12_RESOURCE_DESC rd = {D3D12_RESOURCE_DIMENSION_BUFFER, 0, size, 1, 1, 1, DXGI_FORMAT_UNKNOWN, {1, 0},
                              D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_RESOURCE_FLAG_NONE};
    ID3D12Resource* r = nullptr;
    HRESULT hr = d->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, state, nullptr, IID_PPV_ARGS(&r));
    if (FAILED(hr)) Log("CreateCommittedResource(heap %d, %llu bytes) failed %08x", heap, (unsigned long long)size, hr);
    return r;
}

static ID3D12Resource* MakeBuffer(ID3D12Device* d, UINT64 size) {
    D3D12_HEAP_PROPERTIES hp = {D3D12_HEAP_TYPE_DEFAULT};
    D3D12_RESOURCE_DESC rd = {D3D12_RESOURCE_DIMENSION_BUFFER, 0, size, 1, 1, 1, DXGI_FORMAT_UNKNOWN, {1, 0},
                              D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS};
    ID3D12Resource* r = nullptr;
    HRESULT hr = d->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_COMMON, nullptr,
                                            IID_PPV_ARGS(&r));
    if (FAILED(hr)) Log("CreateCommittedResource(%llu MB) failed %08x", (unsigned long long)(size >> 20), hr);
    return r;
}

static bool EmuInit(List* list) {
    std::lock_guard<std::mutex> lk(g_emu.mu);
    if (g_emu.tried) return g_emu.ok;
    g_emu.tried = true;
    ID3D12Device* d = nullptr;
    if (FAILED(list->GetDevice(IID_PPV_ARGS(&d)))) return false;
    g_emu.dev = d;
    g_emu.scratch = MakeBuffer(d, kScratchCap + (g_batch.load() ? g_batchArena : 0) + kScratchTrash);
    g_emu.upload = MakeHeapBuffer(d, D3D12_HEAP_TYPE_UPLOAD, kUploadSlots * 16, D3D12_RESOURCE_STATE_GENERIC_READ);
    g_emu.stats = MakeHeapBuffer(d, D3D12_HEAP_TYPE_READBACK, kStatSlots * sizeof(D3D12_DRAW_INDEXED_ARGUMENTS),
                                 D3D12_RESOURCE_STATE_COPY_DEST);
    if (!g_emu.scratch || !g_emu.upload || !g_emu.stats) return false;
    g_emu.scratch->SetName(L"meshemu scratch");
    g_emu.scratchVA = g_emu.scratch->GetGPUVirtualAddress();
    D3D12_RANGE none = {0, 0};
    g_emu.upload->Map(0, &none, (void**)&g_emu.uploadPtr);
    g_emu.stats->Map(0, nullptr, (void**)&g_emu.statsPtr);

    g_emu.profile = GetFileAttributesW((g_dir + L"profile.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
    if (g_emu.profile) {
        D3D12_QUERY_HEAP_DESC qd = {D3D12_QUERY_HEAP_TYPE_TIMESTAMP, kProfQueries, 0};
        ID3D12CommandQueue* q = nullptr;
        D3D12_COMMAND_QUEUE_DESC cqd = {D3D12_COMMAND_LIST_TYPE_DIRECT};
        UINT64 freq = 0;
        if (SUCCEEDED(d->CreateCommandQueue(&cqd, IID_PPV_ARGS(&q)))) {
            q->GetTimestampFrequency(&freq);
            q->Release();
        }
        g_emu.qrb = MakeHeapBuffer(d, D3D12_HEAP_TYPE_READBACK, kProfQueries * 8ull, D3D12_RESOURCE_STATE_COPY_DEST);
        if (freq && g_emu.qrb && SUCCEEDED(d->CreateQueryHeap(&qd, IID_PPV_ARGS(&g_emu.qheap)))) {
            g_emu.qrb->Map(0, nullptr, (void**)&g_emu.qptr);
            g_emu.ticksPerUs = freq / 1e6;
            Log("profiling enabled (timestamp frequency %llu Hz)", (unsigned long long)freq);
        } else {
            g_emu.profile = false;
            Log("profiling requested but timestamp queries unavailable");
        }
    }

    HRESULT hr;
    D3D12_INDIRECT_ARGUMENT_DESC xa = {D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH};
    D3D12_COMMAND_SIGNATURE_DESC xsd = {12, 1, &xa, 0};
    if (FAILED(hr = d->CreateCommandSignature(&xsd, nullptr, IID_PPV_ARGS(&g_emu.dispatchSig)))) {
        Log("dispatch command signature failed %08x", hr);
        return false;
    }
    D3D12_INDIRECT_ARGUMENT_DESC da = {D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED};
    D3D12_COMMAND_SIGNATURE_DESC dsd = {sizeof(D3D12_DRAW_INDEXED_ARGUMENTS), 1, &da, 0};
    if (FAILED(hr = d->CreateCommandSignature(&dsd, nullptr, IID_PPV_ARGS(&g_emu.drawIndexedSig)))) {
        Log("draw-indexed command signature failed %08x", hr);
        return false;
    }
    g_emu.ok = true;
    Log("emulation resources ready: scratch %llu MB", (unsigned long long)(kScratchCap >> 20));
    return true;
}

// Original (unhooked) command list calls.
#define CL_ORIG(tab, fn) ((decltype(&fn))OrigFor(tab, self))
static inline void* ClVt(List* self, int slot) { return (*(void***)self)[slot]; }

static void Barriers(List* self, UINT n, const D3D12_RESOURCE_BARRIER* b) {
    // ResourceBarrier is not hooked, so the vtable entry is the runtime's.
    using Fn = void(STDMETHODCALLTYPE*)(List*, UINT, const D3D12_RESOURCE_BARRIER*);
    ((Fn)ClVt(self, kClResourceBarrier))(self, n, b);
}

static D3D12_RESOURCE_BARRIER Transition(ID3D12Resource* r, D3D12_RESOURCE_STATES a, D3D12_RESOURCE_STATES b) {
    D3D12_RESOURCE_BARRIER x = {};
    x.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    x.Transition = {r, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, a, b};
    return x;
}

static D3D12_RESOURCE_BARRIER UavBarrier(ID3D12Resource* r) {
    D3D12_RESOURCE_BARRIER x = {};
    x.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    x.UAV.pResource = r;
    return x;
}

static void SetPso(List* self, ID3D12PipelineState* p) { CL_ORIG(t_clSetPipelineState, Hk_ClSetPipelineState)(self, p); }

// Move scratch to the given state (tracked per command list); a UAV barrier when it stays UAV.
static void ToStates(List* self, ClState* s, D3D12_RESOURCE_STATES scratch) {
    D3D12_RESOURCE_BARRIER b;
    if (s->scratchState != scratch) {
        b = Transition(g_emu.scratch, s->scratchState, scratch);
        s->scratchState = scratch;
    } else if (scratch == D3D12_RESOURCE_STATE_UNORDERED_ACCESS) {
        b = UavBarrier(g_emu.scratch);
    } else {
        return;
    }
    Barriers(self, 1, &b);
}

// Bind graphics root arguments as compute root arguments (same root signature).
static void BindAsCompute(List* self, ID3D12RootSignature* rs, const BindState& b) {
    CL_ORIG(t_clSetComputeRootSignature, Hk_ClSetComputeRootSignature)(self, rs);
    for (UINT i = 0; i < b.n; i++) {
        const RootArg& a = b.args[i];
        switch (a.kind) {
        case RootArg::Table:
            ((decltype(&Hk_CSetTable))ClOrig(t_clSetRoot[0], 31 + (0), self))(self, i, D3D12_GPU_DESCRIPTOR_HANDLE{a.value});
            break;
        case RootArg::Consts:
            ((decltype(&Hk_CSetCN))ClOrig(t_clSetRoot[4], 31 + (4), self))(self, i, a.n, b.words + a.at, 0);
            break;
        case RootArg::Cbv: ((decltype(&Hk_CSetCbv))ClOrig(t_clSetRoot[6], 31 + (6), self))(self, i, a.value); break;
        case RootArg::Srv: ((decltype(&Hk_CSetSrv))ClOrig(t_clSetRoot[8], 31 + (8), self))(self, i, a.value); break;
        case RootArg::Uav: ((decltype(&Hk_CSetUav))ClOrig(t_clSetRoot[10], 31 + (10), self))(self, i, a.value); break;
        default: break;
        }
    }
}

static void RestoreAfterEmu(List* self, ClState* s) {
    SetPso(self, s->pso);
    s->cornerBound = nullptr;
    if (s->hasIb) CL_ORIG(t_clIASetIndexBuffer, Hk_ClIASetIndexBuffer)(self, &s->ib);
    if (s->cmp.rs) BindAsCompute(self, s->cmp.rs, s->cmp);
    if (s->topo != D3D_PRIMITIVE_TOPOLOGY_UNDEFINED) {
        CL_ORIG(t_clIASetPrimitiveTopology, Hk_ClIASetPrimitiveTopology)(self, s->topo);
        s->cornerTopo = false;
    }
}

// --- Corner draws (ABI v11, meshemu\corner.txt) -----------------------------------------------------

static Apart<uint64_t> g_cornerDirect{0}, g_cornerIndirect{0}, g_cornerSkipped{0};

static EmuPso* CurEmu(ClState* s) { return s->emu; }

// Before a corner draw of e: its pipeline in place of the null one, and a triangle list. False if the list's
// root signature is not the pipeline's (the draw is dropped, as the compute path drops it).
static bool CornerBind(List* self, ClState* s, EmuPso* e) {
    if (s->gfx.rs != e->rs) {
        LOG_N(20, "corner draw with root signature %p but PSO expects %p; skipping", s->gfx.rs, e->rs);
        return false;
    }
    if (s->cornerBound != e->corner) {
        SetPso(self, e->corner);
        s->cornerBound = e->corner;
    }
    if (s->topo != D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST && !s->cornerTopo) {
        CL_ORIG(t_clIASetPrimitiveTopology, Hk_ClIASetPrimitiveTopology)(self, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        s->cornerTopo = true;
    }
    return true;
}

static void CornerCount(std::atomic<uint64_t>& which, UINT add = 1) {
    uint64_t n = which.fetch_add(add, std::memory_order_relaxed) + add;
    if ((n & 0xffff) < add) {
        Log("corner draws: %llu direct, %llu indirect, %llu dropped; late builds: %llu corner, %llu emulation",
            (unsigned long long)g_cornerDirect.load(), (unsigned long long)g_cornerIndirect.load(),
            (unsigned long long)g_cornerSkipped.load(), (unsigned long long)g_lateCorner.load(),
            (unsigned long long)g_lateEmu.load());
        ULONGLONG now = GetTickCount64(), next = g_clsNextLog.load(std::memory_order_relaxed);
        if (now >= next && g_clsNextLog.compare_exchange_strong(next, now + 30000)) ClsLog();
    }
}

// An indirect corner draw (about 900 a frame): counted for all in lots of 64, and what is left at the list's Close.
static inline void CornerDrawn(ClState* s) {
    if (++s->corners == 64) {
        s->corners = 0;
        CornerCount(g_cornerIndirect, 64);
    }
}

static Apart<uint64_t> g_skippedDispatchMesh{0}, g_skippedIndirect{0}, g_emulatedIndirect{0}, g_emulatedDirect{0};

// For the emulator: mesh pipelines made as corners, emulated, empty until converted and with another surface's
// conversion, then the mesh draws dropped so far. Writes up to n of them, returns how many there are.
extern "C" UINT Meshemu_Counts(UINT64* out, UINT n) {
    const UINT64 all[] = {g_madeCorner.load(), g_madeEmu.load(), g_madeEmpty.load(), g_byOther.load(),
                          g_skippedDispatchMesh.load() + g_skippedIndirect.load() + g_cornerSkipped.load()};
    for (UINT i = 0; i < n && i < _countof(all); i++) out[i] = all[i];
    return _countof(all);
}

static bool EmuReady(List* self, ClState* s, EmuPso* e) {
    if (!e || !EmuInit(self)) return false;
    if (!e->ready.load(std::memory_order_acquire) && !TryLateBuild(e)) return false;
    if (s->gfx.rs != e->rs) {
        LOG_N(20, "mesh draw with root signature %p but PSO expects %p; skipping", s->gfx.rs, e->rs);
        return false;
    }
    return true;
}

// --- GPU timestamp profiling ------------------------------------------------------------------------

static void ProfReport(UINT64 firstDraw) {
    // Draws [firstDraw, firstDraw + kProfWindow) were recorded at least kProfWindow draws ago: long done on the GPU.
    double cs = 0, draw = 0;
    UINT64 lo = ~0ull, hi = 0;
    UINT n = 0;
    for (UINT64 i = firstDraw; i < firstDraw + kProfWindow; i++) {
        const UINT64* q = g_emu.qptr + (i * 4) % kProfQueries;
        if (!q[0] || q[1] < q[0] || q[2] < q[1]) continue;
        cs += double(q[1] - q[0]);
        draw += double(q[2] - q[1]);
        if (q[0] < lo) lo = q[0];
        if (q[2] > hi) hi = q[2];
        n++;
    }
    if (!n || hi <= lo) return;
    double span = double(hi - lo) / g_emu.ticksPerUs / 1000.0, csMs = cs / g_emu.ticksPerUs / 1000.0,
           drawMs = draw / g_emu.ticksPerUs / 1000.0;
    Log("profile: %u draws over %.1f ms of GPU time: emulation %.1f ms (%.0f%%) = cs %.1f ms + draw %.1f ms; "
        "per draw cs %.1f us, draw %.1f us",
        n, span, csMs + drawMs, 100.0 * (csMs + drawMs) / span, csMs, drawMs, 1000.0 * csMs / n, 1000.0 * drawMs / n);
}

static UINT64 ProfBegin(List* self) {
    if (!g_emu.profile) return ~0ull;
    UINT64 d = g_emu.profDraws.fetch_add(1);
    UINT slot = (UINT)((d * 4) % kProfQueries);
    UINT64* q = (UINT64*)g_emu.qptr + slot;
    q[0] = q[1] = q[2] = 0;  // invalid until the GPU resolves them
    using EndQueryFn = void(STDMETHODCALLTYPE*)(List*, ID3D12QueryHeap*, D3D12_QUERY_TYPE, UINT);
    ((EndQueryFn)ClVt(self, kClEndQuery))(self, g_emu.qheap, D3D12_QUERY_TYPE_TIMESTAMP, slot);
    if (d % kProfWindow == 0 && d >= 2 * kProfWindow) ProfReport(d - 2 * kProfWindow);
    return slot;
}

static void ProfMark(List* self, UINT64 slot, UINT i) {
    if (slot == ~0ull) return;
    using EndQueryFn = void(STDMETHODCALLTYPE*)(List*, ID3D12QueryHeap*, D3D12_QUERY_TYPE, UINT);
    ((EndQueryFn)ClVt(self, kClEndQuery))(self, g_emu.qheap, D3D12_QUERY_TYPE_TIMESTAMP, (UINT)slot + i);
    if (i == 2) {
        using ResolveFn = void(STDMETHODCALLTYPE*)(List*, ID3D12QueryHeap*, D3D12_QUERY_TYPE, UINT, UINT, ID3D12Resource*, UINT64);
        ((ResolveFn)ClVt(self, kClResolveQueryData))(self, g_emu.qheap, D3D12_QUERY_TYPE_TIMESTAMP, (UINT)slot, 3,
                                                     g_emu.qrb, slot * 8);
    }
}

// Copy this draw's DrawIndexed arguments (scratch must be readable) to the stats ring; logged periodically.
static void SampleDrawSize(List* self, EmuPso* e) {
    if (!g_emu.profile) return;
    UINT slot = g_emu.statsHead.fetch_add(1) % kStatSlots;
    g_emu.statsMaxPrims[slot] = e->maxPrims;
    g_emu.statsMaxGroups[slot] = e->maxGroups;
    using CopyFn = void(STDMETHODCALLTYPE*)(List*, ID3D12Resource*, UINT64, ID3D12Resource*, UINT64, UINT64);
    ((CopyFn)ClVt(self, kClCopyBufferRegion))(self, g_emu.stats, slot * sizeof(D3D12_DRAW_INDEXED_ARGUMENTS),
                                              g_emu.scratch, kDrawArgs, sizeof(D3D12_DRAW_INDEXED_ARGUMENTS));
    if (slot != kStatSlots - 1) return;
    // Whole ring written once: summarize (entries are a frame or two stale at most).
    UINT n = 0, maxG = 0, full = 0;
    double sumG = 0, sumFrac = 0;
    for (UINT i = 0; i < kStatSlots; i++) {
        UINT mp = g_emu.statsMaxPrims[i];
        if (!mp) continue;
        UINT groups = g_emu.statsPtr[i].IndexCountPerInstance / (mp * 3);
        n++;
        sumG += groups;
        sumFrac += (double)groups / g_emu.statsMaxGroups[i];
        if (groups > maxG) maxG = groups;
        if (groups >= g_emu.statsMaxGroups[i]) full++;
    }
    if (n)
        Log("draw sizes over last %u emulated draws: avg %.0f groups, max %u, avg %.2f%% of capacity, %u hit the cap",
            n, sumG / n, maxG, 100.0 * sumFrac / n, full);
}

// --- Whole-frame GPU profiler (meshemu\gpuprof.txt) --------------------------------------------------
// Two timestamps around every draw, dispatch, indirect call, copy and emulated mesh command on direct and
// compute lists. A list takes kGpBlock timestamps of a ring at a time and resolves all it took at Close. A
// thread adds up GPU time per pipeline every few seconds, one interval behind (so the GPU has finished that
// work), and logs the most expensive pipelines, what they ran at, and the viewport sizes the game sets.
// Each timed call waits for the work before it, so the numbers are serialized costs: good for ranking.

constexpr UINT kGpN = 1u << 21;         // timestamps in the ring (a multiple of kGpBlock)
constexpr UINT kGpBlock = 256;          // timestamps a command list takes at a time
constexpr UINT kGpMaxLabels = 1u << 17; // labels with per-label details
enum GpKind : uint8_t { kGpDraw, kGpDispatch, kGpIndirect, kGpCopy, kGpMesh, kGpKinds };
struct GpRec {
    int label;
    uint8_t kind;
    uint16_t w, h;  // viewport when recorded (draws)
};
struct GpState {
    std::once_flag once;
    std::atomic<bool> on{false};
    ID3D12QueryHeap* heap = nullptr;
    ID3D12Resource* rb = nullptr;
    volatile UINT64* ptr = nullptr;
    GpRec* rec = nullptr;
    std::atomic<uint64_t>* vpOf = nullptr;   // label -> last viewport w | h << 16 (draws)
    std::atomic<uint64_t>* dimOf = nullptr;  // label -> last groups x | y << 16 | z << 32 (dispatches)
    double ticksPerUs = 1000.0;
    std::atomic<UINT64> head{0};
    UINT64 done = 0;
    std::mutex vpMu;
    std::unordered_map<UINT64, UINT64> vp;
    Apart<UINT64> skipped{0};
    int lblCopyBuf = -1, lblCopyTex = -1, lblCopyRes = -1, lblBatch = -1;
};
static GpState g_gp;


using EndQueryFn = void(STDMETHODCALLTYPE*)(List*, ID3D12QueryHeap*, D3D12_QUERY_TYPE, UINT);
using ResolveFn = void(STDMETHODCALLTYPE*)(List*, ID3D12QueryHeap*, D3D12_QUERY_TYPE, UINT, UINT, ID3D12Resource*, UINT64);

// Report the timestamps in [done, upto) (taken during the `wall` seconds before the last tick); `cur` is the
// ring head now, to leave out entries that were already reused.
static void GpReport(UINT64 upto, UINT64 cur, double wall) {
    UINT64 lo = g_gp.done;
    g_gp.done = upto;
    bool lost = false;
    if (cur > lo + kGpN - kGpN / 8) {
        lo = cur - (kGpN - kGpN / 8);
        lost = true;
    }
    if (upto <= lo || wall <= 0) return;
    size_t nl;
    {
        std::shared_lock<std::shared_mutex> lk(g_lblMu);
        nl = g_labelStr.size();
    }
    std::vector<double> acc(nl + 1, 0.0);
    std::vector<UINT64> cnt(nl + 1, 0);
    double kind[kGpKinds] = {};
    UINT64 kcnt[kGpKinds] = {};
    std::unordered_map<uint32_t, std::pair<double, UINT64>> byVp;  // w << 16 | h -> time, calls (draws)
    for (UINT64 i = lo & ~1ull; i < upto; i += 2) {
        UINT sl = (UINT)(i % kGpN);
        UINT64 t0 = g_gp.ptr[sl], t1 = g_gp.ptr[sl + 1];
        if (!t0 || !t1 || t1 < t0) continue;
        double us = (double)(t1 - t0) / g_gp.ticksPerUs;
        if (us > 2e6) continue;
        GpRec r = g_gp.rec[sl / 2];
        size_t li = r.label >= 0 && (size_t)r.label < nl ? (size_t)r.label : nl;
        acc[li] += us;
        cnt[li]++;
        if (r.kind < kGpKinds) {
            kind[r.kind] += us;
            kcnt[r.kind]++;
        }
        if (r.kind != kGpDispatch && r.kind != kGpCopy) {
            auto& v = byVp[(uint32_t)r.w << 16 | r.h];
            v.first += us;
            v.second++;
        }
    }
    double total = 0;
    for (double v : kind) total += v;
    if (total <= 0) return;
    auto ms = [&](double us) { return us / 1000.0 / wall; };
    Log("gpuprof: ---- %.1f s, GPU time per second %.0f ms = draws %.0f (%.0f calls), dispatches %.0f (%.0f), "
        "indirect %.0f (%.0f), copies %.0f (%.0f), mesh emulation %.0f (%.0f)%s",
        wall, ms(total), ms(kind[kGpDraw]), kcnt[kGpDraw] / wall, ms(kind[kGpDispatch]), kcnt[kGpDispatch] / wall,
        ms(kind[kGpIndirect]), kcnt[kGpIndirect] / wall, ms(kind[kGpCopy]), kcnt[kGpCopy] / wall, ms(kind[kGpMesh]),
        kcnt[kGpMesh] / wall, lost ? " (part of this interval was lost to ring reuse)" : "");
    std::vector<size_t> order(acc.size());
    for (size_t i = 0; i < order.size(); i++) order[i] = i;
    size_t top = (std::min)(order.size(), (size_t)40);
    std::partial_sort(order.begin(), order.begin() + top, order.end(), [&](size_t a, size_t b) { return acc[a] > acc[b]; });
    {
        std::shared_lock<std::shared_mutex> lk(g_lblMu);
        for (size_t k = 0; k < top && acc[order[k]] > 0; k++) {
            size_t i = order[k];
            char extra[96] = "";
            if (i < nl && i < kGpMaxLabels) {
                uint64_t v = g_gp.vpOf[i].load(std::memory_order_relaxed), d = g_gp.dimOf[i].load(std::memory_order_relaxed);
                if (d)
                    snprintf(extra, sizeof extra, "  [groups %llux%llux%llu]", (unsigned long long)(d & 0xffff),
                             (unsigned long long)((d >> 16) & 0xffff), (unsigned long long)((d >> 32) & 0xffff));
                else if (v)
                    snprintf(extra, sizeof extra, "  [viewport %llux%llu]", (unsigned long long)(v & 0xffff),
                             (unsigned long long)((v >> 16) & 0xffff));
            }
            Log("gpuprof: %2zu. %7.1f ms/s %5.1f%% %8.0f calls/s %9.1f us/call  %s%s", k + 1, ms(acc[i]),
                100.0 * acc[i] / total, cnt[i] / wall, acc[i] / cnt[i], i < nl ? g_labelStr[i].c_str() : "(unlabelled)",
                extra);
        }
    }
    {
        std::vector<std::pair<uint32_t, std::pair<double, UINT64>>> v(byVp.begin(), byVp.end());
        std::sort(v.begin(), v.end(), [](auto& a, auto& b) { return a.second.first > b.second.first; });
        for (size_t k = 0; k < v.size() && k < 12; k++)
            Log("gpuprof: draws at viewport %ux%u: %.1f ms/s in %.0f calls/s", v[k].first >> 16, v[k].first & 0xffff,
                ms(v[k].second.first), v[k].second.second / wall);
    }
    if (g_shadowSkipped.load())
        Log("gpuprof: %llu shadow-map draws dropped by skip-shadows.txt so far", (unsigned long long)g_shadowSkipped.load());
    std::vector<std::pair<UINT64, UINT64>> vps;
    {
        std::lock_guard<std::mutex> lk(g_gp.vpMu);
        vps.assign(g_gp.vp.begin(), g_gp.vp.end());
        g_gp.vp.clear();
    }
    std::sort(vps.begin(), vps.end(), [](auto& a, auto& b) { return a.second > b.second; });
    for (size_t k = 0; k < vps.size() && k < 10; k++)
        Log("gpuprof: viewport %llux%llu set %.0f times/s", (unsigned long long)(vps[k].first >> 32),
            (unsigned long long)(vps[k].first & 0xffffffff), vps[k].second / wall);
    if (g_gp.skipped.load()) Log("gpuprof: %llu calls dropped by skip.txt so far", (unsigned long long)g_gp.skipped.load());
}

static void GpThread() {
    ULONGLONG tPrev = GetTickCount64();
    UINT64 hPrev = g_gp.head.load();
    g_gp.done = hPrev;
    double wallPrev = 0;
    for (;;) {
        Sleep(4000);
        ULONGLONG now = GetTickCount64();
        UINT64 h = g_gp.head.load();
        GpReport(hPrev, h, wallPrev);
        wallPrev = (now - tPrev) / 1000.0;
        tPrev = now;
        hPrev = h;
    }
}

static void GpInit(List* list) {
    std::call_once(g_gp.once, [list] {
        if (!g_gpWanted.load()) return;
        ID3D12Device* d = nullptr;
        if (FAILED(list->GetDevice(IID_PPV_ARGS(&d)))) return;
        UINT64 freq = 0;
        ID3D12CommandQueue* q = nullptr;
        D3D12_COMMAND_QUEUE_DESC cqd = {D3D12_COMMAND_LIST_TYPE_DIRECT};
        if (SUCCEEDED(d->CreateCommandQueue(&cqd, IID_PPV_ARGS(&q)))) {
            q->GetTimestampFrequency(&freq);
            q->Release();
        }
        D3D12_QUERY_HEAP_DESC qd = {D3D12_QUERY_HEAP_TYPE_TIMESTAMP, kGpN, 0};
        g_gp.rb = MakeHeapBuffer(d, D3D12_HEAP_TYPE_READBACK, kGpN * 8ull, D3D12_RESOURCE_STATE_COPY_DEST);
        void* p = nullptr;
        if (freq && g_gp.rb && SUCCEEDED(d->CreateQueryHeap(&qd, IID_PPV_ARGS(&g_gp.heap))) &&
            SUCCEEDED(g_gp.rb->Map(0, nullptr, &p))) {
            g_gp.ptr = (volatile UINT64*)p;
            for (UINT i = 0; i < kGpN; i++) g_gp.ptr[i] = 0;
            g_gp.rec = new GpRec[kGpN / 2]();
            g_gp.vpOf = new std::atomic<uint64_t>[kGpMaxLabels]();
            g_gp.dimOf = new std::atomic<uint64_t>[kGpMaxLabels]();
            g_gp.ticksPerUs = freq / 1e6;
            {
                std::unique_lock<std::shared_mutex> lk(g_lblMu);
                g_gp.lblCopyBuf = LabelIndex("copy buffer");
                g_gp.lblCopyTex = LabelIndex("copy texture");
                g_gp.lblCopyRes = LabelIndex("copy resource");
                g_gp.lblBatch = LabelIndex("mesh batch draws");
            }
            g_gp.on = true;
            std::thread(GpThread).detach();
            Log("gpuprof: enabled (timestamp frequency %llu Hz, %u timestamps)", (unsigned long long)freq, kGpN);
        } else {
            Log("gpuprof: timestamp queries unavailable");
        }
        d->Release();
    });
}

// Resolve every timestamp block this recording took. Only at Close: ResolveQueryData is not allowed inside a
// render pass, and a list can be closed only outside one.
static void GpFlush(List* self, ClState* s) {
    if (s->gpHave && s->gpUsed) s->gpPend.push_back({s->gpStart, s->gpUsed});
    for (auto& r : s->gpPend)
        ((ResolveFn)ClVt(self, kClResolveQueryData))(self, g_gp.heap, D3D12_QUERY_TYPE_TIMESTAMP, r.first, r.second,
                                                     g_gp.rb, r.first * 8ull);
    s->gpClear();
}

static UINT GpBegin(List* self, ClState* s, int label, uint8_t kind, bool force = false) {
    if (!g_gp.on.load(std::memory_order_relaxed) || (s->inEmu && !force)) return ~0u;
    D3D12_COMMAND_LIST_TYPE t = self->GetType();
    if (t != D3D12_COMMAND_LIST_TYPE_DIRECT && t != D3D12_COMMAND_LIST_TYPE_COMPUTE) return ~0u;
    if (!s->gpHave || s->gpUsed + 2 > kGpBlock) {
        if (s->gpHave && s->gpUsed) s->gpPend.push_back({s->gpStart, s->gpUsed});
        s->gpStart = (UINT)(g_gp.head.fetch_add(kGpBlock) % kGpN);
        for (UINT i = 0; i < kGpBlock; i++) g_gp.ptr[s->gpStart + i] = 0;
        s->gpHave = true;
        s->gpUsed = 0;
    }
    UINT slot = s->gpStart + s->gpUsed;
    s->gpUsed += 2;
    g_gp.rec[slot / 2] = {label, kind, (uint16_t)(kind == kGpDispatch ? 0 : s->vpW), (uint16_t)(kind == kGpDispatch ? 0 : s->vpH)};
    ((EndQueryFn)ClVt(self, kClEndQuery))(self, g_gp.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot);
    return slot;
}

static void GpEnd(List* self, UINT slot) {
    if (slot != ~0u) ((EndQueryFn)ClVt(self, kClEndQuery))(self, g_gp.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot + 1);
}

static inline void GpNoteDraw(ClState* s) {
    if (g_gp.on.load(std::memory_order_relaxed) && s->label >= 0 && (UINT)s->label < kGpMaxLabels && s->vpW)
        g_gp.vpOf[s->label].store(s->vpW | (uint64_t)s->vpH << 16, std::memory_order_relaxed);
}

static inline void GpNoteDispatch(ClState* s, UINT x, UINT y, UINT z) {
    if (g_gp.on.load(std::memory_order_relaxed) && s->label >= 0 && (UINT)s->label < kGpMaxLabels)
        g_gp.dimOf[s->label].store((x & 0xffff) | (uint64_t)(y & 0xffff) << 16 | (uint64_t)(z & 0xffff) << 32,
                                   std::memory_order_relaxed);
}

// A depth-only draw into a square viewport: a shadow map (the game's views are 16:9).
static inline bool ShadowSkip(ClState* s) {
    if (!s->depthOnly || !g_skipShadows.load(std::memory_order_relaxed) || !s->vpW || s->vpW != s->vpH || s->vpW < 64)
        return false;
    g_shadowSkipped.fetch_add(1, std::memory_order_relaxed);
    return true;
}

static HRESULT STDMETHODCALLTYPE Hk_ClClose(List* self) {
    FlushIfPending(self, 9);
    ClState* s = Cl(self);
    if (s->corners) {
        CornerCount(g_cornerIndirect, s->corners);
        s->corners = 0;
    }
    if (g_gp.on.load(std::memory_order_relaxed)) GpFlush(self, s);
    const HRESULT hr = ORIG(t_clClose, self, decltype(&Hk_ClClose))(self);
    // Agility SDK 1.620 gives a closed list another vtable, one in its DLL for all closed lists of a type, and the next
    // Reset is called through that. Not hooked there, every recording but the first began with what the one before had
    // left here: root arguments, stencil reference, topology, the state of scratch.
    if ((*(void***)self)[kClReset] != (void*)&Hk_ClReset) HookSlot(t_clReset, self, kClReset, (void*)&Hk_ClReset, true);
    return hr;
}

static void STDMETHODCALLTYPE Hk_ClDrawInstanced(List* self, UINT a, UINT b, UINT c, UINT d) {
    auto orig = ORIG(t_clDrawInstanced, self, decltype(&Hk_ClDrawInstanced));
    if (Cl(self)->inEmu) return orig(self, a, b, c, d);
    FlushIfPending(self, 12);
    ClState* s = Cl(self);
    if (s->skip) { g_gp.skipped++; return; }
    if (ShadowSkip(s)) return;
    GpNoteDraw(s);
    UINT g = GpBegin(self, s, s->label, kGpDraw);
    orig(self, a, b, c, d);
    GpEnd(self, g);
}

static void STDMETHODCALLTYPE Hk_ClDrawIndexedInstanced(List* self, UINT a, UINT b, UINT c, INT d, UINT e) {
    auto orig = ORIG(t_clDrawIndexedInstanced, self, decltype(&Hk_ClDrawIndexedInstanced));
    if (Cl(self)->inEmu) return orig(self, a, b, c, d, e);
    FlushIfPending(self, 13);
    ClState* s = Cl(self);
    if (s->skip) { g_gp.skipped++; return; }
    if (ShadowSkip(s)) return;
    GpNoteDraw(s);
    UINT g = GpBegin(self, s, s->label, kGpDraw);
    orig(self, a, b, c, d, e);
    GpEnd(self, g);
}

static void STDMETHODCALLTYPE Hk_ClDispatch(List* self, UINT x, UINT y, UINT z) {
    auto orig = ORIG(t_clDispatch, self, decltype(&Hk_ClDispatch));
    if (Cl(self)->inEmu) return orig(self, x, y, z);
    FlushIfPending(self, 14);
    ClState* s = Cl(self);
    if (s->skip) { g_gp.skipped++; return; }
    GpNoteDispatch(s, x, y, z);
    UINT g = GpBegin(self, s, s->label, kGpDispatch);
    orig(self, x, y, z);
    GpEnd(self, g);
}

static void STDMETHODCALLTYPE Hk_ClCopyBufferRegion(List* self, ID3D12Resource* dst, UINT64 dOff, ID3D12Resource* src,
                                                    UINT64 sOff, UINT64 n) {
    auto orig = ORIG(t_clCopyBufferRegion, self, decltype(&Hk_ClCopyBufferRegion));
    if (Cl(self)->inEmu) return orig(self, dst, dOff, src, sOff, n);
    FlushIfPending(self, 15);
    UINT g = GpBegin(self, Cl(self), g_gp.lblCopyBuf, kGpCopy);
    orig(self, dst, dOff, src, sOff, n);
    GpEnd(self, g);
}

static void STDMETHODCALLTYPE Hk_ClCopyTextureRegion(List* self, const D3D12_TEXTURE_COPY_LOCATION* dst, UINT x, UINT y,
                                                     UINT z, const D3D12_TEXTURE_COPY_LOCATION* src, const D3D12_BOX* box) {
    auto orig = ORIG(t_clCopyTextureRegion, self, decltype(&Hk_ClCopyTextureRegion));
    if (Cl(self)->inEmu) return orig(self, dst, x, y, z, src, box);
    FlushIfPending(self, 16);
    UINT g = GpBegin(self, Cl(self), g_gp.lblCopyTex, kGpCopy);
    orig(self, dst, x, y, z, src, box);
    GpEnd(self, g);
}

static void STDMETHODCALLTYPE Hk_ClCopyResource(List* self, ID3D12Resource* dst, ID3D12Resource* src) {
    auto orig = ORIG(t_clCopyResource, self, decltype(&Hk_ClCopyResource));
    if (Cl(self)->inEmu) return orig(self, dst, src);
    FlushIfPending(self, 17);
    UINT g = GpBegin(self, Cl(self), g_gp.lblCopyRes, kGpCopy);
    orig(self, dst, src);
    GpEnd(self, g);
}

static ClTab<kClRSSetScissorRects> t_clRSSetScissorRects;
static ClTab<kClOMSetBlendFactor> t_clOMSetBlendFactor;
static ClTab<kClOMSetStencilRef> t_clOMSetStencilRef;
static ClTab<kClResourceBarrier> t_clResourceBarrier;

static void STDMETHODCALLTYPE Hk_ClRSSetScissorRects(List* self, UINT n, const D3D12_RECT* r) {
    ClState* s = Cl(self);
    if (!s->inEmu) {
        if (!s->ras.nsc) FlushIfPending(self, kClRSSetScissorRects);
        s->ras.nsc = r ? (std::min)(n, (UINT)D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE) : 0;
        if (s->ras.nsc) memcpy(s->ras.sc, r, s->ras.nsc * sizeof *r);
        s->rasCur = -1;
    }
    ORIG(t_clRSSetScissorRects, self, decltype(&Hk_ClRSSetScissorRects))(self, n, r);
}

static void STDMETHODCALLTYPE Hk_ClOMSetBlendFactor(List* self, const FLOAT f[4]) {
    ClState* s = Cl(self);
    if (!s->inEmu) {
        if (!s->ras.blendSet) FlushIfPending(self, kClOMSetBlendFactor);
        static const float kOnes[4] = {1, 1, 1, 1};
        memcpy(s->ras.blend, f ? f : kOnes, sizeof s->ras.blend);  // NULL means {1,1,1,1}
        s->ras.blendSet = true;
        s->rasCur = -1;
    }
    ORIG(t_clOMSetBlendFactor, self, decltype(&Hk_ClOMSetBlendFactor))(self, f);
}

static void STDMETHODCALLTYPE Hk_ClOMSetStencilRef(List* self, UINT ref) {
    ClState* s = Cl(self);
    if (!s->inEmu) {
        if (!s->ras.stencilSet) FlushIfPending(self, kClOMSetStencilRef);
        s->ras.stencil = ref;
        s->ras.stencilSet = true;
        s->rasCur = -1;
    }
    ORIG(t_clOMSetStencilRef, self, decltype(&Hk_ClOMSetStencilRef))(self, ref);
}

// Sets want where it differs from have (the list's state now). Unknown parts (never set) are left alone; a
// first setting flushed the batch, so an unknown part never follows a known one.
static void ApplyRaster(List* self, const ClState::Raster& want, const ClState::Raster& have) {
    if (want.nvp && (want.nvp != have.nvp || memcmp(want.vp, have.vp, want.nvp * sizeof want.vp[0])))
        ORIG(t_clRSSetViewports, self, void(STDMETHODCALLTYPE*)(List*, UINT, const D3D12_VIEWPORT*))(self, want.nvp, want.vp);
    if (want.nsc && (want.nsc != have.nsc || memcmp(want.sc, have.sc, want.nsc * sizeof want.sc[0])))
        ORIG(t_clRSSetScissorRects, self, decltype(&Hk_ClRSSetScissorRects))(self, want.nsc, want.sc);
    if (want.stencilSet && (!have.stencilSet || want.stencil != have.stencil))
        ORIG(t_clOMSetStencilRef, self, decltype(&Hk_ClOMSetStencilRef))(self, want.stencil);
    if (want.blendSet && (!have.blendSet || memcmp(want.blend, have.blend, sizeof want.blend)))
        ORIG(t_clOMSetBlendFactor, self, decltype(&Hk_ClOMSetBlendFactor))(self, want.blend);
}

// A transition out of a state no draw can use the resource in (copy, resolve, indirect-argument/predication)
// cannot concern the pending draws: they were recorded while the resource was in that state. Such barriers
// go through without flushing. COMMON does flush: a draw may have promoted the resource from it implicitly.
static bool BarrierLeavesBatch(const D3D12_RESOURCE_BARRIER& b) {
    if (b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION) return false;
    constexpr UINT kDrawStates = (UINT)D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | (UINT)D3D12_RESOURCE_STATE_INDEX_BUFFER |
        (UINT)D3D12_RESOURCE_STATE_RENDER_TARGET | (UINT)D3D12_RESOURCE_STATE_UNORDERED_ACCESS |
        (UINT)D3D12_RESOURCE_STATE_DEPTH_WRITE | (UINT)D3D12_RESOURCE_STATE_DEPTH_READ |
        (UINT)D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | (UINT)D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE |
        (UINT)D3D12_RESOURCE_STATE_STREAM_OUT | (UINT)D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE;
    UINT before = (UINT)b.Transition.StateBefore;
    return before != D3D12_RESOURCE_STATE_COMMON && !(before & kDrawStates);
}

static Apart<uint64_t> g_barrierPassed{0};
static std::mutex g_barMu;
static std::unordered_map<uint64_t, uint64_t> g_barFlush;  // (type or before<<32|after) -> batches it flushed

static void STDMETHODCALLTYPE Hk_ClResourceBarrier(List* self, UINT n, const D3D12_RESOURCE_BARRIER* b) {
    ClState* s = Cl(self);
    if (!s->inEmu && b) {
        if (s->npend) {
            UINT i = 0;
            while (i < n && BarrierLeavesBatch(b[i])) i++;
            if (i == n) {
                g_barrierPassed.fetch_add(1, std::memory_order_relaxed);
            } else {
                uint64_t key = b[i].Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION
                    ? ((uint64_t)b[i].Transition.StateBefore << 32) | (uint32_t)b[i].Transition.StateAfter
                    : (0xffffffffull << 32) | (uint32_t)b[i].Type;
                {
                    std::lock_guard<std::mutex> lk(g_barMu);
                    g_barFlush[key]++;
                }
                g_flushBy[kClResourceBarrier].fetch_add(1, std::memory_order_relaxed);
                FlushBatch(self, s);
            }
        }
    }
    ORIG(t_clResourceBarrier, self, decltype(&Hk_ClResourceBarrier))(self, n, b);
}

static void STDMETHODCALLTYPE Hk_ClRSSetViewports(List* self, UINT n, const D3D12_VIEWPORT* v) {
    ClState* s = Cl(self);
    if (!s->inEmu && g_batch.load(std::memory_order_relaxed)) {
        if (!s->ras.nvp) FlushIfPending(self, kClRSSetViewports);
        s->ras.nvp = v ? (std::min)(n, (UINT)D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE) : 0;
        if (s->ras.nvp) memcpy(s->ras.vp, v, s->ras.nvp * sizeof *v);
        s->rasCur = -1;
    }
    if (n && v && !s->inEmu) {
        s->vpW = (UINT)v[0].Width;
        s->vpH = (UINT)v[0].Height;
        if (g_gp.on.load(std::memory_order_relaxed) && g_gp.vpMu.try_lock()) {
            g_gp.vp[((UINT64)s->vpW << 32) | s->vpH]++;
            g_gp.vpMu.unlock();
        }
    }
    ORIG(t_clRSSetViewports, self, decltype(&Hk_ClRSSetViewports))(self, n, v);
}

// --- Mesh batching (meshemu\batch.txt) ------------------------------------------------------------
// Emulating a mesh draw is compute pass -> barrier -> draw, and on Pascal every barrier drains the GPU: ~4000
// drains a frame, each around tiny work. Batched, a list's emulated draws run their compute passes as they
// come, each into its own slice of scratch (no barrier between them), and their draws wait in the list's
// pending batch. Before any command that could observe them (a draw, dispatch, copy, barrier, state change
// other than root arguments / pipeline / IA, Close...) the batch is flushed: one barrier, then every pending
// draw with the root arguments it had, then the game's state again.
// A draw's scratch slice at offset X: indices [X, X + n*idxBytes), vertices [X + idxRegion, ... + n*vtxBytes),
// and the converted CS's DrawIndexed arguments at X + kDrawArgs; slices of one batch must not overlap.

static Apart<uint64_t> g_batches{0}, g_batchedDraws{0};

constexpr UINT64 kTrashOff = kScratchCap + 256;  // TRASH in conv/src/ir.rs

static UINT64 BatchAlloc(ClState* s, EmuPso* e, UINT ng) {
    using Span = ClState::Span;
    UINT64 ib = (UINT64)ng * e->idxBytes, vb = (UINT64)ng * e->vtxBytes;
    UINT64 X = (s->bCursor + 255) & ~255ull;
    if (X > g_batchArena) return ~0ull;
    // Idle threads store 12 bytes at TRASH; a group past maxGroups (never, chunks fit) would put its whole
    // output there.
    UINT64 tb = (std::max)((UINT64)(std::max)(e->idxBytes, e->vtxBytes), (UINT64)16);
    Span I = {X, X + ib, true}, V = {X + e->idxRegion, X + e->idxRegion + vb, true},
         A = {X + kDrawArgs, X + kDrawArgs + 32, false}, T = {X + kTrashOff, X + kTrashOff + tb, false};
    if (V.hi > kScratchCap + g_batchArena || T.hi > kScratchCap + g_batchArena + kScratchTrash) return ~0ull;
    auto hit = [](const Span& a, const Span& b) { return a.lo < b.hi && b.lo < a.hi; };
    for (const Span& sp : s->spans) {
        if (hit(I, sp) || hit(V, sp)) return ~0ull;               // live data meets nothing
        if (sp.live && (hit(A, sp) || hit(T, sp))) return ~0ull;  // junk never lands on live data
    }
    s->spans.push_back(I);
    s->spans.push_back(V);
    s->spans.push_back(A);
    s->spans.push_back(T);
    s->bCursor = X + (std::max)((std::max)(ib, vb), (UINT64)256);
    return X;
}

// Root arguments and the words of the root constants among them.
struct ArgsView {
    const RootArg* args;
    UINT n;
    const UINT* words;
};
static ArgsView ViewOf(const BindState& b) { return {b.args, b.n, b.words}; }
static ArgsView ViewOf(const ClState::PendingDraw& d) { return {d.args.data(), (UINT)d.args.size(), d.words.data()}; }

static bool RootArgEq(const ArgsView& a, const ArgsView& b, UINT i) {
    const RootArg &x = a.args[i], &y = b.args[i];
    return x.kind == y.kind && x.value == y.value &&
           (x.kind != RootArg::Consts || (x.n == y.n && !memcmp(a.words + x.at, b.words + y.at, x.n * sizeof(UINT))));
}

// Graphics root arguments; only those that differ from prev when it is given.
static void ApplyGfxArgs(List* self, const ArgsView& all, const ArgsView* prev) {
    for (UINT i = 0; i < all.n; i++) {
        const RootArg& a = all.args[i];
        if (prev && i < prev->n && RootArgEq(all, *prev, i)) continue;
        switch (a.kind) {
        case RootArg::Table:
            ((decltype(&Hk_GSetTable))ClOrig(t_clSetRoot[1], 31 + (1), self))(self, i, D3D12_GPU_DESCRIPTOR_HANDLE{a.value});
            break;
        case RootArg::Consts:
            if (a.n)
                ((decltype(&Hk_GSetCN))ClOrig(t_clSetRoot[5], 31 + (5), self))(self, i, a.n, all.words + a.at, 0);
            break;
        case RootArg::Cbv: ((decltype(&Hk_GSetCbv))ClOrig(t_clSetRoot[7], 31 + (7), self))(self, i, a.value); break;
        case RootArg::Srv: ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, i, a.value); break;
        case RootArg::Uav: ((decltype(&Hk_GSetUav))ClOrig(t_clSetRoot[11], 31 + (11), self))(self, i, a.value); break;
        default: break;
        }
    }
}

static void FlushBatch(List* self, ClState* s) {
    if (!s->npend) return;
    bool prev = s->inEmu;
    s->inEmu = true;
    using DrawIdxFn = void(STDMETHODCALLTYPE*)(List*, UINT, UINT, UINT, INT, UINT);
    if (s->scratchState != kScratchRead) {
        D3D12_RESOURCE_BARRIER b = Transition(g_emu.scratch, s->scratchState, kScratchRead);
        s->scratchState = kScratchRead;
        Barriers(self, 1, &b);
    }
    UINT gp = GpBegin(self, s, g_gp.lblBatch, kGpMesh, true);
    ID3D12RootSignature* curRs = nullptr;
    ID3D12PipelineState* curPso = nullptr;
    ArgsView cur = {};
    bool haveCur = false;
    const ClState::Raster* applied = &s->ras;  // the game's latest calls went through
    CL_ORIG(t_clIASetPrimitiveTopology, Hk_ClIASetPrimitiveTopology)(self, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    for (UINT k = 0; k < s->npend; k++) {
        ClState::PendingDraw& d = s->pend[k];
        EmuPso* e = d.e;
        if (d.ras >= 0 && d.ras < (int)s->rasHist.size()) {
            ApplyRaster(self, s->rasHist[d.ras], *applied);
            applied = &s->rasHist[d.ras];
        }
        if (e->gfx != curPso) {
            SetPso(self, e->gfx);
            curPso = e->gfx;
        }
        if (d.rs != curRs) {
            CL_ORIG(t_clSetGraphicsRootSignature, Hk_ClSetGraphicsRootSignature)(self, d.rs);
            curRs = d.rs;
            haveCur = false;
        }
        const ArgsView own = ViewOf(d);
        ApplyGfxArgs(self, own, haveCur ? &cur : nullptr);
        cur = own;
        haveCur = true;
        UINT ng = d.n[0] * d.n[1] * d.n[2];
        D3D12_INDEX_BUFFER_VIEW ibv = {g_emu.scratchVA + d.base, ng * e->idxBytes, DXGI_FORMAT_R32_UINT};
        CL_ORIG(t_clIASetIndexBuffer, Hk_ClIASetIndexBuffer)(self, &ibv);
        ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, e->emuSrv, g_emu.scratchVA + d.base);
        ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, e->emuArgs, d.dimsVA);
        ((decltype(&Hk_GSetCN))ClOrig(t_clSetRoot[5], 31 + (5), self))(self, e->emuOff, kEmuOffDwords, d.o, 0);
        ((DrawIdxFn)ClVt(self, kClDrawIndexedInstanced))(self, ng * e->maxPrims * 3, 1, 0, 0, 0);
    }
    GpEnd(self, gp);
    // The game's own state again.
    ApplyRaster(self, s->ras, *applied);
    s->rasHist.clear();
    s->rasCur = -1;
    SetPso(self, s->pso);
    s->cornerBound = nullptr;
    if (s->gfx.rs) {
        CL_ORIG(t_clSetGraphicsRootSignature, Hk_ClSetGraphicsRootSignature)(self, s->gfx.rs);
        ApplyGfxArgs(self, ViewOf(s->gfx), nullptr);
    }
    CL_ORIG(t_clIASetIndexBuffer, Hk_ClIASetIndexBuffer)(self, s->hasIb ? &s->ib : nullptr);
    if (s->topo != D3D_PRIMITIVE_TOPOLOGY_UNDEFINED) {
        CL_ORIG(t_clIASetPrimitiveTopology, Hk_ClIASetPrimitiveTopology)(self, s->topo);
        s->cornerTopo = false;
    } else {
        s->cornerTopo = true;  // FlushBatch left a triangle list
    }
    uint64_t nb = g_batches.fetch_add(1) + 1;
    uint64_t nd = g_batchedDraws.fetch_add(s->npend) + s->npend;
    s->npend = 0;
    s->spans.clear();
    s->bCursor = 0;
    s->inEmu = prev;
    if ((nb & 0x3fff) == 0) {
        std::pair<uint64_t, int> top[kFlushReasons];
        for (int i = 0; i < kFlushReasons; i++) top[i] = {g_flushBy[i].load(), i};
        std::sort(top, top + kFlushReasons, [](auto& a, auto& b) { return a.first > b.first; });
        Log("mesh batching: %llu batches, %.1f draws each; flushed most by slot %d (%llu), %d (%llu), %d (%llu), %d (%llu)",
            (unsigned long long)nb, (double)nd / nb, top[0].second, (unsigned long long)top[0].first, top[1].second,
            (unsigned long long)top[1].first, top[2].second, (unsigned long long)top[2].first, top[3].second,
            (unsigned long long)top[3].first);
        std::vector<std::pair<uint64_t, uint64_t>> bars;
        {
            std::lock_guard<std::mutex> lk(g_barMu);
            bars.assign(g_barFlush.begin(), g_barFlush.end());
        }
        std::sort(bars.begin(), bars.end(), [](auto& a, auto& b) { return a.second > b.second; });
        std::string txt;
        for (size_t i = 0; i < bars.size() && i < 6; i++) {
            char buf[80];
            if ((bars[i].first >> 32) == 0xffffffffull)
                snprintf(buf, sizeof buf, "%s type %u: %llu", i ? "," : "", (unsigned)bars[i].first,
                         (unsigned long long)bars[i].second);
            else
                snprintf(buf, sizeof buf, "%s 0x%x->0x%x: %llu", i ? "," : "", (unsigned)(bars[i].first >> 32),
                         (unsigned)bars[i].first, (unsigned long long)bars[i].second);
            txt += buf;
        }
        Log("mesh batching: barriers let through %llu; flushing ones by state:%s",
            (unsigned long long)g_barrierPassed.load(), txt.c_str());
    }
}

// genhooks.S: every other command-list method flushes the batch first.
extern "C" void* GenHookTable[96];
extern "C" void* FlushAndOrig(List* self, int slot) {
    ClState* s = Cl(self);
    if (!s->inEmu) {
        if (s->npend) {
            if (slot >= 0 && slot < kFlushReasons) g_flushBy[slot].fetch_add(1, std::memory_order_relaxed);
            FlushBatch(self, s);
        }
        if (slot == kClOMSetFrontAndBackStencilRef) {  // a reference for each face: the one kept here is not in force
            s->ras.stencilSet = false;
            s->rasCur = -1;
        }
    }
    return ClOrig(t_gen[slot], slot, self);
}

static void STDMETHODCALLTYPE Hk_ClEndQuery(List* self, ID3D12QueryHeap* h, D3D12_QUERY_TYPE type, UINT idx) {
    if (type != D3D12_QUERY_TYPE_TIMESTAMP) FlushIfPending(self, kClEndQuery);  // occlusion etc. must see the draws
    ORIG(t_clEndQuery, self, decltype(&Hk_ClEndQuery))(self, h, type, idx);
}

// One direct DispatchMesh, batched: its compute passes now, its draws when the batch is flushed.
static void BatchedDispatchMesh(List* self, ClState* s, EmuPso* e, UINT x, UINT y, UINT z, UINT cx, UINT cy, UINT cz) {
    using DispatchFn = void(STDMETHODCALLTYPE*)(List*, UINT, UINT, UINT);
    s->inEmu = true;
    for (UINT oz = 0; oz < z; oz += cz)
        for (UINT oy = 0; oy < y; oy += cy)
            for (UINT ox = 0; ox < x; ox += cx) {
                UINT n[3] = {(std::min)(cx, x - ox), (std::min)(cy, y - oy), (std::min)(cz, z - oz)};
                UINT o[3] = {ox, oy, oz};
                UINT ng = n[0] * n[1] * n[2];
                if (s->npend >= g_batchMax) {
                    g_flushBy[kFlushFull].fetch_add(1, std::memory_order_relaxed);
                    FlushBatch(self, s);
                }
                UINT64 X = BatchAlloc(s, e, ng);
                if (X == ~0ull) {
                    g_flushBy[kFlushRoom].fetch_add(1, std::memory_order_relaxed);
                    FlushBatch(self, s);
                    X = BatchAlloc(s, e, ng);  // an empty batch always has room (slice at 0, ng <= maxGroups)
                    if (X == ~0ull) continue;
                }
                UINT slot = g_emu.uploadHead.fetch_add(1) % kUploadSlots;
                UINT* dims = g_emu.uploadPtr + slot * 4;
                dims[0] = n[0];
                dims[1] = n[1];
                dims[2] = n[2];
                D3D12_GPU_VIRTUAL_ADDRESS dimsVA = g_emu.upload->GetGPUVirtualAddress() + slot * 16;
                if (s->scratchState != D3D12_RESOURCE_STATE_UNORDERED_ACCESS) {
                    D3D12_RESOURCE_BARRIER b = Transition(g_emu.scratch, s->scratchState, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    s->scratchState = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                    Barriers(self, 1, &b);
                }
                SetPso(self, e->cs);
                BindAsCompute(self, e->computeRs, s->gfx);
                ((decltype(&Hk_CSetUav))ClOrig(t_clSetRoot[10], 31 + (10), self))(self, e->emuUav, g_emu.scratchVA + X);
                ((decltype(&Hk_CSetSrv))ClOrig(t_clSetRoot[8], 31 + (8), self))(self, e->emuArgs, dimsVA);
                ((decltype(&Hk_CSetCN))ClOrig(t_clSetRoot[4], 31 + (4), self))(self, e->emuOff, kEmuOffDwords, o, 0);
                ((DispatchFn)ClVt(self, kClDispatch))(self, n[0], n[1], n[2]);
                if (s->pend.size() <= s->npend) s->pend.emplace_back();
                ClState::PendingDraw& d = s->pend[s->npend++];
                d.e = e;
                d.base = X;
                memcpy(d.n, n, sizeof n);
                memcpy(d.o, o, sizeof o);
                d.dimsVA = dimsVA;
                d.rs = s->gfx.rs;
                d.args.assign(s->gfx.args, s->gfx.args + s->gfx.n);
                d.words.assign(s->gfx.words, s->gfx.words + s->gfx.used);
                if (s->rasCur < 0) {
                    s->rasHist.push_back(s->ras);
                    s->rasCur = (int)s->rasHist.size() - 1;
                }
                d.ras = s->rasCur;
            }
    // The compute passes changed the pipeline and the compute bindings; the graphics state is untouched.
    SetPso(self, s->pso);
    s->cornerBound = nullptr;
    if (s->cmp.rs) BindAsCompute(self, s->cmp.rs, s->cmp);
    s->inEmu = false;
}

static void STDMETHODCALLTYPE Hk_ClDispatchMesh(List* self, UINT x, UINT y, UINT z) {
    ClState* s = Cl(self);
    if (s->skip) { g_gp.skipped++; return; }
    if (ShadowSkip(s)) return;
    EmuPso* e = CurEmu(s);
    if (e && y == 1 && z == 1 && !g_cornerNoDirect.load(std::memory_order_relaxed) && !CornerFiltered(e, false) &&
        CornerReady(e)) {
        // One step: three vertices a primitive slot, one instance a group (the game's dispatches are x only).
        if (!x) return;
        FlushIfPending(self, 59);
        if (!CornerBind(self, s, e)) {
            g_cornerSkipped.fetch_add(1, std::memory_order_relaxed);
            return;
        }
        CornerCount(g_cornerDirect);
        ClsCount(e, 0, s->draws);
        using DrawFn = void(STDMETHODCALLTYPE*)(List*, UINT, UINT, UINT, UINT);
        UINT gp = GpBegin(self, s, s->label, kGpMesh);
        s->inEmu = true;
        if (g_cornerSync.load(std::memory_order_relaxed) >= 2) {
            D3D12_RESOURCE_BARRIER wait = UavBarrier(nullptr);
            Barriers(self, 1, &wait);
        }
        ((DrawFn)ClVt(self, kClDrawInstanced))(self, e->cornerVerts, x, 0, 0);
        s->inEmu = false;
        GpEnd(self, gp);
        return;
    }
    if (!EmuReady(self, s, e)) {
        if ((g_skippedDispatchMesh.fetch_add(1) & 0xffff) == 0)
            Log("DispatchMesh skipped (%s pipeline), total %llu", e ? "null" : "unknown",
                (unsigned long long)g_skippedDispatchMesh.load());
        return;
    }
    UINT64 groups = (UINT64)x * y * z;
    if (!groups) return;
    g_emulatedDirect.fetch_add(1);
    ClsCount(e, 2, s->draws);

    // A dispatch larger than scratch holds (maxGroups) is split into chunks of whole xy slices, x rows or x
    // runs, each its own cs + draw with chunk-local group ids; the group offset constants (ABI v10) give the
    // game's code its original SV_GroupID.
    UINT64 mg = e->maxGroups;
    UINT cx = x, cy = y, cz = z;
    if (groups > mg) {
        if ((UINT64)x * y <= mg) cz = (UINT)(mg / ((UINT64)x * y));
        else if (x <= mg) cy = (UINT)(mg / x), cz = 1;
        else cx = (UINT)mg, cy = cz = 1;
        LOG_N(50, "DispatchMesh %ux%ux%u exceeds scratch (%u groups): split into %llu chunks of %ux%ux%u", x, y, z,
              e->maxGroups, (unsigned long long)((x + cx - 1) / cx) * ((y + cy - 1) / cy) * ((z + cz - 1) / cz),
              cx, cy, cz);
    }
    if (g_batch.load(std::memory_order_relaxed)) {
        BatchedDispatchMesh(self, s, e, x, y, z, cx, cy, cz);
        return;
    }
    using DispatchFn = void(STDMETHODCALLTYPE*)(List*, UINT, UINT, UINT);
    using DrawIdxFn = void(STDMETHODCALLTYPE*)(List*, UINT, UINT, UINT, INT, UINT);
    UINT gpSlot = GpBegin(self, s, s->label, kGpMesh);
    s->inEmu = true;
    for (UINT oz = 0; oz < z; oz += cz)
        for (UINT oy = 0; oy < y; oy += cy)
            for (UINT ox = 0; ox < x; ox += cx) {
                UINT n[3] = {(std::min)(cx, x - ox), (std::min)(cy, y - oy), (std::min)(cz, z - oz)};
                UINT o[3] = {ox, oy, oz};
                UINT slot = g_emu.uploadHead.fetch_add(1) % kUploadSlots;
                UINT* dims = g_emu.uploadPtr + slot * 4;
                dims[0] = n[0];
                dims[1] = n[1];
                dims[2] = n[2];
                D3D12_GPU_VIRTUAL_ADDRESS dimsVA = g_emu.upload->GetGPUVirtualAddress() + slot * 16;

                UINT64 prof = ProfBegin(self);
                ToStates(self, s, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                SetPso(self, e->cs);
                BindAsCompute(self, e->computeRs, s->gfx);
                ((decltype(&Hk_CSetUav))ClOrig(t_clSetRoot[10], 31 + (10), self))(self, e->emuUav, g_emu.scratchVA);
                ((decltype(&Hk_CSetSrv))ClOrig(t_clSetRoot[8], 31 + (8), self))(self, e->emuArgs, dimsVA);
                ((decltype(&Hk_CSetCN))ClOrig(t_clSetRoot[4], 31 + (4), self))(self, e->emuOff, kEmuOffDwords, o, 0);
                ((DispatchFn)ClVt(self, kClDispatch))(self, n[0], n[1], n[2]);
                ProfMark(self, prof, 1);

                ToStates(self, s, kScratchRead);
                SetPso(self, e->gfx);
                CL_ORIG(t_clIASetPrimitiveTopology, Hk_ClIASetPrimitiveTopology)(self, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                D3D12_INDEX_BUFFER_VIEW ibv = {g_emu.scratchVA, e->idxRegion, DXGI_FORMAT_R32_UINT};
                CL_ORIG(t_clIASetIndexBuffer, Hk_ClIASetIndexBuffer)(self, &ibv);
                ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, e->emuSrv, g_emu.scratchVA);
                // ABI v7: a mesh shader run as the VS reads the dispatch size to split SV_VertexID into group
                // coordinates (chunk-local; v10 adds the offset).
                ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, e->emuArgs, dimsVA);
                ((decltype(&Hk_GSetCN))ClOrig(t_clSetRoot[5], 31 + (5), self))(self, e->emuOff, kEmuOffDwords, o, 0);
                UINT draw = n[0] * n[1] * n[2] * e->maxPrims * 3;
                ((DrawIdxFn)ClVt(self, kClDrawIndexedInstanced))(self, draw, 1, 0, 0, 0);
                ProfMark(self, prof, 2);
            }
    RestoreAfterEmu(self, s);
    s->inEmu = false;
    GpEnd(self, gpSlot);
}

// ExecuteIndirect(DISPATCH_MESH) without a count buffer: each command is
//   [scratch -> UAV]  cs via ExecuteIndirect({DISPATCH}) on the game's own argument record
//   [scratch -> read] ExecuteIndirect(DRAW_INDEXED) from the arguments the cs wrote; the game's record is the
//                     count buffer, so a command with x == 0 (no groups, nothing written) draws nothing.
// The group count is only known on the GPU, so a pipeline whose scratch holds fewer than kIndirectGroups of its
// groups draws the record in windows (ABI v12): the same record each time, with the window's first group in the
// offset constants (top bit of x set). Groups outside a window end at once, and the arguments the cs writes are for
// the window alone, so windows past the record's end draw nothing. Four of the title's pipelines need it (colour
// passes with 176 to 248 bytes a vertex: 2016 to 2788 groups in 64 MB). kIndirectGroups is what the widest of them
// held in 256 MB.
constexpr UINT kIndirectGroups = 8064, kMaxWindows = 256;
static void EmulateIndirect(List* self, ClState* s, EmuPso* e, UINT argStride, UINT maxCount, ID3D12Resource* args,
                            UINT64 argsOff) {
    auto ei = ORIG(t_clExecuteIndirect, self, decltype(&Hk_ClExecuteIndirect));
    D3D12_GPU_VIRTUAL_ADDRESS argsVA = args->GetGPUVirtualAddress() + argsOff;
    const UINT mg = e->maxGroups, windows = (std::min)(kMaxWindows, (kIndirectGroups + mg - 1) / mg);
    for (UINT n = 0; n < maxCount * windows; n++) {
        const UINT k = n / windows, w = n % windows;
        const UINT o[kEmuOffDwords] = {w ? 0x80000000u | w * mg : 0};
        g_emulatedIndirect.fetch_add(1);
        UINT64 off = argsOff + (UINT64)k * argStride;
        UINT64 prof = ProfBegin(self);
        ToStates(self, s, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        SetPso(self, e->cs);
        BindAsCompute(self, e->computeRs, s->gfx);
        ((decltype(&Hk_CSetUav))ClOrig(t_clSetRoot[10], 31 + (10), self))(self, e->emuUav, g_emu.scratchVA);
        ((decltype(&Hk_CSetSrv))ClOrig(t_clSetRoot[8], 31 + (8), self))(self, e->emuArgs, argsVA + (UINT64)k * argStride);
        ((decltype(&Hk_CSetCN))ClOrig(t_clSetRoot[4], 31 + (4), self))(self, e->emuOff, kEmuOffDwords, o, 0);
        ei(self, g_emu.dispatchSig, 1, args, off, nullptr, 0);
        ProfMark(self, prof, 1);

        ToStates(self, s, kScratchRead);
        SampleDrawSize(self, e);
        SetPso(self, e->gfx);
        CL_ORIG(t_clIASetPrimitiveTopology, Hk_ClIASetPrimitiveTopology)(self, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        D3D12_INDEX_BUFFER_VIEW ibv = {g_emu.scratchVA, e->idxRegion, DXGI_FORMAT_R32_UINT};
        CL_ORIG(t_clIASetIndexBuffer, Hk_ClIASetIndexBuffer)(self, &ibv);
        ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, e->emuSrv, g_emu.scratchVA);
        ((decltype(&Hk_GSetSrv))ClOrig(t_clSetRoot[9], 31 + (9), self))(self, e->emuArgs, argsVA + (UINT64)k * argStride);
        ((decltype(&Hk_GSetCN))ClOrig(t_clSetRoot[5], 31 + (5), self))(self, e->emuOff, kEmuOffDwords, o, 0);
        ei(self, g_emu.drawIndexedSig, 1, g_emu.scratch, kDrawArgs, args, off);
        ProfMark(self, prof, 2);
    }
    RestoreAfterEmu(self, s);
}

static void STDMETHODCALLTYPE Hk_ClExecuteIndirect(List* self, ID3D12CommandSignature* sig, UINT maxCount,
                                                   ID3D12Resource* args, UINT64 argsOff, ID3D12Resource* count,
                                                   UINT64 countOff) {
    ClState* s = Cl(self);
    const uint32_t sigVer = g_sigVer.load(std::memory_order_acquire);
    if (s->sig != sig || s->sigVer != sigVer) {
        std::shared_lock<std::shared_mutex> lk(g_sigMu);
        auto it = g_meshSigs.find(sig);
        s->sigMesh = it != g_meshSigs.end();
        s->sigStride = s->sigMesh ? it->second : 0;
        s->sig = sig;
        s->sigVer = sigVer;
    }
    const bool mesh = s->sigMesh;
    const UINT stride = s->sigStride;
    FlushIfPending(self, mesh ? kFlushMeshIndirect : 59);
    if (!mesh) {
        auto orig = ORIG(t_clExecuteIndirect, self, decltype(&Hk_ClExecuteIndirect));
        if (s->inEmu) return orig(self, sig, maxCount, args, argsOff, count, countOff);
        if (s->skip) { g_gp.skipped++; return; }
        if (ShadowSkip(s)) return;
        if (g_corner.load(std::memory_order_relaxed)) {
            if (EmuPso* e = CurEmu(s)) {
                // A draw signature with a mesh pipeline bound is the emulator's corner draw (Meshemu_Corner): its
                // records are {vertices, groups, 0, 0}, or an indexed draw's with its own index buffer
                // (Meshemu_Indexed). Nothing else draws with a mesh pipeline.
                if (!CornerReady(e) || !CornerBind(self, s, e)) {
                    g_cornerSkipped.fetch_add(1, std::memory_order_relaxed);
                    return;
                }
                CornerDrawn(s);
                ClsCount(e, 1, s->draws);
                if (g_cornerSync.load(std::memory_order_relaxed) >= 1) {
                    D3D12_RESOURCE_BARRIER wait = UavBarrier(nullptr);
                    s->inEmu = true;
                    Barriers(self, 1, &wait);
                    s->inEmu = false;
                }
                UINT g = GpBegin(self, s, s->label, kGpMesh);
                orig(self, sig, maxCount, args, argsOff, count, countOff);
                GpEnd(self, g);
                return;
            }
        }
        GpNoteDraw(s);
        UINT g = GpBegin(self, s, s->label, kGpIndirect);
        orig(self, sig, maxCount, args, argsOff, count, countOff);
        GpEnd(self, g);
        return;
    }
    if (s->skip) { g_gp.skipped++; return; }
    if (ShadowSkip(s)) return;
    EmuPso* e = CurEmu(s);
    if (count) LOG_N(10, "ExecuteIndirect(DispatchMesh) with a count buffer is not supported; skipped");
    if (stride && maxCount && maxCount <= 64 && !count && EmuReady(self, s, e)) {
        LOG_N(30, "ExecuteIndirect(DispatchMesh) emulated: ms=%s maxCount=%u", e->ms.c_str(), maxCount);
        UINT gpSlot = GpBegin(self, s, s->label, kGpMesh);
        ClsCount(e, 3, s->draws);
        s->inEmu = true;
        EmulateIndirect(self, s, e, stride, maxCount, args, argsOff);
        s->inEmu = false;
        GpEnd(self, gpSlot);
        if ((g_emulatedIndirect.load() & 0x3fff) == 0)
            Log("emulated ExecuteIndirect: %llu, skipped: %llu", (unsigned long long)g_emulatedIndirect.load(),
                (unsigned long long)g_skippedIndirect.load());
        return;
    }
    if ((g_skippedIndirect.fetch_add(1) & 0xfff) == 0)
        Log("ExecuteIndirect(DispatchMesh) skipped (%s), total %llu", !e ? "unknown pipeline" : !e->ready ? "null pipeline" : "other",
            (unsigned long long)g_skippedIndirect.load());
}

static void HookCommandList(void* obj) {
    ID3D12GraphicsCommandList6* l = nullptr;
    if (FAILED(((IUnknown*)obj)->QueryInterface(IID_PPV_ARGS(&l)))) return;
    void** vt = *(void***)l;
    Origs own;
    const bool fixed = InModule(vt);
    auto hook = [&](SlotTab& t, int slot, void* fn) {
        void* was = vt[slot];
        HookSlot(t, l, slot, fn, fixed);
        // Not what a shared vtable holds now: that may be somebody else's hook, which calls ours.
        own.fn[slot] = !fixed && was != fn ? was : OrigFor(t, l);
    };
    hook(t_clReset, kClReset, (void*)&Hk_ClReset);
    hook(t_clClose, kClClose, (void*)&Hk_ClClose);
    hook(t_clClearState, kClClearState, (void*)&Hk_ClClearState);
    hook(t_clSetPipelineState, kClSetPipelineState, (void*)&Hk_ClSetPipelineState);
    hook(t_clSetComputeRootSignature, kClSetComputeRootSignature, (void*)&Hk_ClSetComputeRootSignature);
    hook(t_clSetGraphicsRootSignature, kClSetGraphicsRootSignature, (void*)&Hk_ClSetGraphicsRootSignature);
    void* setters[12] = {(void*)&Hk_CSetTable, (void*)&Hk_GSetTable, (void*)&Hk_CSetC1, (void*)&Hk_GSetC1,
                         (void*)&Hk_CSetCN,    (void*)&Hk_GSetCN,    (void*)&Hk_CSetCbv, (void*)&Hk_GSetCbv,
                         (void*)&Hk_CSetSrv,   (void*)&Hk_GSetSrv,   (void*)&Hk_CSetUav, (void*)&Hk_GSetUav};
    for (int i = 0; i < 12; i++) hook(t_clSetRoot[i], 31 + i, setters[i]);
    hook(t_clIASetPrimitiveTopology, kClIASetPrimitiveTopology, (void*)&Hk_ClIASetPrimitiveTopology);
    hook(t_clIASetIndexBuffer, kClIASetIndexBuffer, (void*)&Hk_ClIASetIndexBuffer);
    hook(t_clExecuteIndirect, kClExecuteIndirect, (void*)&Hk_ClExecuteIndirect);
    hook(t_clDispatchMesh, kClDispatchMesh, (void*)&Hk_ClDispatchMesh);
    if (g_batch.load()) {
        // Every method that is not a root argument, pipeline, IA or DispatchMesh call (those are hooked above
        // and batch-aware) flushes the pending draws first. Markers (56-58) are left alone.
        static const int kGen[] = {18, 19, 27, 28, 44, 45, 46, 47, 48, 49, 50, 51, 52, 54, 55,
                                   60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78};
        int maxSlot = 80;  // ID3D12GraphicsCommandList6
        IUnknown* q = nullptr;
        if (SUCCEEDED(l->QueryInterface(__uuidof(ID3D12GraphicsCommandList10), (void**)&q))) maxSlot = 86;
        else if (SUCCEEDED(l->QueryInterface(__uuidof(ID3D12GraphicsCommandList9), (void**)&q))) maxSlot = 84;
        else if (SUCCEEDED(l->QueryInterface(__uuidof(ID3D12GraphicsCommandList8), (void**)&q))) maxSlot = 82;
        else if (SUCCEEDED(l->QueryInterface(__uuidof(ID3D12GraphicsCommandList7), (void**)&q))) maxSlot = 81;
        if (q) q->Release();
        for (int k : kGen) hook(t_gen[k], k, GenHookTable[k]);
        for (int k = 80; k < maxSlot; k++) hook(t_gen[k], k, GenHookTable[k]);
        hook(t_clEndQuery, kClEndQuery, (void*)&Hk_ClEndQuery);
        hook(t_clRSSetScissorRects, kClRSSetScissorRects, (void*)&Hk_ClRSSetScissorRects);
        hook(t_clOMSetBlendFactor, kClOMSetBlendFactor, (void*)&Hk_ClOMSetBlendFactor);
        hook(t_clOMSetStencilRef, kClOMSetStencilRef, (void*)&Hk_ClOMSetStencilRef);
        hook(t_clResourceBarrier, kClResourceBarrier, (void*)&Hk_ClResourceBarrier);
        LOG_N(1, "mesh batching: command-list hooks installed (%d vtable slots)", maxSlot);
    }
    if (g_gpWanted.load() || g_skipOn.load() || g_batch.load()) {
        GpInit(l);
        hook(t_clDrawInstanced, kClDrawInstanced, (void*)&Hk_ClDrawInstanced);
        hook(t_clDrawIndexedInstanced, kClDrawIndexedInstanced, (void*)&Hk_ClDrawIndexedInstanced);
        hook(t_clDispatch, kClDispatch, (void*)&Hk_ClDispatch);
        hook(t_clCopyBufferRegion, kClCopyBufferRegion, (void*)&Hk_ClCopyBufferRegion);
        hook(t_clCopyTextureRegion, kClCopyTextureRegion, (void*)&Hk_ClCopyTextureRegion);
        hook(t_clCopyResource, kClCopyResource, (void*)&Hk_ClCopyResource);
        hook(t_clRSSetViewports, kClRSSetViewports, (void*)&Hk_ClRSSetViewports);
    }
    // Every slot whose hook asks for its original is in the row: the hooks ask by the tables above and no others.
    const Origs* row = KeepOrigs(own);
    Cl(l)->orig = row;
    Cl(obj)->orig = row;
    l->Release();
}

// A list the hooks do not go into, at an address one of theirs may have had.
static void ForgetCommandList(void* obj) {
    std::shared_lock<std::shared_mutex> lk(g_clMu);
    auto it = g_cl.find(obj);
    if (it != g_cl.end()) it->second->orig = nullptr;
}

static HRESULT STDMETHODCALLTYPE Hk_CreateCommandList(ID3D12Device* self, UINT node, D3D12_COMMAND_LIST_TYPE type,
                                                      ID3D12CommandAllocator* alloc, ID3D12PipelineState* pso,
                                                      REFIID riid, void** out) {
    HRESULT hr = ORIG(t_devCreateCommandList, self, decltype(&Hk_CreateCommandList))(self, node, type, alloc, pso, riid, out);
    if (SUCCEEDED(hr) && out && *out && type != D3D12_COMMAND_LIST_TYPE_COPY) {
        HookCommandList(*out);
        ClState* s = Cl(*out);
        s->reset(pso);
        s->scratchState = kScratchRead;
        s->gpClear();
        NotePso(s, pso);
    } else if (SUCCEEDED(hr) && out && *out) {
        ForgetCommandList(*out);
    }
    return hr;
}

static HRESULT STDMETHODCALLTYPE Hk_CreateCommandList1(ID3D12Device4* self, UINT node, D3D12_COMMAND_LIST_TYPE type,
                                                       D3D12_COMMAND_LIST_FLAGS flags, REFIID riid, void** out) {
    HRESULT hr = ORIG(t_devCreateCommandList1, self, decltype(&Hk_CreateCommandList1))(self, node, type, flags, riid, out);
    if (SUCCEEDED(hr) && out && *out && type != D3D12_COMMAND_LIST_TYPE_COPY) {
        HookCommandList(*out);
        Cl(*out)->gpClear();
    } else if (SUCCEEDED(hr) && out && *out) {
        ForgetCommandList(*out);
    }
    return hr;
}

// Set once a feature level 12_2 device request had to be served at 12_1 (no DX12 Ultimate hardware).
static std::atomic<bool> g_spoof122{false};

// Report what the game needs to pick its mesh shader path: mesh shader tier 1 (emulated) and, on 12_1
// hardware, feature level 12_2. This replaces patching ff7rebirth_.exe.
static HRESULT STDMETHODCALLTYPE Hk_CheckFeatureSupport(ID3D12Device* self, D3D12_FEATURE f, void* data, UINT size) {
    HRESULT hr = ORIG(t_devCheckFeatureSupport, self, decltype(&Hk_CheckFeatureSupport))(self, f, data, size);
    if (f == D3D12_FEATURE_D3D12_OPTIONS7 && SUCCEEDED(hr) && size >= sizeof(D3D12_FEATURE_DATA_D3D12_OPTIONS7)) {
        auto o7 = (D3D12_FEATURE_DATA_D3D12_OPTIONS7*)data;
        if (o7->MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED) {
            o7->MeshShaderTier = D3D12_MESH_SHADER_TIER_1;
            LOG_N(5, "CheckFeatureSupport(OPTIONS7): reporting MeshShaderTier 1 (emulated)");
        }
    }
    if (f == D3D12_FEATURE_FEATURE_LEVELS && g_spoof122 && size >= sizeof(D3D12_FEATURE_DATA_FEATURE_LEVELS)) {
        auto fl = (D3D12_FEATURE_DATA_FEATURE_LEVELS*)data;
        D3D_FEATURE_LEVEL best = SUCCEEDED(hr) ? fl->MaxSupportedFeatureLevel : (D3D_FEATURE_LEVEL)0;
        for (UINT i = 0; i < fl->NumFeatureLevels; i++)
            if (fl->pFeatureLevelsRequested[i] == D3D_FEATURE_LEVEL_12_2 && best < D3D_FEATURE_LEVEL_12_2)
                best = D3D_FEATURE_LEVEL_12_2;
        if (best == D3D_FEATURE_LEVEL_12_2) {
            fl->MaxSupportedFeatureLevel = best;
            LOG_N(5, "CheckFeatureSupport(FEATURE_LEVELS): reporting 12_2 (was %08x)", hr);
            hr = S_OK;
        }
    }
    return hr;
}

static void HookDevice(void* obj) {
    ID3D12Device4* d = nullptr;
    if (FAILED(((IUnknown*)obj)->QueryInterface(IID_PPV_ARGS(&d)))) {
        Log("device does not implement ID3D12Device4; not hooking");
        return;
    }
    HookSlot(t_devCreateCommandList, d, kDevCreateCommandList, (void*)&Hk_CreateCommandList);
    HookSlot(t_devCreateCommandList1, d, kDevCreateCommandList1, (void*)&Hk_CreateCommandList1);
    HookSlot(t_devCheckFeatureSupport, d, kDevCheckFeatureSupport, (void*)&Hk_CheckFeatureSupport);
    HookSlot(t_devCreateRootSignature, d, kDevCreateRootSignature, (void*)&Hk_CreateRootSignature);
    HookSlot(t_devCreateCommandSignature, d, kDevCreateCommandSignature, (void*)&Hk_CreateCommandSignature);
    HookSlot(t_devCreatePipelineLibrary, d, kDevCreatePipelineLibrary, (void*)&Hk_CreatePipelineLibrary);
    HookSlot(t_devCreatePipelineState, d, kDevCreatePipelineState, (void*)&Hk_CreatePipelineState);
    HookSlot(t_devCreateGraphicsPipelineState, d, kDevCreateGraphicsPipelineState, (void*)&Hk_CreateGraphicsPipelineState);
    HookSlot(t_devCreateComputePipelineState, d, kDevCreateComputePipelineState, (void*)&Hk_CreateComputePipelineState);

    // What the GPU lacks that game shaders may need (the patch only fills in mesh shaders).
    static std::once_flag once;
    std::call_once(once, [d] {
        // Older runtimes reject shader models they do not know, so step down until one is accepted.
        D3D12_FEATURE_DATA_SHADER_MODEL sm = {D3D_SHADER_MODEL_6_8};
        while (sm.HighestShaderModel && FAILED(d->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, &sm, sizeof(sm))))
            sm.HighestShaderModel = sm.HighestShaderModel > D3D_SHADER_MODEL_6_0   ? (D3D_SHADER_MODEL)(sm.HighestShaderModel - 1)
                                    : sm.HighestShaderModel == D3D_SHADER_MODEL_6_0 ? D3D_SHADER_MODEL_5_1
                                                                                     : (D3D_SHADER_MODEL)0;
        if (sm.HighestShaderModel < D3D_SHADER_MODEL_6_6)
            Log("WARNING: shader model %x < 6.6; the game and the patch need 6.6 (Windows 10 too old, or the game's "
                "D3D12 Agility SDK did not load)", sm.HighestShaderModel);
        D3D12_FEATURE_DATA_D3D12_OPTIONS4 o4 = {};
        d->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS4, &o4, sizeof(o4));
        g_native16 = o4.Native16BitShaderOpsSupported ? 1 : 0;
        D3D12_FEATURE_DATA_D3D12_OPTIONS5 o5 = {};
        d->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, &o5, sizeof(o5));
        D3D12_FEATURE_DATA_D3D12_OPTIONS6 o6 = {};
        d->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, &o6, sizeof(o6));
        D3D12_FEATURE_DATA_D3D12_OPTIONS3 o3 = {};
        d->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, &o3, sizeof(o3));
        g_bary = o3.BarycentricsSupported ? 1 : 0;
        g_gpWanted = GetFileAttributesW((g_dir + L"gpuprof.txt").c_str()) != INVALID_FILE_ATTRIBUTES;
        std::call_once(g_skipOnce, LoadSkipList);
        PsoTablesChanged();
        Log("GPU: shader model %x, native 16-bit ops %d, barycentrics %d, raytracing tier %x, VRS tier %d",
            sm.HighestShaderModel, o4.Native16BitShaderOpsSupported, o3.BarycentricsSupported, o5.RaytracingTier,
            o6.VariableShadingRateTier);
    });
    d->Release();
}

extern "C" HRESULT WINAPI Proxy_D3D12CreateDevice(IUnknown* adapter, D3D_FEATURE_LEVEL fl, REFIID riid, void** out) {
    HRESULT hr = g_realCreateDevice(adapter, fl, riid, out);
    if (FAILED(hr) && fl == D3D_FEATURE_LEVEL_12_2) {
        // DX12 Ultimate requested on 12_1 hardware: the only 12_2 feature the game cannot do without is
        // mesh shaders, which we emulate.
        HRESULT hr121 = g_realCreateDevice(adapter, D3D_FEATURE_LEVEL_12_1, riid, out);
        LOG_N(20, "D3D12CreateDevice(12_2) failed %08x, retried at 12_1 -> %08x", hr, hr121);
        if (hr == E_INVALIDARG)
            LOG_N(1, "WARNING: the D3D12 runtime does not know feature level 12_2. Windows is older than 10 version 2004 "
                     "or the game's D3D12 Agility SDK did not load; update Windows");
        if (SUCCEEDED(hr121)) {
            g_spoof122 = true;
            hr = hr121;
        }
    }
    LOG_N(20, "D3D12CreateDevice(fl=%x, out=%p) -> %08x", fl, out, hr);
    if (SUCCEEDED(hr) && out && *out) {
        HookDevice(*out);
        static std::once_flag once;
        std::call_once(once, RequestConvert);  // convert anything dumped by earlier sessions
    }
    return hr;
}

// ---------------------------------------------------------------------------------------------
// DllMain
// ---------------------------------------------------------------------------------------------

static void Init(HMODULE self) {
    wchar_t path[MAX_PATH];
    GetModuleFileNameW(self, path, MAX_PATH);
    std::wstring dir(path);
    dir = dir.substr(0, dir.find_last_of(L"\\/") + 1) + L"meshemu\\";
    g_dir = dir;
    CreateDirectoryW(dir.c_str(), nullptr);
    CreateDirectoryW((dir + L"dump").c_str(), nullptr);
    CreateDirectoryW((dir + L"cache").c_str(), nullptr);
    g_log = _wfsopen((dir + L"meshemu.log").c_str(), L"w", _SH_DENYWR);

    wchar_t sys[MAX_PATH];
    GetSystemDirectoryW(sys, MAX_PATH);
    g_real = LoadLibraryW((std::wstring(sys) + L"\\d3d12.dll").c_str());
    if (!g_real) {
        Log("failed to load system d3d12.dll (%lu)", GetLastError());
        return;
    }
    for (int i = 0; i < 18; i++) p_tbl[i] = (void*)GetProcAddress(g_real, kExports[i]);
    g_realCreateDevice = (PFN_D3D12_CREATE_DEVICE)GetProcAddress(g_real, "D3D12CreateDevice");
    g_realCreateRsDeserializer = (PFN_D3D12_CREATE_VERSIONED_ROOT_SIGNATURE_DESERIALIZER)p_tbl[7];
    g_realSerializeRs = (PFN_D3D12_SERIALIZE_VERSIONED_ROOT_SIGNATURE)p_tbl[16];
    Log("meshemu loaded, real d3d12 at %p", g_real);
}

BOOL WINAPI DllMain(HMODULE mod, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(mod);
        Init(mod);
    }
    return TRUE;
}
