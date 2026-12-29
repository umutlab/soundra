using System.Text.Json;
using System.Text.Json.Serialization;

namespace Soundra;

record Sound
{
    public required long Id { get; init; }
    public required string Name { get; init; }
    public required string Extension { get; init; }
    public required float Seconds { get; init; }
    public string Category { get; init; } = "";
    public bool Favorite { get; init; }
    public float Volume { get; init; } = 1;
    public string? Hotkey { get; init; }
    /// <summary>Loudness outline drawn on the pad, 0 to 255 per slice.</summary>
    [JsonConverter(typeof(BytesAsNumbers))]
    public byte[] Peaks { get; init; } = [];
}

record Settings
{
    /// <summary>What other people hear.</summary>
    public float SendVolume { get; init; } = 0.8f;
    /// <summary>What the user hears.</summary>
    public float MonitorVolume { get; init; } = 0.5f;
    public float MicVolume { get; init; } = 1;
    /// <summary>Lower the microphone to <see cref="DuckLevel"/> while a sound plays.</summary>
    public bool Duck { get; init; }
    public float DuckLevel { get; init; } = 0.3f;
    /// <summary>Playing a sound stops the previous one.</summary>
    public bool OneAtATime { get; init; } = true;
    public string? OutputDevice { get; init; }
    public string? StopHotkey { get; init; }

    public Settings Clamped() => this with
    {
        SendVolume = Library.Level(SendVolume),
        MonitorVolume = Library.Level(MonitorVolume),
        MicVolume = Library.Level(MicVolume),
        DuckLevel = Math.Min(Library.Level(DuckLevel), 1),
        // Versions before 0.2 wrote "wasapi:" in front of the Windows id.
        OutputDevice = OutputDevice?[Math.Max(0, OutputDevice.IndexOf('{'))..],
    };
}

/// <summary>Reads and writes [1, 2, 3] instead of .NET's usual Base64 text.</summary>
sealed class BytesAsNumbers : JsonConverter<byte[]>
{
    public override byte[] Read(ref Utf8JsonReader reader, Type type, JsonSerializerOptions options) =>
        [.. JsonSerializer.Deserialize<int[]>(ref reader, options)!.Select(n => checked((byte)n))];

    public override void Write(Utf8JsonWriter writer, byte[] value, JsonSerializerOptions options)
    {
        writer.WriteStartArray();
        foreach (var b in value) writer.WriteNumberValue(b);
        writer.WriteEndArray();
    }
}

static class Json
{
    public static readonly JsonSerializerOptions Options = new(JsonSerializerDefaults.Web) { WriteIndented = true };

    /// <summary>Swaps the finished file in, so a crash cannot leave half of one.</summary>
    public static void Save<T>(string path, T value)
    {
        var temporary = path + ".tmp";
        using (var file = File.Create(temporary))
        {
            JsonSerializer.Serialize(file, value, Options);
            file.Flush(flushToDisk: true);
        }
        File.Move(temporary, path, overwrite: true);
    }
}

/// <summary>
/// The saved sounds. Imported files are copied into the program's own folder under
/// generated names, so names that users type never become paths.
/// </summary>
sealed class Library
{
    const int MaxName = 80;

    record Data
    {
        [JsonPropertyName("next_id")]
        public long NextId { get; set; }
        public List<Sound> Sounds { get; init; } = [];
        public Settings Settings { get; set; } = new();
    }

    readonly string folder;
    readonly Data data;

    public Library(string folder)
    {
        this.folder = folder;
        Directory.CreateDirectory(Path.Combine(folder, "sounds"));
        var index = Path.Combine(folder, "library.json");
        try
        {
            data = File.Exists(index)
                ? JsonSerializer.Deserialize<Data>(File.ReadAllBytes(index), Json.Options) ?? new()
                : new();
        }
        catch (Exception e) when (e is JsonException or OverflowException)
        {
            // Keep the unreadable file so nothing is silently lost.
            File.Move(index, Path.Combine(folder, "library.corrupt.json"), overwrite: true);
            data = new();
        }
        data.Settings = data.Settings.Clamped();
        data.Sounds.RemoveAll(s => !Decoder.Extensions.Contains(s.Extension));
        for (var i = 0; i < data.Sounds.Count; i++)
            data.Sounds[i] = data.Sounds[i] with { Volume = Level(data.Sounds[i].Volume) };
        data.NextId = Math.Max(data.NextId, data.Sounds.Select(s => s.Id).DefaultIfEmpty().Max() + 1);
    }

    public IReadOnlyList<Sound> Sounds => data.Sounds;
    public Settings Settings => data.Settings;

    public Settings SetSettings(Settings settings)
    {
        data.Settings = settings.Clamped();
        Save();
        return data.Settings;
    }

    public Sound Get(long id) => data.Sounds[IndexOf(id)];

    public string PathOf(Sound sound) => Path.Combine(folder, "sounds", $"{sound.Id}.{sound.Extension}");

    /// <summary>Adds an already decoded file, copying it into the library.</summary>
    public Sound Add(string source, Clip clip)
    {
        var name = CleanName(Path.GetFileNameWithoutExtension(source));
        var sound = new Sound
        {
            Id = data.NextId,
            Name = name.Length > 0 ? name : "Adsız",
            Extension = SupportedExtension(source),
            Seconds = clip.Seconds,
            Peaks = clip.Outline(),
        };
        var target = PathOf(sound);
        File.Copy(source, target, overwrite: true);
        data.NextId++;
        data.Sounds.Add(sound);
        try { Save(); }
        catch
        {
            data.Sounds.Remove(sound);
            File.Delete(target);
            throw;
        }
        return sound;
    }

    /// <summary>Replaces the parts of a sound that the user can edit.</summary>
    public Sound Update(Sound change)
    {
        var index = IndexOf(change.Id);
        var name = CleanName(change.Name);
        var sound = data.Sounds[index] with
        {
            Category = CleanName(change.Category),
            Favorite = change.Favorite,
            Volume = Level(change.Volume),
            Hotkey = string.IsNullOrEmpty(change.Hotkey) ? null : change.Hotkey,
        };
        data.Sounds[index] = sound = name.Length > 0 ? sound with { Name = name } : sound;
        Save();
        return sound;
    }

    public void Remove(long id)
    {
        var sound = Get(id);
        data.Sounds.Remove(sound);
        Save();
        File.Delete(PathOf(sound));
    }

    /// <summary>Decodes a file the user picked, checking its type first.</summary>
    public static Clip LoadCandidate(string path)
    {
        SupportedExtension(path);
        return Decoder.Decode(path);
    }

    /// <summary>Volumes go up to 200 %.</summary>
    public static float Level(float value) => float.IsFinite(value) ? Math.Clamp(value, 0, 2) : 1;

    int IndexOf(long id)
    {
        var index = data.Sounds.FindIndex(s => s.Id == id);
        return index >= 0 ? index : throw new UserError("Ses bulunamadı.");
    }

    void Save() => Json.Save(Path.Combine(folder, "library.json"), data);

    static string SupportedExtension(string path)
    {
        var extension = Path.GetExtension(path).TrimStart('.').ToLowerInvariant();
        return Decoder.Extensions.Contains(extension)
            ? extension
            : throw new UserError("Bu dosya türü desteklenmiyor.");
    }

    static string CleanName(string name) =>
        string.Concat(name.Where(c => !char.IsControl(c)).Take(MaxName)).Trim();
}
