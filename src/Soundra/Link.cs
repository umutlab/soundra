using System.IO.MemoryMappedFiles;
using System.Runtime.InteropServices;

namespace Soundra;

/// <summary>
/// The memory shared with the microphone effect, which runs inside Windows' audio engine.
/// Holding it open keeps it alive when Windows restarts that engine.
/// </summary>
sealed unsafe class Link : IDisposable
{
    const uint Magic = 0x53524E44, Version = 1;
    const int RingFrames = 1 << 15;
    const ulong MaxQueued = RingFrames / 2;

    /// <summary>Keep in sync with mixer.h. The ring of stereo samples follows it.</summary>
    [StructLayout(LayoutKind.Explicit, Size = 48)]
    struct Header
    {
        [FieldOffset(0)] public uint Magic;
        [FieldOffset(4)] public uint Version;
        [FieldOffset(8)] public uint EffectBeat;
        [FieldOffset(16)] public ulong ReadFrames;
        [FieldOffset(24)] public float MicPeak;
        [FieldOffset(28)] public float OutPeak;
        [FieldOffset(32)] public ulong WriteFrames;
        [FieldOffset(40)] public uint AppBeat;
        [FieldOffset(44)] public float MicGain;
    }

    const long Size = 48 + RingFrames * 8;

    readonly MemoryMappedFile section;
    readonly MemoryMappedViewAccessor view;
    readonly Header* header;
    readonly float* ring;

    Link(MemoryMappedFile section)
    {
        this.section = section;
        view = section.CreateViewAccessor(0, Size);
        byte* start = null;
        view.SafeMemoryMappedViewHandle.AcquirePointer(ref start);
        header = (Header*)start;
        ring = (float*)(start + sizeof(Header));
    }

    /// <summary>Null until the effect is installed and some program has used the microphone.</summary>
    public static Link? Open(string name = @"Global\SoundraMicLinkV1")
    {
        MemoryMappedFile? section = null;
        try
        {
            section = MemoryMappedFile.OpenExisting(name, MemoryMappedFileRights.ReadWrite);
            var link = new Link(section);
            if (Volatile.Read(ref link.header->Magic) == Magic && link.header->Version == Version)
            {
                link.SilenceLeftovers();
                return link;
            }
            link.Dispose();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            section?.Dispose();
        }
        return null;
    }

    public uint EffectBeat => Volatile.Read(ref header->EffectBeat);
    public float MicPeak => Peak(Volatile.Read(ref header->MicPeak));
    public float OutPeak => Peak(Volatile.Read(ref header->OutPeak));

    /// <summary>Tells the effect that the app is alive, and how loud the microphone should be.</summary>
    public void Beat(float micGain)
    {
        Volatile.Write(ref header->MicGain, micGain);
        Volatile.Write(ref header->AppBeat, header->AppBeat + 1);
    }

    /// <summary>How many frames to write to keep <paramref name="latency"/> frames queued.</summary>
    public int Wanted(int latency)
    {
        var queued = unchecked(header->WriteFrames - Volatile.Read(ref header->ReadFrames));
        return queued > MaxQueued || queued > (ulong)latency ? 0 : latency - (int)queued;
    }

    /// <summary>Appends interleaved stereo frames. Only one instance of the program may write.</summary>
    public void Push(ReadOnlySpan<float> samples)
    {
        var start = header->WriteFrames;
        for (var i = 0; i < samples.Length; i++)
            ring[(int)(unchecked(start * 2 + (ulong)i) & (RingFrames * 2 - 1))] = samples[i];
        Volatile.Write(ref header->WriteFrames, unchecked(start + (ulong)samples.Length / 2));
    }

    /// <summary>Frames from an earlier run of the program must not be heard now.</summary>
    void SilenceLeftovers() => new Span<float>(ring, RingFrames * 2).Clear();

    static float Peak(float value) => float.IsFinite(value) ? Math.Clamp(value, 0, 1) : 0;

    public void Dispose()
    {
        view.SafeMemoryMappedViewHandle.ReleasePointer();
        view.Dispose();
        section.Dispose();
    }
}
