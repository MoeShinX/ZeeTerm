//! 系统界面语言：决定「跟随系统」时用中文、英文还是印尼文。

/// 系统界面语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemLanguage {
    Zh,
    En,
    Id,
}

/// 把 POSIX locale 值（`id_ID.UTF-8`、`zh_CN.UTF-8`、`en_US.UTF-8`…）分成三种语言。
/// 旧式印尼语代码 `in` 也认：部分老系统仍把 Indonesian 写成 `in_ID`。
/// Windows 本机不走这条：只在 macOS/Unix 和单测里编译。
#[cfg(any(test, target_os = "macos", all(not(windows), not(target_os = "macos"))))]
fn classify_posix(value: &str) -> SystemLanguage {
    let v = value.to_ascii_lowercase();
    if v.starts_with("zh") {
        SystemLanguage::Zh
    } else if v.starts_with("id") || v.starts_with("in_") || v == "in" {
        SystemLanguage::Id
    } else {
        SystemLanguage::En
    }
}

/// 把 Windows LANGID 分成三种语言：只看主语言 ID（低 10 位）。
/// 中文主语言 `0x04`，印尼语主语言 `0x21`（如 `0x0421` = Indonesian）。
fn classify_windows_lang_id(lang_id: u16) -> SystemLanguage {
    match lang_id & 0x3ff {
        0x04 => SystemLanguage::Zh,
        0x21 => SystemLanguage::Id,
        _ => SystemLanguage::En,
    }
}

/// 系统界面语言。
pub fn system_language() -> SystemLanguage {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::GetUserDefaultUILanguage;
        // SAFETY: 无参数、无副作用，只读当前用户的语言设置。
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        classify_windows_lang_id(lang_id)
    }
    // macOS：从 Finder / Dock 启动的程序一般没有 LANG，系统界面语言要问 NSLocale。
    #[cfg(target_os = "macos")]
    {
        macos::preferred_language()
    }
    // 其他 Unix 按 POSIX locale 判断；LC_ALL 优先于 LC_MESSAGES，最后才是 LANG。
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|value| !value.is_empty())
            .map_or(SystemLanguage::En, |value| classify_posix(&value))
    }
}

/// 系统界面语言是不是中文。主语言 ID 0x04 = 中文（简体、繁体都算）。
pub fn system_is_chinese() -> bool {
    system_language() == SystemLanguage::Zh
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2_foundation::{NSArray, NSLocale, NSString};

    use super::classify_posix;
    use super::SystemLanguage;

    /// macOS 的首选语言（`NSLocale.preferredLanguages` 的第一项）。
    pub fn preferred_language() -> SystemLanguage {
        let languages: objc2::rc::Retained<NSArray<NSString>> = NSLocale::preferredLanguages();
        let Some(first) = languages.firstObject() else {
            return SystemLanguage::En;
        };
        classify_posix(&first.to_string())
    }

    /// macOS 的首选语言是不是中文。
    pub fn preferred_language_is_chinese() -> bool {
        preferred_language() == SystemLanguage::Zh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_detection_never_panics() {
        // 只验证接口可用；系统语言取决于这台机器，不能断言具体值。
        let _ = system_is_chinese();
        let _ = system_language();
    }

    #[test]
    fn posix_values_classify() {
        assert_eq!(classify_posix("zh_CN.UTF-8"), SystemLanguage::Zh);
        assert_eq!(classify_posix("ZH_TW"), SystemLanguage::Zh);
        assert_eq!(classify_posix("id_ID.UTF-8"), SystemLanguage::Id);
        assert_eq!(classify_posix("in_ID"), SystemLanguage::Id);
        assert_eq!(classify_posix("en_US.UTF-8"), SystemLanguage::En);
        assert_eq!(classify_posix("fr_FR"), SystemLanguage::En);
    }

    #[test]
    fn windows_langids_classify() {
        // 0x0404 简体中文、0x0804 繁体中文（台湾）、0x0421 印尼语、0x0409 美式英文。
        assert_eq!(classify_windows_lang_id(0x0404), SystemLanguage::Zh);
        assert_eq!(classify_windows_lang_id(0x0804), SystemLanguage::Zh);
        assert_eq!(classify_windows_lang_id(0x0421), SystemLanguage::Id);
        assert_eq!(classify_windows_lang_id(0x0409), SystemLanguage::En);
    }
}
