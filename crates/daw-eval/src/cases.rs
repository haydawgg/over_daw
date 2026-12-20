//! Eval case files: a shared preamble and one prompt plus brief per case.

use std::collections::HashSet;
use std::path::Path;

use daw_mcp::tools::eval::Brief;
use serde::Deserialize;

/// The cases that ship with OverDAW.
pub const BUNDLED: &str = include_str!("../../../eval/beats/cases.json");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseFile {
    /// Sent before every case prompt: the situation, not production tips.
    pub preamble: String,
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// Short unique name, used for folders: letters, digits and dashes.
    pub id: String,
    /// What the user would type.
    pub prompt: String,
    /// What the scorer checks.
    #[serde(default)]
    pub brief: Brief,
}

impl CaseFile {
    /// Reads `path`, or the bundled cases when `None`.
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let text = match path {
            Some(p) => std::fs::read_to_string(p)
                .map_err(|e| format!("could not read {}: {e}", p.display()))?,
            None => BUNDLED.to_owned(),
        };
        let file: Self = serde_json::from_str(&text).map_err(|e| format!("bad case file: {e}"))?;
        file.validate()?;
        Ok(file)
    }

    fn validate(&self) -> Result<(), String> {
        if self.cases.is_empty() {
            return Err("the case file has no cases".into());
        }
        let mut seen = HashSet::new();
        for c in &self.cases {
            if c.id.is_empty()
                || !c
                    .id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
            {
                return Err(format!(
                    "case id {:?} must be letters, digits and dashes",
                    c.id
                ));
            }
            if !seen.insert(c.id.as_str()) {
                return Err(format!("case id {:?} is used twice", c.id));
            }
            if c.prompt.trim().is_empty() {
                return Err(format!("case {:?} has an empty prompt", c.id));
            }
            c.brief
                .validate()
                .map_err(|e| format!("case {:?}: {e}", c.id))?;
        }
        Ok(())
    }

    /// The case with `id`.
    pub fn case(&self, id: &str) -> Result<&Case, String> {
        self.cases.iter().find(|c| c.id == id).ok_or_else(|| {
            let ids: Vec<&str> = self.cases.iter().map(|c| c.id.as_str()).collect();
            format!("no case {id:?}; cases: {}", ids.join(", "))
        })
    }

    /// The full prompt sent to the model.
    pub fn prompt(&self, case: &Case) -> String {
        format!("{}\n\n{}", self.preamble.trim(), case.prompt.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_cases_load_and_cover_every_genre() {
        let file = CaseFile::load(None).unwrap();
        let genres: HashSet<&str> = file
            .cases
            .iter()
            .filter_map(|c| c.brief.genre.as_deref())
            .collect();
        for g in daw_mcp::tools::eval::genres() {
            assert!(genres.contains(g), "no case for {g}");
        }
        assert!(file.cases.iter().any(|c| c.brief.genre.is_none()));
        let prompt = file.prompt(&file.cases[0]);
        assert!(prompt.starts_with(file.preamble.trim()));
    }

    #[test]
    fn case_files_with_mistakes_are_rejected() {
        for bad in [
            r#"{"preamble":"p","cases":[]}"#,
            r#"{"preamble":"p","cases":[{"id":"a b","prompt":"x"}]}"#,
            r#"{"preamble":"p","cases":[{"id":"a","prompt":"x"},{"id":"a","prompt":"y"}]}"#,
            r#"{"preamble":"p","cases":[{"id":"a","prompt":" "}]}"#,
            r#"{"preamble":"p","cases":[{"id":"a","prompt":"x","brief":{"genre":"polka"}}]}"#,
            r#"{"preamble":"p","cases":[{"id":"a","prompt":"x","brief":{"tempo":120}}]}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("cases.json");
            std::fs::write(&path, bad).unwrap();
            assert!(CaseFile::load(Some(&path)).is_err(), "{bad}");
        }
    }
}
