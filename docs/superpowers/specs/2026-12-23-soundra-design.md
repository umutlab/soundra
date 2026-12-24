# Soundra tasarımı

## Amaç

Windows için hızlı bir soundboard. Kullanıcı ses yükler, tuşla çalar; Discord, WhatsApp
ve mikrofon kullanan diğer uygulamalardaki kişiler sesi duyar. Karşıya giden seviye
kullanıcının kendi duyduğu seviyeden ayrı ayarlanır.

## Yaklaşımlar

| Yol | Sonuç |
|---|---|
| Sanal kablo (VB-CABLE) | Kullanıcı reddetti: ek kurulum istemiyor. |
| Kendi çekirdek sürücümüz | Microsoft imzası gerekir; pahalı ve uzun. |
| Uygulamalara kod enjekte etmek | Kırılgan ve riskli. |
| **Gerçek mikrofona takılan ses efekti (APO)** | **Seçildi.** Soundpad'in yaptığına en yakın yol. |

## Bileşenler

- `soundra-shared`: paylaşılan bellek düzeni, halka tampon, sınırlayıcı. Sistemden bağımsız, testli.
- `soundra-apo`: `audiodg.exe` içinde çalışan Rust DLL. Mikrofon sesine halka tampondaki sesi ekler.
- `soundra-core`: ses çözme, kitaplık, karıştırıcı, kendine dinletme, mikrofon besleme.
- `soundra-app`: Tauri 2 arayüzü, kısayollar, efekt kurulum/kaldırma.

## Kurallar

- APO bölümü oluşturur (`Global\` ad alanı hizmet yetkisi ister), uygulama yalnızca açar.
- Bellekten gelen her değer güvenilmezdir: indisler sınırlanır, NaN/sonsuz sıfırlanır.
- Ses iş parçacığında bellek ayırma, kilit, dosya erişimi ve panik yoktur.
- Uygulama kapalıysa ya da takılırsa mikrofon sesi değişmeden geçer.
- Her sesin mikrofon ve hoparlör için ayrı konumu vardır; iki aygıtın saat farkı sorun olmaz.
- Kurulum mevcut kayıt değerlerini yedekler, kaldırma aynen geri yükler.
- Kurulum yönetici izni ister ve değiştirdiği ayarları kullanıcıya önceden söyler.

## Özellikler

MP3/WAV/OGG/FLAC, sürükle-bırak, arama, kategori, favori, ses başına seviye, karşıya giden
seviye, kendi duyduğum seviye, mikrofon seviyesi, çalarken mikrofonu kısma, genel kısayollar,
hepsini durdur, canlı göstergeler, Türkçe koyu arayüz, kurulum rehberi.

## Kapsam dışı

Ses değiştirici, bulut, hesap, telemetri, Windows dışı sistemler.

## Bilinen sınırlar

- İmzasız APO için Windows'un korumalı ses ayarının kapatılması gerekebilir. Kullanıcı onayı şarttır.
- Mikrofonu özel (exclusive) kipte açan uygulamalar efektleri atlar.
- Discord'un gürültü engelleme özelliği efekt seslerini bastırabilir.
