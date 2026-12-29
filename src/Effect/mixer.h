// Memory shared with the app, and the real-time code that mixes its sound into the
// microphone. Everything in Shared is untrusted input: indices are masked, samples
// are sanitised, and nothing read from it can cause an out-of-bounds access.
#pragma once
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstddef>
#include <cstdint>

constexpr uint32_t MAGIC = 0x53524E44;
constexpr uint32_t VERSION = 1;
constexpr uint32_t RING_RATE = 48000;
constexpr size_t RING_FRAMES = 1 << 15; // Must stay a power of two.
constexpr float CEILING = 0.97f;
constexpr float MAX_GAIN = 4.0f;
// More than this waiting in the ring means a reader has fallen behind.
constexpr uint64_t MAX_QUEUED = RING_FRAMES / 2;

// Keep in sync with Link.cs. All-zero bytes are valid.
struct Shared {
    std::atomic<uint32_t> magic, version;
    // Written by the effect.
    std::atomic<uint32_t> effectBeat;
    std::atomic<uint64_t> readFrames;
    std::atomic<float> micPeak, outPeak;
    // Written by the app.
    std::atomic<uint64_t> writeFrames;
    std::atomic<uint32_t> appBeat;
    std::atomic<float> micGain;
    std::atomic<float> ring[RING_FRAMES * 2];
};
static_assert(offsetof(Shared, readFrames) == 16 && offsetof(Shared, writeFrames) == 32 &&
              offsetof(Shared, micGain) == 44 && offsetof(Shared, ring) == 48 &&
              sizeof(Shared) == 48 + RING_FRAMES * 8);
static_assert(std::atomic<uint64_t>::is_always_lock_free && std::atomic<float>::is_always_lock_free);

inline float sanitize(float x) { return std::isfinite(x) ? std::clamp(x, -MAX_GAIN, MAX_GAIN) : 0.0f; }

// Instant-attack, slow-release peak limiter.
struct Limiter {
    float gain = 1.0f, release;
    explicit Limiter(uint32_t rate) : release(1.0f - std::exp(-1.0f / (0.12f * std::max(rate, 1u)))) {}

    float next(float peak) {
        gain += (1.0f - gain) * release;
        if (gain > 0.9999f) gain = 1.0f;
        if (peak * gain > CEILING) gain = CEILING / peak;
        return gain;
    }
};

// Mixes queued frames into one microphone stream.
class Reader {
public:
    uint64_t cursor;

    Reader(const Shared& s, uint32_t sampleRate)
        : cursor(s.readFrames.load(std::memory_order_acquire)), // Join where the other streams are.
          appBeat(s.appBeat.load(std::memory_order_relaxed)),
          staleFrames(sampleRate), // Until the app proves it is alive, leave the microphone untouched.
          rate(std::max(sampleRate, 1u)), limiter(sampleRate) {}

    // Mixes in place and returns the output peak. No allocation, lock or system call.
    float process(Shared& s, float* buffer, size_t frames, size_t channels) {
        constexpr auto relaxed = std::memory_order_relaxed;
        const uint32_t beat = s.appBeat.load(relaxed);
        if (beat != appBeat) {
            appBeat = beat;
            staleFrames = 0;
        } else {
            staleFrames = static_cast<uint32_t>(std::min<uint64_t>(uint64_t{staleFrames} + frames, UINT32_MAX));
        }
        const bool alive = staleFrames < rate / 2;

        const uint64_t written = s.writeFrames.load(std::memory_order_acquire);
        uint64_t queued = written - cursor;
        if (!alive) {
            // Consume nothing, but stay level with any stream that already does.
            cursor = s.readFrames.load(relaxed);
            queued = 0;
        } else if (queued > MAX_QUEUED) {
            // Fell behind another stream, or the counters are corrupt.
            const uint64_t fallback = written - s.readFrames.load(relaxed);
            queued = fallback <= MAX_QUEUED ? fallback : 0;
            cursor = written - queued;
        }
        const double pace = double(RING_RATE) / rate;
        // Averaging when slowing down keeps high notes from folding into noise.
        const uint64_t width = std::max<uint64_t>(static_cast<uint64_t>(pace), 1);
        const double needed = double(width) + (pace == 1.0 ? 0.0 : 1.0);
        const double spare = double(queued) - needed - fraction;
        const size_t ready = spare < 0 ? 0 : std::min(static_cast<size_t>(spare / pace) + 1, frames);

        const float target = alive ? std::max(sanitize(s.micGain.load(relaxed)), 0.0f) : 1.0f;
        const float step = 1.0f / (0.01f * rate);
        float micPeak = 0, outPeak = 0;
        for (size_t i = 0; i < frames; i++) {
            float* frame = buffer + i * channels;
            gain += std::clamp(target - gain, -step, step);
            float left = 0, right = 0;
            if (i < ready) {
                const double position = fraction + i * pace;
                const uint64_t whole = static_cast<uint64_t>(position);
                const float between = static_cast<float>(position - double(whole));
                left = read(s, cursor + whole, 0, width, pace, between);
                right = read(s, cursor + whole, 1, width, pace, between);
            }
            float peak = 0;
            for (size_t c = 0; c < channels; c++) {
                micPeak = std::max(micPeak, std::fabs(frame[c]));
                const float add = channels == 1 ? (left + right) * 0.5f : c & 1 ? right : left;
                // Skipping the arithmetic keeps an idle microphone bit-exact.
                if (gain != 1.0f || add != 0.0f) frame[c] = frame[c] * gain + add;
                peak = std::max(peak, std::fabs(frame[c]));
            }
            // Only police peaks we could have caused.
            if (i < ready || limiter.gain != 1.0f) {
                const float g = limiter.next(peak);
                if (g != 1.0f) {
                    for (size_t c = 0; c < channels; c++) frame[c] *= g;
                    peak *= g;
                }
            }
            outPeak = std::max(outPeak, peak);
        }

        const double moved = fraction + ready * pace;
        const uint64_t whole = static_cast<uint64_t>(moved);
        cursor += whole;
        fraction = moved - double(whole);
        // Several streams may read at once; the one furthest ahead drives the app.
        const uint64_t published = s.readFrames.load(relaxed);
        if (cursor - published <= MAX_QUEUED || written - published > MAX_QUEUED)
            s.readFrames.store(cursor, std::memory_order_release);
        s.micPeak.store(micPeak, relaxed);
        s.outPeak.store(outPeak, relaxed);
        s.effectBeat.fetch_add(1, relaxed);
        return outPeak;
    }

private:
    double fraction = 0; // Position between two ring frames, for streams not at RING_RATE.
    uint32_t appBeat, staleFrames, rate;
    float gain = 1.0f;
    Limiter limiter;

    static float sample(const Shared& s, uint64_t frame, size_t channel) {
        return sanitize(s.ring[(frame & (RING_FRAMES - 1)) * 2 + channel].load(std::memory_order_relaxed));
    }

    static float read(const Shared& s, uint64_t at, size_t channel, uint64_t width, double pace, float between) {
        if (pace == 1.0) return sample(s, at, channel);
        float sum = 0;
        for (uint64_t n = 0; n < width; n++) {
            const float a = sample(s, at + n, channel), b = sample(s, at + n + 1, channel);
            sum += a + (b - a) * between;
        }
        return sum / width;
    }
};
