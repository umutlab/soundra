# Soundra

Hafif, açık kaynaklı bir ses paneli (soundboard). Rust ile yazıldı. [English below.](#english)

![Soundra](docs/screenshot.png)

**[Son sürümü indir](https://github.com/umutlab/soundra/releases/latest)** (Windows, Linux, macOS)

## Özellikler

- **Sınırsız ses:** dosya veya klasör ekle, ya da pencereye sürükle bırak. MP3, WAV, OGG Vorbis, FLAC, M4A/AAC, AIFF ve CAF çalar. (Opus ve WMA desteklenmez.)
- **Çift tıkla, çalsın.** Duraklat, durdur, ileri geri sar; istersen sesler üst üste çalsın.
- **dB kontrolü:** her ses için ayrı, ayrıca genel seviye; -60 dB ile +24 dB arası. Yükseltilen sesin patlamasını sınırlayıcı önler.
- **Mikrofona ses verme:** sesler ve kendi mikrofonun birlikte sanal bir mikrofona gider, Discord'dakiler ve oyundakiler duyar.
- **Kısayollar:** her sese, Soundra simge durumundayken de çalışan bir tuş ata.
- **Hafif:** dosyalar belleğe yüklenmez, çalarken diskten okunur. Ses çalmazken pencere kendini yenilemez.

## Discord'da veya oyunda kullanma

1. **Windows / macOS:** ücretsiz [VB-CABLE](https://vb-audio.com/Cable/) sanal kablosunu kur ve bilgisayarı yeniden başlat.
   **Linux:** kablo yerine şu komut yeter:
   ```sh
   pactl load-module module-null-sink sink_name=soundra sink_properties=device.description=Soundra
   ```
2. Soundra'da **Ayarlar → Sesleri mikrofona gönder** kısmından `CABLE Input` (Linux'ta `Soundra`) seç.
3. **Kendi mikrofonun** kısmından gerçek mikrofonunu seç ki sesin de duyulsun.
4. Discord'da ya da oyunda mikrofon olarak `CABLE Output` (Linux'ta `Monitor of Soundra`) seç. Discord'un gürültü engellemesi ses efektlerini kesebilir; gerekirse kapat.

Kulaklık kullan; hoparlör kullanırsan mikrofonun sesleri ikinci kez alır.

## Bilmen gerekenler

- Soundra dosyaları kopyalamaz, yerlerini hatırlar. Taşınan veya silinen dosya listede kırmızı görünür.
- Harf ve rakam kısayolları Ctrl veya Alt ister, yoksa başka programlarda yazı yazamazdın. F tuşları tek başına çalışır.
- Linux'ta Wayland, genel kısayollara ve pencereye dosya sürüklemeye izin vermeyebilir. X11'de ikisi de çalışır.
- Liste şurada durur: Windows `%APPDATA%\Soundra\data`, Linux `~/.local/share/soundra`, macOS `~/Library/Application Support/Soundra`.

| Tuş | İş |
|---|---|
| Enter | Seçili sesi çal |
| Boşluk | Duraklat / devam et |
| Esc | Durdur |
| Delete | Listeden kaldır (geri alınabilir) |

## Kaynaktan derleme

[Rust](https://rustup.rs) 1.95 veya üstü gerekir. Debian/Ubuntu'da ayrıca `sudo apt install libasound2-dev`.

```sh
cargo run --release
cargo test
```

---

## English

A lightweight, open source soundboard written in Rust.

- **Unlimited sounds** from files, folders or drag and drop: MP3, WAV, OGG Vorbis, FLAC, M4A/AAC, AIFF, CAF. (No Opus or WMA.)
- **Double-click to play**, with pause, seek and optional overlapping playback.
- **Level control in dB**, per sound and overall, from -60 to +24 dB, with a limiter that prevents clipping.
- **Virtual microphone output** that mixes the sounds with your own voice for Discord and games.
- **Global shortcuts** that work while the window is minimised.
- **Light**: files are streamed from disk, and an idle window does not redraw.

**Use it in voice chat:** install [VB-CABLE](https://vb-audio.com/Cable/) (on Linux run the `pactl` command above), choose `CABLE Input` under *Settings → Send sounds to microphone*, choose your real microphone below it, then select `CABLE Output` as the microphone in the other program.

**Build:** Rust 1.95+, plus `libasound2-dev` on Debian/Ubuntu, then `cargo run --release`.

**How it works:** each playing sound has a decoder thread that resamples into a lock-free ring buffer; the audio callback only mixes. See [`src/audio/mod.rs`](src/audio/mod.rs).

## Lisans / License

[MIT](LICENSE)
