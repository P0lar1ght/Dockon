use serde::{Deserialize, Serialize};

use crate::{
    MAX_PHASE_DETAIL_LEN, MAX_PHASE_TITLE_LEN, MAX_WORKFLOW_DESCRIPTION_LEN,
    MAX_WORKFLOW_EXAMPLE_LEN, MAX_WORKFLOW_EXAMPLES, MAX_WORKFLOW_NAME_LEN, MAX_WORKFLOW_PHASES,
    MAX_WORKFLOW_TITLE_LEN, MAX_WORKFLOW_WHEN_TO_USE_LEN,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowMeta {
    pub name: String,
    /// 给人看的名字（「代码审查」）。没有就显示 `name`。
    #[serde(default)]
    pub title: Option<String>,
    pub description: String,
    /// 几条能直接照抄的用法（`/code-review #42`），界面列成「试试」。
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default, alias = "whenToUse")]
    pub when_to_use: Option<String>,
    #[serde(default)]
    pub phases: Vec<PhaseMeta>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseMeta {
    pub title: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    #[error("script failed to parse: {0}")]
    Parse(String),
    #[error("第一条语句要是 `export const meta = {{ … }}`")]
    MetaNotFirst,
    #[error(
        "这是老的 Rhai 工作流，已经不支持了，要改写成 JS：读 dock-harness 技能的 \
         references/workflows-js.md，照着改完存成同名的 .js"
    )]
    Rhai,
    #[error("meta is not a valid map: {0}")]
    InvalidShape(String),
    #[error("{0} must be a non-empty string")]
    MissingField(&'static str),
    #[error("meta.name must be lowercase ASCII letters or digits separated by single hyphens")]
    InvalidName,
    #[error("{field} must be at most {max} UTF-8 bytes (got {actual})")]
    StringTooLong {
        field: String,
        max: usize,
        actual: usize,
    },
    #[error("meta.phases must contain at most {max} entries (got {actual})")]
    TooManyPhases { max: usize, actual: usize },
    #[error("meta.examples must contain at most {max} entries (got {actual})")]
    TooManyExamples { max: usize, actual: usize },
}

/// 老的 Rhai 工作流（`let meta = #{ … }` 开头）。
fn is_rhai(script: &str) -> bool {
    skip_comments(script).is_some_and(|rest| {
        let rest = rest.strip_prefix("let ").or(rest.strip_prefix("const "));
        rest.is_some_and(|rest| {
            let after = rest.trim_start().strip_prefix("meta").map(str::trim_start);
            after.is_some_and(|rest| rest.starts_with('='))
        })
    })
}

pub fn extract_meta(script: &str) -> Result<WorkflowMeta, MetaError> {
    if !crate::js::starts_with_meta(script) {
        return Err(if is_rhai(script) {
            MetaError::Rhai
        } else {
            MetaError::MetaNotFirst
        });
    }
    let meta = crate::js::extract_meta(script)?;
    validate_meta(&meta)?;
    Ok(meta)
}

