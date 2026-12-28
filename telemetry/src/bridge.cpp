#include <windows.h>
#include <cmath>
#include <string>
#include "natives.h"
#include "gamestate.h"
#include "places.h"
#include "progress.h"
#include "vhapi.h"

static std::string quote(const std::string& s) {
    std::string out = "\"";
    for (unsigned char c : s) {
        if (c < 32) continue;
        if (c == '"' || c == '\\') out += '\\';
        out += c;
    }
    return out + '"';
}
static std::string sample(const GameState& s, const StoryProgress& story, const std::string& location, bool loading, bool switching, bool cinema, bool gameplay, bool scene) {
    std::string result = "{\"schema\":1,\"pid\":" + std::to_string(GetCurrentProcessId());
    if (loading) result += ",\"loading\":true";
    if (switching) result += ",\"switching\":true";
    if (scene) result += ",\"possible_scene\":true";
    if (gameplay) result += ",\"gameplay\":true";
    if (cinema) result += ",\"cinema\":true";
    if (s.ok && !loading && !switching) {
        result += ",\"player\":true";
        if (s.model == 0x6B13B6B43F959856ull || s.model == 0xFBF1DAE41545B75Dull)
            result += s.male ? ",\"character\":\"Джейсон\"" : ",\"character\":\"Лусия\"";
        if (!location.empty())
            result += ",\"location\":" + quote(location);
        if (!story.mission.empty()) result += ",\"mission\":" + quote(story.mission);
        if (story.available) result += ",\"story_done\":" + std::to_string(story.done) + ",\"story_total\":" + std::to_string(story.total);
    }
    return result + "}";
}
static bool envEnabled(const wchar_t* name) {
    wchar_t buf[16] = {};
    DWORD n = GetEnvironmentVariableW(name, buf, 16);
    return n == 1 && buf[0] == L'1';
}
static void publish(const std::wstring& path, const std::string& data) {
    auto temp = path + L".tmp";
    HANDLE f = CreateFileW(temp.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (f == INVALID_HANDLE_VALUE) return;
    DWORD written = 0;
    BOOL ok = WriteFile(f, data.data(), DWORD(data.size()), &written, nullptr);
    CloseHandle(f);
    if (ok && written == data.size()) MoveFileExW(temp.c_str(), path.c_str(), MOVEFILE_REPLACE_EXISTING);
}
// 1.0.2.1 only. Same atmosphere signal as runtime/apps/larp/src/rain.rs.
// Sample our own process without dereferencing a possibly retired manager.
static bool atmosphereActive() {
    auto base = reinterpret_cast<uintptr_t>(getGameBase());
    uintptr_t mgr = 0; DWORD active = 0;
    return base && ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<void*>(base+0x856E340), &mgr, sizeof mgr, nullptr)
        && mgr && mgr % 4 == 0 && mgr < UINTPTR_MAX-8
        && ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<void*>(mgr+4), &active, sizeof active, nullptr) && active;
}
static void scriptMain() {
    wchar_t path[2048];
    DWORD size = GetEnvironmentVariableW(L"SP_TELEMETRY",path,2048);
    if (!size || size >= 2048) return;
    std::wstring base(path);
    auto slash = base.find_last_of(L"\\/");
    if (slash == std::wstring::npos) return;
    auto dest = base.substr(0,slash+1) + L"scene-" + std::to_wstring(GetCurrentProcessId()) + L".json";
    vhapi::Load();
    // Disabled by default: ViceHook's synchronous `flow` scan stalls the game's
    // main script thread for ~735-948 ms every 6 s ("active 300") and 60 s
    // ("finished 2048"), causing periodic 0.8 s gameplay freezes.
    // Opt-in via SP_TELEMETRY_FLOW=1 for debugging only.
    const bool allowFlow = envEnabled(L"SP_TELEMETRY_FLOW");
    StoryTracker tracker;
    const bool canFlow = allowFlow && tracker.CanQuery();
    if (!nativeExists(0x6471F11FF69D8A77ull) || !nativeExists(0x6DEF2C9A2589560Cull) || !nativeExists(0x8B7745B99260A055ull)) return;
    ULONGLONG mission = 0, finished = 0, lastWrite = 0;
    bool hasLastPos = false;
    float lastX = 0.0f, lastY = 0.0f;
    std::string lastLocation, lastJson;
    for (;;) {
        bool loading = nativeExists(0x6F9A64F38E2B40A7ull) && DLC::GET_IS_LOADING_SCREEN_ACTIVE() != 0;
        bool switching = !loading && nativeExists(0xAD6886E212DF34E0ull) && STREAMING::IS_PLAYER_SWITCH_IN_PROGRESS();
        auto s = loading || switching ? GameState{} : ReadGameState();
        auto now = GetTickCount64();
        if (canFlow) {
            if (!s.ok) {
                mission = finished = 0;
            } else if (now >= mission) {
                tracker.PollMission();
                mission = now + 6000;
            } else if (now >= finished) {
                tracker.PollFinished();
                finished = now + 60000;
            }
        }
        auto story = canFlow ? tracker.Get() : StoryProgress{};
        if (!canFlow || !finished) story.available = false;
        if (s.ok && !loading && !switching && std::isfinite(s.x) && std::isfinite(s.y) && (s.x || s.y)) {
            const float dx = s.x - lastX, dy = s.y - lastY;
            if (!hasLastPos || dx * dx + dy * dy >= 9.0f) {
                hasLastPos = true;
                lastX = s.x;
                lastY = s.y;
                auto p = NearestPlace(s.x, s.y);
                lastLocation = (!p.label.empty() || !p.landmark.empty())
                    ? (p.landmark.empty() ? p.label : p.landmark + " · " + p.label)
                    : std::string{};
            }
        } else {
            hasLastPos = false;
            lastLocation.clear();
        }
        bool cinema = s.ok && nativeExists(0xCE552407408387F8ull) && CAM::IS_CINEMATIC_CAM_RENDERING();
        bool hasCam = s.ok && nativeExists(0xB7CB1BED799F158Eull);
        bool gameplay = hasCam && CAM::IS_GAMEPLAY_CAM_RENDERING();
        bool scene = hasCam && !gameplay && atmosphereActive();
        auto json = sample(s, story, lastLocation, loading, switching, cinema, gameplay, scene);
        if (json != lastJson || now - lastWrite >= 5000) {
            publish(dest, json);
            lastJson = std::move(json);
            lastWrite = now;
        }
        WAIT(750);
    }
}
BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) scriptRegister(module, scriptMain);
    if (reason == DLL_PROCESS_DETACH) scriptUnregister(module);
    return TRUE;
}

