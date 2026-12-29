using System.IO.MemoryMappedFiles;
using System.Text;

namespace Soundra.Tests;

/// <summary>A folder that disappears after the test.</summary>
public abstract class WithFolder : IDisposable
{
    protected readonly string Folder = Directory.CreateTempSubdirectory("soundra-test-").FullName;
    protected string In(string name) => Path.Combine(Folder, name);
    public void Dispose() => Directory.Delete(Folder, recursive: true);

    /// <summary>A minimal 16-bit WAV file.</summary>
    protected string Wav(string name, int rate, short channels, short[] samples)
    {
        using var writer = new BinaryWriter(File.Create(In(name)));
        writer.Write("RIFF"u8);
        writer.Write(36 + samples.Length * 2);
        writer.Write("WAVEfmt "u8);
        writer.Write(16);
        writer.Write((short)1);
        writer.Write(channels);
        writer.Write(rate);
        writer.Write(rate * channels * 2);
        writer.Write((short)(channels * 2));
        writer.Write((short)16);
        writer.Write("data"u8);
        writer.Write(samples.Length * 2);
        foreach (var sample in samples) writer.Write(sample);
        return In(name);
    }

    protected static short[] Repeat(int count, params short[] frame) =>
        [.. Enumerable.Range(0, count * frame.Length).Select(i => frame[i % frame.Length])];
}

public class DecoderTests : WithFolder
{
    static readonly string DataFolder = Path.Combine(AppContext.BaseDirectory, "data");
    static string Data(string name) => Path.Combine(DataFolder, name);

    /// <summary>How loud one note is.</summary>
    static double Tone(Clip clip, double hz)
    {
        double sin = 0, cos = 0, step = hz * Math.Tau / clip.Rate;
        for (var i = 0; i < clip.Frames; i++)
        {
            sin += clip.Samples[i * 2] * Math.Sin(i * step);
            cos += clip.Samples[i * 2] * Math.Cos(i * step);
        }
        return 2 * Math.Sqrt(sin * sin + cos * cos) / clip.Frames;
    }

    [Fact]
    public void Decodes_mono_and_stereo_wav()
    {
        var clip = Decoder.Decode(Wav("a.wav", 44_100, 1, Repeat(4410, 16_384)));
        Assert.Equal((44_100, 4410), (clip.Rate, clip.Frames));
        Assert.Equal(0.5f, clip.Samples[200], 1e-3f);
        Assert.Equal(clip.Samples[200], clip.Samples[201]);
        Assert.True(clip.Outline().Length <= 48 && clip.Outline().All(p => p == 255));

        clip = Decoder.Decode(Wav("a.wav", 48_000, 2, Repeat(480, 16_384, -16_384)));
        Assert.Equal(480, clip.Frames);
        Assert.Equal(-0.5f, clip.Samples[11], 1e-3f);
    }

    /// <summary>WhatsApp and Discord voice messages are Opus inside an .ogg file.</summary>
    [Fact]
    public void Decodes_opus_voice_messages()
    {
        var clip = Decoder.Decode(Data("voice.ogg"));
        Assert.Equal(0.3f, clip.Seconds, 0.03f);
        Assert.Equal(0.3, Tone(clip, 440), 0.03);
    }

    public static TheoryData<string> Tones =>
        [.. Directory.GetFiles(DataFolder, "tone*").Select(f => Path.GetFileName(f)!)];

    /// <summary>Each file is a quarter of a second of 440 Hz at half volume.</summary>
    [Theory, MemberData(nameof(Tones))]
    public void Decodes_every_kind_of_file(string name)
    {
        var clip = Decoder.Decode(Data(name));
        // Windows leaves out the last piece of a WMA file; some others add silence around the sound.
        Assert.InRange(clip.Seconds, 0.21, 0.36);
        Assert.InRange(Tone(clip, 440), 0.33, 0.55);
    }

    [Fact]
    public void Windows_decoder_reads_the_same_sound()
    {
        var to = new Collector();
        WindowsMedia.Decode(Wav("ses ğüş.wav", 44_100, 2, Repeat(4410, 16_384, -16_384)), to);
        var clip = to.Finish()!;
        Assert.Equal((44_100, 4410), (clip.Rate, clip.Frames));
        Assert.Equal(0.5f, clip.Samples[18], 1e-3f);
        Assert.Equal(-0.5f, clip.Samples[19], 1e-3f);
    }

    [Fact]
    public void Rejects_garbage_without_crashing()
    {
        var files = new Dictionary<string, byte[]>
        {
            ["a.mp3"] = new byte[5000],
            ["b.wav"] = [.. "RIFF"u8, 255, 255, 255, 255, .. "WAVEfmt "u8],
            ["c.ogg"] = Encoding.ASCII.GetBytes(string.Concat(Enumerable.Repeat("OggS", 300))),
            ["d.flac"] = [],
            ["e.aiff"] = [.. "FORM"u8, .. new byte[400]],
            ["f.caf"] = [.. "caff"u8, .. Enumerable.Repeat((byte)255, 400)],
        };
        foreach (var (name, bytes) in files)
        {
            File.WriteAllBytes(In(name), bytes);
            Assert.Throws<UserError>(() => Decoder.Decode(In(name)));
        }
        Assert.Throws<UserError>(() => Decoder.Decode(Wav("silent.wav", 48_000, 2, [])));
        Assert.Throws<UserError>(() => Decoder.Decode(Folder));
        Assert.Throws<UserError>(() => Decoder.Decode(In("missing.mp3")));
    }

