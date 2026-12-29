// Self-check for the effect: build.ps1 compiles and runs it.
#define SOUNDRA_TEST
#include "apo.cpp"
#include <cstdio>
#include <functional>
#include <limits>
#include <memory>
#include <vector>

static int failures = 0;
#define CHECK(x) \
    do { \
        if (!(x)) { \
            failures++; \
            printf("FAILED line %d: %s\n", __LINE__, #x); \
        } \
    } while (0)

constexpr uint32_t RATE = 48000;
using Buffer = std::vector<float>;

// The app's side, as in Link.cs.
static void alive(Shared& s, float gain) {
    s.micGain = gain;
    s.appBeat++;
}
static void push(Shared& s, size_t count, const std::function<std::pair<float, float>()>& next) {
    uint64_t at = s.writeFrames;
    for (size_t i = 0; i < count; i++, at++) {
        const auto [left, right] = next();
        s.ring[(at & (RING_FRAMES - 1)) * 2] = left;
        s.ring[(at & (RING_FRAMES - 1)) * 2 + 1] = right;
    }
    s.writeFrames = at;
}
static void push(Shared& s, size_t count, float left, float right) {
    push(s, count, [=] { return std::pair{left, right}; });
}
static size_t wanted(const Shared& s, size_t latency) {
    const uint64_t queued = s.writeFrames - s.readFrames;
    return queued > MAX_QUEUED || queued > latency ? 0 : latency - queued;
}
static float run(Reader& r, Shared& s, Buffer& b, size_t channels) {
    return r.process(s, b.data(), b.size() / channels, channels);
}
static bool all(const Buffer& b, float value) {
    return std::all_of(b.begin(), b.end(), [=](float x) { return std::fabs(x - value) < 1e-6f; });
}

static void mixing() {
    { // The microphone is bit-exact when the app is absent.
        auto s = std::make_unique<Shared>();
        Reader r(*s, RATE);
        Buffer in(960);
        for (size_t i = 0; i < in.size(); i++) in[i] = std::sin(i * 0.1f) * 1.3f;
        Buffer b = in;
        run(r, *s, b, 2);
        CHECK(b == in);
    }
    { // Queued sound is added, then only the microphone remains.
        auto s = std::make_unique<Shared>();
        Reader r(*s, RATE);
        alive(*s, 1);
        push(*s, 100, 0.25f, -0.25f);
        Buffer b(400, 0.1f);
        run(r, *s, b, 2);
        CHECK(std::fabs(b[0] - 0.35f) < 1e-6f && std::fabs(b[1] + 0.15f) < 1e-6f);
        CHECK(b[200] == 0.1f && s->readFrames == 100);
    }
    { // A mono microphone gets the average.
        auto s = std::make_unique<Shared>();
        Reader r(*s, RATE);
        alive(*s, 1);
        push(*s, 10, 0.4f, 0.2f);
        Buffer b(10);
        run(r, *s, b, 1);
        CHECK(std::fabs(b[5] - 0.3f) < 1e-6f);
    }
    { // Output never exceeds the ceiling.
        auto s = std::make_unique<Shared>();
        Reader r(*s, RATE);
        alive(*s, 1);
        push(*s, 480, 3.5f, -3.5f);
        Buffer b(960, 0.9f);
        run(r, *s, b, 2);
        CHECK(std::all_of(b.begin(), b.end(), [](float x) { return std::fabs(x) <= CEILING + 1e-5f; }));
    }
    { // A dead app cannot leave the microphone ducked.
        auto s = std::make_unique<Shared>();
        Reader r(*s, RATE);
        alive(*s, 0);
        Buffer b(4800, 0.5f);
        run(r, *s, b, 1);
        CHECK(std::fabs(b.back()) < 1e-6f);
        for (int i = 0; i < 10; i++) {
            b.assign(4800, 0.5f);
            run(r, *s, b, 1);
        }
        CHECK(b.back() == 0.5f);
    }
}

static void hostileValues() {
    const auto finite = [](const Buffer& b) {
        return std::all_of(b.begin(), b.end(), [](float x) { return std::isfinite(x); });
    };
    auto s = std::make_unique<Shared>();
    Reader r(*s, RATE);
    const float nan = std::numeric_limits<float>::quiet_NaN(), inf = std::numeric_limits<float>::infinity();
    alive(*s, nan);
    push(*s, 64, nan, inf);
    Buffer b(128, 0.1f);
    run(r, *s, b, 2);
    CHECK(finite(b));
    for (uint64_t bogus : {UINT64_MAX, UINT64_MAX / 2, uint64_t{1} << 40, uint64_t{0}}) {
        alive(*s, 1);
        s->writeFrames = bogus;
        b.assign(4096, 0.1f);
        run(r, *s, b, 2);
        CHECK(finite(b));
    }

    // The link recovers after corrupt counters.
    auto t = std::make_unique<Shared>();
    Reader u(*t, RATE);
    t->readFrames = UINT64_MAX - 5;
    t->writeFrames = 77;
    for (int i = 0; i < 5; i++) {
        alive(*t, 1);
        push(*t, wanted(*t, 1440), 0.5f, 0.5f);
        b.assign(480, 0.0f);
        run(u, *t, b, 1);
    }
    CHECK(all(b, 0.5f));
}

static void twoStreams() {
    auto s = std::make_unique<Shared>();
    Reader discord(*s, RATE);
    std::unique_ptr<Reader> whatsapp;
    bool heard = true, latency = true;
    for (int round = 0; round < 400; round++) {
        alive(*s, 1);
        push(*s, wanted(*s, 1440), 0.5f, 0.5f);
        if (round == 100) whatsapp = std::make_unique<Reader>(*s, RATE);
        Buffer b(480);
        run(discord, *s, b, 1);
        heard &= all(b, 0.5f);
        if (whatsapp) {
            b.assign(480, 0.0f);
            run(*whatsapp, *s, b, 1);
            // A new stream stays untouched until it sees the app's next beat.
            heard &= all(b, round == 100 ? 0.0f : 0.5f);
        }
        latency &= wanted(*s, 1440) <= 480;
    }
    CHECK(heard);
    CHECK(latency);
    CHECK(s->readFrames > RING_FRAMES); // The ring wrapped around.
    const uint64_t a = discord.cursor, c = whatsapp->cursor;
    CHECK((a > c ? a - c : c - a) <= 1440);
}

static void otherRatesKeepThePitch() {
    auto s = std::make_unique<Shared>();
    const uint32_t rates[] = {48000, 16000, 44100};
    std::vector<Reader> readers;
    for (uint32_t rate : rates) readers.emplace_back(*s, rate);
    Buffer heard[3];
    float phase = 0;
    for (int i = 0; i < 200; i++) {
        alive(*s, 1);
        push(*s, wanted(*s, 1680), [&] {
            phase = std::fmod(phase + 440.0f / RING_RATE, 1.0f);
            const float x = std::sin(phase * 6.2831853f) * 0.5f;
            return std::pair{x, x};
        });
        for (int n = 0; n < 3; n++) {
            Buffer b(rates[n] / 100);
            run(readers[n], *s, b, 1);
            heard[n].insert(heard[n].end(), b.begin(), b.end());
        }
    }
    for (int n = 0; n < 3; n++) {
        // Skips the start, where a stream waits for the app's first beat.
        int rising = 0;
        float jump = 0;
        for (size_t i = rates[n] / 2 + 1; i < rates[n] / 2 + rates[n]; i++) {
            const float a = heard[n][i - 1], b = heard[n][i];
            rising += a < 0 && b >= 0;
            jump = std::max(jump, std::fabs(b - a));
        }
        CHECK(std::abs(rising - 440) <= 1);
        CHECK(jump < 0.1f);
    }
}

struct Format final : IAudioMediaType { // Lives on the stack.
    UNCOMPRESSEDAUDIOFORMAT format{};
    Format(DWORD channels, DWORD bytes) {
        format.guidFormatType = KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
        format.dwSamplesPerFrame = channels;
        format.dwBytesPerSampleContainer = bytes;
        format.dwValidBitsPerSample = bytes * 8;
        format.fFramesPerSecond = 48000;
    }
    STDMETHODIMP QueryInterface(REFIID, void**) override { return E_NOINTERFACE; }
    STDMETHODIMP_(ULONG) AddRef() override { return 2; }
    STDMETHODIMP_(ULONG) Release() override { return 1; }
    STDMETHODIMP IsCompressedFormat(BOOL*) override { return E_NOTIMPL; }
    STDMETHODIMP IsEqual(IAudioMediaType*, DWORD*) override { return E_NOTIMPL; }
    STDMETHODIMP_(const WAVEFORMATEX*) GetAudioFormat() override { return nullptr; }
    STDMETHODIMP GetUncompressedAudioFormat(UNCOMPRESSEDAUDIOFORMAT* out) override {
        *out = format;
        return S_OK;
    }
};

static APO_CONNECTION_PROPERTY process(IAudioProcessingObjectRT* rt, Buffer& in, Buffer& out, APO_BUFFER_FLAGS flags) {
    APO_CONNECTION_PROPERTY from{}, to{};
    from.pBuffer = reinterpret_cast<UINT_PTR>(in.data());
    from.u32ValidFrameCount = static_cast<UINT32>(in.size() / 2);
    from.u32BufferFlags = flags;
    to.pBuffer = reinterpret_cast<UINT_PTR>(out.data());
    APO_CONNECTION_PROPERTY *a = &from, *b = &to;
    rt->APOProcess(1, &a, 1, &b);
    return to;
}

static void lifecycleThroughCom() {
    IClassFactory* factory = nullptr;
    void* none = nullptr;
    CHECK(DllGetClassObject(GUID{}, IID_PPV_ARGS(&factory)) == CLASS_E_CLASSNOTAVAILABLE && !factory);
    CHECK(DllGetClassObject(EFFECT, IID_PPV_ARGS(&factory)) == S_OK);
    IAudioProcessingObject* apo = nullptr;
    CHECK(factory->CreateInstance(nullptr, IID_PPV_ARGS(&apo)) == S_OK);
    IAudioProcessingObjectRT* rt = nullptr;
    IAudioProcessingObjectConfiguration* config = nullptr;
    CHECK(apo->QueryInterface(IID_PPV_ARGS(&rt)) == S_OK && apo->QueryInterface(IID_PPV_ARGS(&config)) == S_OK);
    CHECK(apo->QueryInterface(__uuidof(IClassFactory), &none) == E_NOINTERFACE);

    Format good(2, 4), bad(2, 2);
    IAudioMediaType* supported = nullptr;
    CHECK(apo->IsInputFormatSupported(nullptr, &good, &supported) == S_OK && supported == &good);
    CHECK(FAILED(apo->IsInputFormatSupported(nullptr, &bad, &supported)) && !supported);
    UINT32 count = 0;
    CHECK(FAILED(apo->GetInputChannelCount(&count)));
    APO_REG_PROPERTIES* properties = nullptr;
    CHECK(apo->GetRegistrationProperties(&properties) == S_OK && properties->clsid == EFFECT);
    CoTaskMemFree(properties);

    APO_CONNECTION_DESCRIPTOR descriptor{};
    descriptor.u32MaxFrameCount = 480;
    descriptor.pFormat = &good;
    APO_CONNECTION_DESCRIPTOR* list = &descriptor;
    CHECK(config->LockForProcess(1, &list, 1, &list) == S_OK);
    CHECK(apo->GetInputChannelCount(&count) == S_OK && count == 2);
    Shared* s = link();
    CHECK(s && s->magic == MAGIC && s->version == VERSION);
    if (!s) return;

    // App absent: untouched.
    Buffer in(960, 0.2f), out(960, 9.0f);
    auto done = process(rt, in, out, BUFFER_VALID);
    CHECK(out == in && done.u32ValidFrameCount == 480 && done.u32BufferFlags == BUFFER_VALID);

    // Silent microphone with garbage contents, and a queued sound.
    alive(*s, 1);
    push(*s, 240, 0.5f, 0.25f);
    Buffer garbage(960, std::numeric_limits<float>::quiet_NaN());
    done = process(rt, garbage, out, BUFFER_SILENT);
    CHECK(done.u32BufferFlags == BUFFER_VALID && out[0] == 0.5f && out[1] == 0.25f && out[900] == 0.0f);

    // Nothing queued: silence stays flagged as silence.
    CHECK(process(rt, garbage, out, BUFFER_SILENT).u32BufferFlags == BUFFER_SILENT);

    // More frames than agreed must not be written.
    Buffer large(2000, 0.2f), guarded(2000, 9.0f);
    CHECK(process(rt, large, guarded, BUFFER_VALID).u32ValidFrameCount == 480 && guarded[960] == 9.0f);

    CHECK(config->UnlockForProcess() == S_OK);
    out.assign(960, 9.0f);
    process(rt, in, out, BUFFER_VALID);
    CHECK(out[0] == 9.0f);
    config->Release();
    rt->Release();
    CHECK(apo->Release() == 0);
}

// The audio engine wraps the effect in a larger object, as here.
static void aggregation() {
    struct Outer final : IUnknown {
        ULONG references = 1;
        STDMETHODIMP QueryInterface(REFIID iid, void** out) override {
            if (iid == __uuidof(IUnknown)) {
                *out = this;
                AddRef();
                return S_OK;
            }
            return inner->QueryInterface(iid, out);
        }
        STDMETHODIMP_(ULONG) AddRef() override { return ++references; }
        STDMETHODIMP_(ULONG) Release() override { return --references; }
        IUnknown* inner = nullptr;
    } outer;
    IClassFactory* factory = nullptr;
    DllGetClassObject(EFFECT, IID_PPV_ARGS(&factory));
    IAudioProcessingObject* apo = nullptr;
    CHECK(FAILED(factory->CreateInstance(&outer, IID_PPV_ARGS(&apo))));
    CHECK(factory->CreateInstance(&outer, IID_PPV_ARGS(&outer.inner)) == S_OK);
    CHECK(outer.inner->QueryInterface(IID_PPV_ARGS(&apo)) == S_OK && outer.references == 2);
    IUnknown *identity = nullptr, *effects = nullptr;
    // Every interface must lead back to the outer object, not to ours.
    CHECK(apo->QueryInterface(IID_PPV_ARGS(&identity)) == S_OK && identity == &outer);
    CHECK(apo->QueryInterface(__uuidof(IAudioSystemEffects2), reinterpret_cast<void**>(&effects)) == S_OK);
    HNSTIME latency = 1;
    CHECK(apo->GetLatency(&latency) == S_OK && latency == 0);
    effects->Release();
    identity->Release();
    apo->Release();
    CHECK(outer.references == 1 && outer.inner->Release() == 0);
}

int main() {
    mixing();
    hostileValues();
    twoStreams();
    otherRatesKeepThePitch();
    lifecycleThroughCom();
    aggregation();
    printf(failures ? "%d effect checks failed\n" : "effect checks passed\n", failures);
    return failures != 0;
}
