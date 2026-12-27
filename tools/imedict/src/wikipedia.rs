//! How many articles of the Japanese Wikipedia use each word.
//!
//! The dump (`jawiki-latest-pages-articles.xml.bz2` from
//! <https://dumps.wikimedia.org/jawiki/latest/>) is read article by
//! article by the reader in `dump.rs`. The text of an article is looked
//! at from its beginning: at each position the longest word that begins
//! there is taken, and the search goes on after that word, so 京都 is
//! not found in 東京都 when 東京 is a word. An article counts once for
//! a word however often it uses the word, and not at all when its title
//! contains the word, because an article about a rare word does not make
//! the word common.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;

use crate::dump;

/// The line the dictionary carries when its words are ordered with the
/// dump.
pub const CREDIT: &str =
    "# The words of Wiktionary are ordered by how many articles of the\n\
     # Japanese Wikipedia (https://ja.wikipedia.org/) use them.\n";

/// The number of articles in the dump at `path` (`.xml` or `.xml.bz2`)
/// that use each of `words`. A word that no article uses has no entry.
pub fn count_articles<'a>(
    path: &Path,
    words: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, u32>> {
    let words: Vec<Vec<char>> =
        words.map(|word| word.chars().collect()).collect();
    let prefixes = prefixes_of(&words);
    let mut counts = HashMap::new();
    dump::for_each_article(path, |title, text| {
        for word in words_in(text, &prefixes) {
            if !title.contains(&word) {
                *counts.entry(word).or_insert(0) += 1;
            }
        }
    })?;
    Ok(counts)
}

// Every beginning of every word, with whether it is a word by itself.
// With this, the search at a position of a text can stop as soon as no
// word begins with the characters read so far.
fn prefixes_of(words: &[Vec<char>]) -> HashMap<&[char], bool> {
    let mut prefixes = HashMap::new();
    for word in words {
        for len in 1..=word.len() {
            *prefixes.entry(&word[..len]).or_insert(false) |= len == word.len();
        }
    }
    prefixes
}

// The words that `text` uses, each of them once.
fn words_in(text: &str, prefixes: &HashMap<&[char], bool>) -> HashSet<String> {
    let text: Vec<char> = text.chars().collect();
    let mut found = HashSet::new();
    let mut start = 0;
    while start < text.len() {
        // The length of the longest word that begins at `start`.
        let mut longest = 0;
        let mut end = start + 1;
        while let Some(&is_word) =
            text.get(start..end).and_then(|s| prefixes.get(s))
        {
            if is_word {
                longest = end - start;
            }
            end += 1;
        }
        if longest > 0 {
            found.insert(text[start..start + longest].iter().collect());
        }
        start += longest.max(1);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn words(words: &[&str]) -> Vec<Vec<char>> {
        words.iter().map(|word| word.chars().collect()).collect()
    }

    #[test]
    fn the_longest_word_at_each_position_is_taken() {
        let words = words(&["東京", "京都", "東京都", "都市"]);
        let found = words_in("東京都市と京都", &prefixes_of(&words));
        assert_eq!(found, HashSet::from(["東京都".into(), "京都".into()]));
        // 京都 is not found in 東京都 when 東京 is a word.
        let words = &words[..2];
        let found = words_in("東京都", &prefixes_of(words));
        assert_eq!(found, HashSet::from(["東京".into()]));
    }

    #[test]
    fn the_beginning_of_a_longer_word_is_not_a_word() {
        let words = words(&["記者会見"]);
        assert!(words_in("記者会", &prefixes_of(&words)).is_empty());
    }

    #[test]
    fn an_article_counts_once_and_not_for_a_word_in_its_title() {
        let path = std::env::temp_dir().join("imedict_wikipedia_counts.xml");
        let xml = "<page>\n<title>唐鏡</title>\n<ns>0</ns>\n\
                   <text>唐鏡は東京にある。</text>\n</page>\n\
                   <page>\n<title>日本</title>\n<ns>0</ns>\n\
                   <text>東京は首都。\n東京は都市。</text>\n</page>\n\
                   <page>\n<title>東京都</title>\n<ns>0</ns>\n\
                   <text>東京の都。</text>\n</page>\n";
        fs::write(&path, xml).unwrap();
        let counts = count_articles(&path, ["東京", "唐鏡"].into_iter());
        let counts = counts.unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(counts, HashMap::from([("東京".to_string(), 2)]));
    }
}
