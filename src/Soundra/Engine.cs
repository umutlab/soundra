using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
using NAudio.CoreAudioApi;
using NAudio.Wave;

namespace Soundra;

record Playing(long Sound, float Progress);

/// <param name="Live">Some program is using the microphone right now.</param>
record Status(bool Live, float MicPeak, float SendPeak, Playing[] Playing, string? MonitorError);

record Device(string Id, string Name);

/// <param name="Id">The endpoint's GUID with braces, as in the registry.</param>
record Microphone(string Id, string Name, bool IsDefault);

/// <summary>Feeds the microphone effect and the user's own speakers.</summary>
sealed class Engine : IDisposable
{
    /// <summary>Queued ahead of the effect; covers one 10 ms engine period plus timer jitter.</summary>
    const int LatencyFrames = Bus.Rate * 35 / 1000;

    readonly Bus send = new(), monitor = new();
    readonly AutoResetEvent monitorChanged = new(false);
    readonly Thread feeder, speaker;
    volatile Status status = new(false, 0, 0, [], null);
    volatile string? monitorError, outputDevice;
    volatile float micGain = 1, duckedGain = 1;
    volatile bool quit;

    public Engine(Settings settings)
    {
        SetLevels(settings);
        outputDevice = settings.OutputDevice;
        feeder = new(FeedMicrophone) { Name = "soundra-mic", IsBackground = true, Priority = ThreadPriority.Highest };
        speaker = new(RunMonitor) { Name = "soundra-monitor", IsBackground = true };
        feeder.Start();
        speaker.Start();
    }

    public Status Status => status with { MonitorError = monitorError };

    public void SetLevels(Settings s)
    {
        send.Volume = s.SendVolume;
        monitor.Volume = s.MonitorVolume;
        micGain = s.MicVolume;
        duckedGain = s.Duck ? s.MicVolume * s.DuckLevel : s.MicVolume;
    }

    public void SetOutput(string? device)
    {
        outputDevice = device;
        monitorChanged.Set();
    }

    public void Play(long sound, Clip clip, float gain)
    {
        send.Play(sound, clip, gain);
        monitor.Play(sound, clip, gain);
    }

    /// <summary>Plays for the user only.</summary>
    public void Preview(long sound, Clip clip, float gain) => monitor.Play(sound, clip, gain);

    public void SetGain(long sound, float gain)
    {
        send.SetGain(sound, gain);
        monitor.SetGain(sound, gain);
    }

    public void Stop(long sound)
    {
        send.Stop(sound);
        monitor.Stop(sound);
    }

    public void StopAll()
    {
        send.StopAll();
        monitor.StopAll();
    }

    public void Dispose()
    {
        quit = true;
        monitorChanged.Set();
        feeder.Join();
        speaker.Join();
    }

    void FeedMicrophone()
    {
        using var timer = new PreciseTimer(milliseconds: 5);
        Link? link = null;
        var clock = Stopwatch.StartNew();
        TimeSpan now = default, nextAttempt = default, lastBeatAt = TimeSpan.MinValue;
        uint lastBeat = 0;
        var idleDebt = 0.0;
        var buffer = new float[Bus.Rate]; // Half a second; more is never asked for.

        while (!quit)
        {
            timer.Wait();
            var elapsed = clock.Elapsed - now;
            now = clock.Elapsed;

            if (link is null && now >= nextAttempt)
            {
                nextAttempt = now + TimeSpan.FromSeconds(1);
                link = Link.Open();
                lastBeat = link?.EffectBeat ?? 0;
            }

            var live = false;
            if (link is not null)
            {
                if (link.EffectBeat != lastBeat)
                {
                    lastBeat = link.EffectBeat;
                    lastBeatAt = now;
                }
                live = lastBeatAt != TimeSpan.MinValue && now - lastBeatAt < TimeSpan.FromMilliseconds(250);
                link.Beat(send.IsPlaying ? duckedGain : micGain);
                if (live)
                {
                    var block = buffer.AsSpan(0, link.Wanted(LatencyFrames) * 2);
                    send.Render(block);
                    link.Push(block);
                }
            }
            if (!live)
            {
                // Nobody is listening: keep time, so progress and endings stay correct.
                idleDebt += Math.Min(elapsed.TotalSeconds, 0.4) * Bus.Rate;
                var frames = (int)idleDebt;
                idleDebt -= frames;
                send.Render(buffer.AsSpan(0, frames * 2));
            }
            status = new(live, live ? link!.MicPeak : 0, live ? link!.OutPeak : 0, send.Progress(), null);
        }
        link?.Dispose();
    }

