using System.Buffers.Binary;
using System.Text;
using Concentus;
using NAudio.Codecs;

namespace Soundra;

/// <summary>OGG files: Opus (WhatsApp and Discord voice messages), Vorbis and FLAC.</summary>
static class Ogg
{
    record Page(uint Serial, bool First, long Granule, byte[] Lacing, byte[] Body);

    public static void Decode(Stream file, Collector to)
    {
        var packets = new List<byte[]>();
        long end = 0;
        uint? chosen = null;
        using var partial = new MemoryStream();
        foreach (var page in Pages(file))
        {
            if (chosen is null)
            {
                if (!page.First) return;
                if (page.Body.AsSpan().StartsWith("\x01vorbis"u8))
                {
                    file.Position = 0;
                    Vorbis(file, to);
                    return;
                }
                if (IsOpus(page.Body) || IsFlac(page.Body)) chosen = page.Serial;
            }
            if (page.Serial != chosen) continue; // For example the picture of a video.
            if (page.Granule >= 0) end = page.Granule;
            var at = 0;
            foreach (var length in page.Lacing)
            {
                partial.Write(page.Body, at, length);
                at += length;
                if (length == 255) continue; // The packet goes on in the next segment.
                packets.Add(partial.ToArray());
                partial.SetLength(0);
            }
        }
        if (packets.Count == 0) return;
        if (IsOpus(packets[0])) Opus(packets, end, to);
        // Without the 9 bytes that OGG adds, the packets form a normal FLAC file.
        else Decoder.Rewrapped("flac", to, flac =>
        {
            flac.Write(packets[0].AsSpan(9));
            foreach (var packet in packets.Skip(1)) flac.Write(packet);
        });
    }

    static bool IsOpus(ReadOnlySpan<byte> packet) => packet.StartsWith("OpusHead"u8);
    static bool IsFlac(ReadOnlySpan<byte> packet) => packet.StartsWith("\x7F"u8) && packet[1..].StartsWith("FLAC"u8);

    static IEnumerable<Page> Pages(Stream file)
    {
        var header = new byte[27];
        while (file.ReadAtLeast(header, 27, false) == 27 && header.AsSpan().StartsWith("OggS"u8))
        {
            var lacing = new byte[header[26]];
            if (file.ReadAtLeast(lacing, lacing.Length, false) < lacing.Length) yield break;
            var body = new byte[lacing.Sum(l => l)];
            if (file.ReadAtLeast(body, body.Length, false) < body.Length) yield break;
            yield return new Page(BitConverter.ToUInt32(header, 14), (header[5] & 2) != 0,
                BitConverter.ToInt64(header, 6), lacing, body);
        }
    }

    static void Vorbis(Stream file, Collector to)
    {
        using var reader = new NVorbis.VorbisReader(file, closeOnDispose: false);
        var block = new float[reader.Channels * 4096];
        for (int count; (count = reader.ReadSamples(block, 0, block.Length)) > 0;)
            to.Push(block.AsSpan(0, count), reader.Channels, reader.SampleRate);
    }

    static void Opus(List<byte[]> packets, long end, Collector to)
    {
        const int Rate = 48_000, LongestPacket = Rate * 120 / 1000;
        var head = packets[0];
        int channels = head[9], skip = BitConverter.ToUInt16(head, 10);
        var length = end - skip;
        var gain = MathF.Pow(10, BitConverter.ToInt16(head, 16) / (20f * 256));
        var simple = head[18] == 0; // Mono or stereo; other files list their streams.
        var mapping = simple ? [0, 1] : head[21..(21 + channels)];
        // Otherwise it would search for an opus.dll to load.
        OpusCodecFactory.AttemptToUseNativeLibrary = false;
        using var decoder = OpusCodecFactory.CreateMultiStreamDecoder(Rate, channels, simple ? 1 : head[19],
            simple ? channels - 1 : head[20], mapping[..channels]);
        var block = new float[LongestPacket * channels];
        foreach (var packet in packets.Skip(2)) // After the header and the tags.
        {
            int frames;
            try { frames = decoder.DecodeMultistream(packet, block, LongestPacket, false); }
            catch (OpusException) { continue; }
            foreach (ref var sample in block.AsSpan(0, frames * channels)) sample *= gain;
            var skipped = Math.Min(skip, frames);
            skip -= skipped;
            to.Push(block.AsSpan(skipped * channels, (frames - skipped) * channels), channels, Rate);
        }
        if (length > 0) to.Trim(length); // The last packet is padded.
    }
}

/// <summary>Apple's AIFF and CAF files, which hold plain samples or, in CAF, Apple Lossless.</summary>
static class PcmFiles
{
    enum Kind { Integer, Float, ALaw, MuLaw }
    record Format(Kind Kind, int Bits, bool BigEndian, int Channels, double Rate);

