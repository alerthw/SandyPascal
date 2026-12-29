#define NOMINMAX
extern "C" __declspec(dllexport) const unsigned int D3D12SDKVersion=620;
extern "C" __declspec(dllexport) const char* D3D12SDKPath=".\\runtime\\D3D12\\";
#include <windows.h>
#include <winioctl.h>
#include <dxgi1_6.h>
#include <d3dkmthk.h>
#pragma comment(lib,"gdi32.lib")
static unsigned long long bandwidth(LUID id){
 D3DKMT_OPENADAPTERFROMLUID open{};open.AdapterLuid=id;
 if(D3DKMTOpenAdapterFromLuid(&open)<0)return 0;
 D3DKMT_ADAPTER_PERFDATACAPS caps{};
 D3DKMT_QUERYADAPTERINFO query{};
 query.hAdapter=open.hAdapter;query.Type=KMTQAITYPE_ADAPTERPERFDATA_CAPS;
 query.pPrivateDriverData=&caps;query.PrivateDriverDataSize=sizeof(caps);
 auto status=D3DKMTQueryAdapterInfo(&query);
 D3DKMT_CLOSEADAPTER close{};close.hAdapter=open.hAdapter;D3DKMTCloseAdapter(&close);
 return status<0?0:caps.MaxMemoryBandwidth/1000000;
}
#include <d3d12.h>
#include <wrl/client.h>
#include <intrin.h>
#include <iostream>
#include <sstream>
#include <iomanip>
#include <algorithm>
#include <vector>
#include <string>
using Microsoft::WRL::ComPtr;
using namespace std;
static string quote(const wstring& w){
 string s(WideCharToMultiByte(CP_UTF8,0,w.data(),int(w.size()),nullptr,0,nullptr,nullptr),0);
 WideCharToMultiByte(CP_UTF8,0,w.data(),int(w.size()),s.data(),int(s.size()),nullptr,nullptr);
 string out="\""; for(unsigned char c:s){if(c=='"'||c=='\\')out+='\\';if(c>=32)out+=char(c);}return out+"\"";
}
static void storage(const wchar_t* path){
 wchar_t root[MAX_PATH]={}; ULARGE_INTEGER space{};
 if(!GetVolumePathNameW(path,root,MAX_PATH)) {cout<<"null";return;}
 GetDiskFreeSpaceExW(root,&space,nullptr,nullptr);
 wstring device=L"\\\\.\\X:";device[4]=root[0];
 HANDLE h=CreateFileW(device.c_str(),0,FILE_SHARE_READ|FILE_SHARE_WRITE,nullptr,OPEN_EXISTING,0,nullptr);
 STORAGE_PROPERTY_QUERY q{};q.PropertyId=StorageDeviceSeekPenaltyProperty;
 DEVICE_SEEK_PENALTY_DESCRIPTOR seek{};DWORD bytes=0;
 bool ok=DeviceIoControl(h,IOCTL_STORAGE_QUERY_PROPERTY,&q,sizeof(q),&seek,sizeof(seek),&bytes,nullptr)&&bytes>=sizeof(seek);
 q.PropertyId=StorageDeviceProperty;alignas(STORAGE_DEVICE_DESCRIPTOR) BYTE data[2048]{};
 bool nvme=DeviceIoControl(h,IOCTL_STORAGE_QUERY_PROPERTY,&q,sizeof(q),data,sizeof(data),&bytes,nullptr)&&reinterpret_cast<STORAGE_DEVICE_DESCRIPTOR*>(data)->BusType==BusTypeNvme;
 if(h!=INVALID_HANDLE_VALUE)CloseHandle(h);
 cout<<"{\"root\":"<<quote(root)<<",\"free\":"<<(space.QuadPart>>20)<<",\"type\":\""<<(nvme?"NVMe":ok?seek.IncursSeekPenalty?"HDD":"SSD":"unknown")<<"\"}";
}
int wmain(int argc,wchar_t** argv){
 SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
 OSVERSIONINFOW os{sizeof(os)};
 auto ver=(LONG(WINAPI*)(OSVERSIONINFOW*))GetProcAddress(GetModuleHandleW(L"ntdll.dll"),"RtlGetVersion"); if(ver)ver(&os);
 int a[4]{};__cpuid(a,0);int highest=a[0];__cpuid(a,1);unsigned ec=a[2],sig=a[0];
 bool avx=(ec&(1<<27))&&(ec&(1<<28))&&(_xgetbv(0)&6)==6;
 __cpuidex(a,7,0);int b=highest>=7?a[1]:0;
 __cpuid(a,0x80000001);bool lz=a[2]&(1<<5);
 char name[49]{};for(int i=0;i<3;i++){__cpuid(a,0x80000002+i);memcpy(name+16*i,a,16);}
 string cpu(name);wstring wc(cpu.begin(),cpu.end());
 DWORD size=0;GetLogicalProcessorInformationEx(RelationProcessorCore,nullptr,&size);
 vector<char> buf(size);int cores=0;
 if(size&&GetLogicalProcessorInformationEx(RelationProcessorCore,(PSYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)buf.data(),&size))
 for(DWORD i=0;i<size;){auto info=(PSYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)(buf.data()+i);if(!info->Size)break;cores++;i+=info->Size;}
 MEMORYSTATUSEX mem{sizeof(mem)};GlobalMemoryStatusEx(&mem);
 DWORD mhz=0,sz=sizeof(mhz);RegGetValueW(HKEY_LOCAL_MACHINE,L"HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0",L"~MHz",RRF_RT_REG_DWORD,nullptr,&mhz,&sz);
 bool native=avx&&(b&32)&&(b&8)&&(b&256)&&(ec&(1<<12))&&(ec&(1<<29))&&(ec&(1<<22))&&lz;
 cout<<boolalpha<<"{\"cpu\":"<<quote(wc)<<",\"signature\":"<<sig<<",\"mhz\":"<<mhz<<",\"cores\":"<<cores<<",\"threads\":"<<GetActiveProcessorCount(ALL_PROCESSOR_GROUPS)
 <<",\"ram\":"<<(mem.ullTotalPhys>>20)<<",\"available\":"<<(mem.ullAvailPhys>>20)<<",\"os\":"<<os.dwBuildNumber
 <<",\"width\":"<<GetSystemMetrics(SM_CXSCREEN)<<",\"height\":"<<GetSystemMetrics(SM_CYSCREEN)
 <<",\"avx\":"<<(avx&&bool(ec&(1<<20)))<<",\"avx2\":"<<(avx&&bool(b&32))<<",\"native\":"<<native<<",\"storage\":[";
 for(int i=1;i<argc;i++){if(i!=1)cout<<",";storage(argv[i]);}cout<<"],\"gpus\":[";
 ComPtr<IDXGIFactory1> factory;if(FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory))))return 2;
 bool comma=false;
 for(UINT i=0;;i++){
 ComPtr<IDXGIAdapter1> ad;if(FAILED(factory->EnumAdapters1(i,&ad)))break;
 DXGI_ADAPTER_DESC1 d{};if(FAILED(ad->GetDesc1(&d))||(d.Flags&DXGI_ADAPTER_FLAG_SOFTWARE))continue;
 ComPtr<ID3D12Device> dev;bool capable=SUCCEEDED(D3D12CreateDevice(ad.Get(),D3D_FEATURE_LEVEL_12_0,IID_PPV_ARGS(&dev)));
 D3D12_FEATURE_DATA_D3D12_OPTIONS12 enhanced{};
 D3D12_FEATURE_DATA_D3D12_OPTIONS7 opt{};D3D12_FEATURE_DATA_D3D12_OPTIONS1 waves{};D3D12_FEATURE_DATA_ARCHITECTURE arch{};
 D3D12_FEATURE_DATA_SHADER_MODEL model{};
 if(capable){
 dev->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12,&enhanced,sizeof(enhanced));
 dev->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7,&opt,sizeof(opt));
 dev->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1,&waves,sizeof(waves));
 dev->CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE,&arch,sizeof(arch));
 for(int sm=0x68;sm>=0x60;--sm){model.HighestShaderModel=D3D_SHADER_MODEL(sm);if(SUCCEEDED(dev->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL,&model,sizeof(model))))break;model={};}
 }
 LARGE_INTEGER version{};ad->CheckInterfaceSupport(__uuidof(IDXGIDevice),&version);
 auto v=version.QuadPart;auto l=d.AdapterLuid;
 if(comma)cout<<",";comma=true;
 cout<<"{\"name\":"<<quote(d.Description)<<",\"vendor\":"<<d.VendorId<<",\"device\":"<<d.DeviceId<<",\"sub\":"<<d.SubSysId<<",\"bandwidth\":"<<bandwidth(d.AdapterLuid)
 <<",\"luid\":\""<<l.HighPart<<","<<l.LowPart<<"\",\"driver\":\""<<(v>>48)<<"."<<((v>>32)&65535)<<"."<<((v>>16)&65535)<<"."<<(v&65535)<<"\""
 <<",\"vram\":"<<(d.DedicatedVideoMemory>>20)<<",\"shared\":"<<(d.SharedSystemMemory>>20)<<",\"uma\":"<<bool(arch.UMA)<<",\"d3d12_basic\":"<<capable<<",\"dx12\":"<<(capable&&enhanced.EnhancedBarriersSupported)<<",\"sm\":"<<int(model.HighestShaderModel)
 <<",\"wave\":"<<bool(waves.WaveOps)<<",\"lanes\":"<<waves.WaveLaneCountMin<<",\"max_lanes\":"<<waves.WaveLaneCountMax<<",\"mesh\":"<<(opt.MeshShaderTier!=D3D12_MESH_SHADER_TIER_NOT_SUPPORTED&&model.HighestShaderModel>=D3D_SHADER_MODEL_6_6)<<"}";
 }
 cout<<"]}\n";
}
