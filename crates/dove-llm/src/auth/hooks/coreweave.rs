//! `coreweave-project`: CoreWeave Serverless Inference (W&B Inference)
//! needs an `OpenAI-Project: <team>/<project>` header.

use super::Env;

pub(super) const PROJECT_HEADER: &str = "OpenAI-Project";

/// `COREWEAVE_PROJECT`, else `WANDB_INFERENCE_PROJECT`, else
/// `WANDB_PROJECT` (qualified by `WANDB_ENTITY` when it has no `/`).
fn project(env: Env<'_>) -> Option<String> {
    let var = |name: &str| env(name).map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
    if let Some(project) = var("COREWEAVE_PROJECT").or_else(|| var("WANDB_INFERENCE_PROJECT")) {
        return Some(project);
    }
    let project = var("WANDB_PROJECT")?;
    if project.contains('/') {
        return Some(project);
    }
    var("WANDB_ENTITY").map(|entity| format!("{entity}/{project}"))
}

pub(super) fn project_headers(env: Env<'_>) -> anyhow::Result<Vec<(String, String)>> {
    match project(env) {
        Some(project) => Ok(vec![(PROJECT_HEADER.to_owned(), project)]),
        None => anyhow::bail!(
            "CoreWeave Serverless Inference requires OpenAI-Project. Set COREWEAVE_PROJECT=<team>/<project> \
             (in your environment or ~/.env) before signing in to CoreWeave."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_comes_from_coreweave_or_wandb_settings() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
        };
        assert_eq!(project(&vars(&[("COREWEAVE_PROJECT", " team/proj ")])).as_deref(), Some("team/proj"));
        assert_eq!(project(&vars(&[("WANDB_PROJECT", "proj"), ("WANDB_ENTITY", "team")])).as_deref(), Some("team/proj"));
        assert_eq!(project(&vars(&[("WANDB_PROJECT", "proj")])), None);
        assert!(project_headers(&vars(&[])).is_err());
        assert_eq!(
            project_headers(&vars(&[("WANDB_INFERENCE_PROJECT", "a/b")])).unwrap(),
            vec![(PROJECT_HEADER.to_owned(), "a/b".to_owned())]
        );
    }
}
