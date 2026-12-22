//! Interface texts.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Tr,
    En,
}

impl Lang {
    pub fn system() -> Self {
        match sys_locale::get_locale() {
            Some(l) if l.to_lowercase().starts_with("tr") => Self::Tr,
            _ => Self::En,
        }
    }

    pub fn text(self) -> &'static Text {
        match self {
            Self::Tr => &TR,
            Self::En => &EN,
        }
    }
}

macro_rules! texts {
    ($($name:ident: $tr:literal, $en:literal;)*) => {
        pub struct Text { $(pub $name: &'static str,)* }
        static TR: Text = Text { $($name: $tr,)* };
        static EN: Text = Text { $($name: $en,)* };
    };
}

texts! {
    add_files: "Ses ekle", "Add sounds";
    add_folder: "Klasör ekle", "Add folder";
    search: "Ara", "Search";
    settings: "Ayarlar", "Settings";
    col_name: "Ad", "Name";
    col_length: "Süre", "Length";
    col_level: "Seviye", "Level";
    col_hotkey: "Kısayol", "Shortcut";
    empty_title: "Listen boş", "Your list is empty";
    empty_hint: "Ses dosyalarını buraya sürükle ya da Ses ekle'ye bas. Çalmak için çift tıkla.",
        "Drop audio files here or press Add sounds. Double-click a sound to play it.";
    no_match: "Aramayla eşleşen ses yok", "No sounds match your search";
    drop_here: "Eklemek için bırak", "Drop to add";
    play: "Çal", "Play";
    pause: "Duraklat", "Pause";
    resume: "Devam et", "Resume";
    stop: "Durdur", "Stop";
    rename: "Yeniden adlandır", "Rename";
    remove: "Listeden kaldır", "Remove from list";
    reset_level: "Seviyeyi 0 dB yap", "Reset level to 0 dB";
    open_folder: "Klasörünü aç", "Open its folder";
    assign: "Ata", "Assign";
    hotkey_assign: "Kısayol ata", "Assign shortcut";
    hotkey_clear: "Kısayolu sil", "Clear shortcut";
    hotkey_press: "Tuşlara bas…", "Press keys…";
    hotkey_cancel: "Vazgeçmek için Esc", "Esc to cancel";
    hotkey_modifier: "Harf ve rakamları Ctrl veya Alt ile birlikte kullan", "Combine letters and digits with Ctrl or Alt";
    hotkey_unsupported: "Bu tuş kısayol olarak kullanılamıyor", "This key cannot be used as a shortcut";
    hotkey_refused: "Kısayol kullanılamadı, başka bir program kullanıyor olabilir:", "Shortcut unavailable, another program may be using it:";
    removed: "Listeden kaldırıldı:", "Removed from list:";
    undo: "Geri al", "Undo";
    added: "ses eklendi", "sounds added";
    nothing_added: "Yeni ses bulunamadı", "No new sounds found";
    cannot_play: "Çalınamadı:", "Could not play:";
    file_missing: "Dosya bulunamadı", "File not found";
    nothing_playing: "Çalan ses yok", "Nothing playing";
    volume: "Kulaklık", "Speakers";
    volume_mic: "Mikrofon hattı", "Mic line";
    muted: "Sessiz", "Muted";
    speakers: "Dinleme aygıtı", "Listening device";
    system_default: "Sistem varsayılanı", "System default";
    virtual_mic: "Sesleri mikrofona gönder", "Send sounds to microphone";
    virtual_mic_hint: "Discord veya oyundakilerin sesleri duyması için burada sanal kabloyu (ör. CABLE Input) seç, o programda mikrofon olarak kablonun diğer ucunu (CABLE Output) kullan.",
        "To let people in Discord or games hear your sounds, pick a virtual cable here (e.g. CABLE Input) and use its other end (CABLE Output) as the microphone in that program.";
    virtual_mic_link: "Ücretsiz sanal kabloyu indir (VB-CABLE)", "Get a free virtual cable (VB-CABLE)";
    microphone: "Kendi mikrofonun", "Your microphone";
    microphone_level: "Mikrofon seviyesi", "Microphone level";
    off: "Kapalı", "Off";
    device_missing: "Aygıt kullanılamıyor:", "Device unavailable:";
    refresh: "Aygıtları yenile", "Refresh devices";
    limiter: "Yükseltilen sesin patlamasını önle", "Prevent boosted sounds from clipping";
    overlap: "Sesler üst üste çalabilsin", "Let sounds overlap";
    stop_hotkey: "Tümünü durdur kısayolu", "Stop all shortcut";
    language: "Dil", "Language";
    close: "Kapat", "Close";
    save_failed: "Liste kaydedilemedi:", "Could not save the list:";
    library_damaged: "Liste dosyası okunamadı, yedeği şurada:", "The list file could not be read, a backup is at:";
    already_running: "Soundra zaten açık.", "Soundra is already running.";
}
