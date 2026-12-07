//! Command-line arguments as docker reads them: flags, with or without a value, before the first word that is not one.

use anyhow::{Context, Result};
use std::collections::BTreeMap;

/// Arguments split into flags and the rest, as Docker reads them: flags come before the first word that is not one.
pub struct Args {
    pub values: BTreeMap<String, Vec<String>>,
    pub switches: Vec<String>,
    pub rest: Vec<String>,
}

impl Args {
    /// `with_value` lists the flags that take a value; every other flag is a switch.
    pub fn parse(args: &[String], with_value: &[&str]) -> Result<Args> {
        let mut parsed = Args { values: BTreeMap::new(), switches: Vec::new(), rest: Vec::new() };
        let mut words = args.iter();
        while let Some(word) = words.next() {
            if !word.starts_with('-') || word == "-" {
                parsed.rest.push(word.clone());
                parsed.rest.extend(words.cloned());
                break;
            }
            let (flag, inline) = match word.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag.to_string(), Some(value.to_string())),
                _ => (word.clone(), None),
            };
            if with_value.contains(&flag.as_str()) {
                let value = match inline {
                    Some(value) => value,
                    None => words.next().cloned().with_context(|| format!("{flag} needs a value"))?,
                };
                parsed.values.entry(flag).or_default().push(value);
            } else if !flag.starts_with("--") && flag.len() > 2 && flag[1..].chars().all(|c| c.is_ascii_alphabetic()) {
                // Short switches given together, as `-dit`.
                parsed.switches.extend(flag[1..].chars().map(|c| format!("-{c}")));
            } else {
                parsed.switches.push(flag);
            }
        }
        Ok(parsed)
    }

    pub fn one(&self, names: &[&str]) -> Option<String> {
        names.iter().find_map(|n| self.values.get(*n).and_then(|v| v.last().cloned()))
    }

    pub fn all(&self, names: &[&str]) -> Vec<String> {
        names.iter().flat_map(|n| self.values.get(*n).cloned().unwrap_or_default()).collect()
    }

    pub fn has(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.switches.iter().any(|s| s == n))
    }
}
