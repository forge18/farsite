use regex::{Regex, RegexBuilder};

/// A literal or a slash-delimited regular expression, compiled once per query.
pub enum TextMatcher<'a> {
    Literal(&'a str),
    Regex(Regex),
}

impl<'a> TextMatcher<'a> {
    pub fn new(pattern: &'a str) -> Result<Self, String> {
        if let Some((body, flags)) = pattern.strip_prefix('/').and_then(|s| s.rsplit_once('/')) {
            return Self::regex_with_flags(body, flags);
        }
        Ok(Self::Literal(pattern))
    }

    pub fn regex(pattern: &'a str) -> Result<Self, String> {
        match Self::new(pattern)? {
            Self::Literal(_) => Self::regex_with_flags(pattern, ""),
            regex => Ok(regex),
        }
    }

    fn regex_with_flags(pattern: &str, flags: &str) -> Result<Self, String> {
        let mut builder = RegexBuilder::new(pattern);
        for flag in flags.chars() {
            match flag {
                'i' => {
                    builder.case_insensitive(true);
                }
                'm' => {
                    builder.multi_line(true);
                }
                's' => {
                    builder.dot_matches_new_line(true);
                }
                // Stateful JavaScript matching flags do not affect a single match.
                'g' | 'u' => {}
                _ => return Err(format!("unsupported regex flag: {flag}")),
            }
        }
        builder
            .build()
            .map(Self::Regex)
            .map_err(|error| error.to_string())
    }

    pub fn contains(&self, text: &str, case_sensitive: bool) -> bool {
        match self {
            Self::Literal(needle) if case_sensitive => text.contains(needle),
            Self::Literal(needle) => text.to_lowercase().contains(&needle.to_lowercase()),
            Self::Regex(regex) => regex.is_match(text),
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        match self {
            Self::Literal(needle) => text == *needle,
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}
