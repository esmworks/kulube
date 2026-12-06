//! The part of the Dockerfile language kulube builds: `FROM`, `ARG`, `ENV`, `RUN`, `COPY`, `WORKDIR`, `LABEL`, `CMD`
//! and `ENTRYPOINT`. Anything else is refused by name rather than skipped, so an image is never built differently from
//! what its file says.

use anyhow::{Result, anyhow, bail};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
pub enum Step {
    Run(Vec<String>),
    Copy { sources: Vec<String>, dest: String },
    Workdir(String),
    Env(Vec<(String, String)>),
    Label(Vec<(String, String)>),
    Arg(String, Option<String>),
    Cmd(Vec<String>),
    Entrypoint(Vec<String>),
}

#[derive(Debug)]
pub struct Dockerfile {
    pub from: String,
    /// Each step with the line it came from, for progress and errors.
    pub steps: Vec<(String, Step)>,
}

pub fn parse(text: &str) -> Result<Dockerfile> {
    let mut from = None;
    let mut args_before_from: BTreeMap<String, String> = BTreeMap::new();
    let mut steps = Vec::new();
    for (number, line) in logical_lines(text) {
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line.as_str(), ""));
        let rest = rest.trim();
        let at = |e: anyhow::Error| anyhow!("line {number}: {e}");
        let step = match word.to_ascii_uppercase().as_str() {
            "FROM" => {
                if from.is_some() {
                    return Err(at(anyhow!("a second FROM (multi-stage builds) is not supported")));
                }
                let image = rest.split_whitespace().next().ok_or_else(|| at(anyhow!("FROM names no image")))?;
                if rest.split_whitespace().count() > 1 {
                    return Err(at(anyhow!("FROM takes one image, without options or a stage name")));
                }
                from = Some(substitute(image, &args_before_from));
                continue;
            }
            "ARG" => {
                let (name, value) = match rest.split_once('=') {
                    Some((name, value)) => (name.trim().to_string(), Some(unquote(value.trim()))),
                    None => (rest.to_string(), None),
                };
                if from.is_none() {
                    args_before_from.insert(name, value.unwrap_or_default());
                    continue;
                }
                Step::Arg(name, value)
            }
            "RUN" => Step::Run(command(rest).map_err(at)?),
            "CMD" => Step::Cmd(command(rest).map_err(at)?),
            "ENTRYPOINT" => Step::Entrypoint(command(rest).map_err(at)?),
            "ENV" => Step::Env(pairs(rest, true).map_err(at)?),
            "LABEL" => Step::Label(pairs(rest, false).map_err(at)?),
            "WORKDIR" => Step::Workdir(rest.to_string()),
            "COPY" => {
                let words =
                    if rest.starts_with('[') { json_list(rest).map_err(at)? } else { words(rest).map_err(at)? };
                if let Some(flag) = words.iter().find(|w| w.starts_with("--")) {
                    return Err(at(anyhow!("COPY {flag} is not supported")));
                }
                let Some((dest, sources)) = words.split_last().filter(|(_, s)| !s.is_empty()) else {
                    return Err(at(anyhow!("COPY needs a source and a destination")));
                };
                Step::Copy { sources: sources.to_vec(), dest: dest.clone() }
            }
            other => return Err(at(anyhow!("{other} is not supported"))),
        };
        if from.is_none() {
            bail!("line {number}: {word} comes before FROM");
        }
        steps.push((line.clone(), step));
    }
    Ok(Dockerfile { from: from.ok_or_else(|| anyhow!("the Dockerfile has no FROM"))?, steps })
}

/// Instructions with their continuation lines joined, numbered by the line each starts on. A backslash at the end of
/// a line joins the next one without adding anything; comment lines are dropped, also inside a continued instruction.
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (index, raw) in text.lines().enumerate() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with('#') || (current.is_none() && trimmed.is_empty()) {
            continue;
        }
        let (body, continues) = match raw.trim_end().strip_suffix('\\') {
            Some(body) => (body, true),
            None => (raw.trim_end(), false),
        };
        let entry = current.get_or_insert_with(|| (index + 1, String::new()));
        entry.1.push_str(if entry.1.is_empty() { body.trim_start() } else { body });
        if !continues {
            out.extend(current.take());
        }
    }
    out.extend(current);
    out
}

