//! Lexical hints for one visible row. Never re-shape a run or change bytes.
//! No cross-line state, file access, parser, or project configuration.
use cosmic_text::Color;
use rustide_editor::workbench::MAX_LINE_BYTES;

const TEXT: Color = Color(0xff182e33);
const KEYWORD: Color = Color(0xff84386c);
const COMMENT: Color = Color(0xff516858);
const STRING: Color = Color(0xff00644f);
const VALUE: Color = Color(0xff934215);
const KEY: Color = Color(0xff15558b);

// Keep the lexical categories, but use deep inks on both the page and current row.
pub(super) fn high_contrast(ink: Color) -> Color {
    match ink {
        KEYWORD => Color(0xff570052),
        COMMENT => Color(0xff213220),
        STRING => Color(0xff003d26),
        VALUE => Color(0xff661700),
        KEY => Color(0xff002565),
        _ => Color(0xff000000),
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Language {
    Rust,
    Yaml,
    Toml,
}

impl Language {
    pub(super) fn for_path(path: &str) -> Option<Self> {
        match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "yaml" | "yml" => Some(Self::Yaml),
            "toml" => Some(Self::Toml),
            _ => None,
        }
    }

    pub(super) fn paint(self, line: &str, output: &mut [Color; MAX_LINE_BYTES]) {
        let bytes = line.as_bytes();
        let Some(colors) = output.get_mut(..bytes.len()) else {
            return;
        };
        colors.fill(TEXT);
        let rust = self == Self::Rust;
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            let c = bytes[i];
            let rest = &bytes[i..];
            i += 1;
            let color = if (rust && rest.starts_with(b"//"))
                || (!rust
                    && c == b'#'
                    && (self == Self::Toml || start == 0 || bytes[start - 1].is_ascii_whitespace()))
            {
                i = bytes.len();
                COMMENT
            } else if rust && rest.starts_with(b"/*") {
                i = rest[2..]
                    .windows(2)
                    .position(|p| p == b"*/")
                    .map_or(bytes.len(), |n| start + 4 + n);
                COMMENT
            } else if self == Self::Toml
                && c == b'['
                && bytes[..start].iter().all(u8::is_ascii_whitespace)
            {
                i = rest
                    .iter()
                    .position(|&b| b == b']')
                    .map_or(bytes.len(), |n| start + n + 1);
                if bytes.get(i) == Some(&b']') {
                    i += 1;
                }
                KEY
            } else if c == b'"' || c == b'\'' {
                if rust
                    && c == b'\''
                    && bytes.get(i).is_some_and(u8::is_ascii_alphabetic)
                    && bytes.get(i + 1) != Some(&b'\'')
                {
                    continue;
                }
                while let Some(&b) = bytes.get(i) {
                    i += 1;
                    if b == c {
                        if self == Self::Yaml && c == b'\'' && bytes.get(i) == Some(&c) {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    if b == b'\\' && (rust || c == b'"') && i < bytes.len() {
                        i += 1;
                    }
                }
                if self.key_follows(&bytes[i..]) {
                    KEY
                } else {
                    STRING
                }
            } else if c.is_ascii_alphanumeric() || c == b'_' || !c.is_ascii() {
                while let Some(&b) = bytes.get(i) {
                    if b.is_ascii_alphanumeric()
                        || b == b'_'
                        || !b.is_ascii()
                        || (!rust && b == b'-')
                    {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let word = &line[start..i];
                if self.key_follows(&bytes[i..]) || (rust && bytes.get(i) == Some(&b'!')) {
                    KEY
                } else if c.is_ascii_digit()
                    || matches!(word, "true" | "false")
                    || (self == Self::Yaml && matches!(word, "null" | "True" | "False" | "Null"))
                {
                    VALUE
                } else if rust
                    && matches!(
                        word,
                        "as" | "async"
                            | "await"
                            | "break"
                            | "const"
                            | "continue"
                            | "crate"
                            | "dyn"
                            | "else"
                            | "enum"
                            | "extern"
                            | "fn"
                            | "for"
                            | "if"
                            | "impl"
                            | "in"
                            | "let"
                            | "loop"
                            | "match"
                            | "mod"
                            | "move"
                            | "mut"
                            | "pub"
                            | "ref"
                            | "return"
                            | "self"
                            | "Self"
                            | "static"
                            | "struct"
                            | "super"
                            | "trait"
                            | "type"
                            | "unsafe"
                            | "use"
                            | "where"
                            | "while"
                    )
                {
                    KEYWORD
                } else {
                    continue;
                }
            } else {
                continue;
            };
            colors[start..i].fill(color);
        }
    }

    fn key_follows(self, tail: &[u8]) -> bool {
        match self {
            Self::Rust => false,
            Self::Yaml => tail
                .trim_ascii_start()
                .strip_prefix(b":")
                .is_some_and(|after| after.first().is_none_or(u8::is_ascii_whitespace)),
            Self::Toml => matches!(tail.trim_ascii_start().first(), Some(b'=' | b'.')),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_comments_and_keys_stay_on_their_own_row() {
        let mut c = [TEXT; MAX_LINE_BYTES];
        for (path, row, tokens) in [
            (
                "file.rs",
                "let café = \"//\"; // note",
                vec![
                    ("let", KEYWORD),
                    ("café", TEXT),
                    ("\"//\"", STRING),
                    ("// note", COMMENT),
                ],
            ),
            (
                "a.YML",
                "  窓: 'a # b' # note",
                vec![("窓", KEY), ("'a # b'", STRING), ("# note", COMMENT)],
            ),
            (
                "a.yaml",
                "- open: true",
                vec![("open", KEY), ("true", VALUE)],
            ),
            (
                "a.toml",
                "[[ports]] # map",
                vec![("[[ports]]", KEY), ("# map", COMMENT)],
            ),
            ("a.toml", "port = 123", vec![("port", KEY), ("123", VALUE)]),
        ] {
            let lang = Language::for_path(path).unwrap();
            lang.paint(row, &mut c);
            for (part, color) in tokens {
                let start = row.find(part).unwrap();
                assert!(c[start..start + part.len()].iter().all(|&a| a == color));
            }
        }
        assert!(Language::for_path("a.rs.txt").is_none());
        Language::Rust.paint(&"界".repeat(341), &mut c);
        assert!(c[..1023].iter().all(|&a| a == TEXT));
    }
}
