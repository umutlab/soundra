// Microphone effect DLL. Windows loads it into audiodg.exe and passes the microphone
// signal through it; it adds whatever the app has queued. If anything goes wrong,
// the microphone passes through unchanged.
#define NOMINMAX
#include <windows.h>
#include <audioenginebaseapo.h>
#include <audiomediatype.h>
#include <ks.h>
#include <ksmedia.h>
#include <sddl.h>
#include <cstring>
#include <new>
#include "mixer.h"

#pragma comment(lib, "advapi32.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(linker, "/EXPORT:DllGetClassObject,PRIVATE")
#pragma comment(linker, "/EXPORT:DllCanUnloadNow,PRIVATE")

// Keep both in sync with MicrophoneSetup.cs.
static constexpr CLSID EFFECT = {0x7c1f0b52, 0x93d4, 0x4e0a, {0xa6, 0xa7, 0x5e, 0x9d, 0x2b, 0x8f, 0x4c, 0x31}};
#define EFFECT_KEY L"SOFTWARE\\Classes\\CLSID\\{7C1F0B52-93D4-4E0A-A6A7-5E9D2B8F4C31}"

#ifdef SOUNDRA_TEST
// Creating Global\ sections needs a privilege that only services and admins hold.
#define SECTION L"Local\\SoundraMicLinkTest"
static bool user(wchar_t (&text)[128]) { return wcscpy_s(text, L"IU") == 0; }
#else
#define SECTION L"Global\\SoundraMicLinkV1"
// The account that connected the microphone; only administrators can change it.
static bool user(wchar_t (&text)[128]) {
    DWORD size = sizeof(text);
    return RegGetValueW(HKEY_LOCAL_MACHINE, EFFECT_KEY, L"User", RRF_RT_REG_SZ, nullptr, text, &size) == ERROR_SUCCESS;
}
#endif

static Shared* mapSection() {
    wchar_t account[128], acl[256];
    // System, Local Service and that one person; no sandboxed (low-integrity) programs.
    if (!user(account) ||
        swprintf_s(acl, L"D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GRGW;;;%s)S:(ML;;NWNR;;;ME)", account) < 0)
        return nullptr;
    SECURITY_ATTRIBUTES attributes{sizeof(attributes)};
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(acl, SDDL_REVISION_1,
                                                              &attributes.lpSecurityDescriptor, nullptr))
        return nullptr;
    HANDLE section =
        CreateFileMappingW(INVALID_HANDLE_VALUE, &attributes, PAGE_READWRITE, 0, sizeof(Shared), SECTION);
    LocalFree(attributes.lpSecurityDescriptor);
    if (!section) return nullptr;
    // Fails if an existing section is smaller. The section handle stays open on purpose.
    auto view = static_cast<Shared*>(MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, sizeof(Shared)));
    if (!view) CloseHandle(section);
    return view;
}

// Mapped once and kept for the process's lifetime, so the app's view stays valid
// while streams come and go.
static Shared* link() {
    static SRWLOCK lock = SRWLOCK_INIT;
    static Shared* mapped = nullptr;
    AcquireSRWLockExclusive(&lock);
    if (!mapped) mapped = mapSection();
    Shared* result = mapped;
    ReleaseSRWLockExclusive(&lock);
    return result;
}

static HRESULT describe(IAudioMediaType* format, UNCOMPRESSEDAUDIOFORMAT& out) {
    return format ? format->GetUncompressedAudioFormat(&out) : E_POINTER;
}

static bool isSupported(const UNCOMPRESSEDAUDIOFORMAT& f) {
    return f.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && f.dwBytesPerSampleContainer == 4 &&
           f.dwSamplesPerFrame >= 1 && f.dwSamplesPerFrame <= 8 && f.fFramesPerSecond >= 8000 &&
           f.fFramesPerSecond <= 384000;
}

static HRESULT accept(IAudioMediaType* requested, IAudioMediaType** supported) {
    if (!supported) return E_POINTER;
    *supported = nullptr;
    UNCOMPRESSEDAUDIOFORMAT format{};
    const HRESULT hr = describe(requested, format);
    if (FAILED(hr)) return hr;
    if (!isSupported(format)) return APOERR_FORMAT_NOT_SUPPORTED;
    requested->AddRef();
    *supported = requested;
    return S_OK;
}