fn validate_meta(meta: &WorkflowMeta) -> Result<(), MetaError> {
    if meta.name.trim().is_empty() {
        return Err(MetaError::MissingField("meta.name"));
    }
    validate_len("meta.name", &meta.name, MAX_WORKFLOW_NAME_LEN)?;
    if !valid_workflow_name(&meta.name) {
        return Err(MetaError::InvalidName);
    }

    if meta.description.trim().is_empty() {
        return Err(MetaError::MissingField("meta.description"));
    }
    validate_len(
        "meta.description",
        &meta.description,
        MAX_WORKFLOW_DESCRIPTION_LEN,
    )?;
    if let Some(when_to_use) = &meta.when_to_use {
        validate_len(
            "meta.when_to_use",
            when_to_use,
            MAX_WORKFLOW_WHEN_TO_USE_LEN,
        )?;
    }

    if let Some(title) = &meta.title {
        validate_len("meta.title", title, MAX_WORKFLOW_TITLE_LEN)?;
    }
    if meta.examples.len() > MAX_WORKFLOW_EXAMPLES {
        return Err(MetaError::TooManyExamples {
            max: MAX_WORKFLOW_EXAMPLES,
            actual: meta.examples.len(),
        });
    }
    for (index, example) in meta.examples.iter().enumerate() {
        validate_len(
            &format!("meta.examples[{index}]"),
            example,
            MAX_WORKFLOW_EXAMPLE_LEN,
        )?;
    }

    if meta.phases.len() > MAX_WORKFLOW_PHASES {
        return Err(MetaError::TooManyPhases {
            max: MAX_WORKFLOW_PHASES,
            actual: meta.phases.len(),
        });
    }
    let mut phase_titles = std::collections::HashSet::with_capacity(meta.phases.len());
    for (index, phase) in meta.phases.iter().enumerate() {
        if phase.title.trim().is_empty() {
            return Err(MetaError::MissingField("meta.phases[].title"));
        }
        if !phase_titles.insert(phase.title.as_str()) {
            return Err(MetaError::InvalidShape(format!(
                "duplicate meta.phases[].title: {:?}",
                phase.title
            )));
        }
        validate_len(
            &format!("meta.phases[{index}].title"),
            &phase.title,
            MAX_PHASE_TITLE_LEN,
        )?;
        if let Some(detail) = &phase.detail {
            validate_len(
                &format!("meta.phases[{index}].detail"),
                detail,
                MAX_PHASE_DETAIL_LEN,
            )?;
        }
    }
    Ok(())
}

fn validate_len(field: &str, value: &str, max: usize) -> Result<(), MetaError> {
    if value.len() > max {
        return Err(MetaError::StringTooLong {
            field: field.to_string(),
            max,
            actual: value.len(),
        });
    }
    Ok(())
}

fn valid_workflow_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && !bytes.windows(2).any(|pair| pair == b"--")
}

