//! Port of the go-git v5 gitignore pattern matcher used by `hashFiles`.
//!
//! Mirrors `plumbing/format/gitignore/{pattern.go,matcher.go}` from
//! `github.com/go-git/go-git/v5@v5.19.2`, which `pkg/exprparser/functions.go`
//! uses. Only what `hashFiles` needs is kept: domains are always empty,
//! patterns come from expression arguments rather than `.gitignore` files, and
//! path elements are already split on `/`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchResult {
    NoMatch,
    Exclude,
    Include,
}

/// A single parsed gitignore pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pattern {
    inclusion: bool,
    dir_only: bool,
    is_glob: bool,
    pattern: Vec<String>,
}

impl Pattern {
    /// Mirrors `gitignore.ParsePattern(pattern, nil)`.
    pub(crate) fn parse(raw: &str) -> Self {
        let mut text = raw;
        let mut inclusion = false;
        if let Some(rest) = text.strip_prefix('!') {
            inclusion = true;
            text = rest;
        }

        // Go: if !strings.HasSuffix(p, "\\ ") { p = strings.TrimRight(p, " ") }
        let mut cleaned = if text.ends_with("\\ ") {
            text.to_string()
        } else {
            text.trim_end_matches(' ').to_string()
        };

        let mut dir_only = false;
        if cleaned.ends_with('/') {
            dir_only = true;
            cleaned.pop();
        }

        let is_glob = cleaned.contains('/');
        let pattern = cleaned.split('/').map(str::to_string).collect();
        Self {
            inclusion,
            dir_only,
            is_glob,
            pattern,
        }
    }

    fn match_parts(&self, path: &[&str], is_dir: bool) -> MatchResult {
        // Domain is always empty in `hashFiles`, so len(path) <= 0 means no
        // possible match.
        if path.is_empty() {
            return MatchResult::NoMatch;
        }
        let matched = if self.is_glob {
            self.glob_match(path, is_dir)
        } else {
            self.simple_name_match(path, is_dir)
        };
        if !matched {
            MatchResult::NoMatch
        } else if self.inclusion {
            MatchResult::Include
        } else {
            MatchResult::Exclude
        }
    }

    fn simple_name_match(&self, path: &[&str], is_dir: bool) -> bool {
        let pattern = self.pattern.first().map(String::as_str).unwrap_or("");
        for (index, name) in path.iter().enumerate() {
            match path_match(pattern, name) {
                Ok(true) => {}
                _ => continue,
            }
            if self.dir_only && !is_dir && index == path.len() - 1 {
                return false;
            }
            return true;
        }
        false
    }

    fn glob_match(&self, mut path: &[&str], is_dir: bool) -> bool {
        let mut matched = false;
        let mut can_traverse = false;
        for (index, pattern) in self.pattern.iter().enumerate() {
            if pattern.is_empty() {
                can_traverse = false;
                continue;
            }
            if pattern == "**" {
                if index == self.pattern.len() - 1 {
                    break;
                }
                can_traverse = true;
                continue;
            }
            if pattern.contains("**") {
                return false;
            }
            if path.is_empty() {
                return false;
            }
            if can_traverse {
                can_traverse = false;
                while !path.is_empty() {
                    let element = path[0];
                    path = &path[1..];
                    match path_match(pattern, element) {
                        Ok(true) => {
                            matched = true;
                            break;
                        }
                        Ok(false) => {
                            if path.is_empty() {
                                matched = false;
                            }
                        }
                        Err(()) => return false,
                    }
                }
            } else {
                match path_match(pattern, path[0]) {
                    Ok(true) => {
                        matched = true;
                        path = &path[1..];
                    }
                    _ => return false,
                }
            }
        }
        if matched && self.dir_only && !is_dir && path.is_empty() {
            matched = false;
        }
        matched
    }
}

/// Multi-pattern matcher with the same precedence as
/// `gitignore.NewMatcher`: later patterns win, evaluated from last to first.
#[derive(Debug, Clone, Default)]
pub(crate) struct Matcher {
    patterns: Vec<Pattern>,
}

impl Matcher {
    pub(crate) fn new(patterns: Vec<Pattern>) -> Self {
        Self { patterns }
    }

    /// Mirrors `matcher.Match(path, isDir)` in go-git, which returns `true`
    /// when the highest-priority matching pattern is a non-negated pattern
    /// (gitignore "Exclude", which means the file is selected by `hashFiles`).
    pub(crate) fn matches(&self, path: &[&str], is_dir: bool) -> bool {
        for pattern in self.patterns.iter().rev() {
            match pattern.match_parts(path, is_dir) {
                MatchResult::NoMatch => continue,
                result => return result == MatchResult::Exclude,
            }
        }
        false
    }
}