    public static void Aiff(Stream file, Collector to)
    {
        var reader = new BinaryReader(file);
        file.Position = 8;
        var compressed = Text(reader) == "AIFC";
        Format? format = null;
        (long At, long Length)? data = null;
        while (file.Length - file.Position >= 8 && (format is null || data is null))
        {
            var name = Text(reader);
            long length = Big(reader.ReadUInt32()), next = file.Position + length + (length & 1);
            if (name == "COMM")
            {
                int channels = Big(reader.ReadUInt16());
                file.Position += 4;
                int bits = Big(reader.ReadUInt16()), exponent = Big(reader.ReadUInt16()) & 0x7FFF;
                // An 80-bit number, which .NET has no type for.
                var rate = Math.ScaleB(Big(reader.ReadUInt64()), exponent - 16383 - 63);
                var type = compressed ? Text(reader) : "NONE";
                format = type switch
                {
                    "NONE" or "twos" or "in24" or "in32" => new(Kind.Integer, bits, true, channels, rate),
                    "sowt" => new(Kind.Integer, bits, false, channels, rate),
                    "fl32" or "FL32" => new(Kind.Float, 32, true, channels, rate),
                    "fl64" or "FL64" => new(Kind.Float, 64, true, channels, rate),
                    "alaw" or "ALAW" => new(Kind.ALaw, 8, true, channels, rate),
                    "ulaw" or "ULAW" => new(Kind.MuLaw, 8, true, channels, rate),
                    _ => throw new InvalidDataException(),
                };
            }
            else if (name == "SSND")
            {
                var offset = Big(reader.ReadUInt32());
                data = (file.Position + 4 + offset, length - 8 - offset);
            }
            file.Position = next;
        }
        if (format is null || data is null) return;
        file.Position = data.Value.At;
        Samples(file, data.Value.Length, format, to);
    }

    public static void Caf(Stream file, Collector to)
    {
        var reader = new BinaryReader(file);
        file.Position = 8;
        double rate = 0;
        var type = "";
        uint flags = 0, perPacket = 0;
        int channels = 0, bits = 0;
        byte[] cookie = [], table = [];
        (long At, long Length)? data = null;
        while (file.Length - file.Position >= 12)
        {
            var name = Text(reader);
            var length = (long)Big(reader.ReadUInt64());
            var start = file.Position;
            // A recording that was cut off says -1: everything up to the end.
            if (length < 0 || length > file.Length - start) length = file.Length - start;
            if (name == "desc")
            {
                rate = BitConverter.UInt64BitsToDouble(Big(reader.ReadUInt64()));
                type = Text(reader);
                flags = Big(reader.ReadUInt32());
                file.Position += 4;
                perPacket = Big(reader.ReadUInt32());
                channels = (int)Big(reader.ReadUInt32());
                bits = (int)Big(reader.ReadUInt32());
            }
            else if (name == "kuki") cookie = reader.ReadBytes((int)length);
            else if (name == "pakt") table = reader.ReadBytes((int)length);
            else if (name == "data") data = (start + 4, length - 4);
            file.Position = start + length;
        }
        if (data is null) return;
        file.Position = data.Value.At;
        if (type == "alac")
        {
            var sizes = PacketSizes(table);
            Decoder.Rewrapped("m4a", to, m4a => AppleLossless(m4a, file, cookie, sizes, perPacket, channels, bits, rate));
            return;
        }
        Samples(file, data.Value.Length, type switch
        {
            "lpcm" => new((flags & 1) != 0 ? Kind.Float : Kind.Integer, bits, (flags & 2) == 0, channels, rate),
            "alaw" => new(Kind.ALaw, 8, true, channels, rate),
            "ulaw" => new(Kind.MuLaw, 8, true, channels, rate),
            _ => throw new InvalidDataException(),
        }, to);
    }

    static void Samples(Stream file, long length, Format f, Collector to)
    {
        var size = (f.Bits + 7) / 8;
        if (f.Channels is < 1 or > 64 || (f.Kind == Kind.Float ? size is not (4 or 8) : size is < 1 or > 4))
            throw new InvalidDataException();
        var bytes = new byte[f.Channels * size * 4096];
        var block = new float[f.Channels * 4096];
        while (length > 0)
        {
            var count = file.ReadAtLeast(bytes.AsSpan(0, (int)Math.Min(bytes.Length, length)), 1, false);
            // Also completes a frame that a short read has split.
            if (count > 0 && count < Math.Min(bytes.Length, length))
                count += file.ReadAtLeast(bytes.AsSpan(count, (int)Math.Min(bytes.Length, length) - count),
                    (int)Math.Min(bytes.Length, length) - count, false);
            if (count < f.Channels * size) return;
            length -= count;
            var samples = count / size;
            for (var i = 0; i < samples; i++) block[i] = Sample(bytes.AsSpan(i * size, size), f);
            to.Push(block.AsSpan(0, samples), f.Channels, (int)Math.Round(f.Rate));
        }
    }

