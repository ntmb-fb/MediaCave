use flate2::read::DeflateDecoder;
use std::{collections::HashMap, io::Read, sync::LazyLock};

struct JaDict {
    kanji: HashMap<char, String>,
    words: HashMap<String, String>,
    max_word_len: usize,
}

static JA_DICT: LazyLock<JaDict> = LazyLock::new(|| {
    let mut decoder = DeflateDecoder::new(&include_bytes!("ja_romaji.deflate")[..]);
    let mut raw = String::new();
    decoder
        .read_to_string(&mut raw)
        .expect("Valid embedded Japanese reading dictionary");
    let mut kanji = HashMap::with_capacity(13_000);
    let mut words = HashMap::with_capacity(30_000);
    let mut max_word_len = 0usize;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("K\t") {
            if let Some((hex, reading)) = rest.split_once('\t')
                && let Ok(cp) = u32::from_str_radix(hex, 16)
                && let Some(ch) = char::from_u32(cp)
            {
                kanji.insert(ch, reading.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("W\t")
            && let Some((word, reading)) = rest.split_once('\t')
        {
            max_word_len = max_word_len.max(word.chars().count());
            words.insert(word.to_owned(), reading.to_owned());
        }
    }
    JaDict {
        kanji,
        words,
        max_word_len,
    }
});

pub(crate) fn is_japanese_language(lang: Option<&str>) -> bool {
    let Some(code) = lang.map(|s| s.trim().to_ascii_lowercase()) else {
        return false;
    };
    matches!(code.as_str(), "ja" | "jpn") || code.starts_with("ja-")
}

pub(crate) fn is_korean_language(lang: Option<&str>) -> bool {
    let Some(code) = lang.map(|s| s.trim().to_ascii_lowercase()) else {
        return false;
    };
    matches!(code.as_str(), "ko" | "kor") || code.starts_with("ko-")
}

fn title_case_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(word.len());
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    out
}

// ============================================================================
// Korean: Hangul -> Revised Romanization of Korean
// ============================================================================

const KO_INITIALS: [&str; 19] = [
    "g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p",
    "h",
];

const KO_VOWELS: [&str; 21] = [
    "a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we",
    "wi", "yu", "eu", "ui", "i",
];

// Final consonants (jongseong) 0..28, index 0 = none
const KO_FINALS: [&str; 28] = [
    "", "k", "k", "k", "n", "n", "n", "t", "l", "k", "m", "p", "l", "l", "p", "l", "m", "p", "p",
    "t", "t", "ng", "t", "t", "k", "t", "p", "t",
];

fn decompose_hangul(ch: char) -> Option<(usize, usize, usize)> {
    let cp = ch as u32;
    if !(0xAC00..=0xD7A3).contains(&cp) {
        return None;
    }
    let idx = (cp - 0xAC00) as usize;
    let lead = idx / 588;
    let vowel = (idx % 588) / 28;
    let tail = idx % 28;
    Some((lead, vowel, tail))
}

fn romanize_hangul_run(syllables: &[(usize, usize, usize)]) -> String {
    let mut out = String::new();
    for i in 0..syllables.len() {
        let (mut lead, vowel, mut tail) = syllables[i];
        let prev_tail = if i > 0 { syllables[i - 1].2 } else { 0 };
        let next = syllables.get(i + 1).copied();

        // Handle liaison when previous syllable ended in a consonant and current starts with silent ㅇ (lead == 11)
        let mut lead_override: Option<&str> = None;
        if i > 0 && lead == 11 && prev_tail != 0 {
            lead_override = Some(match prev_tail {
                1 => "g",
                2 => "kk",
                3 => "s",
                4 => "n",
                5 => "j",
                6 => "n",
                7 => {
                    if vowel == 20 {
                        "j"
                    } else {
                        "d"
                    }
                }
                8 => "r",
                9 => "g",
                10 => "m",
                11 => "b",
                12 => "s",
                13 => "t",
                14 => "p",
                15 => "r",
                16 => "m",
                17 => "b",
                18 => "s",
                19 => "s",
                20 => "ss",
                21 => "", // ng stays as coda
                22 => "j",
                23 => "ch",
                24 => "k",
                25 => {
                    if vowel == 20 {
                        "ch"
                    } else {
                        "t"
                    }
                }
                26 => "p",
                27 => "", // h silent before vowel
                _ => "",
            });
        }

        // Liquid assimilation: ㄴ+ㄹ or ㄹ+ㄴ -> ll (l + l)
        if i > 0 && lead == 5 && (prev_tail == 4 || prev_tail == 8) {
            lead_override = Some("l");
        }
        if i > 0 && lead == 2 && prev_tail == 8 {
            lead_override = Some("l");
        }
        // Aspiration with previous ㅎ (tail 27)
        if i > 0 && prev_tail == 27 {
            match lead {
                0 => lead = 15,  // g -> k
                3 => lead = 16,  // d -> t
                7 => lead = 17,  // b -> p
                12 => lead = 14, // j -> ch
                _ => {}
            }
        }

        if let Some(ov) = lead_override {
            out.push_str(ov);
        } else {
            out.push_str(KO_INITIALS[lead]);
        }
        out.push_str(KO_VOWELS[vowel]);

        // Determine coda output considering next syllable
        if tail != 0 {
            if let Some((next_lead, _next_vowel, _)) = next {
                if next_lead == 11 {
                    // Liaison moves single coda consonant to next syllable's onset (except ㅇ ng, compound codas keep first part)
                    let coda = match tail {
                        21 => "ng",
                        3 => "k",
                        5 => "n",
                        6 => "n",
                        9..=15 => "l",
                        18 => "p",
                        _ => "",
                    };
                    out.push_str(coda);
                    continue;
                }
                // Nasal assimilation before ㄴ(2) or ㅁ(6)
                if matches!(next_lead, 2 | 6) {
                    match tail {
                        1 | 2 | 3 | 9 | 24 => {
                            out.push_str("ng");
                            continue;
                        }
                        7 | 19 | 20 | 22 | 23 | 25 | 27 => {
                            out.push('n');
                            continue;
                        }
                        17 | 18 | 26 => {
                            out.push('m');
                            continue;
                        }
                        _ => {}
                    }
                }
                // ㄴ + ㄹ -> l + l
                if tail == 4 && next_lead == 5 {
                    out.push('l');
                    continue;
                }
                // ㅎ absorbed into following g/d/b/j
                if tail == 27 && matches!(next_lead, 0 | 3 | 7 | 12) {
                    continue;
                }
            }
            // Prevent k-k / t-t / p-p / l-l ambiguity only minimally; Revised Romanization keeps simple coda
            if tail == 27 {
                tail = 0;
            }
            out.push_str(KO_FINALS[tail]);
        }
    }
    title_case_word(&out)
}

pub(crate) fn korean_to_latin(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut run: Vec<(usize, usize, usize)> = Vec::new();
    let mut converted = false;

    let flush = |run: &mut Vec<(usize, usize, usize)>, out: &mut String| {
        if run.is_empty() {
            return;
        }
        if !out.is_empty() && !out.ends_with([' ', '(', '[', '-', '/', ':']) {
            out.push(' ');
        }
        out.push_str(&romanize_hangul_run(run));
        run.clear();
    };

    for ch in text.chars() {
        if let Some(jamo) = decompose_hangul(ch) {
            converted = true;
            run.push(jamo);
        } else {
            flush(&mut run, &mut out);
            if ch.is_whitespace() {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            } else {
                match ch {
                    '：' | ':' => {
                        while out.ends_with(' ') {
                            out.pop();
                        }
                        out.push_str(": ");
                    }
                    '·' | '・' => {
                        while out.ends_with(' ') {
                            out.pop();
                        }
                        out.push_str(" · ");
                    }
                    '，' | ',' => {
                        while out.ends_with(' ') {
                            out.pop();
                        }
                        out.push_str(", ");
                    }
                    '。' => {}
                    other => out.push(other),
                }
            }
        }
    }
    flush(&mut run, &mut out);
    let cleaned = out.trim().to_owned();
    (converted && !cleaned.is_empty()).then_some(cleaned)
}

// ============================================================================
// Japanese: Kanji + Kana -> Modified Hepburn Romaji
// ============================================================================

fn is_kanji(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) || ch == '々'
}

