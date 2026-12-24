# Soundra

Windows için hızlı bir soundboard. Ses yükle, tuşa bas; Discord, WhatsApp ve
mikrofonunu kullanan diğer uygulamalardaki kişiler duysun. Sanal kablo gerekmez.

## Neler yapar

- MP3, WAV, OGG, FLAC ve M4A dosyalarını sürükleyip bırakarak ekler.
- Karşıya giden sesi, senin duyduğunu ve mikrofonunu ayrı ayrı ayarlar.
- Her sese kendi seviyesini, kategorisini ve kısayolunu verir. Kısayollar oyundayken de çalışır.
- İstersen ses çalarken mikrofonunu kısar.
- Sesleri bilgisayarında tutar. Hesap, internet bağlantısı ve veri toplama yoktur.

## Nasıl çalışır

Soundra, seçtiğin mikrofona küçük bir ses efekti (APO) ekler. Windows mikrofon sesini
bu efektten geçirir, efekt de çaldığın sesi araya karıştırır. Bu yüzden Discord'da
mikrofon değiştirmen gerekmez. Soundra kapalıyken mikrofonun sesi aynen geçer.

Bağlamak için **Mikrofonu bağla** düğmesine bas. Yönetici izni gerekir ve bilgisayarın
sesi birkaç saniye kesilir. Aynı pencereden bağlantıyı kaldırınca değişen ayarlar eski
haline döner. Programı silmeden önce bağlantıyı kaldır.

### İmzasız efektlere izin

Efekt dosyası dijital olarak imzalı değildir. Denenen Windows 11 bilgisayarında bu sorun
olmadı. Windows onu yüklemezse penceredeki
**İmzasız ses efektlerine izin ver** seçeneği gerekir. Bu seçenek
`DisableProtectedAudioDG` ayarını açar. Ayar açıkken yönetici izni almış başka programlar
da imzasız efekt ekleyebilir ve bazı korumalı içerikler çalmayabilir. Equalizer APO gibi
programlar da bu ayarı kullanır; Soundra bağlantısını kaldırınca onları yeniden ayarlaman
gerekebilir.

### Ses gitmiyorsa

- Discord'da sesli kanaldan çıkıp yeniden katıl.
- Discord'un gürültü engellemesini (Krisp) kapat; efekt seslerini gürültü sanabilir.
- Mikrofonu özel (exclusive) ya da ham (raw) kipte açan programlarda efekt çalışmaz.

## Derleme

Rust ve Visual Studio C++ derleme araçları gerekir.

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1
```

Program `target\release\soundra.exe` olarak oluşur. Testler için `cargo test --workspace`.

Tasarım kararları: [docs/superpowers/specs/2026-12-23-soundra-design.md](docs/superpowers/specs/2026-12-23-soundra-design.md)
