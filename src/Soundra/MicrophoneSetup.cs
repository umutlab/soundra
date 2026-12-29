using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

namespace Soundra;

/// <summary>A registry value exactly as stored.</summary>
sealed record RegistryValue(uint Kind, [property: JsonConverter(typeof(BytesAsNumbers))] byte[] Bytes)
{
    const uint Text = 1, Dword = 4, Multi = 7;

    public static RegistryValue String(string text) => new(Text, Encoding.Unicode.GetBytes(text + "\0"));
    public static RegistryValue Number(uint value) => new(Dword, BitConverter.GetBytes(value));
    public static RegistryValue List(IEnumerable<string> items) =>
        new(Multi, Encoding.Unicode.GetBytes(string.Concat(items.Select(i => i + "\0")) + "\0"));

    [JsonIgnore]
    public string[] Items => Kind is Text or Multi
        ? Encoding.Unicode.GetString(Bytes).Split('\0', StringSplitOptions.RemoveEmptyEntries)
        : [];

    [JsonIgnore]
    public bool IsNonZeroNumber => Kind == Dword && Bytes.Any(b => b != 0);
    public bool Mentions(string clsid) => Items.Contains(clsid, StringComparer.OrdinalIgnoreCase);

    public bool Equals(RegistryValue? other) => other is not null && Kind == other.Kind && Bytes.SequenceEqual(other.Bytes);
    public override int GetHashCode() => HashCode.Combine(Kind, Bytes.Length);
}

/// <summary>
/// Installs and removes the microphone effect. The window runs without admin rights; for
/// changes it starts a second, elevated copy of the program with one of the arguments
/// below. Every registry value that is changed is saved first and put back on removal.
/// </summary>
static partial class MicrophoneSetup
{
    /// <summary>Keep in sync with apo.cpp.</summary>
    public const string Clsid = "{7C1F0B52-93D4-4E0A-A6A7-5E9D2B8F4C31}";
    const string Capture = @"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";
    const string Audio = @"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio";
    const string Class = @"SOFTWARE\Classes\CLSID\" + Clsid;
    const string ApoClass = @"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\" + Clsid;

    const string InstallArgument = "--install-effect", UninstallArgument = "--uninstall-effect";
    const string UnsignedArgument = "--allow-unsigned";
    const string Unprotected = "DisableProtectedAudioDG";

