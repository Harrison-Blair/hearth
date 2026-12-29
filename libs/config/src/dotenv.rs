//! Reads `.env` files with the rules of python-dotenv, so that existing files keep
//! their meaning.

/// One readable `NAME=value` statement, or the line number of one that is not.
pub(crate) type Statement = Result<(String, String), usize>;

/// Splits a file into statements. A name without `=` is not one.
pub(crate) fn parse(text: &str) -> Vec<Statement> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_start_matches('\u{feff}');
    let mut rest = text;
    let mut statements = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return statements;
        }
        let line = 1 + text[..text.len() - rest.len()].matches('\n').count();
        match statement(&mut rest) {
            Some((name, Some(value))) => statements.push(Ok((name, value))),
            // A comment has no name.
            Some((name, None)) if name.is_empty() => {}
            Some((_, None)) => statements.push(Err(line)),
            None => {
                statements.push(Err(line));
                rest = &rest[line_length(rest)..];
            }
        }
    }
}

/// Replaces each `${NAME}` and `${NAME:-default}`. Unknown names become empty.
pub(crate) fn interpolate(value: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut result = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let body = &rest[start + 2..];
        let name_length = body.find(['}', ':']).unwrap_or(body.len());
        let (name, tail) = body.split_at(name_length);
        let variable = match tail.strip_prefix(":-") {
            Some(tail) => tail.split_once('}'),
            None => tail.strip_prefix('}').map(|after| ("", after)),
        };
        if let Some((default, after)) = variable {
            result.push_str(&rest[..start]);
            result.push_str(&lookup(name).unwrap_or_else(|| default.to_owned()));
            rest = after;
        } else {
            result.push_str(&rest[..start + 2]);
            rest = body;
        }
    }
    result + rest
}

/// Takes one statement or comment up to the end of its line. After `None`, `rest`
/// is at the part that is not readable.
fn statement(rest: &mut &str) -> Option<(String, Option<String>)> {
    if let Some(after) = rest.strip_prefix("export")
        && after.starts_with(is_blank)
    {
        *rest = after.trim_start_matches(is_blank);
    }

    let mut name = String::new();
    if !rest.starts_with('#') {
        name = if let Some(quoted) = rest.strip_prefix('\'') {
            let (name, after) = quoted
                .split_once('\'')
                .filter(|(name, _)| !name.is_empty())?;
            *rest = after;
            name.to_owned()
        } else {
            let ends = |c: char| c == '=' || c == '#' || c.is_whitespace();
            let length = rest.find(ends).unwrap_or(rest.len());
            if length == 0 {
                return None;
            }
            take(rest, length).to_owned()
        };
    }
    *rest = rest.trim_start_matches(is_blank);

    let mut value = None;
    if let Some(after) = rest.strip_prefix('=') {
        *rest = after.trim_start_matches(is_blank);
        let comment_follows = rest.len() < after.len() && rest.starts_with('#');
        value = Some(if comment_follows {
            String::new()
        } else {
            take_value(rest)?
        });
    }

    let after = rest.trim_start_matches(is_blank);
    if after.starts_with('#') {
        *rest = &after[line_length(after)..];
    } else if after.is_empty() || after.starts_with('\n') {
        *rest = after;
    } else {
        return None;
    }
    Some((name, value))
}

fn take_value(rest: &mut &str) -> Option<String> {
    match rest.chars().next() {
        Some(quote @ ('\'' | '"')) => {
            let (value, length) = quoted_value(&rest[1..], quote)?;
            take(rest, 1 + length);
            Some(value)
        }
        _ => {
            let line = take(rest, line_length(rest));
            // A comment needs white space before its `#`.
            let end = line
                .match_indices('#')
                .map(|(index, _)| index)
                .find(|&index| line[..index].ends_with(char::is_whitespace))
                .unwrap_or(line.len());
            Some(line[..end].trim_end().to_owned())
        }
    }
}

/// The value up to the closing quote, and the length of the text with that quote.
fn quoted_value(text: &str, quote: char) -> Option<(String, usize)> {
    let mut value = String::new();
    let mut chars = text.char_indices();
    while let Some((index, c)) = chars.next() {
        if c == quote {
            return Some((value, index + 1));
        }
        if c != '\\' {
            value.push(c);
            continue;
        }
        let (_, escaped) = chars.next()?;
        match (quote, escaped) {
            (_, '\\' | '\'') | ('"', '"') => value.push(escaped),
            ('"', 'a') => value.push('\x07'),
            ('"', 'b') => value.push('\x08'),
            ('"', 'f') => value.push('\x0c'),
            ('"', 'n') => value.push('\n'),
            ('"', 'r') => value.push('\r'),
            ('"', 't') => value.push('\t'),
            ('"', 'v') => value.push('\x0b'),
            _ => value.extend(['\\', escaped]),
        }
    }
    None
}

fn take<'a>(rest: &mut &'a str, length: usize) -> &'a str {
    let (taken, after) = rest.split_at(length);
    *rest = after;
    taken
}

fn is_blank(c: char) -> bool {
    c.is_whitespace() && c != '\n'
}

fn line_length(text: &str) -> usize {
    text.find('\n').unwrap_or(text.len())
}