    /// <summary>Header bytes of real files are damaged in turn; none may do worse than fail politely.</summary>
    [Theory]
    [InlineData("tone-pcm.caf")]
    [InlineData("tone-alac.caf")]
    [InlineData("tone.aiff")]
    [InlineData("voice.ogg")]
    public void Damaged_headers_do_not_crash(string name)
    {
        var original = File.ReadAllBytes(Data(name));
        for (var i = 4; i < 120; i += 3)
        {
            var damaged = (byte[])original.Clone();
            damaged[i] ^= 0xFF;
            File.WriteAllBytes(In(name), damaged);
            try { Decoder.Decode(In(name)); }
            catch (UserError) { }
        }
    }

    [Fact]
    public void Refuses_sounds_that_would_fill_the_memory()
    {
        var to = new Collector();
        var block = new float[8000 * 60];
        var error = Assert.Throws<UserError>(() =>
        {
            for (var minute = 0; minute <= 10; minute++) to.Push(block, 1, 8000);
        });
        Assert.Contains("10 dakika", error.Message);
    }
}

public class LibraryTests : WithFolder
{
    Sound Import(Library library, string name)
    {
        var source = Wav(name, 48_000, 1, Repeat(4800, 1000));
        return library.Add(source, Library.LoadCandidate(source));
    }

    [Fact]
    public void Survives_a_restart()
    {
        var home = In("home");
        var library = new Library(home);
        var sound = Import(library, "Kahkaha şğü.WAV");
        Assert.Equal(("Kahkaha şğü", "wav"), (sound.Name, sound.Extension));
        library.Update(sound with { Volume = 99, Favorite = true });
        File.Delete(In("Kahkaha şğü.WAV"));

        library = new(home);
        sound = Assert.Single(library.Sounds);
        Assert.Equal((2f, true), (sound.Volume, sound.Favorite));
        Assert.NotEmpty(sound.Peaks);
        Decoder.Decode(library.PathOf(sound)); // The library keeps its own copy.
    }

    /// <summary>In the format that version 0.1, written in Rust, saved.</summary>
    [Fact]
    public void Reads_the_library_of_version_0_1()
    {
        File.WriteAllText(In("library.json"), """
            {"next_id": 5, "sounds": [{"id": 3, "name": "Ses", "extension": "ogg", "seconds": 3.5735,
              "category": "komik", "favorite": true, "volume": 1.5, "hotkey": "Ctrl+KeyA", "peaks": [0, 246, 255]}],
             "settings": {"sendVolume": 0.9, "monitorVolume": 0.2, "micVolume": 1.0, "duck": true, "duckLevel": 0.3,
              "oneAtATime": false, "outputDevice": "wasapi:{0.0.0.00000000}.{abc}", "stopHotkey": "F9"}}
            """);
        var library = new Library(Folder);
        var sound = Assert.Single(library.Sounds);
        Assert.Equal((3L, "komik", 1.5f, "Ctrl+KeyA"), (sound.Id, sound.Category, sound.Volume, sound.Hotkey));
        Assert.Equal<byte[]>([0, 246, 255], sound.Peaks);
        var s = library.Settings;
        Assert.Equal((0.9f, true, false, "{0.0.0.00000000}.{abc}", "F9"),
            (s.SendVolume, s.Duck, s.OneAtATime, s.OutputDevice, s.StopHotkey));
        library.SetSettings(s);
        var saved = File.ReadAllText(In("library.json"));
        Assert.Contains("\"next_id\": 5", saved);
        Assert.Contains("246", saved);
    }

    [Fact]
    public void Ids_are_not_reused_and_files_are_removed()
    {
        var library = new Library(Folder);
        var first = Import(library, "a.wav");
        library.Remove(first.Id);
        Assert.False(File.Exists(library.PathOf(first)));
        Assert.Throws<UserError>(() => library.Remove(first.Id));
        Assert.NotEqual(first.Id, Import(library, "a.wav").Id);
    }

    [Fact]
    public void Corrupt_index_is_kept_aside()
    {
        File.WriteAllText(In("library.json"), "{ bozuk");
        Assert.Empty(new Library(Folder).Sounds);
        Assert.True(File.Exists(In("library.corrupt.json")));
    }

    [Fact]
    public void Tampered_index_cannot_point_outside_the_library()
    {
        File.WriteAllText(In("library.json"),
            """{"sounds":[{"id":1,"name":"x","extension":"/../../../secret","seconds":1}]}""");
        Assert.Empty(new Library(Folder).Sounds);
        Assert.Throws<UserError>(() => Library.LoadCandidate(@"C:\Windows\win.ini"));
    }
}

