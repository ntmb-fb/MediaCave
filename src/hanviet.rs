use flate2::read::DeflateDecoder;
use std::{collections::HashMap, io::Read, sync::LazyLock};

static DICT: LazyLock<HashMap<char, String>> = LazyLock::new(|| {
    let mut decoder = DeflateDecoder::new(&include_bytes!("hanviet.deflate")[..]);
    let mut raw = String::new();
    decoder
        .read_to_string(&mut raw)
        .expect("Valid embedded hanviet dictionary");
    let mut map = HashMap::with_capacity(22_000);
    for line in raw.lines() {
        let Some((hex, reading)) = line.split_once('\t') else {
            continue;
        };
        if let Ok(cp) = u32::from_str_radix(hex, 16)
            && let Some(ch) = char::from_u32(cp)
        {
            map.insert(ch, reading.to_owned());
        }
    }
    map
});

pub(crate) fn is_chinese_language(lang: Option<&str>) -> bool {
    let Some(code) = lang.map(|s| s.trim().to_ascii_lowercase()) else {
        return false;
    };
    matches!(code.as_str(), "zh" | "cn" | "yue" | "wuu") || code.starts_with("zh-")
}

fn title_case_syllable(syllable: &str) -> String {
    let mut chars = syllable.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(syllable.len());
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    out
}

pub(crate) fn to_han_viet(text: &str) -> Option<String> {
    let dict = &*DICT;
    let mut out = String::new();
    let mut converted = false;
    let mut prev_ascii_alnum = false;

    for ch in text.chars() {
        if let Some(reading) = dict.get(&ch) {
            converted = true;
            if !out.is_empty() && !out.ends_with([' ', '(', '[']) {
                out.push(' ');
            }
            out.push_str(&title_case_syllable(reading));
            prev_ascii_alnum = false;
        } else if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            prev_ascii_alnum = false;
        } else {
            match ch {
                '：' | ':' => {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push_str(": ");
                    prev_ascii_alnum = false;
                }
                '·' | '・' => {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push_str(" · ");
                    prev_ascii_alnum = false;
                }
                '，' | '、' | ',' => {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push_str(", ");
                    prev_ascii_alnum = false;
                }
                '（' | '(' => {
                    if !out.is_empty() && !out.ends_with([' ', '(']) {
                        out.push(' ');
                    }
                    out.push('(');
                    prev_ascii_alnum = false;
                }
                '）' | ')' => {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push(')');
                    prev_ascii_alnum = false;
                }
                '《' | '》' | '〈' | '〉' | '「' | '」' | '『' | '』' => {
                    prev_ascii_alnum = false;
                }
                other => {
                    let is_alnum = other.is_ascii_alphanumeric();
                    if is_alnum
                        && !prev_ascii_alnum
                        && !out.is_empty()
                        && !out.ends_with([' ', '(', '[', '-', '/'])
                    {
                        out.push(' ');
                    }
                    out.push(other);
                    prev_ascii_alnum = is_alnum;
                }
            }
        }
    }

    let cleaned = out.trim().to_owned();
    (converted && !cleaned.is_empty()).then_some(cleaned)
}

pub(crate) fn for_title(
    original_title: Option<&str>,
    original_language: Option<&str>,
) -> Option<String> {
    is_chinese_language(original_language)
        .then_some(original_title?)
        .and_then(to_han_viet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_simplified_and_traditional_chinese_titles() {
        assert_eq!(
            to_han_viet("卧虎藏龙").as_deref(),
            Some("Ngọa Hổ Tàng Long")
        );
        assert_eq!(
            to_han_viet("臥虎藏龍").as_deref(),
            Some("Ngọa Hổ Tàng Long")
        );
        assert_eq!(to_han_viet("无间道").as_deref(), Some("Vô Gian Đạo"));
        assert_eq!(
            to_han_viet("花样年华").as_deref(),
            Some("Hoa Dạng Niên Hoa")
        );
        assert_eq!(to_han_viet("霸王别姬").as_deref(), Some("Bá Vương Biệt Cơ"));
        assert_eq!(
            to_han_viet("哪吒：魔童降世2").as_deref(),
            Some("Na Tra: Ma Đồng Giáng Thế 2")
        );
        assert_eq!(to_han_viet("赵子龙").as_deref(), Some("Triệu Tử Long"));
        assert_eq!(to_han_viet("趙子龍").as_deref(), Some("Triệu Tử Long"));
        assert_eq!(to_han_viet("诸葛亮").as_deref(), Some("Chư Cát Lượng"));
        assert_eq!(to_han_viet("刘备").as_deref(), Some("Lưu Bị"));
    }

    #[test]
    fn only_converts_when_original_language_is_chinese() {
        assert_eq!(
            for_title(Some("卧虎藏龙"), Some("zh")).as_deref(),
            Some("Ngọa Hổ Tàng Long")
        );
        assert_eq!(
            for_title(Some("無間道"), Some("zh-HK")).as_deref(),
            Some("Vô Gian Đạo")
        );
        assert_eq!(for_title(Some("千と千尋の神隠し"), Some("ja")), None);
        assert_eq!(for_title(Some("The Matrix"), Some("en")), None);
    }
}