fn is_hiragana(ch: char) -> bool {
    ('\u{3041}'..='\u{3096}').contains(&ch)
}

fn is_katakana(ch: char) -> bool {
    ('\u{30A1}'..='\u{30F6}').contains(&ch) || ch == 'ー'
}

fn is_kana(ch: char) -> bool {
    is_hiragana(ch) || is_katakana(ch)
}

fn kata_char_to_hira(ch: char) -> char {
    let cp = ch as u32;
    if (0x30A1..=0x30F6).contains(&cp) {
        char::from_u32(cp - 0x60).unwrap_or(ch)
    } else {
        ch
    }
}

fn kana_digraph(a: char, b: char) -> Option<&'static str> {
    Some(match (a, b) {
        ('き', 'ゃ') => "kya",
        ('き', 'ゅ') => "kyu",
        ('き', 'ょ') => "kyo",
        ('し', 'ゃ') => "sha",
        ('し', 'ゅ') => "shu",
        ('し', 'ょ') => "sho",
        ('し', 'ぇ') => "she",
        ('ち', 'ゃ') => "cha",
        ('ち', 'ゅ') => "chu",
        ('ち', 'ょ') => "cho",
        ('ち', 'ぇ') => "che",
        ('に', 'ゃ') => "nya",
        ('に', 'ゅ') => "nyu",
        ('に', 'ょ') => "nyo",
        ('ひ', 'ゃ') => "hya",
        ('ひ', 'ゅ') => "hyu",
        ('ひ', 'ょ') => "hyo",
        ('み', 'ゃ') => "mya",
        ('み', 'ゅ') => "myu",
        ('み', 'ょ') => "myo",
        ('り', 'ゃ') => "rya",
        ('り', 'ゅ') => "ryu",
        ('り', 'ょ') => "ryo",
        ('ぎ', 'ゃ') => "gya",
        ('ぎ', 'ゅ') => "gyu",
        ('ぎ', 'ょ') => "gyo",
        ('じ', 'ゃ') => "ja",
        ('じ', 'ゅ') => "ju",
        ('じ', 'ょ') => "jo",
        ('じ', 'ぇ') => "je",
        ('ぢ', 'ゃ') => "ja",
        ('ぢ', 'ゅ') => "ju",
        ('ぢ', 'ょ') => "jo",
        ('び', 'ゃ') => "bya",
        ('び', 'ゅ') => "byu",
        ('び', 'ょ') => "byo",
        ('ぴ', 'ゃ') => "pya",
        ('ぴ', 'ゅ') => "pyu",
        ('ぴ', 'ょ') => "pyo",
        ('ふ', 'ぁ') => "fa",
        ('ふ', 'ぃ') => "fi",
        ('ふ', 'ぇ') => "fe",
        ('ふ', 'ぉ') => "fo",
        ('て', 'ぃ') => "ti",
        ('で', 'ぃ') => "di",
        ('と', 'ぅ') => "tu",
        ('ど', 'ぅ') => "du",
        ('う', 'ぃ') => "wi",
        ('う', 'ぇ') => "we",
        ('う', 'ぉ') => "wo",
        ('ゔ', 'ぁ') => "va",
        ('ゔ', 'ぃ') => "vi",
        ('ゔ', 'ぇ') => "ve",
        ('ゔ', 'ぉ') => "vo",
        _ => return None,
    })
}

