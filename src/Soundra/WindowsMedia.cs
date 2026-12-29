using System.Runtime.InteropServices;

namespace Soundra;

/// <summary>
/// Decodes whatever Windows itself can play, including the sound of videos.
/// NAudio's own reader fails on AMR inside 3GP files, and misses that HE-AAC changes
/// its format on the way, so this talks to Media Foundation directly.
/// </summary>
static unsafe partial class WindowsMedia
{
    const uint AllStreams = 0xFFFFFFFE, FirstAudio = 0xFFFFFFFD;
    const uint EndOfStream = 2, FormatChanged = 0x20;

    static readonly Guid MajorType = new("48eba18e-f8c9-4687-bf11-0a74c9f96a8f");
    static readonly Guid Subtype = new("f7e34c9a-42e8-4714-b74b-cb29d72c35e5");
    static readonly Guid Channels = new("37e48bf5-645e-4c5b-89de-ada9e29b696a");
    static readonly Guid Rate = new("5faeeae7-0290-4c31-9e8a-c534f68d9dba");
    static readonly Guid Bits = new("f2deb57f-40fa-4764-aa33-ed4f2d1ff669");
    static readonly Guid Audio = new("73647561-0000-0010-8000-00aa00389b71");
    static readonly Guid Pcm = new("00000001-0000-0010-8000-00aa00389b71");
    static readonly Guid Float = new("00000003-0000-0010-8000-00aa00389b71");

    public static void Decode(string path, Collector to)
    {
        // Windows "N" editions lack these libraries; the caller treats that as an unknown format.
        Check(MFStartup(0x20070, 1)); // Never shut down: repeated calls are only counted.
        Check(MFCreateSourceReaderFromURL(path, 0, out var reader));
        try
        {
            var set = (delegate* unmanaged<nint, uint, int, int>)Method(reader, 4); // SetStreamSelection
            Check(set(reader, AllStreams, 0));
            Check(set(reader, FirstAudio, 1));
            // Some decoders only offer 16-bit samples.
            if (Request(reader, Float) < 0) Check(Request(reader, Pcm));
            Read(reader, to);
        }
        finally { Marshal.Release(reader); }
    }

    static int Request(nint reader, in Guid subtype)
    {
        Check(MFCreateMediaType(out var type));
        try
        {
            var set = (delegate* unmanaged<nint, in Guid, in Guid, int>)Method(type, 24); // SetGUID
            Check(set(type, in MajorType, in Audio));
            Check(set(type, in Subtype, in subtype));
            return ((delegate* unmanaged<nint, uint, nint, nint, int>)Method(reader, 7))(reader, FirstAudio, 0, type);
        }
        finally { Marshal.Release(type); }
    }

    static void Read(nint reader, Collector to)
    {
        var format = CurrentFormat(reader);
        var read = (delegate* unmanaged<nint, uint, uint, uint*, uint*, long*, nint*, int>)Method(reader, 9);
        var block = Array.Empty<float>();
        while (true)
        {
            uint stream, flags;
            long time;
            nint sample = 0;
            Check(read(reader, FirstAudio, 0, &stream, &flags, &time, &sample));
            try
            {
                if ((flags & FormatChanged) != 0) format = CurrentFormat(reader);
                if (sample != 0) Push(sample, format, ref block, to);
            }
            finally { if (sample != 0) Marshal.Release(sample); }
            if ((flags & EndOfStream) != 0) return;
        }
    }

    static void Push(nint sample, (int Channels, int Rate, bool Float) format, ref float[] block, Collector to)
    {
        nint buffer;
        Check(((delegate* unmanaged<nint, nint*, int>)Method(sample, 41))(sample, &buffer)); // ConvertToContiguousBuffer
        try
        {
            byte* data;
            uint capacity, length;
            Check(((delegate* unmanaged<nint, byte**, uint*, uint*, int>)Method(buffer, 3))(buffer, &data, &capacity, &length));
            try
            {
                if (format.Float)
                {
                    to.Push(new ReadOnlySpan<float>(data, (int)length / 4), format.Channels, format.Rate);
                    return;
                }
                var samples = new ReadOnlySpan<short>(data, (int)length / 2);
                if (block.Length < samples.Length) block = new float[samples.Length];
                for (var i = 0; i < samples.Length; i++) block[i] = samples[i] / 32768f;
                to.Push(block.AsSpan(0, samples.Length), format.Channels, format.Rate);
            }
            finally { ((delegate* unmanaged<nint, int>)Method(buffer, 4))(buffer); } // Unlock
        }
        finally { Marshal.Release(buffer); }
    }

    static (int Channels, int Rate, bool Float) CurrentFormat(nint reader)
    {
        nint type;
        Check(((delegate* unmanaged<nint, uint, nint*, int>)Method(reader, 6))(reader, FirstAudio, &type));
        try
        {
            Guid subtype;
            Check(((delegate* unmanaged<nint, in Guid, Guid*, int>)Method(type, 10))(type, in Subtype, &subtype));
            var isFloat = subtype == Float;
            if (Number(type, Bits) != (isFloat ? 32 : 16)) throw new InvalidDataException();
            return (Number(type, Channels), Number(type, Rate), isFloat);
        }
        finally { Marshal.Release(type); }
    }

    static int Number(nint type, in Guid key)
    {
        int value;
        Check(((delegate* unmanaged<nint, in Guid, int*, int>)Method(type, 7))(type, in key, &value)); // GetUINT32
        return value;
    }

    /// <summary>A COM method, by its position in the interface's table in the Windows SDK.</summary>
    static void* Method(nint instance, int index) => (*(void***)instance)[index];

    static void Check(int result) => Marshal.ThrowExceptionForHR(result);

    [LibraryImport("mfplat"), DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static partial int MFStartup(uint version, uint flags);

    [LibraryImport("mfplat"), DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static partial int MFCreateMediaType(out nint type);

    [LibraryImport("mfreadwrite", StringMarshalling = StringMarshalling.Utf16)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static partial int MFCreateSourceReaderFromURL(string url, nint attributes, out nint reader);
}