/// Shell-style glob match for a single path element, following Go's
/// `path.Match` (`path/match.go`): `*` matches any run of characters, `?` one
/// character, `[class]` a character class with optional `^` negation and
/// ranges, and `\` escapes the next character.
fn path_match(pattern: &str, name: &str) -> Result<bool, ()> {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    match_chars(&pattern, &name)
}

fn match_chars(pattern: &[char], name: &[char]) -> Result<bool, ()> {
    let mut pi = 0;
    let mut ni = 0;
    while pi < pattern.len() {
        match pattern[pi] {
            '*' => {
                while pi < pattern.len() && pattern[pi] == '*' {
                    pi += 1;
                }
                if pi == pattern.len() {
                    return Ok(true);
                }
                for split in ni..=name.len() {
                    if match_chars(&pattern[pi..], &name[split..])? {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            '?' => {
                if ni >= name.len() {
                    return Ok(false);
                }
                pi += 1;
                ni += 1;
            }
            '\\' => {
                pi += 1;
                if pi >= pattern.len() {
                    return Err(());
                }
                if ni >= name.len() || name[ni] != pattern[pi] {
                    return Ok(false);
                }
                pi += 1;
                ni += 1;
            }
            '[' => {
                if ni >= name.len() {
                    return Ok(false);
                }
                let (matched, next_pi) = match_class(pattern, pi + 1, name[ni])?;
                if !matched {
                    return Ok(false);
                }
                pi = next_pi;
                ni += 1;
            }
            literal => {
                if ni >= name.len() || name[ni] != literal {
                    return Ok(false);
                }
                pi += 1;
                ni += 1;
            }
        }
    }
    Ok(ni == name.len())
}

fn match_class(pattern: &[char], mut index: usize, target: char) -> Result<(bool, usize), ()> {
    let mut negated = false;
    if index < pattern.len() && pattern[index] == '^' {
        negated = true;
        index += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let Some(&current) = pattern.get(index) else {
            return Err(());
        };
        if current == ']' && !first {
            index += 1;
            break;
        }
        first = false;
        let low = if current == '\\' {
            index += 1;
            let escaped = *pattern.get(index).ok_or(())?;
            index += 1;
            escaped
        } else {
            index += 1;
            current
        };
        if index + 1 < pattern.len() && pattern[index] == '-' && pattern[index + 1] != ']' {
            index += 1;
            let high = if pattern[index] == '\\' {
                index += 1;
                let escaped = *pattern.get(index).ok_or(())?;
                index += 1;
                escaped
            } else {
                let normal = pattern[index];
                index += 1;
                normal
            };
            if low > high {
                return Err(());
            }
            if low <= target && target <= high {
                matched = true;
            }
        } else if low == target {
            matched = true;
        }
    }
    Ok((matched != negated, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, path: &[&str]) -> bool {
        Matcher::new(vec![Pattern::parse(pattern)]).matches(path, false)
    }

    #[test]
    fn simple_and_glob_patterns() {
        assert!(matches("for-hashing-1.txt", &["for-hashing-1.txt"]));
        assert!(matches("for-hashing-*.txt", &["for-hashing-2.txt"]));
        assert!(!matches("for-hashing-*.txt", &["other.txt"]));
        assert!(matches(
            "**/nested-data.txt",
            &["a", "b", "nested-data.txt"]
        ));
        assert!(!matches("**/nested-data.txt", &["a", "nested-data.txtx"]));
        assert!(matches("for-hashing-3/**", &["for-hashing-3", "data.txt"]));
        assert!(matches(
            "for-hashing-3/**/nested-data.txt",
            &["for-hashing-3", "nested", "nested-data.txt"]
        ));
        assert!(!matches(
            "for-hashing-3/**/nested-data.txt",
            &["for-hashing-3", "data.txt"]
        ));
        assert!(matches("for-hashing-**", &["for-hashing-3", "data.txt"]));
    }

    #[test]
    fn negation_wins_when_listed_later() {
        let matcher = Matcher::new(vec![
            Pattern::parse("for-hashing-*.txt"),
            Pattern::parse("!for-hashing-2.txt"),
        ]);
        assert!(matcher.matches(&["for-hashing-1.txt"], false));
        assert!(!matcher.matches(&["for-hashing-2.txt"], false));
    }

    #[test]
    fn character_classes_and_questions() {
        assert!(matches("file-?.txt", &["file-a.txt"]));
        assert!(!matches("file-?.txt", &["file-ab.txt"]));
        assert!(matches("file-[0-9].txt", &["file-3.txt"]));
        assert!(!matches("file-[^0-9].txt", &["file-3.txt"]));
        assert!(matches("file-[^0-9].txt", &["file-x.txt"]));
    }
}
