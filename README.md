# Soundra

Windows için hızlı bir soundboard. Ses yükle, tuşa bas; Discord, WhatsApp ve
mikrofonunu kullanan diğer uygulamalardaki kişiler duysun. Sanal kablo gerekmez.

## Neler yapar

- MP3, WAV, OGG (WhatsApp ve Discord ses mesajları dahil), Opus, FLAC, M4A, AAC, WMA, AIFF,
  CAF ve AMR dosyalarını sürükleyip bırakarak ekler. MP4, MOV, MKV, WebM, AVI ve 3GP
  videoların sesini de alır.
- Karşıya giden sesi, senin duyduğunu ve mikrofonunu ayrı ayrı ayarlar.
- Her sese kendi seviyesini, kategorisini ve kısayolunu verir. Kısayollar oyundayken de çalışır.
- İstersen ses çalarken mikrofonunu kısar.
- Sesleri bilgisayarında tutar. Hesap, internet bağlantısı ve veri toplama yoktur.

## İndirme

[Son sürümü indir](https://github.com/umutlab/soundra/releases/latest): `Soundra-Setup.exe` dosyasını
çalıştır. Kurulum yönetici izni ister. Windows 11'de denendi.

Kaldırmak için Windows'un **Yüklü uygulamalar** listesini kullan. Kaldırıcı önce mikrofon ayarlarını
eski haline döndürür, seslerini silmeden önce sorar.

0.1 sürümünden geçiyorsan seslerin ve mikrofon bağlantın olduğu gibi çalışır. Eski `soundra.exe`
dosyasını silebilirsin.

## Nasıl çalışır

Soundra, seçtiğin mikrofona küçük bir ses efekti (APO) ekler. Windows mikrofon sesini
bu efektten geçirir, efekt de çaldığın sesi araya karıştırır. Bu yüzden Discord'da
mikrofon değiştirmen gerekmez. Soundra kapalıyken mikrofonun sesi aynen geçer.

Bağlamak için **Mikrofonu bağla** düğmesine bas. Yönetici izni gerekir ve bilgisayarın
sesi birkaç saniye kesilir. Aynı pencereden bağlantıyı kaldırınca değişen ayarlar eski
haline döner.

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
- Mikrofonu özel (exclusive) kipte açan programlarda efekt çalışmaz.
- Mikrofonda boş efekt yeri yoksa Soundra, sürücünün kendi efektinin (ör. Realtek gürültü
  azaltma) yerine geçer. **Bağlantıyı kaldır** onu geri getirir.

## Derleme

.NET 10 SDK, Visual Studio C++ derleme araçları ve [Inno Setup 6](https://jrsoftware.org/isdl.php) gerekir.

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1
```

Testleri çalıştırır ve `build\Soundra-Setup.exe` dosyasını oluşturur. Program `src/Soundra` (C#),
mikrofon efekti `src/Effect` (C++), arayüz `ui` klasöründedir.

Kullanılan yazılımların lisansları: [setup/licenses.txt](setup/licenses.txt).
