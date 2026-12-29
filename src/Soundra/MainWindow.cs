using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace Soundra;

/// <summary>Shows the page in ui/ and passes its requests to <see cref="App"/>.</summary>
sealed partial class MainWindow : Form
{
    // ".example" can never be a real site.
    const string Host = "soundra.example", Origin = $"https://{Host}/";

    readonly WebView2 web = new() { Dock = DockStyle.Fill };
    readonly string folder;
    readonly Library library;
    readonly Engine engine;
    readonly App app;
    readonly List<Action> shortcuts = [];
    nint job;

    public MainWindow(string folder)
    {
        this.folder = folder;
        Text = "Soundra";
        Icon = Icon.ExtractAssociatedIcon(Environment.ProcessPath!);
        BackColor = web.DefaultBackgroundColor = Color.FromArgb(0x10, 0x26, 0x2B);
        AutoScaleDimensions = new(96, 96);
        AutoScaleMode = AutoScaleMode.Dpi;
        ClientSize = new(1080, 700);
        MinimumSize = new(640, 520);
        StartPosition = FormStartPosition.CenterScreen;
        Controls.Add(web);

        library = new(folder);
        engine = new(library.Settings);
        app = new(library, engine, () => Invoke(SyncShortcuts), () => Invoke(PickFiles));
    }

    protected override async void OnLoad(EventArgs e)
    {
        base.OnLoad(e);
        try
        {
            await OpenPage();
            SyncShortcuts();
            _ = Task.Run(app.Preload);
        }
        catch (Exception error)
        {
            Program.ShowError(error is WebView2RuntimeNotFoundException
                ? "Soundra'nın penceresi için Microsoft Edge WebView2 gerekiyor. Microsoft'un sitesinden kurup yeniden dene."
                : $"Soundra açılamadı. Biraz bekleyip yeniden dene.\n\n{error.Message}");
            Close();
        }
    }

    async Task OpenPage()
    {
        await web.EnsureCoreWebView2Async(await CoreWebView2Environment.CreateAsync(userDataFolder: folder));
        var core = web.CoreWebView2;
        EndBrowserWithUs(core.BrowserProcessId);
        core.Settings.AreDefaultContextMenusEnabled = false;
        core.Settings.AreBrowserAcceleratorKeysEnabled = false;
        core.Settings.AreDevToolsEnabled = false;
        core.Settings.IsStatusBarEnabled = false;
        core.Settings.IsZoomControlEnabled = false;
        core.SetVirtualHostNameToFolderMapping(Host, Path.Combine(AppContext.BaseDirectory, "ui"),
            CoreWebView2HostResourceAccessKind.Deny);
        // Only our own page may be shown, because it can give commands.
        core.NavigationStarting += (_, e) => e.Cancel = !e.Uri.StartsWith(Origin, StringComparison.Ordinal);
        core.NewWindowRequested += (_, e) => e.Handled = true;
        core.WebMessageReceived += OnRequest;
        core.Navigate(Origin + "index.html");
    }

    async void OnRequest(object? sender, CoreWebView2WebMessageReceivedEventArgs e)
    {
        if (!e.Source.StartsWith(Origin, StringComparison.Ordinal)) return;
        using var message = JsonDocument.Parse(e.WebMessageAsJson);
        var request = message.RootElement;
        var id = request.GetProperty("id").GetInt32();
        var command = request.GetProperty("command").GetString()!;
        var args = request.GetProperty("args");
        // The page only knows the names of dropped files; Windows tells us where they are.
        var dropped = e.AdditionalObjects?.OfType<CoreWebView2File>().Select(f => f.Path).ToArray() ?? []; // Null without files.
        if (dropped.Length > 0) args = JsonSerializer.SerializeToElement(new { Paths = dropped }, Json.Options);

        object reply;
        try { reply = new { Id = id, Result = await Task.Run(() => app.Run(command, args)) }; }
        catch (Exception error) { reply = new { Id = id, Error = error.Message }; }
        if (!IsDisposed && !Disposing) web.CoreWebView2?.PostWebMessageAsJson(JsonSerializer.Serialize(reply, Json.Options));
    }

    string[] PickFiles()
    {
        using var dialog = new OpenFileDialog
        {
            Title = "Ses ekle",
            Multiselect = true,
            Filter = $"Ses dosyaları|{string.Join(';', Decoder.Extensions.Select(x => $"*.{x}"))}",
        };
        return dialog.ShowDialog(this) == DialogResult.OK ? dialog.FileNames : [];
    }

    List<string> SyncShortcuts()
    {
        for (var id = 0; id < shortcuts.Count; id++) Shortcut.Unregister(Handle, id);
        shortcuts.Clear();
        var failed = new List<string>();
        void Add(string? keys, Action action)
        {
            if (Shortcut.Parse(keys) is not { } shortcut) return;
            if (!shortcut.Register(Handle, shortcuts.Count)) failed.Add(keys!);
            shortcuts.Add(action);
        }
        Sound[] sounds;
        string? stop;
        lock (library) (sounds, stop) = ([.. library.Sounds], library.Settings.StopHotkey);
        foreach (var sound in sounds)
        {
            // Decoding a long sound must not hold up the window or other shortcuts.
            Add(sound.Hotkey, () => Task.Run(() =>
            {
                try { app.Toggle(sound.Id); }
                catch (UserError) { } // There may be no window in view to show it in.
            }));
        }
        Add(stop, app.StopAll);
        return failed;
    }

    protected override void WndProc(ref System.Windows.Forms.Message m)
    {
        if (m.Msg == Shortcut.Message && m.WParam >= 0 && m.WParam < shortcuts.Count) shortcuts[(int)m.WParam]();
        base.WndProc(ref m);
    }

    /// <summary>Called from any thread when the program is started a second time.</summary>
    public void ComeForward() => BeginInvoke(() =>
    {
        if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
        Activate();
    });

    protected override void Dispose(bool disposing)
    {
        if (disposing) engine.Dispose();
        base.Dispose(disposing);
    }

    /// <summary>
    /// WebView2 outlives a program that crashes or is ended from Task Manager, and for about
    /// half a minute the program then cannot open its window again. The job is deliberately
    /// never closed: Windows does that when this process ends, which ends the browser.
    /// </summary>
    void EndBrowserWithUs(uint browser)
    {
        const int ExtendedLimits = 9, KillOnClose = 0x2000, LimitFlagsAt = 16, Size = 144;
        const uint SetQuotaAndTerminate = 0x101;
        // Not essential: if any of this fails, only a restart after a crash is slower.
        job = CreateJobObjectW(0, 0);
        var limits = new byte[Size]; // JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        BitConverter.TryWriteBytes(limits.AsSpan(LimitFlagsAt), KillOnClose);
        var process = OpenProcess(SetQuotaAndTerminate, 0, browser);
        if (SetInformationJobObject(job, ExtendedLimits, limits, Size) != 0) AssignProcessToJobObject(job, process);
        if (process != 0) CloseHandle(process);
    }

    [LibraryImport("kernel32")] private static partial nint CreateJobObjectW(nint security, nint name);
    [LibraryImport("kernel32")] private static partial int SetInformationJobObject(nint job, int type, byte[] value, int size);
    [LibraryImport("kernel32")] private static partial int AssignProcessToJobObject(nint job, nint process);
    [LibraryImport("kernel32")] private static partial nint OpenProcess(uint access, int inherit, uint id);
    [LibraryImport("kernel32")] private static partial int CloseHandle(nint handle);
}