// The audio engine creates effects as part of a larger COM object ("aggregation"), so
// every interface forwards IUnknown calls to the outer object. Only Identity counts
// our own references.
class Effect final : public IAudioProcessingObject,
                     public IAudioProcessingObjectRT,
                     public IAudioProcessingObjectConfiguration,
                     public IAudioSystemEffects2 {
public:
    struct Identity final : IUnknown {
        Effect& effect;
        std::atomic<ULONG> references{1};
        explicit Identity(Effect& e) : effect(e) {}

        STDMETHODIMP QueryInterface(REFIID iid, void** out) override {
            if (!out) return E_POINTER;
            *out = nullptr;
            IUnknown* found;
            if (iid == __uuidof(IUnknown)) found = this;
            else if (iid == __uuidof(IAudioProcessingObject)) found = static_cast<IAudioProcessingObject*>(&effect);
            else if (iid == __uuidof(IAudioProcessingObjectRT)) found = static_cast<IAudioProcessingObjectRT*>(&effect);
            else if (iid == __uuidof(IAudioProcessingObjectConfiguration))
                found = static_cast<IAudioProcessingObjectConfiguration*>(&effect);
            else if (iid == __uuidof(IAudioSystemEffects) || iid == __uuidof(IAudioSystemEffects2))
                found = static_cast<IAudioSystemEffects2*>(&effect);
            else return E_NOINTERFACE;
            found->AddRef(); // Counted by whoever will receive the Release.
            *out = found;
            return S_OK;
        }
        STDMETHODIMP_(ULONG) AddRef() override { return ++references; }
        STDMETHODIMP_(ULONG) Release() override {
            const ULONG left = --references;
            if (!left) delete &effect;
            return left;
        }
    } identity{*this};

    explicit Effect(IUnknown* o) : outer(o ? o : &identity) {}

    STDMETHODIMP QueryInterface(REFIID iid, void** out) override { return outer->QueryInterface(iid, out); }
    STDMETHODIMP_(ULONG) AddRef() override { return outer->AddRef(); }
    STDMETHODIMP_(ULONG) Release() override { return outer->Release(); }

    STDMETHODIMP Reset() override { return S_OK; }
    STDMETHODIMP GetLatency(HNSTIME* time) override {
        if (!time) return E_POINTER;
        *time = 0;
        return S_OK;
    }
    STDMETHODIMP GetRegistrationProperties(APO_REG_PROPERTIES** out) override {
        if (!out) return E_POINTER;
        *out = static_cast<APO_REG_PROPERTIES*>(CoTaskMemAlloc(sizeof(APO_REG_PROPERTIES)));
        if (!*out) return E_OUTOFMEMORY;
        APO_REG_PROPERTIES p{};
        p.clsid = EFFECT;
        p.Flags = static_cast<APO_FLAG>(APO_FLAG_INPLACE | APO_FLAG_DEFAULT);
        wcscpy_s(p.szFriendlyName, L"Soundra");
        p.u32MajorVersion = 1;
        p.u32MinInputConnections = p.u32MaxInputConnections = 1;
        p.u32MinOutputConnections = p.u32MaxOutputConnections = 1;
        p.u32MaxInstances = UINT32_MAX;
        p.u32NumAPOInterfaces = 1;
        p.iidAPOInterfaceList[0] = __uuidof(IAudioProcessingObject);
        **out = p;
        return S_OK;
    }
    STDMETHODIMP Initialize(UINT32, BYTE*) override { return S_OK; }
    STDMETHODIMP IsInputFormatSupported(IAudioMediaType*, IAudioMediaType* requested, IAudioMediaType** out) override {
        return accept(requested, out);
    }
    STDMETHODIMP IsOutputFormatSupported(IAudioMediaType*, IAudioMediaType* requested, IAudioMediaType** out) override {
        return accept(requested, out);
    }
    STDMETHODIMP GetInputChannelCount(UINT32* count) override {
        if (!count) return E_POINTER;
        *count = static_cast<UINT32>(channels);
        return locked ? S_OK : APOERR_NOT_INITIALIZED;
    }

    // The engine never overlaps LockForProcess, APOProcess and UnlockForProcess.
    STDMETHODIMP LockForProcess(UINT32 inputs, APO_CONNECTION_DESCRIPTOR** input, UINT32 outputs,
                                APO_CONNECTION_DESCRIPTOR** output) override {
        if (inputs != 1 || outputs != 1) return APOERR_NUM_CONNECTIONS_INVALID;
        if (!input || !*input || !output || !*output) return E_POINTER;
        UNCOMPRESSEDAUDIOFORMAT from{}, to{};
        HRESULT hr = describe((*input)->pFormat, from);
        if (SUCCEEDED(hr)) hr = describe((*output)->pFormat, to);
        if (FAILED(hr)) return hr;
        if (!isSupported(from) || !isSupported(to) || from.dwSamplesPerFrame != to.dwSamplesPerFrame ||
            from.fFramesPerSecond != to.fFramesPerSecond)
            return APOERR_INVALID_CONNECTION_FORMAT;
        shared = link();
        if (shared) {
            shared->version.store(VERSION, std::memory_order_relaxed);
            shared->magic.store(MAGIC, std::memory_order_release);
            reader = Reader(*shared, static_cast<uint32_t>(from.fFramesPerSecond));
        }
        channels = from.dwSamplesPerFrame;
        maxFrames = std::min((*input)->u32MaxFrameCount, (*output)->u32MaxFrameCount);
        locked = true;
        return S_OK;
    }
    STDMETHODIMP UnlockForProcess() override {
        locked = false;
        return S_OK;
    }

    STDMETHODIMP_(void) APOProcess(UINT32 inputs, APO_CONNECTION_PROPERTY** input, UINT32 outputs,
                                   APO_CONNECTION_PROPERTY** output) override {
        if (!locked || inputs != 1 || outputs != 1 || !input || !*input || !output || !*output) return;
        const APO_CONNECTION_PROPERTY& in = **input;
        APO_CONNECTION_PROPERTY& out = **output;
        const UINT32 frames = std::min(in.u32ValidFrameCount, maxFrames);
        const size_t bytes = frames * channels * sizeof(float);
        const auto src = reinterpret_cast<const float*>(in.pBuffer);
        const auto dst = reinterpret_cast<float*>(out.pBuffer);
        const APO_BUFFER_FLAGS flags = in.u32BufferFlags;
        out.u32ValidFrameCount = frames;
        out.u32BufferFlags = flags;
        if (flags == BUFFER_INVALID || !src || !dst) return;
        // A silent buffer's contents are undefined.
        if (flags == BUFFER_SILENT) std::memset(dst, 0, bytes);
        else if (src != dst) std::memmove(dst, src, bytes);
        if (shared && reader.process(*shared, dst, frames, channels) > 0 && flags == BUFFER_SILENT)
            out.u32BufferFlags = BUFFER_VALID;
    }
    STDMETHODIMP_(UINT32) CalcInputFrames(UINT32 frames) override { return frames; }
    STDMETHODIMP_(UINT32) CalcOutputFrames(UINT32 frames) override { return frames; }

    STDMETHODIMP GetEffectsList(LPGUID* ids, UINT* count, HANDLE) override {
        if (!ids || !count) return E_POINTER;
        *ids = nullptr;
        *count = 0;
        return S_OK;
    }

private:
    IUnknown* outer; // Not counted: the outer object owns this one.
    Shared* shared = nullptr;
    static inline Shared none{};
    Reader reader{none, RING_RATE};
    size_t channels = 0;
    UINT32 maxFrames = 0;
    bool locked = false;
};

