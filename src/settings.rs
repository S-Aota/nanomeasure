//! アプリ全体の設定と、表示用の長さフォーマット。
//!
//! 設定は eframe の persistence でアプリ終了後も保存される
//! （保存先は OS ごとのデータディレクトリ）。`format_length` は
//! あくまで画面表示用の桁数調整で、ファイルへの保存には使わない
//! （測定結果 JSON やコマンド履歴は元精度の f64 のまま保存する）。

use std::path::Path;

use serde::{Deserialize, Serialize};

/// eframe storage 内で設定を保存するキー。
pub const SETTINGS_KEY: &str = "settings";

pub const DEFAULT_LENGTH_DIGITS: u8 = 5;

/// 「最近使ったファイル」に残す上限件数。
pub const RECENT_LIMIT: usize = 10;

/// UI 言語。保存値は rust-i18n のロケール名（locales/ 以下のファイル名）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Ja,
    En,
    Kr,
    Cn,
    Tw,
}

impl Language {
    /// 設定ダイアログで選べる言語の一覧。
    pub const ALL: [Language; 5] = [
        Language::Ja,
        Language::En,
        Language::Kr,
        Language::Cn,
        Language::Tw,
    ];

    /// rust-i18n のロケール名。起動時に `set_locale` へ渡す。
    pub fn code(self) -> &'static str {
        match self {
            Language::Ja => "ja",
            Language::En => "en",
            Language::Kr => "kr",
            Language::Cn => "cn",
            Language::Tw => "tw",
        }
    }

    /// 選択肢の表示名。各言語自身の表記のまま（翻訳しない）。
    pub fn label(self) -> &'static str {
        match self {
            Language::Ja => "日本語",
            Language::En => "English",
            Language::Kr => "한국어",
            Language::Cn => "简体中文",
            Language::Tw => "繁體中文",
        }
    }

    pub fn from_code(code: &str) -> Option<Language> {
        match code {
            "ja" => Some(Language::Ja),
            "en" => Some(Language::En),
            "kr" => Some(Language::Kr),
            "cn" => Some(Language::Cn),
            "tw" => Some(Language::Tw),
            _ => None,
        }
    }
}

impl Default for Language {
    fn default() -> Self {
        Language::En
    }
}

/// 保存ファイルを手で書き換えられても既定値に戻せるよう、未知の値は En にする。
impl<'de> Deserialize<'de> for Language {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let code = String::deserialize(deserializer)?;
        Ok(Self::from_code(&code).unwrap_or_default())
    }
}

/// 文字列として保存する。derive のままだと eframe の保存形式 (RON) で
/// 識別子（`ja`）として書かれ、読み戻しに失敗して設定ごと既定値に戻るため。
impl Serialize for Language {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.code())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 長さ表示の小数点以下桁数（1〜5）。
    pub length_digits: u8,
    /// UI 言語。起動時に `rust_i18n::set_locale` へ反映される。
    pub language: Language,
    /// 最近開いた（または保存した）コマンド履歴ファイルのパス。新しい順、
    /// 最大 [`RECENT_LIMIT`] 件。文字列で持つのは、eframe の保存形式 (RON) を
    /// 素直に往復させるため。
    pub recent: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            length_digits: DEFAULT_LENGTH_DIGITS,
            language: Language::default(),
            recent: Vec::new(),
        }
    }
}

impl Settings {
    /// 保存ファイルはユーザーが手で書き換えられるので、範囲外の値を直す。
    pub fn sanitized(mut self) -> Self {
        self.length_digits = self.length_digits.clamp(1, 5);
        // 空文字・重複を落とし、上限件数までに切り詰める。
        let mut seen: Vec<String> = Vec::new();
        self.recent.retain(|path| {
            if path.is_empty() || seen.iter().any(|s| same_path(s, path)) {
                return false;
            }
            seen.push(path.clone());
            true
        });
        self.recent.truncate(RECENT_LIMIT);
        self
    }

    /// 最近使ったファイルとして先頭へ積む（同じファイルは 1 つに寄せる）。
    pub fn push_recent(&mut self, path: &Path) {
        self.remove_recent(path);
        self.recent.insert(0, path.to_string_lossy().into_owned());
        self.recent.truncate(RECENT_LIMIT);
    }

    /// 最近使ったファイルの一覧から除く。
    pub fn remove_recent(&mut self, path: &Path) {
        let text = path.to_string_lossy();
        self.recent.retain(|p| !same_path(p, text.as_ref()));
    }

    pub fn clear_recent(&mut self) {
        self.recent.clear();
    }

    /// eframe storage から読み込む。未保存・読み込み失敗は既定値。
    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        let mut settings = storage
            .and_then(|s| eframe::get_value::<Self>(s, SETTINGS_KEY))
            .unwrap_or_default()
            .sanitized();
        // 消えたファイルは一覧に残さない（存在しない項目をメニューに出さない）。
        settings.recent.retain(|path| Path::new(path).is_file());
        settings
    }
}

