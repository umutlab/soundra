using System.Text.Json;

namespace Soundra;

/// <summary>What the window can ask for. The page in ui/ calls these by name.</summary>
/// <param name="syncShortcuts">Registers every shortcut again; returns those another program already owns.</param>
/// <param name="pickFiles">Lets the user choose sound files.</param>
sealed class App(Library library, Engine engine, Func<List<string>> syncShortcuts, Func<string[]> pickFiles)
{
    /// <summary>Sounds up to this long are decoded at startup, so the first press is instant.</summary>
    const float PreloadSeconds = 30;
    /// <summary>Decoded sounds kept in memory. Others are decoded again when played.</summary>
    const long CacheBytes = 256 * 1024 * 1024;

    readonly Dictionary<long, Clip> clips = [];
    /// <summary>Being decoded for playing; a second press must not start them twice.</summary>
    readonly HashSet<long> loading = [];

    public object? Run(string command, JsonElement args)
    {
        T Arg<T>(string name) => args.GetProperty(name).Deserialize<T>(Json.Options)!;
        switch (command)
        {
            case "snapshot":
                lock (library) return new { Sounds = library.Sounds.ToArray(), library.Settings };
            case "status": return engine.Status;
            case "import": return Import(Arg<string[]>("paths"));
            case "pick_files": return pickFiles();
            case "toggle": Toggle(Arg<long>("id")); return null;
            case "preview": Preview(Arg<long>("id"), Arg<float>("volume")); return null;
            case "stop_all": engine.StopAll(); return null;
            case "update_sound": UpdateSound(Arg<Sound>("sound")); return null;
            case "remove_sound": RemoveSound(Arg<long>("id")); return null;
            case "set_settings": SetSettings(Arg<Settings>("settings")); return null;
            case "outputs": return Engine.Outputs();
            case "microphones":
                return Engine.Microphones().Select(m =>
                    new { m.Id, m.Name, m.IsDefault, Installed = MicrophoneSetup.IsInstalled(m.Id) }).ToArray();
            case "unsigned_allowed": return MicrophoneSetup.UnsignedAllowed();
            case "connect_microphone":
                MicrophoneSetup.RequestInstall(Arg<string>("id"), Arg<bool>("allowUnsigned"));
                return null;
            case "disconnect_microphones": MicrophoneSetup.RequestUninstall(); return null;
            default: throw new UserError($"Bilinmeyen komut: {command}");
        }
    }

    public void Preload()
    {
        long[] brief;
        lock (library) brief = [.. library.Sounds.Where(s => s.Seconds <= PreloadSeconds).Select(s => s.Id)];
        foreach (var id in brief)
        {
            // A missing or damaged file is reported when the user plays it.
            try { ClipOf(id); }
            catch (UserError) { }
        }
    }

    /// <summary>Starts a sound, or stops it if it is already playing.</summary>
    public void Toggle(long id)
    {
        if (engine.Status.Playing.Any(p => p.Sound == id))
        {
            engine.Stop(id);
            return;
        }
        lock (loading) if (!loading.Add(id)) return;
        Clip clip;
        try { clip = ClipOf(id); }
        finally { lock (loading) loading.Remove(id); }
        float gain;
        bool alone;
        lock (library) (gain, alone) = (library.Get(id).Volume, library.Settings.OneAtATime);
        if (alone) engine.StopAll();
        engine.Play(id, clip, gain);
    }

    public void StopAll() => engine.StopAll();

    void Preview(long id, float volume)
    {
        var clip = ClipOf(id);
        engine.Stop(id);
        engine.Preview(id, clip, Library.Level(volume));
    }

    Clip ClipOf(long id)
    {
        lock (clips) if (clips.TryGetValue(id, out var known)) return known;
        string path;
        lock (library) path = library.PathOf(library.Get(id));
        // Decoded without holding a lock, so other sounds keep working meanwhile.
        var clip = Decoder.Decode(path);
        Remember(id, clip);
        return clip;
    }

    void Remember(long id, Clip clip)
    {
        static long Size(Clip c) => c.Samples.Length * sizeof(float);
        lock (clips)
        {
            clips[id] = clip;
            // Drops the largest first: that frees the most for the fewest slow starts.
            while (clips.Values.Sum(Size) > CacheBytes) clips.Remove(clips.MaxBy(c => Size(c.Value)).Key);
        }
    }

    object Import(string[] paths)
    {
        var added = 0;
        var errors = new List<string>();
        foreach (var path in paths)
        {
            try
            {
                var clip = Library.LoadCandidate(path);
                Sound sound;
                lock (library) sound = library.Add(path, clip);
                Remember(sound.Id, clip);
                added++;
            }
            catch (Exception e) when (e is UserError or IOException or UnauthorizedAccessException)
            {
                errors.Add($"{Path.GetFileName(path)}: {e.Message}");
            }
        }
        return new { Added = added, Errors = errors };
    }

    void UpdateSound(Sound change)
    {
        Sound sound;
        lock (library)
        {
            CheckShortcut(change.Hotkey, change.Id);
            sound = library.Update(change);
        }
        engine.SetGain(sound.Id, sound.Volume);
        ReportTaken(sound.Hotkey);
    }

    void RemoveSound(long id)
    {
        engine.Stop(id);
        lock (library) library.Remove(id);
        lock (clips) clips.Remove(id);
        ReportTaken(null);
    }

    void SetSettings(Settings change)
    {
        Settings old, now;
        lock (library)
        {
            old = library.Settings;
            if (change.StopHotkey != old.StopHotkey) CheckShortcut(change.StopHotkey, null);
            now = library.SetSettings(change);
        }
        engine.SetLevels(now);
        if (old.OutputDevice != now.OutputDevice) engine.SetOutput(now.OutputDevice);
        if (old.StopHotkey != now.StopHotkey) ReportTaken(now.StopHotkey);
    }

    /// <summary>Rejects a shortcut that is malformed or already used inside Soundra.</summary>
    /// <param name="owner">The sound it is for, or null for "stop everything".</param>
    void CheckShortcut(string? keys, long? owner)
    {
        if (string.IsNullOrEmpty(keys)) return;
        var wanted = Shortcut.Parse(keys) ?? throw new UserError("Bu kısayol kullanılamıyor.");
        var clash = library.Sounds.FirstOrDefault(s => s.Id != owner && Shortcut.Parse(s.Hotkey) == wanted);
        if (clash is not null) throw new UserError($"Bu kısayolu “{clash.Name}” kullanıyor.");
        if (owner is not null && Shortcut.Parse(library.Settings.StopHotkey) == wanted)
            throw new UserError("Bu kısayolu “Hepsini durdur” kullanıyor.");
    }

    void ReportTaken(string? keys)
    {
        // The page recognises this message by its first word.
        if (syncShortcuts().Contains(keys!))
            throw new UserError("Kaydedildi, ama bu kısayolu başka bir program kullanıyor.");
    }
}
