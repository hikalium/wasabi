//! imedict: builds the WasabiOS IME dictionary from the manuscript.
//!
//! Every `*.md` and `*.typ` file under the given inputs is read. Words
//! that contain kanji, and katakana words, are picked out with a
//! morphological analyzer (lindera with the embedded IPADIC), keyed by
//! their reading in hiragana, and ordered by how often they appear.
//! Runs of nouns are also added as compound words. The `SEED` entries
//! always come first in their reading's candidate list.
//!
//! With `--wiktionary <dump>`, the words of the Japanese Wiktionary
//! (`jawiktionary-latest-pages-articles.xml.bz2`) are added as well;
//! see `wiktionary.rs`. They come after the manuscript's words in each
//! candidate list, ordered by how many articles of the Japanese
//! Wikipedia use them: `--wikipedia <dump>` names its dump
//! (`jawiki-latest-pages-articles.xml.bz2`), which `wikipedia.rs`
//! counts them in. Words that only a few articles use are left out.
//!
//! Writes `default/ime_dict.txt` in the wasabi repository, with the
//! files that go to the boot volume of the OS, and appends every kanji
//! and katakana seen to `third_party/unifont/chars_to_include.txt`
//! there. With `--bdf <unifont_jp.bdf>` it also regenerates
//! `third_party/unifont/glyphs.txt` from that font (downloading it first
//! if the file is missing); see `glyphs.rs`. With no inputs, the
//! dictionary holds just the `SEED` entries.

mod dump;
mod glyphs;
mod wikipedia;
mod wiktionary;

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::Result;
use argh::FromArgs;
use lindera::dictionary::load_dictionary;
use lindera::mode::Mode;
use lindera::segmenter::Segmenter;

/// Generates the IME dictionary and glyph list of the wasabi repository
/// from the words used in the manuscript.
#[derive(FromArgs)]
struct Args {
    /// path to the wasabi (code) repository to write into
    #[argh(option)]
    repo: PathBuf,
    /// a jawiktionary pages-articles dump (.xml or .xml.bz2) to add
    /// words from
    #[argh(option)]
    wiktionary: Option<PathBuf>,
    /// a jawiki pages-articles dump (.xml or .xml.bz2) to order the
    /// words of --wiktionary with
    #[argh(option)]
    wikipedia: Option<PathBuf>,
    /// the Unifont Japanese BDF (.bdf or .bdf.gz) to cut glyphs.txt
    /// from; downloaded to this path if missing
    #[argh(option)]
    bdf: Option<PathBuf>,
    /// manuscript files or directories (*.md and *.typ are read)
    #[argh(positional)]
    inputs: Vec<PathBuf>,
}

/// Hand-picked entries; their order of candidates is kept as is.
const SEED: &[(&str, &[&str])] = &[
    ("きょう", &["今日"]),
    ("てんき", &["天気"]),
    ("あめ", &["雨", "飴"]),
    ("わたし", &["私"]),
    ("なまえ", &["名前"]),
    ("なかの", &["中野"]),
    ("きしゃ", &["貴社", "記者", "汽車", "帰社"]),
    ("いい", &["良い"]),
    ("きょうは", &["今日は"]),
];

const GLYPH_CHARS_PER_LINE: usize = 32;

/// A word of Wiktionary is left out of the dictionary when fewer
/// articles of Wikipedia than this use it.
const MIN_ARTICLES: u32 = 300;

// IPADIC token details:
// 品詞,細分類1,細分類2,細分類3,活用型,活用形,原形,読み,発音
const DETAIL_POS: usize = 0;
const DETAIL_POS_SUB: usize = 1;
const DETAIL_READING: usize = 7;

// BMP kanji (incl. 々); the OS font lookup is limited to the BMP.
fn is_kanji(c: char) -> bool {
    c == '々' || ('㐀'..='䶿').contains(&c) || ('一'..='鿿').contains(&c)
}

fn is_katakana(c: char) -> bool {
    c == 'ー' || ('ァ'..='ヺ').contains(&c)
}

fn is_hiragana_reading(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c == 'ー' || ('ぁ'..='ゖ').contains(&c))
}