    static float Sample(Span<byte> bytes, Format f)
    {
        if (f.Kind == Kind.ALaw) return ALawDecoder.ALawToLinearSample(bytes[0]) / 32768f;
        if (f.Kind == Kind.MuLaw) return MuLawDecoder.MuLawToLinearSample(bytes[0]) / 32768f;
        if (!f.BigEndian) bytes.Reverse();
        if (f.Kind == Kind.Float)
            return bytes.Length == 4
                ? BinaryPrimitives.ReadSingleBigEndian(bytes)
                : (float)BinaryPrimitives.ReadDoubleBigEndian(bytes);
        var value = 0;
        foreach (var b in bytes) value = value << 8 | b;
        return (value << (32 - 8 * bytes.Length)) / 2147483648f;
    }

    static List<uint> PacketSizes(byte[] table)
    {
        var sizes = new List<uint>();
        uint value = 0;
        foreach (var b in table.Skip(24)) // After the totals; 7 bits per byte.
        {
            value = value << 7 | (uint)(b & 0x7F);
            if ((b & 0x80) != 0) continue;
            sizes.Add(value);
            value = 0;
        }
        var count = (int)BinaryPrimitives.ReadInt64BigEndian(table);
        return sizes[..Math.Min(count, sizes.Count)];
    }

    /// <summary>Writes the smallest M4A file that Windows accepts, with the packets as they are.</summary>
    static void AppleLossless(Stream to, Stream packets, byte[] cookie, List<uint> sizes, uint perPacket,
        int channels, int bits, double rate)
    {
        // Older files wrap the 24 bytes that matter in two headers.
        var settings = cookie.Length >= 48 ? cookie[24..48] : cookie[..24];
        var scale = (uint)Math.Round(rate);
        var duration = (uint)sizes.Count * perPacket;
        byte[] matrix = [.. U32(0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000)];

        var type = Box("ftyp", "M4A "u8.ToArray(), U32(0), "M4A mp42isom"u8.ToArray());
        var total = sizes.Sum(s => (long)s);
        to.Write(type);
        to.Write(U32((uint)(total + 8)));
        to.Write("mdat"u8);
        var data = new byte[total];
        packets.ReadExactly(data);
        to.Write(data);

        var entry = Box("alac", new byte[6], U16(1), new byte[8], U16(channels), U16(bits > 0 ? bits : settings[5]),
            U32(0), U32(scale < 65536 ? scale << 16 : 0), Box("alac", U32(0), settings));
        var table = Box("stbl",
            Box("stsd", U32(0, 1), entry),
            Box("stts", U32(0, 1, (uint)sizes.Count, perPacket)),
            Box("stsc", U32(0, 1, 1, (uint)sizes.Count, 1)),
            Box("stsz", U32(0, 0, (uint)sizes.Count), U32([.. sizes])),
            Box("stco", U32(0, 1, (uint)type.Length + 8)));
        var media = Box("mdia",
            Box("mdhd", U32(0, 0, 0, scale, duration, 0x55C40000)),
            Box("hdlr", U32(0, 0), "soun"u8.ToArray(), U32(0, 0, 0), [0]),
            Box("minf",
                Box("smhd", U32(0, 0)),
                Box("dinf", Box("dref", U32(0, 1), Box("url ", U32(1)))),
                table));
        to.Write(Box("moov",
            Box("mvhd", U32(0, 0, 0, scale, duration, 0x10000, 0x01000000, 0, 0), matrix, new byte[24], U32(2)),
            Box("trak",
                Box("tkhd", U32(3, 0, 0, 1, 0, duration, 0, 0, 0, 0x01000000), matrix, U32(0, 0)),
                media)));
    }

    static byte[] Box(string name, params byte[][] parts)
    {
        var content = parts.SelectMany(p => p).ToArray();
        return [.. U32((uint)content.Length + 8), .. Encoding.ASCII.GetBytes(name), .. content];
    }

    static byte[] U16(int value) => [(byte)(value >> 8), (byte)value];

    static byte[] U32(params uint[] values) =>
        [.. values.SelectMany(v => new[] { (byte)(v >> 24), (byte)(v >> 16), (byte)(v >> 8), (byte)v })];

    static string Text(BinaryReader reader) => Encoding.ASCII.GetString(reader.ReadBytes(4));
    static ushort Big(ushort value) => BinaryPrimitives.ReverseEndianness(value);
    static uint Big(uint value) => BinaryPrimitives.ReverseEndianness(value);
    static ulong Big(ulong value) => BinaryPrimitives.ReverseEndianness(value);
}
