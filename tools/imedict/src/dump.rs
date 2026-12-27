//! The articles of a pages-articles dump of a Wikimedia project.
//!
//! The dump is one large XML file. It is read line by line, straight
//! from the compressed file, and only the title, the namespace and the
//! text of each page are picked up. A redirect is not an article: its
//! text is only the title of another page.

use std::fs::File;
use std::io::BufRead;
use std::io::BufReader;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use bzip2::read::MultiBzDecoder;

/// Calls `f` with the title and the wikitext of every article in the
/// dump at `path` (`.xml` or `.xml.bz2`).
pub fn for_each_article(
    path: &Path,
    mut f: impl FnMut(&str, &str),
) -> Result<()> {
    let file = File::open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let reader: Box<dyn BufRead> =
        if path.extension().and_then(|e| e.to_str()) == Some("bz2") {
            Box::new(BufReader::new(MultiBzDecoder::new(file)))
        } else {
            Box::new(BufReader::new(file))
        };
    let mut title = String::new();
    let mut is_article = false;
    // The wikitext of the page being read, once inside <text>.
    let mut text: Option<String> = None;
    for line in reader.lines() {
        let line = line?;
        if let Some(body) = text.as_mut() {
            if let Some(end) = line.find("</text>") {
                body.push_str(&line[..end]);
                let body = text.take().unwrap_or_default();
                if is_article {
                    f(&title, &unescape(&body));
                }
            } else {
                body.push_str(&line);
                body.push('\n');
            }
            continue;
        }
        let tag = line.trim();
        if let Some(rest) = tag.strip_prefix("<title>") {
            title = unescape(rest.trim_end_matches("</title>"));
        } else if tag.starts_with("<ns>") {
            is_article = tag == "<ns>0</ns>";
        } else if tag.starts_with("<redirect") {
            is_article = false;
        } else if tag.starts_with("<text") && !tag.ends_with("/>") {
            let Some(start) = tag.find('>') else { continue };
            let body = &tag[start + 1..];
            if let Some(end) = body.find("</text>") {
                if is_article {
                    f(&title, &unescape(&body[..end]));
                }
            } else {
                text = Some(format!("{body}\n"));
            }
        }
    }
    Ok(())
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_articles_are_handed_over() {
        let path = std::env::temp_dir().join("imedict_dump_articles.xml");
        let xml = "<page>\n<title>A &amp; B</title>\n<ns>0</ns>\n\
                   <text bytes=\"7\">one\ntwo</text>\n</page>\n\
                   <page>\n<title>Help:C</title>\n<ns>12</ns>\n\
                   <text bytes=\"5\">three</text>\n</page>\n\
                   <page>\n<title>D</title>\n<ns>0</ns>\n\
                   <text bytes=\"0\" />\n</page>\n\
                   <page>\n<title>E</title>\n<ns>0</ns>\n\
                   <text bytes=\"6\">&lt;br&gt;</text>\n</page>\n\
                   <page>\n<title>F</title>\n<ns>0</ns>\n\
                   <redirect title=\"E\" />\n\
                   <text bytes=\"14\">#REDIRECT [[E]]</text>\n</page>\n";
        fs::write(&path, xml).unwrap();
        let mut articles = Vec::new();
        for_each_article(&path, |title, text| {
            articles.push((title.to_string(), text.to_string()))
        })
        .unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(
            articles,
            [
                ("A & B".to_string(), "one\ntwo".to_string()),
                ("E".to_string(), "<br>".to_string())
            ]
        );
    }
}