fn kana_single(ch: char) -> Option<&'static str> {
    Some(match ch {
        'あ' => "a",
        'い' => "i",
        'う' => "u",
        'え' => "e",
        'お' => "o",
        'か' => "ka",
        'き' => "ki",
        'く' => "ku",
        'け' => "ke",
        'こ' => "ko",
        'さ' => "sa",
        'し' => "shi",
        'す' => "su",
        'せ' => "se",
        'そ' => "so",
        'た' => "ta",
        'ち' => "chi",
        'つ' => "tsu",
        'て' => "te",
        'と' => "to",
        'な' => "na",
        'に' => "ni",
        'ぬ' => "nu",
        'ね' => "ne",
        'の' => "no",
        'は' => "ha",
        'ひ' => "hi",
        'ふ' => "fu",
        'へ' => "he",
        'ほ' => "ho",
        'ま' => "ma",
        'み' => "mi",
        'む' => "mu",
        'め' => "me",
        'も' => "mo",
        'や' => "ya",
        'ゆ' => "yu",
        'よ' => "yo",
        'ら' => "ra",
        'り' => "ri",
        'る' => "ru",
        'れ' => "re",
        'ろ' => "ro",
        'わ' => "wa",
        'ゐ' => "wi",
        'ゑ' => "we",
        'を' => "o",
        'ん' => "n",
        'が' => "ga",
        'ぎ' => "gi",
        'ぐ' => "gu",
        'げ' => "ge",
        'ご' => "go",
        'ざ' => "za",
        'じ' => "ji",
        'ず' => "zu",
        'ぜ' => "ze",
        'ぞ' => "zo",
        'だ' => "da",
        'ぢ' => "ji",
        'づ' => "zu",
        'デ' | 'で' => "de",
        'ど' => "do",
        'ば' => "ba",
        'び' => "bi",
        'ぶ' => "bu",
        'べ' => "be",
        'ぼ' => "bo",
        'ぱ' => "pa",
        'ぴ' => "pi",
        'ぷ' => "pu",
        'ぺ' => "pe",
        'ぽ' => "po",
        'ゔ' => "vu",
        'ぁ' => "a",
        'ぃ' => "i",
        'ぅ' => "u",
        'ぇ' => "e",
        'ぉ' => "o",
        'ゃ' => "ya",
        'ゅ' => "yu",
        'ょ' => "yo",
        'ゎ' => "wa",
        _ => return None,
    })
}