public class MixerTests
{
    static Clip Flat(int frames, float value) => new([.. Enumerable.Repeat(value, frames * 2)], Bus.Rate);

    [Fact]
    public void Applies_volume_and_ends()
    {
        var bus = new Bus { Volume = 0.5f };
        bus.Play(1, Flat(100, 0.8f), 1);
        var output = new float[300];
        bus.Render(output);
        Assert.Equal(0.4f, output[100], 1e-5f);
        Assert.Equal(0, output[240]);
        Assert.False(bus.IsPlaying);
    }

    [Fact]
    public void Resampling_keeps_pitch_and_length()
    {
        static float Tone(int i, float rate) => MathF.Sin(i * 440 * MathF.Tau / rate) * 0.5f;
        var bus = new Bus { Volume = 1 };
        bus.Play(1, new([.. Enumerable.Range(0, 88_200).Select(i => Tone(i / 2, 44_100))], 44_100), 1);
        var output = new float[94_000];
        bus.Render(output);
        for (var i = 10; i < 47_000; i++) Assert.Equal(Tone(i, 48_000), output[i * 2], 5e-3f);
        Assert.True(bus.IsPlaying);
        bus.Render(output.AsSpan(0, 2200));
        Assert.False(bus.IsPlaying);
    }

    [Fact]
    public void Stacked_sounds_do_not_clip()
    {
        var bus = new Bus { Volume = 1 };
        for (var i = 0; i < 50; i++) bus.Play(i, Flat(1000, 1), 1);
        Assert.InRange(bus.Render(new float[1000]), 0.9f, 1);
        Assert.Equal(32, bus.Progress().Length);
    }

    [Fact]
    public void Stop_fades_only_the_chosen_sound()
    {
        var bus = new Bus { Volume = 1 };
        bus.Play(1, Flat(48_000, 0.3f), 1);
        bus.Play(2, Flat(48_000, 0.2f), 1);
        var output = new float[2000];
        bus.Render(output);
        bus.Stop(1);
        bus.Render(output);
        Assert.True(output[2] > 0.45f, "no click at the start of the fade");
        Assert.Equal(0.2f, output[1998], 1e-3f);
        Assert.Equal([2L], bus.Progress().Select(p => p.Sound));
        bus.StopAll();
        bus.Render(output);
        Assert.False(bus.IsPlaying);
    }
}

public class EngineTests
{
    [Fact]
    public void Sounds_progress_and_finish_without_the_effect()
    {
        // Too quiet to hear: it plays on the real speakers.
        var clip = new Clip([.. Enumerable.Repeat(0.0001f, 48_000)], 48_000);
        using var engine = new Engine(new Settings { MonitorVolume = 0 });
        engine.Play(7, clip, 1);
        Assert.True(SpinWait.SpinUntil(() => engine.Status.Playing is [{ Sound: 7, Progress: > 0.1f }], 2000));
        Assert.True(SpinWait.SpinUntil(() => engine.Status.Playing is [], 2000));
        engine.Preview(8, clip, 1);
        Thread.Sleep(60);
        Assert.Empty(engine.Status.Playing); // Previews never reach the microphone.
        Assert.All(Engine.Microphones(), m => Assert.Matches(MicrophoneSetup.MicrophoneId, m.Id));
    }
}

public class LinkTests
{
    /// <summary>The offsets are those that mixer.h asserts.</summary>
    [Fact]
    public void Talks_to_the_effect_through_shared_memory()
    {
        const string Name = @"Local\SoundraLinkTest";
        Assert.Null(Link.Open(Name));
        using var section = MemoryMappedFile.CreateNew(Name, 48 + 32768 * 8);
        using var view = section.CreateViewAccessor();
        Assert.Null(Link.Open(Name)); // The effect has not filled it in yet.
        view.Write(0, 0x53524E44u);
        view.Write(4, 1u);
        view.Write(48, 0.7f); // Left over from an earlier run.
        view.Write(16, 32767UL);
        view.Write(32, 32767UL);

        using var link = Link.Open(Name)!;
        Assert.Equal(0, view.ReadSingle(48));
        link.Beat(0.5f);
        Assert.Equal((1u, 0.5f), (view.ReadUInt32(40), view.ReadSingle(44)));
        Assert.Equal(1680, link.Wanted(1680));
        link.Push([0.1f, 0.2f, 0.3f, 0.4f]); // The second frame wraps around to the start.
        Assert.Equal((0.1f, 0.2f), (view.ReadSingle(48 + 32767 * 8), view.ReadSingle(52 + 32767 * 8)));
        Assert.Equal((0.3f, 0.4f), (view.ReadSingle(48), view.ReadSingle(52)));
        Assert.Equal(32769UL, view.ReadUInt64(32));
        Assert.Equal(1678, link.Wanted(1680));
        view.Write(16, 5UL); // Corrupt counters.
        Assert.Equal(0, link.Wanted(1680));
        view.Write(24, float.NaN);
        view.Write(28, 9f);
        view.Write(8, 3u);
        Assert.Equal((0f, 1f, 3u), (link.MicPeak, link.OutPeak, link.EffectBeat));
    }
}
