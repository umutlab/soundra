using System.Runtime.InteropServices;

namespace Soundra;

/// <summary>A key combination that works in every program, saved as for example "Ctrl+Shift+KeyA".</summary>
readonly partial record struct Shortcut(uint Modifiers, uint Key)
{
    const uint Alt = 1, Control = 2, Shift = 4, NoRepeat = 0x4000;
    public const int Message = 0x0312; // WM_HOTKEY

    /// <summary>Keys whose meaning depends on the keyboard's language, by their position.</summary>
    static readonly Dictionary<string, uint> Positions = new()
    {
        ["Minus"] = 0x0C, ["Equal"] = 0x0D, ["BracketLeft"] = 0x1A, ["BracketRight"] = 0x1B,
        ["Semicolon"] = 0x27, ["Quote"] = 0x28, ["Backquote"] = 0x29, ["Backslash"] = 0x2B,
        ["Comma"] = 0x33, ["Period"] = 0x34, ["Slash"] = 0x35, ["IntlBackslash"] = 0x56,
    };

    static readonly Dictionary<string, Keys> Named = new()
    {
        ["Space"] = Keys.Space, ["Enter"] = Keys.Enter, ["Tab"] = Keys.Tab, ["Insert"] = Keys.Insert,
        ["Delete"] = Keys.Delete, ["Home"] = Keys.Home, ["End"] = Keys.End, ["PageUp"] = Keys.PageUp,
        ["PageDown"] = Keys.PageDown, ["ArrowUp"] = Keys.Up, ["ArrowDown"] = Keys.Down,
        ["ArrowLeft"] = Keys.Left, ["ArrowRight"] = Keys.Right, ["NumpadAdd"] = Keys.Add,
        ["NumpadSubtract"] = Keys.Subtract, ["NumpadMultiply"] = Keys.Multiply, ["NumpadDivide"] = Keys.Divide,
        ["NumpadDecimal"] = Keys.Decimal, ["NumpadEnter"] = Keys.Enter, ["NumLock"] = Keys.NumLock,
        ["Pause"] = Keys.Pause, ["PrintScreen"] = Keys.PrintScreen, ["ScrollLock"] = Keys.Scroll,
    };

    /// <summary>Understands the browser's key names. Null if it cannot be used.</summary>
    public static Shortcut? Parse(string? keys)
    {
        if (string.IsNullOrEmpty(keys)) return null;
        var parts = keys.Split('+');
        uint modifiers = 0;
        foreach (var part in parts[..^1])
        {
            uint modifier = part switch { "Ctrl" => Control, "Alt" => Alt, "Shift" => Shift, _ => 0 };
            if (modifier == 0) return null;
            modifiers |= modifier;
        }
        var key = Code(parts[^1]);
        return key == 0 ? null : new(modifiers, key);
    }

    static uint Code(string name)
    {
        if (Named.TryGetValue(name, out var named)) return (uint)named;
        if (Positions.TryGetValue(name, out var position)) return MapVirtualKeyW(position, 1);
        if (name.Length == 4 && name.StartsWith("Key") && name[3] is >= 'A' and <= 'Z') return name[3];
        if (name.Length == 6 && name.StartsWith("Digit") && char.IsAsciiDigit(name[5])) return name[5];
        if (name.Length == 7 && name.StartsWith("Numpad") && char.IsAsciiDigit(name[6]))
            return (uint)Keys.NumPad0 + name[6] - '0';
        if (name.StartsWith('F') && int.TryParse(name.AsSpan(1), out var f) && f is >= 1 and <= 24)
            return (uint)Keys.F1 + (uint)f - 1;
        return 0;
    }

    /// <summary>False if another program already owns it. Belongs to the thread of <paramref name="window"/>.</summary>
    public bool Register(nint window, int id) => RegisterHotKey(window, id, Modifiers | NoRepeat, Key);

    public static void Unregister(nint window, int id) => UnregisterHotKey(window, id);

    [LibraryImport("user32")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool RegisterHotKey(nint window, int id, uint modifiers, uint key);

    [LibraryImport("user32")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool UnregisterHotKey(nint window, int id);

    [LibraryImport("user32")]
    private static partial uint MapVirtualKeyW(uint code, uint type);
}