    // Property names, from PKEY_FX_* and PKEY_*_ProcessingModes_* in the Windows SDK.
    const string Fx = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},";
    public const string LegacyStream = Fx + "1", LegacyMode = Fx + "2";
    public const string Stream = Fx + "5", Mode = Fx + "6", Endpoint = Fx + "7";
    public const string StreamList = Fx + "13", ModeList = Fx + "14", EndpointList = Fx + "15";
    public const string ModeModes = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},6";
    public const string EndpointModes = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},7";
    public const string EffectsOff = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";
    public const string DefaultMode = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
    public const string RawMode = "{9E90EA20-B493-4FD1-A1A8-7E1361A956CF}";

    /// <summary>A place on the microphone where an effect can go.</summary>
    /// <param name="Needed">The processing modes our effect has to be listed for.</param>
    record Slot(string Single, string List, string Modes, string[] Needed);

    // Discord records in raw mode, where Windows skips stream effects. It does run mode
    // effects that are listed for raw mode, and endpoint effects always.
    static readonly Slot[] Slots =
    [
        new(Mode, ModeList, ModeModes, [DefaultMode, RawMode]),
        new(Endpoint, EndpointList, EndpointModes, [DefaultMode]),
    ];

    static string[] Effects(RegistryValue? value) =>
        [.. (value?.Items ?? []).Where(i => i != "{00000000-0000-0000-0000-000000000000}")];

    /// <summary>
    /// The slot that our effect runs in. Windows was measured to use the single value even
    /// when a list is present, so ours has to be in each of the two that is filled.
    /// </summary>
    static Slot? Joined(Func<string, RegistryValue?> get) => Slots.FirstOrDefault(slot =>
    {
        var filled = new[] { slot.Single, slot.List }.Select(get).Where(v => Effects(v).Length > 0).ToArray();
        return filled.Length > 0 && filled.All(v => v!.Mentions(Clsid));
    });

    public static bool IsConnected(Func<string, RegistryValue?> get) => Joined(get) is not null;

    /// <summary>Decides what to write so the effect runs in every program.</summary>
    public static List<(string Name, RegistryValue Value)> Plan(Func<string, RegistryValue?> get)
    {
        string[] Ids(string name) => Effects(get(name));
        bool Any(params string[] names) => names.Any(n => Ids(n).Length > 0);
        var changes = new List<(string, RegistryValue)>();
        if (get(EffectsOff) is { IsNonZeroNumber: true }) changes.Add((EffectsOff, RegistryValue.Number(0)));

        // Only one effect runs per slot, so take a free one. If there is none, the driver's
        // mode effect makes way until the microphone is disconnected again; an endpoint
        // effect often belongs to another program, which keeps working.
        var already = Joined(get);
        var slot = already ?? Slots.FirstOrDefault(s => !Any(s.Single, s.List)) ?? Slots[0];
        if (already is null)
        {
            var hasList = Any(StreamList, ModeList, EndpointList);
            var hasModern = hasList || Any(Stream, Mode, Endpoint);
            var hasLegacy = !hasModern && Any(LegacyStream, LegacyMode);
            var list = Ids(slot.List);
            var needsList = hasLegacy || (hasList && !Any(slot.Single));
            if (!needsList) changes.Add((slot.Single, RegistryValue.String(Clsid)));
            if (hasLegacy)
            {
                // Older single values are ignored next to a list, so they move into lists.
                if (Any(LegacyStream)) changes.Add((StreamList, RegistryValue.List(Ids(LegacyStream))));
                list = Ids(LegacyMode);
            }
            if (needsList || list.Length > 0) changes.Add((slot.List, RegistryValue.List([.. list, Clsid])));
        }

        // An effect only runs in the processing modes listed here.
        var modes = Ids(slot.Modes);
        var missing = slot.Needed.Except(modes, StringComparer.OrdinalIgnoreCase).ToArray();
        if (missing.Length > 0) changes.Add((slot.Modes, RegistryValue.List([.. modes, .. missing])));
        return changes;
    }

    /// <summary>Checked because it becomes part of a registry path.</summary>
    [GeneratedRegex(@"\A\{[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\}\z")]
    public static partial Regex MicrophoneId { get; }

    /// <summary>The SID of one person's account, never of a group such as Everyone.</summary>
    [GeneratedRegex(@"\AS-1-(5-21|12-1)(-[0-9]{1,10}){1,8}\z")]
    public static partial Regex PersonSid { get; }

    public static bool IsInstalled(string microphone)
    {
        if (!MicrophoneId.IsMatch(microphone)) return false;
        using var key = Registry.LocalMachine.OpenSubKey($@"{Capture}\{microphone}\FxProperties");
        return key is not null && IsConnected(name => Read(key, name));
    }

    /// <summary>Whether Windows currently loads unsigned effects, whoever switched that on.</summary>
    public static bool UnsignedAllowed()
    {
        using var key = Registry.LocalMachine.OpenSubKey(Audio);
        return key is not null && Read(key, Unprotected) == RegistryValue.Number(1);
    }

    // ---- Unprivileged side ----

    public static void RequestInstall(string microphone, bool allowUnsigned)
    {
        if (!MicrophoneId.IsMatch(microphone))
            throw new UserError("Mikrofon tanınmadı. Listeyi yenileyip tekrar seç.");
        // Taken here because the elevated copy may run as a different administrator.
        using var user = WindowsIdentity.GetCurrent();
        RunElevated([InstallArgument, microphone, user.User!.Value, .. allowUnsigned ? new[] { UnsignedArgument } : []]);
    }

    public static void RequestUninstall() => RunElevated([UninstallArgument]);

    static void RunElevated(string[] arguments)
    {
        const int Cancelled = 1223;
        try
        {
            using var job = Process.Start(new ProcessStartInfo(Environment.ProcessPath!, arguments)
            {
                UseShellExecute = true,
                Verb = "runas",
                WindowStyle = ProcessWindowStyle.Hidden,
            })!;
            job.WaitForExit();
            if (job.ExitCode != 0) throw new UserError(Message((Failure)job.ExitCode));
        }
        catch (Win32Exception e) when (e.NativeErrorCode == Cancelled)
        {
            throw new UserError("Yönetici izni verilmedi, hiçbir şey değişmedi.");
        }
    }

    // ---- Elevated side ----

    enum Failure { Unknown = 1, Files = 10, Registry = 11, AudioService = 12, MissingDll = 13, Refused = 14 }

    sealed class SetupError(Failure failure) : Exception
    {
        public Failure Failure => failure;
    }

    static string Message(Failure failure) => failure switch
    {
        Failure.Files => "Efekt dosyası yazılamadı. Bilgisayarı yeniden başlatıp tekrar dene.",
        Failure.Registry => "Mikrofon ayarları değiştirilemedi. Yapılan değişiklikler geri alındı.",
        Failure.AudioService =>
            "Ayarlar kaydedildi ama ses hizmeti yeniden başlatılamadı. Bilgisayarı yeniden başlat.",
        Failure.Refused => "Windows bu mikrofonun ayarlarını değiştirmeye izin vermiyor. Başka bir mikrofon seç.",
        Failure.MissingDll => "Efekt dosyası bulunamadı. Soundra'yı yeniden kur.",
        _ => "Kurulum tamamlanamadı.",
    };

    /// <summary>A change to the registry, saved in backup.json. Version 0.1 wrote the same format.</summary>
    record Change(string Key, string Name, RegistryValue? Before, RegistryValue After);

    /// <summary>Runs an elevated job if the program was started for one, returning its exit code.</summary>
    public static int? RunFromArguments(string[] arguments)
    {
        if (arguments is not [InstallArgument or UninstallArgument, ..]) return null;
        try
        {
            if (arguments[0] == UninstallArgument) Uninstall();
            else if (arguments.Length >= 3 && MicrophoneId.IsMatch(arguments[1]) && PersonSid.IsMatch(arguments[2]))
                Install(arguments[1], arguments[2], arguments.Contains(UnsignedArgument));
            else return (int)Failure.Unknown;
            return 0;
        }
        catch (SetupError e) { return (int)e.Failure; }
        catch (Exception) { return (int)Failure.Unknown; }
    }

    /// <summary>Only administrators can write here, which matters: Windows loads the DLL into a system service.</summary>
    static string Folder
    {
        get
        {
            // Read from the registry, not from the caller's environment.
            using var key = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows\CurrentVersion");
            return Path.Combine(key?.GetValue("ProgramFilesDir") as string ?? throw new SetupError(Failure.Files), "Soundra");
        }
    }

    static string Dll => Path.Combine(Folder, "soundra_apo.dll");
    static string Backup => Path.Combine(Folder, "backup.json");

    static void Install(string microphone, string user, bool allowUnsigned)
    {
        var source = Path.Combine(AppContext.BaseDirectory, "effect", "soundra_apo.dll");
        if (!File.Exists(source)) throw new SetupError(Failure.MissingDll);
        var effect = File.ReadAllBytes(source);
        As(Failure.Files, () => Directory.CreateDirectory(Folder));

        var path = $@"{Capture}\{microphone}\FxProperties";
        try
        {
            using var fx = OpenForChange(path);
            if (fx is null)
            {
                // Some microphones have no effects yet, and so no key for them.
                using var parent = Registry.LocalMachine.OpenSubKey($@"{Capture}\{microphone}", writable: true)
                    ?? throw new SetupError(Failure.Registry);
                parent.CreateSubKey("FxProperties").Dispose();
            }
        }
        catch (Exception e) when (e is SecurityException or UnauthorizedAccessException)
        {
            throw new SetupError(Failure.Refused);
        }

        // Audio is stopped so that an older DLL is not in use while it is replaced.
        StopAudio();
        try { Connect(path, user, allowUnsigned, effect); }
        catch
        {
            StartAudio();
            throw;
        }
        if (!StartAudio()) throw new SetupError(Failure.AudioService);
    }

    static void Connect(string path, string user, bool allowUnsigned, byte[] effect)
    {
        var backup = LoadBackup();

        // Start from the microphone's own settings: earlier versions of Soundra connected in
        // a different place, and two connections would play sounds twice.
        var changes = new List<Change>();
        As(Failure.Registry, () =>
        {
            foreach (var old in Enumerable.Reverse(backup).Where(c => c.Key == path)) Restore(old);
            Detach(path);
            backup.RemoveAll(c => c.Key == path);

            using (var fx = Registry.LocalMachine.OpenSubKey(path)!)
                changes.AddRange(Plan(name => Read(fx, name)).Select(p => new Change(path, p.Name, Read(fx, p.Name), p.Value)));
            if (allowUnsigned)
            {
                if (!UnsignedAllowed())
                {
                    using var audio = Registry.LocalMachine.OpenSubKey(Audio)!;
                    changes.Add(new(Audio, Unprotected, Read(audio, Unprotected), RegistryValue.Number(1)));
                }
                return;
            }
            // Switches the protection back on if an earlier connection switched it off.
            foreach (var old in Enumerable.Reverse(backup).Where(c => c.Name == Unprotected)) Restore(old);
            backup.RemoveAll(c => c.Name == Unprotected);
        });

        // Saved before anything changes, so an interrupted install can still be undone.
        As(Failure.Files, () => Json.Save(Backup, backup.Concat(changes)));
        try
        {
            As(Failure.Files, () => PlaceDll(effect));
            As(Failure.Registry, () =>
            {
                Register(user);
                foreach (var change in changes) Write(change.Key, change.Name, change.After);
            });
        }
        catch (SetupError)
        {
            foreach (var change in Enumerable.Reverse(changes)) Restore(change);
            // Forget these, or a later removal could undo another program's change.
            Json.Save(Backup, backup);
            throw;
        }
    }

    static void Uninstall()
    {
        var backup = LoadBackup();
        StopAudio();
        var failed = false;
        void Attempt(Action action)
        {
            try { action(); }
            catch (Exception) { failed = true; }
        }
        foreach (var change in Enumerable.Reverse(backup)) Attempt(() => Restore(change));
        // A microphone must never be left naming a file that is about to disappear. A driver
        // update, for example, may have rewritten the value after we did.
        Attempt(() =>
        {
            using var capture = Registry.LocalMachine.OpenSubKey(Capture)!;
            foreach (var microphone in capture.GetSubKeyNames())
                Attempt(() => Detach($@"{Capture}\{microphone}\FxProperties"));
        });
        if (!failed)
        {
            Registry.LocalMachine.DeleteSubKeyTree(Class, throwOnMissingSubKey: false);
            Registry.LocalMachine.DeleteSubKeyTree(ApoClass, throwOnMissingSubKey: false);
            // Nothing names the DLL any more, so one that is still in use for a moment does no harm.
            try
            {
                File.Delete(Backup);
                File.Delete(Dll);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        }
        var started = StartAudio();
        if (failed) throw new SetupError(Failure.Registry);
        if (!started) throw new SetupError(Failure.AudioService);
    }

    static void As(Failure failure, Action action)
    {
        try { action(); }
        catch (Exception e) when (e is not SetupError) { throw new SetupError(failure); }
    }

    static List<Change> LoadBackup()
    {
        List<Change> backup = [];
        As(Failure.Files, () =>
        {
            if (File.Exists(Backup))
                backup = JsonSerializer.Deserialize<List<Change>>(File.ReadAllBytes(Backup), Json.Options)!;
        });
        return backup;
    }

    static void Restore(Change change)
    {
        using var key = OpenForChange(change.Key);
        // A microphone that no longer exists has nothing to restore. Also leave values alone
        // that something else, such as a driver update, has changed since.
        if (key is null || Read(key, change.Name) != change.After) return;
        if (change.Before is null) key.DeleteValue(change.Name);
        else Write(key, change.Name, change.Before);
    }

    /// <summary>Takes our effect out of a microphone that still names it.</summary>
    static void Detach(string path)
    {
        using var key = Registry.LocalMachine.OpenSubKey(path);
        if (key is null) return;
        foreach (var name in new[] { Stream, StreamList, Mode, ModeList, Endpoint, EndpointList })
        {
            if (Read(key, name) is not { } value || !value.Mentions(Clsid)) continue;
            var rest = value.Items.Where(i => !i.Equals(Clsid, StringComparison.OrdinalIgnoreCase)).ToArray();
            using var change = OpenForChange(path)!;
            if (rest.Length == 0) change.DeleteValue(name);
            else Write(change, name, RegistryValue.List(rest));
        }
    }

    /// <summary>The audio engine can hold the old file for a moment after its service stops.</summary>
    static void PlaceDll(byte[] effect)
    {
        if (File.Exists(Dll) && File.ReadAllBytes(Dll).AsSpan().SequenceEqual(effect)) return;
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                File.WriteAllBytes(Dll, effect);
                return;
            }
            catch (Exception e) when (attempt < 10 && e is IOException or UnauthorizedAccessException)
            {
                Thread.Sleep(200);
            }
        }
    }

    static void Register(string user)
    {
        using var type = Registry.LocalMachine.CreateSubKey(Class);
        type.SetValue("", "Soundra");
        // The effect lets only this account send sound to the microphone.
        type.SetValue("User", user);
        using var server = type.CreateSubKey("InprocServer32");
        server.SetValue("", Dll);
        server.SetValue("ThreadingModel", "Both");

        using var apo = Registry.LocalMachine.CreateSubKey(ApoClass);
        apo.SetValue("FriendlyName", "Soundra");
        apo.SetValue("Copyright", "Soundra");
        apo.SetValue("APOInterface0", "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}");
        foreach (var (name, value) in new[]
        {
            ("MajorVersion", 1), ("MinorVersion", 0), ("Flags", 15), ("MinInputConnections", 1),
            ("MaxInputConnections", 1), ("MinOutputConnections", 1), ("MaxOutputConnections", 1),
            ("MaxInstances", -1), ("NumAPOInterfaces", 1),
        })
            apo.SetValue(name, value, RegistryValueKind.DWord);
    }

    static bool Net(params string[] arguments)
    {
        var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "net.exe"), arguments)
        {
            CreateNoWindow = true,
        };
        using var net = Process.Start(start)!;
        net.WaitForExit();
        return net.ExitCode == 0;
    }

    /// <summary>Also stops the Windows Audio service, which depends on this one.</summary>
    static void StopAudio() => Net("stop", "AudioEndpointBuilder", "/y");

    /// <summary>Also starts AudioEndpointBuilder.</summary>
    static bool StartAudio() => Net("start", "Audiosrv");

    // ---- Registry ----

    /// <summary>Asks for no more than needed: Windows withholds the other rights on these keys.</summary>
    static RegistryKey? OpenForChange(string path) => Registry.LocalMachine.OpenSubKey(
        path, RegistryKeyPermissionCheck.ReadWriteSubTree, RegistryRights.ReadKey | RegistryRights.SetValue);

    static RegistryValue? Read(RegistryKey key, string name)
    {
        const int Missing = 2;
        uint size = 0;
        var result = RegQueryValueExW(key.Handle, name, 0, out var kind, null, ref size);
        if (result == Missing) return null;
        if (result != 0) throw new Win32Exception(result);
        var bytes = new byte[size];
        result = RegQueryValueExW(key.Handle, name, 0, out kind, bytes, ref size);
        return result == 0 ? new(kind, bytes[..(int)size]) : throw new Win32Exception(result);
    }

    static void Write(string path, string name, RegistryValue value)
    {
        using var key = OpenForChange(path) ?? throw new SetupError(Failure.Registry);
        Write(key, name, value);
    }

    static void Write(RegistryKey key, string name, RegistryValue value)
    {
        var result = RegSetValueExW(key.Handle, name, 0, value.Kind, value.Bytes, (uint)value.Bytes.Length);
        if (result != 0) throw new Win32Exception(result);
    }

    [LibraryImport("advapi32", StringMarshalling = StringMarshalling.Utf16)]
    private static partial int RegQueryValueExW(SafeRegistryHandle key, string name, nint reserved, out uint kind, byte[]? data, ref uint size);

    [LibraryImport("advapi32", StringMarshalling = StringMarshalling.Utf16)]
    private static partial int RegSetValueExW(SafeRegistryHandle key, string name, uint reserved, uint kind, byte[] data, uint size);
}