    /// <summary>Keeps a stream open on the chosen speakers, or on the default ones while those are unplugged.</summary>
    void RunMonitor()
    {
        using var devices = new MMDeviceEnumerator();
        WasapiPlayer? player = null;
        string? playingOn = null;
        var failed = false;
        while (!quit)
        {
            try
            {
                using var device = FindOutput(devices);
                if (failed || device.ID != playingOn)
                {
                    failed = false;
                    player?.Dispose();
                    player = null;
                    player = new WasapiPlayerBuilder().WithDevice(device).WithLatency(30).Build();
                    player.PlaybackStopped += (_, e) =>
                    {
                        if (e.Exception is null) return;
                        failed = true;
                        monitorChanged.Set();
                    };
                    player.Init(new MonitorSource(monitor));
                    player.Play();
                    playingOn = device.ID;
                }
                monitorError = null;
            }
            catch (Exception e) when (e is COMException or InvalidOperationException or NotSupportedException)
            {
                player?.Dispose();
                player = null;
                playingOn = null;
                // Nobody heard these; do not play them late.
                monitor.Clear();
                monitorError = "Ses çıkış aygıtı açılamadı.";
            }
            // Also notices when devices are plugged in or the default one changes.
            monitorChanged.WaitOne(TimeSpan.FromSeconds(3));
            if (failed) Thread.Sleep(500);
        }
        player?.Dispose();
    }

    MMDevice FindOutput(MMDeviceEnumerator devices)
    {
        if (outputDevice is { } id)
        {
            try
            {
                var device = devices.GetDevice(id);
                if (device.State == DeviceState.Active) return device;
                device.Dispose();
            }
            catch (Exception e) when (e is COMException or ArgumentException) { }
        }
        return devices.GetDefaultAudioEndpoint(DataFlow.Render, Role.Multimedia);
    }

    sealed class MonitorSource(Bus bus) : ISampleProvider
    {
        // Windows converts this to whatever the speakers use.
        public WaveFormat WaveFormat { get; } = WaveFormat.CreateIeeeFloatWaveFormat(Bus.Rate, 2);

        public int Read(Span<float> buffer)
        {
            bus.Render(buffer);
            return buffer.Length;
        }
    }

    public static Device[] Outputs()
    {
        using var devices = new MMDeviceEnumerator();
        return [.. devices.EnumerateAudioEndPoints(DataFlow.Render, DeviceState.Active)
            .Select(d => new Device(d.ID, d.FriendlyName))];
    }

    public static Microphone[] Microphones()
    {
        using var devices = new MMDeviceEnumerator();
        var normal = devices.HasDefaultAudioEndpoint(DataFlow.Capture, Role.Console)
            ? devices.GetDefaultAudioEndpoint(DataFlow.Capture, Role.Console).ID
            : null;
        return [.. devices.EnumerateAudioEndPoints(DataFlow.Capture, DeviceState.Active)
            .Select(d => new Microphone(d.ID[d.ID.LastIndexOf('{')..], d.FriendlyName, d.ID == normal))];
    }
}

/// <summary>
/// Ticks every few milliseconds. Thread.Sleep takes up to 16, and Windows 11 ignores
/// requests for a finer clock from programs whose window is hidden.
/// </summary>
sealed partial class PreciseTimer : IDisposable
{
    const uint HighResolution = 2, AllAccess = 0x1F0003;

    sealed class Handle : WaitHandle
    {
        public Handle(SafeWaitHandle handle) => SafeWaitHandle = handle;
    }

    readonly Handle handle;

    public PreciseTimer(int milliseconds)
    {
        var timer = CreateWaitableTimerExW(0, null, HighResolution, AllAccess);
        if (timer.IsInvalid) throw new Win32Exception();
        handle = new(timer);
        long due = -milliseconds * 10_000L;
        if (!SetWaitableTimer(timer, in due, milliseconds, 0, 0, false)) throw new Win32Exception();
    }

    public void Wait() => handle.WaitOne();
    public void Dispose() => handle.Dispose();

    [LibraryImport("kernel32", SetLastError = true, StringMarshalling = StringMarshalling.Utf16)]
    private static partial SafeWaitHandle CreateWaitableTimerExW(nint security, string? name, uint flags, uint access);

    [LibraryImport("kernel32", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool SetWaitableTimer(SafeWaitHandle timer, in long due, int period, nint routine, nint argument,
        [MarshalAs(UnmanagedType.Bool)] bool resume);
}
