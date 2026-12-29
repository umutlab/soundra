using System.Text;
using NAudio.Wave;

namespace Soundra;

/// <summary>An error whose message is shown to the user as it is.</summary>
class UserError(string message) : Exception(message);

/// <summary>A fully decoded sound: interleaved stereo at its original sample rate.</summary>
sealed class Clip(float[] samples, int rate)
{
    public float[] Samples => samples;
    public int Rate => rate;
    public int Frames => samples.Length / 2;
    public float Seconds => (float)Frames / rate;

    /// <summary>Peak of each of up to 48 equal slices, scaled so the loudest is 255.</summary>
    public byte[] Outline()
    {
        var slice = Math.Max(1, (Frames + 47) / 48) * 2;
        var peaks = samples.Chunk(slice).Select(c => c.Max(MathF.Abs)).ToArray();
        var top = peaks.Append(1e-6f).Max();
        return [.. peaks.Select(p => (byte)(p / top * 255))];
    }
}

/// <summary>Gathers decoded blocks into one stereo clip, within the limits below.</summary>
sealed class Collector
{
    const int MaxSeconds = 10 * 60;
    /// <summary>Bounds memory even for files that claim a very high sample rate.</summary>
    const int MaxFrames = MaxSeconds * 48_000;

    readonly List<float> samples = [];
    int rate;

    public int Frames => samples.Count / 2;

    public void Push(ReadOnlySpan<float> interleaved, int channels, int blockRate)
    {
        if (channels < 1 || blockRate is < 4_000 or > 384_000) throw new InvalidDataException();
        if (rate == 0) rate = blockRate;
        if (rate != blockRate) throw new InvalidDataException();
        var right = Math.Min(channels, 2) - 1;
        for (var i = 0; i + channels <= interleaved.Length; i += channels)
        {
            samples.Add(Clean(interleaved[i]));
            samples.Add(Clean(interleaved[i + right]));
        }
        if (Frames > Math.Min(MaxFrames, (long)MaxSeconds * rate))
            throw new UserError("Ses çok uzun (en fazla 10 dakika).");
    }

    /// <summary>Keeps only the first <paramref name="frames"/> frames.</summary>
    public void Trim(long frames)
    {
        if (frames < Frames) samples.RemoveRange((int)frames * 2, samples.Count - (int)frames * 2);
    }

    public Clip? Finish() => samples.Count > 0 ? new Clip([.. samples], rate) : null;

    static float Clean(float s) => float.IsFinite(s) ? Math.Clamp(s, -1, 1) : 0;
}

static class Decoder
{
    /// <summary>Sound files, then videos whose sound can be used.</summary>
    public static readonly string[] Extensions =
    [
        "mp3", "mp2", "mp1", "mpga", "wav", "wave", "ogg", "oga", "opus", "flac", "m4a", "m4b",
        "m4r", "aac", "aif", "aiff", "aifc", "caf", "wma", "asf", "amr", "ac3", "ec3", "mka", "weba",
        "mp4", "m4v", "mov", "webm", "mkv", "avi", "wmv", "3gp", "3g2", "3gpp", "ogx",
    ];
    const long MaxFileBytes = 200 * 1024 * 1024;

    public static Clip Decode(string path)
    {
        try
        {
            using var file = File.OpenRead(path);
            if (file.Length > MaxFileBytes) throw new UserError("Dosya çok büyük (en fazla 200 MB).");
            var start = new byte[4];
            file.ReadAtLeast(start, 4, throwOnEndOfStream: false);
            file.Position = 0;
            // Windows cannot open these containers, or only some of what they can hold.
            Action<Collector>? own = Encoding.ASCII.GetString(start) switch
            {
                "RIFF" => to => Wav(file, to),
                "OggS" => to => Ogg.Decode(file, to),
                "FORM" => to => PcmFiles.Aiff(file, to),
                "caff" => to => PcmFiles.Caf(file, to),
                _ => null,
            };
            return (own is null ? null : Try(own)) ?? Try(to => WindowsMedia.Decode(path, to))
                ?? throw new UserError("Bu ses biçimi desteklenmiyor ya da dosyada çalınacak ses yok.");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            throw new UserError($"Dosya açılamadı: {e.Message}");
        }
    }

    static Clip? Try(Action<Collector> decode)
    {
        var collector = new Collector();
        try { decode(collector); }
        catch (UserError) { throw; }
        // The decoders throw all sorts of things on damaged files; keep what came before the damage.
        catch (Exception) { }
        return collector.Finish();
    }

    static void Wav(Stream file, Collector to)
    {
        using var wav = new WaveFileReader(file);
        var plain = wav.WaveFormat.Encoding is WaveFormatEncoding.Pcm or WaveFormatEncoding.IeeeFloat
            or WaveFormatEncoding.Extensible;
        // The rest (A-law, ADPCM and so on) goes through the converters built into Windows.
        using var source = plain ? wav : WaveFormatConversionStream.CreatePcmStream(wav);
        var samples = source.ToSampleProvider();
        var (channels, rate) = (samples.WaveFormat.Channels, samples.WaveFormat.SampleRate);
        var block = new float[channels * 4096];
        for (int count; (count = samples.Read(block.AsSpan())) > 0;)
            to.Push(block.AsSpan(0, count), channels, rate);
    }

    /// <summary>For formats that Windows knows, but not in the container they came in.</summary>
    public static void Rewrapped(string extension, Collector to, Action<Stream> write)
    {
        var path = Path.Combine(Path.GetTempPath(), $"soundra-{Guid.NewGuid():N}.{extension}");
        try
        {
            using (var file = File.Create(path)) write(file);
            WindowsMedia.Decode(path, to);
        }
        finally { File.Delete(path); }
    }
}
