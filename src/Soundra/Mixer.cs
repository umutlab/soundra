using System.Collections.Concurrent;

namespace Soundra;

/// <summary>Instant-attack, slow-release peak limiter. The same as in the effect's mixer.h.</summary>
sealed class Limiter(int rate)
{
    const float Ceiling = 0.97f;
    readonly float release = 1 - MathF.Exp(-1 / (0.12f * rate));
    float gain = 1;

    public float Next(float peak)
    {
        gain += (1 - gain) * release;
        if (gain > 0.9999f) gain = 1;
        if (peak * gain > Ceiling) gain = Ceiling / peak;
        return gain;
    }
}

/// <summary>
/// One output's set of playing sounds at 48 kHz. The microphone feed and the user's own
/// speakers each own a bus, so their clocks never have to agree. <see cref="Render"/> and
/// <see cref="Progress"/> belong to one thread; the rest may be called from any.
/// </summary>
sealed class Bus
{
    public const int Rate = 48_000;
    const int MaxVoices = 32;
    const float FadeStep = 1 / (0.012f * Rate);

    sealed class Voice
    {
        public required long Sound;
        public required Clip Clip;
        public required float Gain;
        public double Position;
        public float Fade = 1;
        public bool Stopping;
        public bool Ended => Fade <= 0 || Position >= Clip.Frames;
    }

    readonly ConcurrentQueue<Action> commands = new();
    readonly List<Voice> voices = new(MaxVoices);
    readonly Limiter limiter = new(Rate);
    volatile float volume;

    public float Volume { set => volume = value; }
    public bool IsPlaying => voices.Count > 0;

    public void Play(long sound, Clip clip, float gain) => commands.Enqueue(() =>
    {
        if (voices.Count == MaxVoices) voices.RemoveAt(0);
        voices.Add(new() { Sound = sound, Clip = clip, Gain = gain });
    });

    public void SetGain(long sound, float gain) => commands.Enqueue(() =>
    {
        foreach (var voice in voices) if (voice.Sound == sound) voice.Gain = gain;
    });

    public void Stop(long sound) => commands.Enqueue(() =>
    {
        foreach (var voice in voices) if (voice.Sound == sound) voice.Stopping = true;
    });

    public void StopAll() => commands.Enqueue(() =>
    {
        foreach (var voice in voices) voice.Stopping = true;
    });

    /// <summary>Forgets everything playing or waiting. Only while nothing renders.</summary>
    public void Clear()
    {
        commands.Clear();
        voices.Clear();
    }

    /// <summary>Every sound that is not fading out, with its progress from 0 to 1.</summary>
    public Playing[] Progress() =>
        [.. voices.Where(v => !v.Stopping).Select(v => new Playing(v.Sound, (float)Math.Min(v.Position / v.Clip.Frames, 1)))];

    /// <summary>Overwrites <paramref name="output"/> with interleaved stereo and returns its peak.</summary>
    public float Render(Span<float> output)
    {
        while (commands.TryDequeue(out var command)) command();
        output.Clear();
        foreach (var voice in voices)
        {
            var step = (double)voice.Clip.Rate / Rate;
            for (var i = 0; i + 1 < output.Length; i += 2)
            {
                if (voice.Stopping) voice.Fade -= FadeStep;
                if (voice.Ended) break;
                var gain = voice.Gain * volume * voice.Fade;
                output[i] += Interpolate(voice.Clip, voice.Position, 0) * gain;
                output[i + 1] += Interpolate(voice.Clip, voice.Position, 1) * gain;
                voice.Position += step;
            }
        }
        voices.RemoveAll(v => v.Ended);

        var peak = 0f;
        for (var i = 0; i + 1 < output.Length; i += 2)
        {
            var frame = Math.Max(Math.Abs(output[i]), Math.Abs(output[i + 1]));
            var gain = limiter.Next(frame);
            output[i] *= gain;
            output[i + 1] *= gain;
            peak = Math.Max(peak, frame * gain);
        }
        return peak;
    }

    /// <summary>Cubic Hermite interpolation; exact on whole positions.</summary>
    static float Interpolate(Clip clip, double position, int channel)
    {
        var index = (int)position;
        var t = (float)(position - index);
        var last = clip.Frames - 1;
        float At(int i) => clip.Samples[Math.Clamp(i, 0, last) * 2 + channel];
        float a = At(index - 1), b = At(index), c = At(index + 1), d = At(index + 2);
        var c1 = 0.5f * (c - a);
        var c2 = a - 2.5f * b + 2 * c - 0.5f * d;
        var c3 = 0.5f * (d - a) + 1.5f * (b - c);
        return ((c3 * t + c2) * t + c1) * t + b;
    }
}
