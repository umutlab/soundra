using System.Runtime.InteropServices;

namespace Soundra;

static partial class Program
{
    /// <summary>The installer also looks for this name, to ask the user to close the program.</summary>
    const string Running = "SoundraRunning";

    [STAThread]
    static int Main(string[] arguments)
    {
        // The elevated copy started by MicrophoneSetup does its job and exits without a window.
        if (MicrophoneSetup.RunFromArguments(arguments) is { } code) return code;

        using var show = new EventWaitHandle(false, EventResetMode.AutoReset, "SoundraShow");
        using var running = new Mutex(false, Running, out var first);
        if (!first)
        {
            const uint AnyProcess = uint.MaxValue;
            AllowSetForegroundWindow(AnyProcess);
            show.Set();
            return 0;
        }

        ApplicationConfiguration.Initialize();
        Application.SetUnhandledExceptionMode(UnhandledExceptionMode.CatchException);
        Application.ThreadException += (_, e) => ShowError($"Beklenmedik bir hata oluştu.\n\n{e.Exception.Message}");
        try
        {
            // SOUNDRA_DATA lets tests keep their own library.
            var folder = Environment.GetEnvironmentVariable("SOUNDRA_DATA") ?? Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "io.github.umutlab.soundra");
            using var window = new MainWindow(folder);
            window.HandleCreated += (_, _) => ThreadPool.RegisterWaitForSingleObject(
                show, (_, _) => window.ComeForward(), null, Timeout.Infinite, executeOnlyOnce: false);
            Application.Run(window);
            return 0;
        }
        catch (Exception e)
        {
            ShowError($"Soundra beklenmedik bir hatayla karşılaştı. Biraz bekleyip yeniden aç.\n\n{e.Message}");
            return 1;
        }
    }

    public static void ShowError(string text) =>
        MessageBox.Show(text, "Soundra", MessageBoxButtons.OK, MessageBoxIcon.Error);

    [LibraryImport("user32")]
    private static partial int AllowSetForegroundWindow(uint process);
}
