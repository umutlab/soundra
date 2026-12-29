using System.Security.Principal;
using System.Text.Json;
using static Soundra.MicrophoneSetup;

namespace Soundra.Tests;

public class SetupTests
{
    static RegistryValue One(string text) => RegistryValue.String(text);
    static RegistryValue Many(params string[] items) => RegistryValue.List(items);

    static Dictionary<string, string[]> Planned(params (string Name, RegistryValue Value)[] current)
    {
        var values = current.ToDictionary(c => c.Name, c => c.Value);
        return Plan(values.GetValueOrDefault).ToDictionary(c => c.Name, c => c.Value.Items);
    }

    [Fact]
    public void A_free_slot_is_used_and_other_effects_stay()
    {
        var plan = Planned((MicrophoneSetup.Stream, One("{S}")), (Endpoint, One("{E}")));
        Assert.Equal([Clsid], plan[Mode]);
        Assert.Equal([DefaultMode, RawMode], plan[ModeModes]);
        Assert.Equal(2, plan.Count);

        plan = Planned((Mode, One("{M}")));
        Assert.Equal([Clsid], plan[Endpoint]);
        Assert.Equal([DefaultMode], plan[EndpointModes]);
        Assert.Equal(2, plan.Count);
    }

    /// <summary>Found on a Realtek microphone with a voice changer: the endpoint effect stays.</summary>
    [Fact]
    public void Without_a_free_slot_only_the_drivers_mode_effect_makes_way()
    {
        var plan = Planned((LegacyMode, One("{old}")), (Mode, One("{Realtek}")), (Endpoint, One("{Changer}")),
            (ModeModes, Many(DefaultMode, "{X}")));
        Assert.Equal([Clsid], plan[Mode]);
        Assert.Equal([DefaultMode, "{X}", RawMode], plan[ModeModes]);
        Assert.Equal(2, plan.Count);
    }

    [Fact]
    public void Lists_are_extended_and_reinstall_changes_nothing()
    {
        var plan = Planned((ModeList, Many("{M}")), (EndpointList, Many("{E}")));
        Assert.Equal(["{M}", Clsid], plan[ModeList]);
        Assert.False(plan.ContainsKey(Mode) || plan.ContainsKey(EndpointList));

        Assert.Empty(Planned((Mode, One(Clsid.ToLowerInvariant())), (ModeModes, Many(DefaultMode, RawMode))));
    }

    [Fact]
    public void Only_places_that_reach_discord_count_as_connected()
    {
        static bool Has(string[] ours, params string[] others) => IsConnected(name =>
            ours.Contains(name) ? One(Clsid) : others.Contains(name) ? One("{E}") : null);
        Assert.True(Has([Mode], Endpoint) && Has([Endpoint], Mode));
        // Raw recordings skip stream effects, and a list next to a single value is ignored.
        Assert.False(Has([MicrophoneSetup.Stream]) || Has([EndpointList], Endpoint));
    }

    [Fact]
    public void Legacy_effects_are_carried_over_and_effects_are_switched_on()
    {
        var plan = Planned((LegacyStream, One("{L}")), (LegacyMode, One("{G}")), (EffectsOff, RegistryValue.Number(1)));
        Assert.Equal(["{L}"], plan[StreamList]);
        Assert.Equal(["{G}", Clsid], plan[ModeList]);
        Assert.True(plan.ContainsKey(EffectsOff) && !plan.ContainsKey(Mode));
    }

    [Fact]
    public void Only_a_single_persons_account_may_send_sound()
    {
        Assert.Matches(PersonSid, WindowsIdentity.GetCurrent().User!.Value);
        Assert.Matches(PersonSid, "S-1-12-1-1-2-3-4");
        foreach (var bad in new[] { "", "S-1-1-0", "S-1-5-32-545", "S-1-5-21-", "S-1-5-21-1)(A;;GA;;;WD", "S-1-5-21-1\n" })
            Assert.DoesNotMatch(PersonSid, bad);
    }

    [Fact]
    public void Only_real_guids_reach_the_registry_path()
    {
        Assert.Matches(MicrophoneId, "{01234567-89ab-4cde-8f01-23456789ae67}");
        foreach (var bad in new[]
        {
            "", "{01234567-89ab-4cde-8f01-23456789ae6}", @"{01234567-89ab-4cde-8f01-23456789a\..}",
            "{01234567-89ab-4cde-8f01-23456789ae67} --allow-unsigned", "{01234567-89ab-4cde-8f01-23456789ae67}\n", "ş",
        })
            Assert.DoesNotMatch(MicrophoneId, bad);
    }

    /// <summary>Otherwise a connection made by version 0.1 could not be undone.</summary>
    [Fact]
    public void Backups_of_version_0_1_are_understood()
    {
        var value = JsonSerializer.Deserialize<RegistryValue>("""{"kind": 1, "bytes": [123, 0, 125, 0, 0, 0]}""", Json.Options)!;
        Assert.Equal(["{}"], value.Items);
        Assert.Equal(One("{}"), value);
        var text = JsonSerializer.Serialize(value, new JsonSerializerOptions(Json.Options) { WriteIndented = false });
        Assert.Equal("""{"kind":1,"bytes":[123,0,125,0,0,0]}""", text);
    }

    [Theory]
    [InlineData("Ctrl+Shift+KeyA", 6, 'A')]
    [InlineData("Alt+Digit5", 1, '5')]
    [InlineData("F13", 0, 0x7C)]
    [InlineData("Numpad3", 0, 0x63)]
    public void Shortcuts_are_understood(string keys, int modifiers, int key) =>
        Assert.Equal(new Shortcut((uint)modifiers, (uint)key), Shortcut.Parse(keys));

    [Theory]
    [InlineData("")]
    [InlineData("Ctrl+")]
    [InlineData("Hyper+KeyA")]
    [InlineData("KeyŞ")]
    [InlineData("F99")]
    public void Unknown_shortcuts_are_refused(string keys) => Assert.Null(Shortcut.Parse(keys));
}