fn to_hiragana(kana: &str) -> String {
    kana.chars()
        .map(|c| {
            if ('ァ'..='ヶ').contains(&c) {
                char::from_u32(c as u32 - 0x60).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

// Words worth a dictionary entry: anything with kanji in it, or a
// katakana word of two or more characters.
fn is_word(surface: &str) -> bool {
    surface.chars().any(is_kanji)
        || (surface.chars().count() >= 2 && surface.chars().all(is_katakana))
}

fn read_texts(inputs: &[PathBuf]) -> Result<Vec<String>> {
    fn collect(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
        if path.is_dir() {
            let mut entries: Vec<_> = fs::read_dir(path)
                .with_context(|| format!("reading {}", path.display()))?
                .map(|e| e.map(|e| e.path()))
                .collect::<Result<_, _>>()?;
            entries.sort();
            for entry in entries {
                collect(&entry, files)?;
            }
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("md") | Some("typ")
        ) {
            files.push(path.to_path_buf());
        }
        Ok(())
    }
    let mut files = Vec::new();
    for input in inputs {
        if input.is_file() {
            files.push(input.clone());
        } else {
            collect(input, &mut files)?;
        }
    }
    files
        .iter()
        .map(|f| {
            fs::read_to_string(f)
                .with_context(|| format!("reading {}", f.display()))
        })
        .collect()
}

type Counts = HashMap<(String, String), usize>;

fn add_word(counts: &mut Counts, reading: &str, surface: &str) {
    if is_hiragana_reading(reading) && is_word(surface) {
        *counts
            .entry((reading.to_string(), surface.to_string()))
            .or_default() += 1;
    }
}

// A run of two or more nouns counts as one compound word too.
fn flush_compound(counts: &mut Counts, nouns: &mut Vec<(String, String)>) {
    if nouns.len() >= 2 {
        let reading: String = nouns.iter().map(|(r, _)| r.as_str()).collect();
        let surface: String = nouns.iter().map(|(_, s)| s.as_str()).collect();
        add_word(counts, &reading, &surface);
    }
    nouns.clear();
}

fn count_words(texts: &[String]) -> Result<Counts> {
    let dictionary = load_dictionary("embedded://ipadic")?;
    let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
    let mut counts = Counts::new();
    let mut nouns = Vec::new();
    for text in texts {
        for line in text.lines() {
            let mut tokens = segmenter.segment(Cow::Borrowed(line))?;
            for token in tokens.iter_mut() {
                let surface = token.surface.to_string();
                let details = token.details();
                let Some(&kana) = details.get(DETAIL_READING) else {
                    flush_compound(&mut counts, &mut nouns);
                    continue;
                };
                if kana == "*" {
                    flush_compound(&mut counts, &mut nouns);
                    continue;
                }
                let reading = to_hiragana(kana);
                add_word(&mut counts, &reading, &surface);
                if details[DETAIL_POS] == "名詞"
                    && details[DETAIL_POS_SUB] != "数"
                {
                    nouns.push((reading, surface));
                } else {
                    flush_compound(&mut counts, &mut nouns);
                }
            }
            flush_compound(&mut counts, &mut nouns);
        }
    }
    Ok(counts)
}

fn build_dict(counts: &Counts) -> BTreeMap<String, Vec<String>> {
    let mut dict: BTreeMap<String, Vec<String>> = SEED
        .iter()
        .map(|(r, c)| {
            (r.to_string(), c.iter().map(|s| s.to_string()).collect())
        })
        .collect();
    let mut ordered: Vec<_> = counts.iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    for ((reading, surface), _) in ordered {
        if surface.contains([' ', '\t']) {
            continue;
        }
        let candidates = dict.entry(reading.clone()).or_default();
        if !candidates.contains(surface) {
            candidates.push(surface.clone());
        }
    }
    dict
}

// Adds the words of Wiktionary after the candidates that `dict` has for
// their readings: the word that the most articles use first, and words
// that as many articles use in the order of their character codes.
fn add_words_by_articles(
    dict: &mut BTreeMap<String, Vec<String>>,
    words: &[(String, String)],
    articles: &HashMap<String, u32>,
) {
    let mut ordered: Vec<_> = words
        .iter()
        .map(|(reading, surface)| {
            let count = articles.get(surface).copied().unwrap_or(0);
            (Reverse(count), reading, surface)
        })
        .filter(|(Reverse(count), _, _)| *count >= MIN_ARTICLES)
        .collect();
    ordered.sort();
    for (_, reading, surface) in ordered {
        let candidates = dict.entry(reading.clone()).or_default();
        if !candidates.contains(surface) {
            candidates.push(surface.clone());
        }
    }
}

// `manuscript` is the dictionary without the words of Wiktionary. Its
// candidates are the first ones of the same reading in `dict`.
fn render_dict(
    dict: &BTreeMap<String, Vec<String>>,
    manuscript: &BTreeMap<String, Vec<String>>,
    credit: &str,
) -> String {
    let mut out = String::from(
        "# The IME dictionary: a reading in hiragana, a tab, and its\n\
         # candidates separated by spaces, most frequent first. The words\n\
         # that only Wiktionary has follow one more tab. One reading per\n\
         # line, sorted by reading.\n\
         # Generated from the manuscript by imedict (tools/imedict); do not\n\
         # edit by hand.\n",
    );
    out += credit;
    for (reading, candidates) in dict {
        let from_manuscript = manuscript.get(reading).map_or(0, Vec::len);
        let (first, rest) = candidates.split_at(from_manuscript);
        out += &format!("{reading}\t{}", first.join(" "));
        if !rest.is_empty() {
            out += &format!("\t{}", rest.join(" "));
        }
        out.push('\n');
    }
    out
}

// Appends the kanji and katakana not yet in the glyph list.
fn extend_glyph_list(
    path: &Path,
    texts: &[String],
    dict: &BTreeMap<String, Vec<String>>,
) -> Result<usize> {
    let have: BTreeSet<char> = fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .chars()
        .collect();
    let seen: BTreeSet<char> = texts
        .iter()
        .flat_map(|t| t.chars())
        .chain(dict.values().flatten().flat_map(|s| s.chars()))
        .filter(|&c| (is_kanji(c) || is_katakana(c)) && !have.contains(&c))
        .collect();
    let need: Vec<char> = seen.into_iter().collect();
    let mut appended = String::new();
    for line in need.chunks(GLYPH_CHARS_PER_LINE) {
        appended.extend(line);
        appended.push('\n');
    }
    let mut content = fs::read_to_string(path)?;
    content += &appended;
    fs::write(path, content)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(need.len())
}

fn main() -> Result<()> {
    let args: Args = argh::from_env();
    let texts = read_texts(&args.inputs)?;
    let counts = if texts.is_empty() {
        Counts::new()
    } else {
        count_words(&texts)?
    };
    let manuscript = build_dict(&counts);
    let mut dict = manuscript.clone();
    let mut credit = String::new();
    if let Some(dump) = &args.wiktionary {
        let mut words = wiktionary::words(dump)?;
        println!("{} readings taken from {}", words.len(), dump.display());
        words.retain(|(_, surface)| is_word(surface));
        let wikipedia = args
            .wikipedia
            .as_ref()
            .context("--wiktionary needs --wikipedia to order its words")?;
        let surfaces = words.iter().map(|(_, surface)| surface.as_str());
        let articles = wikipedia::count_articles(wikipedia, surfaces)?;
        println!(
            "{} words counted in {}",
            articles.len(),
            wikipedia.display()
        );
        add_words_by_articles(&mut dict, &words, &articles);
        // The words of Wiktionary come with its license.
        credit = format!("{}{}", wiktionary::CREDIT, wikipedia::CREDIT);
    }
    let dict_txt = args.repo.join("default/ime_dict.txt");
    fs::write(&dict_txt, render_dict(&dict, &manuscript, &credit))
        .with_context(|| format!("writing {}", dict_txt.display()))?;
    let chars_txt = args.repo.join("third_party/unifont/chars_to_include.txt");
    let added = extend_glyph_list(&chars_txt, &texts, &dict)?;
    println!("{} readings written to {}", dict.len(), dict_txt.display());
    println!("{added} glyphs added to {}", chars_txt.display());
    if let Some(bdf) = &args.bdf {
        glyphs::check_bdf_name(bdf)?;
        let glyphs_txt = args.repo.join("third_party/unifont/glyphs.txt");
        let (written, missing) =
            glyphs::write_glyphs(bdf, &chars_txt, &glyphs_txt)?;
        println!("{written} glyphs written to {}", glyphs_txt.display());
        if !missing.is_empty() {
            let missing: String = missing.into_iter().collect();
            println!("not in the font: {missing}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn katakana_reading_becomes_hiragana() {
        assert_eq!(to_hiragana("カンサイクーコー"), "かんさいくーこー");
    }

    #[test]
    fn words_need_kanji_or_two_katakana() {
        assert!(is_word("記憶"));
        assert!(is_word("動かす"));
        assert!(is_word("メモリ"));
        assert!(!is_word("ア"));
        assert!(!is_word("うごかす"));
        assert!(!is_word("USB"));
    }

    #[test]
    fn seed_candidates_come_first_then_by_frequency() {
        let mut counts = Counts::new();
        counts.insert(("あめ".into(), "編め".into()), 3);
        counts.insert(("きおく".into(), "記憶".into()), 2);
        counts.insert(("きおく".into(), "紀憶".into()), 5);
        let dict = build_dict(&counts);
        assert_eq!(dict["あめ"], ["雨", "飴", "編め"]);
        assert_eq!(dict["きおく"], ["紀憶", "記憶"]);
    }

    #[test]
    fn words_of_wiktionary_follow_one_more_tab() {
        let mut counts = Counts::new();
        counts.insert(("てんき".into(), "転機".into()), 2);
        let manuscript = build_dict(&counts);
        let mut dict = manuscript.clone();
        let words = [
            ("いてん".to_string(), "移転".to_string()),
            ("てんき".to_string(), "天機".to_string()),
            ("てんき".to_string(), "転機".to_string()),
        ];
        let articles = HashMap::from([
            ("移転".to_string(), MIN_ARTICLES),
            ("天機".to_string(), MIN_ARTICLES),
            ("転機".to_string(), MIN_ARTICLES),
        ]);
        add_words_by_articles(&mut dict, &words, &articles);
        let text = render_dict(&dict, &manuscript, "");
        assert!(text.contains("\nあめ\t雨 飴\n"));
        assert!(text.contains("\nてんき\t天気 転機\t天機\n"));
        assert!(text.contains("\nいてん\t\t移転\n"));
    }

    #[test]
    fn words_of_wiktionary_are_ordered_by_articles() {
        let words = [
            ("とうきょう".to_string(), "唐鏡".to_string()),
            ("とうきょう".to_string(), "東京".to_string()),
            ("とうきょう".to_string(), "東亰".to_string()),
            ("とうきょう".to_string(), "東經".to_string()),
        ];
        // As many articles use 唐鏡 as 東亰, so the two are in the order
        // of their character codes. Too few articles use 東經.
        let articles = HashMap::from([
            ("唐鏡".to_string(), MIN_ARTICLES),
            ("東京".to_string(), MIN_ARTICLES + 1),
            ("東亰".to_string(), MIN_ARTICLES),
            ("東經".to_string(), MIN_ARTICLES - 1),
        ]);
        let mut dict = BTreeMap::new();
        add_words_by_articles(&mut dict, &words, &articles);
        assert_eq!(dict["とうきょう"], ["東京", "唐鏡", "東亰"]);
    }

    #[test]
    fn manuscript_words_are_segmented_with_readings() {
        let texts = vec!["仮想記憶を実装する。".to_string()];
        let counts = count_words(&texts).unwrap();
        assert_eq!(counts[&("かそう".to_string(), "仮想".to_string())], 1);
        assert_eq!(counts[&("きおく".to_string(), "記憶".to_string())], 1);
        assert_eq!(
            counts[&("かそうきおく".to_string(), "仮想記憶".to_string())],
            1
        );
        assert_eq!(counts[&("じっそう".to_string(), "実装".to_string())], 1);
    }
}