struct Factory final : IClassFactory { // One static instance, never freed.
    STDMETHODIMP QueryInterface(REFIID iid, void** out) override {
        if (!out) return E_POINTER;
        const bool known = iid == __uuidof(IUnknown) || iid == __uuidof(IClassFactory);
        *out = known ? this : nullptr;
        return known ? S_OK : E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return 2; }
    STDMETHODIMP_(ULONG) Release() override { return 1; }
    STDMETHODIMP CreateInstance(IUnknown* outer, REFIID iid, void** out) override {
        if (!out) return E_POINTER;
        *out = nullptr;
        // COM requires an outer object to ask for the identity first.
        if (outer && iid != __uuidof(IUnknown)) return CLASS_E_NOAGGREGATION;
        auto effect = new (std::nothrow) Effect(outer);
        if (!effect) return E_OUTOFMEMORY;
        const HRESULT hr = effect->identity.QueryInterface(iid, out);
        effect->identity.Release();
        return hr;
    }
    STDMETHODIMP LockServer(BOOL) override { return S_OK; }
};

STDAPI DllGetClassObject(REFCLSID clsid, REFIID iid, LPVOID* out) {
    static Factory factory;
    if (!out) return E_POINTER;
    *out = nullptr;
    return clsid == EFFECT ? factory.QueryInterface(iid, out) : CLASS_E_CLASSNOTAVAILABLE;
}

// The shared section must outlive individual streams, so the DLL stays loaded.
STDAPI DllCanUnloadNow() { return S_FALSE; }