/// A `RUN`, `CMD` or `ENTRYPOINT` argument: a JSON list as it is, otherwise a command for `/bin/sh -c`.
fn command(rest: &str) -> Result<Vec<String>> {
    if rest.starts_with('[') {
        return json_list(rest);
    }
    if rest.is_empty() {
        bail!("no command");
    }
    Ok(vec!["/bin/sh".into(), "-c".into(), rest.into()])
}

fn json_list(rest: &str) -> Result<Vec<String>> {
    serde_json::from_str(rest).map_err(|e| anyhow!("not a JSON list of strings: {e}"))
}

/// `key=value` pairs; for `ENV` also the old `ENV key value` form.
fn pairs(rest: &str, legacy_allowed: bool) -> Result<Vec<(String, String)>> {
    let words = words(rest)?;
    if legacy_allowed && words.first().is_some_and(|w| !w.contains('=')) {
        let (key, value) = rest.split_once(char::is_whitespace).ok_or_else(|| anyhow!("ENV needs a value"))?;
        return Ok(vec![(key.to_string(), value.trim().to_string())]);
    }
    words
        .into_iter()
        .map(|w| {
            w.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .ok_or_else(|| anyhow!("{w} is not key=value"))
        })
        .collect()
}

/// Splits on whitespace outside quotes, removing the quotes and the backslashes that escape characters.
fn words(text: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (_, '\\') if quote != Some('\'') => {
                current.extend(chars.next());
                started = true;
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (Some(q), c) if c == q => quote = None,
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (_, c) => {
                current.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        bail!("a quote is not closed");
    }
    if started {
        words.push(current);
    }
    Ok(words)
}

fn unquote(text: &str) -> String {
    words(text).ok().and_then(|w| w.into_iter().next()).unwrap_or_else(|| text.to_string())
}

/// Replaces `$NAME` and `${NAME}` with their values; an unknown name becomes empty, as in Docker.
pub fn substitute(text: &str, values: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let name: String = if chars.peek() == Some(&'{') {
            chars.next();
            chars.by_ref().take_while(|c| *c != '}').collect()
        } else {
            let mut name = String::new();
            while let Some(&c) = chars.peek().filter(|c| c.is_ascii_alphanumeric() || **c == '_') {
                name.push(c);
                chars.next();
            }
            name
        };
        if name.is_empty() {
            out.push('$');
        } else {
            out.push_str(values.get(&name).map(String::as_str).unwrap_or(""));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continued_lines_join_and_comments_inside_them_drop() {
        let file = parse(
            "# about\nFROM debian:bookworm-slim\nARG DEBIAN_FRONTEND=noninteractive\nRUN a \\\n # note\n && b\nCOPY rootfs/ /\n",
        )
        .unwrap();
        assert_eq!(file.from, "debian:bookworm-slim");
        assert_eq!(file.steps[0].1, Step::Arg("DEBIAN_FRONTEND".into(), Some("noninteractive".into())));
        assert_eq!(file.steps[1].1, Step::Run(vec!["/bin/sh".into(), "-c".into(), "a  && b".into()]));
        assert_eq!(file.steps[2].1, Step::Copy { sources: vec!["rootfs/".into()], dest: "/".into() });
    }

    #[test]
    fn env_label_and_cmd_take_their_forms() {
        let file = parse(
            "FROM x\nLABEL openrustbot.desktop=\"1\"\nENV DISPLAY=:1 \\\n    HOME=/root LANG=\"en US\"\nENV OLD a b\nCMD [\"/usr/local/bin/orb-session\"]\n",
        )
        .unwrap();
        assert_eq!(file.steps[0].1, Step::Label(vec![("openrustbot.desktop".into(), "1".into())]));
        let Step::Env(env) = &file.steps[1].1 else { panic!() };
        assert_eq!(env[2], ("LANG".into(), "en US".into()));
        assert_eq!(file.steps[2].1, Step::Env(vec![("OLD".into(), "a b".into())]));
        assert_eq!(file.steps[3].1, Step::Cmd(vec!["/usr/local/bin/orb-session".into()]));
    }

    #[test]
    fn what_is_not_supported_is_refused_by_name() {
        assert!(parse("FROM x\nUSER bot\n").unwrap_err().to_string().contains("USER is not supported"));
        assert!(parse("FROM a AS b\n").is_err());
        assert!(parse("FROM x\nCOPY --chown=1 a b\n").is_err());
    }

    #[test]
    fn variables_are_substituted() {
        let values = BTreeMap::from([("A".to_string(), "1".to_string())]);
        assert_eq!(substitute("$A/${A}/$B/$", &values), "1/1//$");
    }
}
