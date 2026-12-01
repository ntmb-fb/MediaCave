use flate2::read::DeflateDecoder;
use std::{collections::HashMap, io::Read, sync::LazyLock};

struct Dict {
    chars: HashMap<char, String>,
    words: HashMap<String, String>,
    max_word_len: usize,
}

static DICT: LazyLock<Dict> = LazyLock::new(|| {
    let mut decoder = DeflateDecoder::new(&include_bytes!("hanviet.deflate")[..]);
    let mut raw = String::new();
    decoder
        .read_to_string(&mut raw)
        .expect("Valid embedded hanviet dictionary");
    let mut chars = HashMap::with_capacity(20_000);
    let mut words = HashMap::with_capacity(6_000);
    let mut max_word_len = 0usize;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("W\t") {
            if let Some((word, reading)) = rest.split_once('\t') {
                max_word_len = max_word_len.max(word.chars().count());
                words.insert(word.to_owned(), reading.to_owned());
            }
            continue;
        }
        let Some((hex, reading)) = line.split_once('\t') else {
            continue;
        };
        if let Ok(cp) = u32::from_str_radix(hex, 16)
            && let Some(ch) = char::from_u32(cp)
        {
            chars.insert(ch, reading.to_owned());
        }
    }
    Dict {
        chars,
        words,
        max_word_len,
    }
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

fn push_reading(out: &mut String, reading: &str) {
    for syllable in reading.split_whitespace() {
        if !out.is_empty() && !out.ends_with([' ', '(', '[']) {
            out.push(' ');
        }
        out.push_str(&title_case_syllable(syllable));
    }
}

pub(crate) fn to_han_viet(text: &str) -> Option<String> {
    let dict = &*DICT;
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut converted = false;
    let mut prev_ascii_alnum = false;
    let mut i = 0;

    while i < chars.len() {
        let mut matched_len = 0;
        let max_len = dict.max_word_len.min(chars.len() - i);
        if max_len >= 2 {
            let mut slice = String::new();
            for len in (2..=max_len).rev() {
                slice.clear();
                for &c in &chars[i..i + len] {
                    slice.push(c);
                }
                if let Some(reading) = dict.words.get(&slice) {
                    converted = true;
                    push_reading(&mut out, reading);
                    prev_ascii_alnum = false;
                    matched_len = len;
                    break;
                }
            }
        }
        if matched_len > 0 {
            i += matched_len;
            continue;
        }

        let ch = chars[i];
        i += 1;
        if let Some(reading) = dict.chars.get(&ch) {
            converted = true;
            push_reading(&mut out, reading);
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
        assert_eq!(to_han_viet("俠女").as_deref(), Some("Hiệp Nữ"));
        assert_eq!(to_han_viet("侠女").as_deref(), Some("Hiệp Nữ"));
        assert_eq!(
            to_han_viet("神鵰俠侶").as_deref(),
            Some("Thần Điêu Hiệp Lữ")
        );
        assert_eq!(to_han_viet("東邪西毒").as_deref(), Some("Đông Tà Tây Độc"));
        assert_eq!(
            to_han_viet("重慶森林").as_deref(),
            Some("Trùng Khánh Sâm Lâm")
        );
        assert_eq!(
            to_han_viet("長安三萬里").as_deref(),
            Some("Trường An Tam Vạn Lý")
        );
        assert_eq!(
            to_han_viet("长安三万里").as_deref(),
            Some("Trường An Tam Vạn Lý")
        );
        assert_eq!(to_han_viet("美人魚").as_deref(), Some("Mỹ Nhân Ngư"));
        assert_eq!(to_han_viet("白蛇傳").as_deref(), Some("Bạch Xà Truyện"));
        assert_eq!(to_han_viet("傳奇").as_deref(), Some("Truyền Kỳ"));
        assert_eq!(to_han_viet("音樂家").as_deref(), Some("Âm Nhạc Gia"));
        assert_eq!(
            to_han_viet("快樂家族").as_deref(),
            Some("Khoái Lạc Gia Tộc")
        );
        assert_eq!(to_han_viet("銀行家").as_deref(), Some("Ngân Hàng Gia"));
        assert_eq!(to_han_viet("紫禁城").as_deref(), Some("Tử Cấm Thành"));
        assert_eq!(to_han_viet("生死戀").as_deref(), Some("Sinh Tử Luyến"));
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