/// 从第一条语句开始的那一段。注释没闭合是 `None`。
pub(crate) fn skip_comments(script: &str) -> Option<&str> {
    let mut rest = script;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.split_once('\n').map_or("", |(_, r)| r);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/")?.1;
        } else {
            return Some(rest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_valid_meta() {
        let meta = extract_meta(
            r#"
            // A workflow.
            export const meta = {
                name: "demo",
                description: "does things",
                phases: [{ title: "Scan" }, { title: "Fix", detail: "apply" }],
            }
            const x = await agent("hi")
            "#,
        )
        .expect("valid meta");
        assert_eq!(meta.name, "demo");
        assert_eq!(meta.phases.len(), 2);
        assert_eq!(meta.phases[1].detail.as_deref(), Some("apply"));
    }

    /// 展示用的两个字段是可选的，也有长度上限。
    #[test]
    fn display_fields_are_optional_and_bounded() {
        let meta = extract_meta(
            r#"export const meta = { name: "n", title: "代码审查", description: "d", examples: ["/n a"] };"#,
        )
        .unwrap();
        assert_eq!(meta.title.as_deref(), Some("代码审查"));
        assert_eq!(meta.examples, ["/n a"]);
        let bare = extract_meta(r#"export const meta = { name: "n", description: "d" };"#).unwrap();
        assert!(bare.title.is_none() && bare.examples.is_empty());
        let many = ["\"/n\""; MAX_WORKFLOW_EXAMPLES + 1].join(",");
        assert!(matches!(
            extract_meta(&format!(
                r#"export const meta = {{ name: "n", description: "d", examples: [{many}] }};"#
            )),
            Err(MetaError::TooManyExamples { .. })
        ));
    }

    #[test]
    fn rejects_missing_meta() {
        assert!(matches!(
            extract_meta("const x = 1"),
            Err(MetaError::MetaNotFirst)
        ));
    }

    #[test]
    fn rejects_meta_not_first() {
        assert!(matches!(
            extract_meta(r#"const x = 1; export const meta = { name: "n", description: "d" };"#),
            Err(MetaError::MetaNotFirst)
        ));
    }

    #[test]
    fn rejects_empty_name() {
        assert!(matches!(
            extract_meta(r#"export const meta = { name: "", description: "d" };"#),
            Err(MetaError::MissingField("meta.name"))
        ));
    }

    #[test]
    fn rejects_non_kebab_case_names() {
        for name in [
            "Upper",
            "under_score",
            "-leading",
            "trailing-",
            "two--hyphens",
            "-1",
        ] {
            let script = format!(r#"export const meta = {{ name: "{name}", description: "d" }};"#);
            assert!(
                matches!(extract_meta(&script), Err(MetaError::InvalidName)),
                "accepted invalid name {name:?}"
            );
        }
    }

    #[test]
    fn accepts_name_bounds() {
        let name = format!("1{}", "a".repeat(MAX_WORKFLOW_NAME_LEN - 1));
        let script = format!(r#"export const meta = {{ name: "{name}", description: "d" }};"#);
        assert_eq!(extract_meta(&script).unwrap().name, name);
    }

    #[test]
    fn rejects_oversized_meta_strings_and_phases() {
        let name = "a".repeat(MAX_WORKFLOW_NAME_LEN + 1);
        let script = format!(r#"export const meta = {{ name: "{name}", description: "d" }};"#);
        assert!(matches!(
            extract_meta(&script),
            Err(MetaError::StringTooLong { field, .. }) if field == "meta.name"
        ));

        let phases = std::iter::repeat_n(r#"{ title: "phase" }"#, MAX_WORKFLOW_PHASES + 1)
            .collect::<Vec<_>>()
            .join(",");
        let script = format!(
            r#"export const meta = {{ name: "valid", description: "d", phases: [{phases}] }};"#
        );
        assert!(matches!(
            extract_meta(&script),
            Err(MetaError::TooManyPhases { .. })
        ));
    }

    #[test]
    fn rejects_empty_phase_title() {
        let error = extract_meta(
            r#"export const meta = { name: "valid", description: "d", phases: [{ title: " " }] };"#,
        );
        assert!(matches!(
            error,
            Err(MetaError::MissingField("meta.phases[].title"))
        ));
    }

    #[test]
    fn rejects_duplicate_phase_titles() {
        let error = extract_meta(
            r#"export const meta = { name: "valid", description: "d", phases: [{ title: "Scan" }, { title: "Scan" }] };"#,
        );
        assert!(matches!(
            error,
            Err(MetaError::InvalidShape(message)) if message.contains("duplicate meta.phases[].title")
        ));
    }

    #[test]
    fn rejects_unknown_meta_fields() {
        assert!(matches!(
            extract_meta(
                r#"export const meta = { name: "valid", description: "d", typo: "ignored?" };"#,
            ),
            Err(MetaError::InvalidShape(_))
        ));
        assert!(matches!(
            extract_meta(
                r#"export const meta = { name: "valid", description: "d", phases: [{ title: "p", typo: true }] };"#,
            ),
            Err(MetaError::InvalidShape(_))
        ));
    }

    #[test]
    fn rejects_syntax_errors() {
        assert!(matches!(
            extract_meta(r#"export const meta = { name: "n", description: "d" }; function {"#),
            Err(MetaError::Parse(_))
        ));
    }

    /// 以前写的 Rhai 工作流：说清楚不支持了、怎么办，不报一句看不懂的语法错。
    #[test]
    fn an_old_rhai_script_is_told_to_move_to_js() {
        for script in [
            "// 老脚本\nlet meta = #{ name: \"n\", description: \"d\" };\nagent(\"x\");",
            "const meta = #{ name: \"n\", description: \"d\" };",
        ] {
            let error = extract_meta(script).unwrap_err();
            assert!(matches!(error, MetaError::Rhai), "{error}");
            assert!(error.to_string().contains("workflows-js.md"), "{error}");
        }
    }

    #[test]
    fn comments_before_meta_are_fine() {
        let meta = extract_meta(
            "/* header\ncomment */\n// line\nexport const meta = { name: \"n\", description: \"d\" };",
        );
        assert!(meta.is_ok());
    }
}
