//! Readings of Japanese words from a jawiktionary pages-articles dump.
//!
//! The dump (`jawiktionary-latest-pages-articles.xml.bz2` from
//! <https://dumps.wikimedia.org/jawiktionary/latest/>) is read page by
//! page by the reader in `dump.rs`. For every article whose
//! title is a Japanese word containing kanji and that has a Japanese
//! section (`=={{L|ja}}==`, `=={{ja}}==` or `==日本語==`), the readings
//! are taken from `{{kana-DEFAULTSORT|よみ}}`. Only readings written
//! entirely in hiragana are kept.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;

use crate::dump;
use crate::is_hiragana_reading;
use crate::is_kanji;
use crate::is_katakana;

const MAX_TITLE_CHARS: usize = 12;

/// The credit the dictionary carries when it holds words from the
/// dump, whose license (CC BY-SA) asks for it.
pub const CREDIT: &str =
    "# The table includes words and readings from the Japanese\n\
     # Wiktionary (https://ja.wiktionary.org/) by its contributors,\n\
     # and is available under CC BY-SA 4.0\n\
     # (https://creativecommons.org/licenses/by-sa/4.0/).\n";

/// All (reading, word) pairs found in the dump at `path` (`.xml` or
/// `.xml.bz2`), each pair once.
pub fn words(path: &Path) -> Result<Vec<(String, String)>> {
    let mut pairs = BTreeSet::new();
    dump::for_each_article(path, |title, text| {
        collect(title, text, &mut pairs)
    })?;
    Ok(pairs.into_iter().collect())
}

fn collect(title: &str, text: &str, pairs: &mut BTreeSet<(String, String)>) {
    if !is_japanese_word(title) {
        return;
    }
    for reading in readings(text) {
        if reading != title {
            pairs.insert((reading, title.to_string()));
        }
    }
}

// A word worth an entry: kanji with, at most, kana around them, and not
// unreasonably long (proverbs and the like are not for an IME).
fn is_japanese_word(title: &str) -> bool {
    title.chars().any(is_kanji)
        && title.chars().count() <= MAX_TITLE_CHARS
        && title.chars().all(|c| {
            is_kanji(c) || is_katakana(c) || ('ぁ'..='ゖ').contains(&c)
        })
}

/// The hiragana readings given for the word in the page's wikitext.
pub fn readings(text: &str) -> Vec<String> {
    let mut readings: Vec<String> = Vec::new();
    if japanese_section(text).is_none() {
        return readings;
    }
    let mut add = |candidate: &str| {
        let candidate = candidate.trim();
        if is_hiragana_reading(candidate)
            && !readings.iter().any(|r| r == candidate)
        {
            readings.push(candidate.to_string());
        }
    };
    for args in templates(text, "kana-DEFAULTSORT") {
        args.iter().for_each(|a| add(a));
    }
    readings
}

// The lines under the Japanese level-2 heading, up to the next one.
fn japanese_section(text: &str) -> Option<String> {
    let mut section = String::new();
    let mut inside = false;
    for line in text.lines() {
        let heading = line.trim();
        if heading.starts_with("==")
            && !heading.starts_with("===")
            && heading.ends_with("==")
        {
            let name = heading.trim_matches('=').trim();
            inside = matches!(name, "{{L|ja}}" | "{{ja}}" | "日本語");
            continue;
        }
        if inside {
            section.push_str(line);
            section.push('\n');
        }
    }
    (!section.is_empty()).then_some(section)
}

// The argument lists of every `{{name|...}}` in text, links unwrapped.
fn templates(text: &str, name: &str) -> Vec<Vec<String>> {
    let opener = format!("{{{{{name}|");
    text.match_indices(&opener)
        .filter_map(|(start, _)| {
            let body = &text[start + opener.len()..];
            let end = body.find("}}")?;
            Some(
                strip_links(&body[..end])
                    .split('|')
                    .map(|a| a.trim().to_string())
                    .collect(),
            )
        })
        .collect()
}

// `[[target|shown]]` and `[[target]]` become `target`.
fn strip_links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            rest = after;
            break;
        };
        let target = after[..end].split('|').next().unwrap_or("");
        out.push_str(target);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sort_key_counts_only_with_a_japanese_section() {
        let text = "{{kana-DEFAULTSORT|かんじ}}\n=={{L|ja}}==\n'''感じ'''\n";
        assert_eq!(readings(text), ["かんじ"]);
        let text = "{{kana-DEFAULTSORT|かんじ}}\n=={{L|en}}==\n";
        assert!(readings(text).is_empty());
    }

    #[test]
    fn titles_must_be_japanese_words_with_kanji() {
        assert!(is_japanese_word("感じる"));
        assert!(is_japanese_word("良い"));
        assert!(!is_japanese_word("かんじ"));
        assert!(!is_japanese_word("感じ (小説)"));
        assert!(!is_japanese_word("ABC"));
    }

    #[test]
    fn links_are_unwrapped() {
        assert_eq!(
            strip_links("[[感]]じ（[[かんじ|カン-じ]]）"),
            "感じ（かんじ）"
        );
    }
}