/// パスが同じファイルを指しているか（Windows は大文字小文字を区別しない）。
fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// 末尾の余計な 0 を落として長さを文字列化する（表示専用）。
pub fn format_length(v: f64, digits: u8) -> String {
    let s = format!("{v:.prec$}", prec = digits as usize);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_trailing_zeros() {
        assert_eq!(format_length(0.5, 5), "0.5");
        assert_eq!(format_length(1.0, 5), "1");
        assert_eq!(format_length(0.093517, 5), "0.09352");
        assert_eq!(format_length(0.0, 5), "0");
    }

    #[test]
    fn respects_digits() {
        assert_eq!(format_length(0.093517, 1), "0.1");
        assert_eq!(format_length(0.093517, 2), "0.09");
        assert_eq!(format_length(0.093517, 3), "0.094");
    }

    #[test]
    fn default_and_sanitize() {
        assert_eq!(Settings::default().length_digits, 5);
        let mut s = Settings::default();
        s.length_digits = 7;
        assert_eq!(s.clone().sanitized().length_digits, 5);
        s.length_digits = 0;
        assert_eq!(s.clone().sanitized().length_digits, 1);
    }

    #[test]
    fn language_default_and_roundtrip() {
        assert_eq!(Settings::default().language, Language::En);
        let json = serde_json::to_string(&Settings::default()).unwrap();
        let s: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s.language, Language::En);
    }

    #[test]
    fn unknown_language_falls_back_to_en() {
        // 手で書き換えられた保存ファイルでも、他の設定は壊さず読み込む。
        let s: Settings =
            serde_json::from_str(r#"{"language": "fr", "length_digits": 3}"#).unwrap();
        assert_eq!(s.language, Language::En);
        assert_eq!(s.length_digits, 3);
        // 言語フィールドが無い（旧バージョンの）保存データも読める。
        let s: Settings = serde_json::from_str(r#"{"length_digits": 2}"#).unwrap();
        assert_eq!(s.language, Language::En);
    }

    /// eframe の persistence は RON。unit バリアントが識別子として書かれると
    /// 読み戻しに失敗して設定が全て既定値へ戻るため、文字列で往復できることを確かめる。
    #[test]
    fn language_ron_roundtrip() {
        let s = Settings::default();
        let ron_text = ron::to_string(&s).unwrap();
        assert!(ron_text.contains("language:\"en\""), "got: {ron_text}");
        let back: Settings = ron::from_str(&ron_text).unwrap();
        assert_eq!(back.language, Language::En);
        assert_eq!(back.length_digits, s.length_digits);
    }

    /// 最近使ったファイルは新しい順・重複なし・上限ありで積まれること。
    #[test]
    fn recent_is_deduped_newest_first_and_capped() {
        let mut s = Settings::default();
        for i in 0..(RECENT_LIMIT + 3) {
            s.push_recent(Path::new(&format!("C:/data/{i}.nmjson")));
        }
        assert_eq!(s.recent.len(), RECENT_LIMIT);
        assert_eq!(s.recent[0], format!("C:/data/{}.nmjson", RECENT_LIMIT + 2));

        // 既にあるファイルを開き直すと、重複せず先頭へ移る。
        let reopened = format!("C:/data/{}.nmjson", RECENT_LIMIT);
        s.push_recent(Path::new(&reopened));
        assert_eq!(s.recent[0], reopened);
        assert_eq!(s.recent.iter().filter(|p| **p == reopened).count(), 1);
        assert_eq!(s.recent.len(), RECENT_LIMIT);

        s.remove_recent(Path::new(&reopened));
        assert!(!s.recent.iter().any(|p| p == &reopened));
        s.clear_recent();
        assert!(s.recent.is_empty());
    }

    /// 手で書き換えられた保存データ（空文字・重複・過多・recent 無し）を直せること。
    #[test]
    fn recent_is_sanitized_and_optional() {
        let s = Settings {
            recent: vec![
                String::new(),
                "C:/a.nmjson".to_owned(),
                "c:/A.NMJSON".to_owned(), // Windows では同じファイル
                "C:/b.nmjson".to_owned(),
            ],
            ..Settings::default()
        };
        let s = s.sanitized();
        // Windows だけ大文字小文字を同じファイルとして寄せる。
        let expected: Vec<&str> = if cfg!(windows) {
            vec!["C:/a.nmjson", "C:/b.nmjson"]
        } else {
            vec!["C:/a.nmjson", "c:/A.NMJSON", "C:/b.nmjson"]
        };
        assert_eq!(
            s.recent.iter().map(String::as_str).collect::<Vec<_>>(),
            expected
        );
        // recent キーの無い旧データも読める（既定 = 空）。
        let old: Settings = ron::from_str(r#"(length_digits:3,language:"ja")"#).unwrap();
        assert!(old.recent.is_empty());
        assert_eq!(old.length_digits, 3);
    }
}