fn lengthen_last_vowel(out: &mut String) {
    let replacement = match out.chars().last() {
        Some('a') => Some('ā'),
        Some('i') => Some('ī'),
        Some('u') => Some('ū'),
        Some('e') => Some('ē'),
        Some('o') => Some('ō'),
        _ => None,
    };
    if let Some(r) = replacement {
        out.pop();
        out.push(r);
    }
}

fn kana_to_hepburn(kana: &str) -> String {
    let chars: Vec<char> = kana.chars().map(kata_char_to_hira).collect();
    let mut out = String::new();
    let mut i = 0;
    let mut geminate = false;

    while i < chars.len() {
        let ch = chars[i];
        if ch == 'っ' {
            geminate = true;
            i += 1;
            continue;
        }
        if ch == 'ー' {
            lengthen_last_vowel(&mut out);
            i += 1;
            continue;
        }
        let (syl, step) = if i + 1 < chars.len()
            && let Some(d) = kana_digraph(ch, chars[i + 1])
        {
            (d, 2)
        } else if let Some(s) = kana_single(ch) {
            (s, 1)
        } else {
            out.push(ch);
            geminate = false;
            i += 1;
            continue;
        };

        if geminate {
            if syl.starts_with("ch") {
                out.push('t');
            } else if let Some(first) = syl.chars().next()
                && first.is_ascii_alphabetic()
                && !matches!(first, 'a' | 'e' | 'i' | 'o' | 'u')
            {
                out.push(first);
            }
            geminate = false;
        }

        // Convert 'ou' -> 'ō' and 'uu' -> 'ū' for natural Modified Hepburn
        if syl == "u" && out.ends_with('o') {
            out.pop();
            out.push('ō');
            i += step;
            continue;
        }
        if syl == "u" && out.ends_with('u') {
            out.pop();
            out.push('ū');
            i += step;
            continue;
        }

        // Syllabic 'n' before vowel or 'y' gets apostrophe (e.g. shin'ichi)
        if out.ends_with('n')
            && !out.ends_with("nn")
            && syl.starts_with(['a', 'i', 'u', 'e', 'o', 'y'])
            && i > 0
            && chars[i - 1] == 'ん'
        {
            out.push('\'');
        }

        out.push_str(syl);
        i += step;
    }
    out
}

fn is_ja_particle_romaji(w: &str) -> bool {
    matches!(
        w,
        "no" | "to" | "wa" | "ga" | "ni" | "o" | "de" | "mo" | "e" | "ya" | "ka"
    )
}

pub(crate) fn japanese_to_romaji(text: &str) -> Option<String> {
    let dict = &*JA_DICT;
    let chars: Vec<char> = text.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut converted = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        // 1. Longest-match lookup against JMdict word table when starting with Kanji or a curated mixed phrase
        let max_len = dict.max_word_len.min(chars.len() - i);
        let mut matched_len = 0;
        if max_len >= 2 && (is_kanji(ch) || is_kana(ch)) {
            let mut slice = String::new();
            for len in (2..=max_len).rev() {
                slice.clear();
                for &c in &chars[i..i + len] {
                    slice.push(c);
                }
                if let Some(reading) = dict.words.get(&slice) {
                    converted = true;
                    for part in reading.split_whitespace() {
                        tokens.push(kana_to_hepburn(part));
                    }
                    matched_len = len;
                    break;
                }
            }
        }
        if matched_len > 0 {
            i += matched_len;
            continue;
        }

        // 2. Single Kanji fallback
        if is_kanji(ch) {
            if let Some(reading) = dict.kanji.get(&ch) {
                converted = true;
                tokens.push(kana_to_hepburn(reading));
            } else {
                tokens.push(ch.to_string());
            }
            i += 1;
            continue;
        }

        // 3. Pure Katakana run (e.g. アニメ, トトロ, ナウシカ, エヴァンゲリオン)
        if is_katakana(ch) {
            let start = i;
            while i < chars.len() && is_katakana(chars[i]) {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            converted = true;
            tokens.push(kana_to_hepburn(&run));
            continue;
        }

        // 4. Hiragana: detect standalone particles between words, or group kana runs
        if is_hiragana(ch) {
            let prev_is_word = !tokens.is_empty()
                && !matches!(
                    tokens.last().map(String::as_str),
                    Some(":" | "·" | "," | "(" | "-")
                );
            let next_char = chars.get(i + 1).copied();
            let next_breaks = next_char.is_none()
                || next_char.is_some_and(|c| {
                    is_kanji(c)
                        || is_katakana(c)
                        || c.is_whitespace()
                        || matches!(c, '。' | '！' | '？' | '!' | '?' | '：' | ':' | '、' | '・')
                });

            if prev_is_word && next_breaks {
                match ch {
                    'は' => {
                        converted = true;
                        tokens.push("wa".into());
                        i += 1;
                        continue;
                    }
                    'へ' => {
                        converted = true;
                        tokens.push("e".into());
                        i += 1;
                        continue;
                    }
                    'を' => {
                        converted = true;
                        tokens.push("o".into());
                        i += 1;
                        continue;
                    }
                    'の' | 'と' | 'が' | 'に' | 'で' | 'も' | 'や' => {
                        converted = true;
                        tokens.push(kana_to_hepburn(&ch.to_string()));
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            let start = i;
            while i < chars.len() && is_hiragana(chars[i]) {
                // Stop before a trailing particle that directly precedes kanji/katakana/end
                if i > start
                    && matches!(chars[i], 'の' | 'と' | 'は' | 'を' | 'が' | 'に' | 'へ')
                    && chars
                        .get(i + 1)
                        .is_none_or(|&c| is_kanji(c) || is_katakana(c) || c == '。')
                {
                    break;
                }
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            converted = true;
            tokens.push(kana_to_hepburn(&run));
            continue;
        }

        // 5. Punctuation, whitespace, numbers, Latin text
        if ch.is_whitespace() || matches!(ch, '。' | '「' | '」' | '『' | '』' | '《' | '》')
        {
            i += 1;
            continue;
        }
        if matches!(ch, '：' | ':') {
            tokens.push(":".into());
            i += 1;
            continue;
        }
        if matches!(ch, '・' | '·') {
            tokens.push("·".into());
            i += 1;
            continue;
        }
        if matches!(ch, '、' | '，' | ',') {
            tokens.push(",".into());
            i += 1;
            continue;
        }
        if matches!(ch, '！' | '!') {
            tokens.push("!".into());
            i += 1;
            continue;
        }
        if matches!(ch, '？' | '?') {
            tokens.push("?".into());
            i += 1;
            continue;
        }
        // Group contiguous ASCII alphanumeric tokens
        if ch.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
            continue;
        }
        tokens.push(ch.to_string());
        i += 1;
    }

    if !converted {
        return None;
    }

    // Format with clean Title Case (keeping Japanese particles lowercase except at start / after colon)
    let mut out = String::new();
    let mut start_of_phrase = true;
    for tok in &tokens {
        match tok.as_str() {
            ":" => {
                out.push_str(": ");
                start_of_phrase = true;
            }
            "," => {
                out.push_str(", ");
                start_of_phrase = false;
            }
            "!" | "?" => {
                out.push_str(tok);
                start_of_phrase = true;
            }
            "·" => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str("· ");
                start_of_phrase = true;
            }
            w => {
                if !out.is_empty() && !out.ends_with([' ', '(', '[']) {
                    out.push(' ');
                }
                if !start_of_phrase && is_ja_particle_romaji(w) {
                    out.push_str(w);
                } else {
                    out.push_str(&title_case_word(w));
                }
                start_of_phrase = false;
            }
        }
    }
    let cleaned = out.trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

pub(crate) fn for_title(
    original_title: Option<&str>,
    original_language: Option<&str>,
) -> Option<String> {
    let title = original_title?.trim();
    if title.is_empty() {
        return None;
    }
    if is_japanese_language(original_language) {
        japanese_to_romaji(title)
    } else if is_korean_language(original_language) {
        korean_to_latin(title)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_korean_titles_to_revised_romanization() {
        assert_eq!(korean_to_latin("기생충").as_deref(), Some("Gisaengchung"));
        assert_eq!(korean_to_latin("올드보이").as_deref(), Some("Oldeuboi"));
        assert_eq!(
            korean_to_latin("오징어 게임").as_deref(),
            Some("Ojingeo Geim")
        );
        assert_eq!(korean_to_latin("부산행").as_deref(), Some("Busanhaeng"));
        assert_eq!(
            korean_to_latin("살인의 추억").as_deref(),
            Some("Sarinui Chueok")
        );
        assert_eq!(korean_to_latin("신라").as_deref(), Some("Silla"));
        assert_eq!(korean_to_latin("한국").as_deref(), Some("Hanguk"));
    }

    #[test]
    fn converts_japanese_titles_to_hepburn_romaji() {
        assert_eq!(
            japanese_to_romaji("千と千尋の神隠し").as_deref(),
            Some("Sen to Chihiro no Kamikakushi")
        );
        assert_eq!(
            japanese_to_romaji("七人の侍").as_deref(),
            Some("Shichinin no Samurai")
        );
        assert_eq!(
            japanese_to_romaji("もののけ姫").as_deref(),
            Some("Mononoke Hime")
        );
        assert_eq!(
            japanese_to_romaji("君の名は。").as_deref(),
            Some("Kimi no Na wa")
        );
        assert_eq!(
            japanese_to_romaji("進撃の巨人").as_deref(),
            Some("Shingeki no Kyojin")
        );
        assert_eq!(
            japanese_to_romaji("鬼滅の刃").as_deref(),
            Some("Kimetsu no Yaiba")
        );
        assert_eq!(
            japanese_to_romaji("東京物語").as_deref(),
            Some("Tōkyō Monogatari")
        );
        assert_eq!(
            japanese_to_romaji("となりのトトロ").as_deref(),
            Some("Tonari no Totoro")
        );
        assert_eq!(
            japanese_to_romaji("紅の豚").as_deref(),
            Some("Kurenai no Buta")
        );
        assert_eq!(
            japanese_to_romaji("天気の子").as_deref(),
            Some("Tenki no Ko")
        );
        assert_eq!(japanese_to_romaji("羅生門").as_deref(), Some("Rashōmon"));
        assert_eq!(
            japanese_to_romaji("万引き家族").as_deref(),
            Some("Manbiki Kazoku")
        );
        assert_eq!(
            japanese_to_romaji("魔女の宅急便").as_deref(),
            Some("Majo no Takkyūbin")
        );
    }

    #[test]
    fn only_converts_japanese_and_korean_languages() {
        assert_eq!(
            for_title(Some("千と千尋の神隠し"), Some("ja")).as_deref(),
            Some("Sen to Chihiro no Kamikakushi")
        );
        assert_eq!(
            for_title(Some("기생충"), Some("ko")).as_deref(),
            Some("Gisaengchung")
        );
        assert_eq!(for_title(Some("卧虎藏龙"), Some("zh")), None);
        assert_eq!(for_title(Some("The Matrix"), Some("en")), None);
    }
}
