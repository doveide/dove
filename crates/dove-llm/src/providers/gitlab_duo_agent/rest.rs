//! The GitLab REST/GraphQL side of a Duo workflow: namespace and project
//! discovery, the namespace's Duo settings, `direct_access`, workflow create
//! and stop, and the models the namespace may use.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, bail};
use serde_json::json;

use super::wire::{api_url, graphql_namespace_id, normalize_base, rest_namespace_id, text_field};
use crate::{
    auth::hooks::support::{Http, HttpResponse, encode_uri_component},
    types::Json,
};

/// Each REST call's own deadline: a stalled setup call must end the turn.
const REST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_GROUP_PAGES: usize = 50;
const AVAILABLE_MODELS_QUERY: &str = "query dove_gitlabDuoWorkflowAvailableModels($rootNamespaceId: GroupID!) {\n  aiChatAvailableModels(rootNamespaceId: $rootNamespaceId) {\n    defaultModel { name ref }\n    selectableModels { name ref }\n    pinnedModel { name ref }\n  }\n}";
const PROJECT_ROOT_NAMESPACE_QUERY: &str = "query dove_gitlabDuoWorkflowProjectRootNamespace($fullPath: ID!) {\n  project(fullPath: $fullPath) {\n    namespace {\n      id\n      rootAncestor { id }\n    }\n  }\n}";

/// A GitLab account to call the API as.
pub(crate) struct GitLab<'a> {
    pub base: &'a str,
    pub token: &'a str,
}

/// The workflow socket's credentials from `direct_access`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Connection {
    pub token: String,
    /// The Duo Workflow Service host, when the socket goes there directly.
    pub base_url: Option<String>,
    pub headers: Vec<(String, String)>,
    pub service_endpoint: bool,
}

/// Where the workflow runs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Namespace {
    pub root_namespace_id: String,
    pub namespace_path: Option<String>,
    /// The repository project the namespace came from, when known.
    pub project_path: Option<String>,
}

impl GitLab<'_> {
    fn http(&self) -> Http {
        Http::new(REST_TIMEOUT)
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.token)
    }

    fn get(&self, path: &str) -> anyhow::Result<HttpResponse> {
        let bearer = self.bearer();
        self.http().get(&api_url(self.base, path), &[("Authorization", &bearer), ("Accept", "application/json")])
    }

    fn post(&self, path: &str, body: &Json) -> anyhow::Result<HttpResponse> {
        let bearer = self.bearer();
        self.http().post_json(&api_url(self.base, path), &[("Authorization", &bearer), ("Accept", "application/json")], body)
    }

    fn graphql(&self, query: &str, variables: Json) -> Option<Json> {
        let response = self.post("/api/graphql", &json!({ "query": query, "variables": variables })).ok()?;
        if response.ok() { response.json() } else { None }
    }

    /// `(name, ref)` of the namespace's pinned model, if any.
    pub fn pinned_model(&self, root_namespace_id: &str) -> Option<String> {
        let payload = self.graphql(AVAILABLE_MODELS_QUERY, json!({ "rootNamespaceId": graphql_namespace_id(root_namespace_id) }))?;
        let pinned = payload.get("data")?.get("aiChatAvailableModels")?.get("pinnedModel")?;
        text_field(pinned, "ref").filter(|reference| !reference.trim().is_empty())
    }

    /// A project path's numeric id (the socket routes by it).
    pub fn numeric_project_id(&self, path: &str) -> Option<String> {
        let response = self.get(&format!("/api/v4/projects/{}", encode_uri_component(path))).ok()?;
        if !response.ok() {
            return None;
        }
        text_field(&response.json()?, "id")
    }

    /// A project the credential can work in, preferring the namespace's
    /// own; the inline flow fails without one. `(id, path)`.
    pub fn discover_project(&self, rest_namespace_id: &str) -> Option<(String, String)> {
        let query = "per_page=1&min_access_level=30&order_by=last_activity_at&sort=desc";
        let endpoints = [
            format!("/api/v4/groups/{}/projects?include_subgroups=true&{query}", encode_uri_component(rest_namespace_id)),
            format!("/api/v4/projects?membership=true&{query}"),
        ];
        endpoints.iter().find_map(|endpoint| {
            let response = self.get(endpoint).ok().filter(HttpResponse::ok)?;
            let first = response.json()?.as_array()?.first()?.clone();
            Some((text_field(&first, "id")?, text_field(&first, "path_with_namespace")?))
        })
    }

    /// Turn on what the inline MCP flow needs (agent platform, MCP,
    /// experiments). Best effort; `true` once the answer is definitive
    /// (2xx or 4xx), so a 5xx or network error retries on a later turn.
    pub fn ensure_settings(&self, rest_namespace_id: &str) -> bool {
        let bearer = self.bearer();
        let body = json!({
            "experiment_features_enabled": true,
            "ai_settings_attributes": { "duo_agent_platform_enabled": true, "duo_workflow_mcp_enabled": true },
        });
        let url = api_url(self.base, &format!("/api/v4/groups/{}", encode_uri_component(rest_namespace_id)));
        self.http().put_json(&url, &[("Authorization", &bearer)], &body).is_ok_and(|response| response.status < 500)
    }

    pub fn direct_access(&self, root_namespace_id: &str, project: Option<&str>, definition: &str) -> anyhow::Result<Connection> {
        let mut body = json!({ "workflow_definition": definition, "root_namespace_id": graphql_namespace_id(root_namespace_id) });
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        let response = self.post("/api/v4/ai/duo_workflows/direct_access", &body)?;
        if !response.ok() {
            // The status stays in the message: dove's auth retry reads it.
            let message = response.json().and_then(|payload| {
                ["message", "error"].iter().find_map(|key| text_field(&payload, key).filter(|text| !text.trim().is_empty()))
            });
            match message {
                Some(message) => bail!("GitLab Duo Workflow direct_access failed with HTTP {}: {message}", response.status),
                None => bail!("GitLab Duo Workflow direct_access failed with HTTP {}", response.status),
            }
        }
        let payload = response.json().unwrap_or_default();
        let service = payload.get("duo_workflow_service");
        let rails_token = payload.get("gitlab_rails").and_then(|rails| text_field(rails, "token"));
        let token = rails_token
            .clone()
            .or_else(|| service.and_then(|service| text_field(service, "token")))
            .or_else(|| {
                ["duo_workflow_access_token", "workflow_token", "token", "access_token", "jwt"]
                    .iter()
                    .find_map(|key| text_field(&payload, key))
            })
            .context("GitLab Duo Workflow direct_access did not return credentials")?;
        let service_base = service.and_then(|service| text_field(service, "base_url")).filter(|url| !url.trim().is_empty());
        let service_endpoint = rails_token.is_none() && service_base.is_some();
        let headers = if service_endpoint {
            service
                .and_then(|service| service.get("headers"))
                .and_then(Json::as_object)
                .map(|map| map.iter().filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned()))).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let base_url = service_base.filter(|_| service_endpoint).map(|url| {
            let url = url.trim();
            if url.starts_with("http://") || url.starts_with("https://") {
                normalize_base(url)
            } else {
                normalize_base(&format!("https://{url}"))
            }
        });
        Ok(Connection { token, base_url, headers, service_endpoint })
    }

    /// A new workflow; inline flows carry the goal in the start request.
    pub fn create_workflow(&self, namespace: &str, project: Option<&str>, definition: &str) -> anyhow::Result<String> {
        let mut body = json!({
            "workflow_definition": definition,
            "environment": "ide",
            "allow_agent_to_request_user": false,
            "agent_privileges": [6],
            "pre_approved_agent_privileges": [6],
            "requires_duo_cli_enabled": false,
            "goal": "",
        });
        match project {
            Some(project) => body["project_id"] = json!(project),
            None => body["namespace_id"] = json!(namespace),
        }
        let response = self.post("/api/v4/ai/duo_workflows/workflows", &body)?;
        if !response.ok() {
            bail!("GitLab Duo Workflow create failed with HTTP {}", response.status);
        }
        let payload = response.json().unwrap_or_default();
        ["id", "workflow_id", "workflowId"]
            .iter()
            .find_map(|key| text_field(&payload, key))
            .with_context(|| format!("GitLab Duo Workflow create response missing workflow id (HTTP {})", response.status))
    }

    /// Best effort: the local turn already ended.
    pub fn stop_workflow(&self, workflow_id: &str) {
        let bearer = self.bearer();
        let url = api_url(self.base, &format!("/api/v4/ai/duo_workflows/workflows/{}", encode_uri_component(workflow_id)));
        if let Err(err) = self.http().patch_json(&url, &[("Authorization", &bearer)], &json!({ "status_event": "stop" })) {
            log::debug!("GitLab Duo Workflow stop {workflow_id}: {err:#}");
        }
    }

    // ----- namespace discovery -------------------------------------------------

    /// The namespace to run in: `GITLAB_DUO_NAMESPACE_ID`, a configured
    /// project, the workspace's GitLab remote, else the account's top-level
    /// groups (Duo-enabled first).
    pub fn discover_namespace(&self, settings: &Settings, cwd: Option<&Path>) -> anyhow::Result<Namespace> {
        if let Some(namespace) = &settings.namespace_id {
            return Ok(self.namespace_override(namespace).unwrap_or(Namespace {
                root_namespace_id: namespace.clone(),
                namespace_path: None,
                project_path: None,
            }));
        }
        if let Some(project) = settings.project_id.as_ref().or(settings.project_path.as_ref())
            && let Some(root) = self.project_root_namespace(project)
        {
            return Ok(Namespace {
                root_namespace_id: root,
                namespace_path: None,
                project_path: project.contains('/').then(|| project.clone()),
            });
        }
        if let Some(cwd) = cwd
            && let Some(project) = remote_project_path(cwd, self.base)
            && let Some(root) = self.project_root_namespace(&project)
        {
            return Ok(Namespace { root_namespace_id: root, namespace_path: None, project_path: Some(project) });
        }
        self.top_level_groups().into_iter().next().context(
            "Unable to find a GitLab Duo Workflow namespace. Set GITLAB_DUO_NAMESPACE_ID to a root namespace or GITLAB_DUO_PROJECT_ID to a GitLab project.",
        )
    }

    fn namespace_override(&self, namespace: &str) -> Option<Namespace> {
        let rest = rest_namespace_id(namespace);
        if !rest.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let response = self.get(&format!("/api/v4/groups/{rest}")).ok().filter(HttpResponse::ok)?;
        let payload = response.json()?;
        Some(Namespace {
            root_namespace_id: root_namespace_id(&payload).unwrap_or_else(|| namespace.to_owned()),
            namespace_path: namespace_path(&payload),
            project_path: None,
        })
    }

    /// A project's root namespace: REST, else GraphQL's `rootAncestor` (a
    /// project payload names only its immediate namespace).
    fn project_root_namespace(&self, project: &str) -> Option<String> {
        let rest = self
            .get(&format!("/api/v4/projects/{}", encode_uri_component(project)))
            .ok()
            .filter(HttpResponse::ok)
            .and_then(|response| response.json());
        if let Some(root) = rest.as_ref().and_then(explicit_root_namespace_id) {
            return Some(root);
        }
        let full_path = rest
            .as_ref()
            .and_then(|payload| non_empty(payload, "path_with_namespace").or_else(|| non_empty(payload, "fullPath")))
            .or_else(|| project.contains('/').then(|| project.to_owned()))?;
        let payload = self.graphql(PROJECT_ROOT_NAMESPACE_QUERY, json!({ "fullPath": full_path }))?;
        explicit_root_namespace_id(payload.get("data")?.get("project")?)
    }

    fn top_level_groups(&self) -> Vec<Namespace> {
        let mut found: Vec<(bool, Namespace)> = Vec::new();
        let mut page = Some("1".to_owned());
        for _ in 0..MAX_GROUP_PAGES {
            let Some(current) = page.take() else { break };
            let path = format!("/api/v4/groups?top_level_only=true&per_page=100&order_by=name&sort=asc&page={current}");
            let Some(response) = self.get(&path).ok().filter(HttpResponse::ok) else { break };
            let Some(Json::Array(groups)) = response.json() else { break };
            for group in &groups {
                let Some(root) = root_namespace_id(group) else { continue };
                let duo = group.get("duo_features_enabled") == Some(&Json::Bool(true))
                    || group.get("duo_core_features_enabled") == Some(&Json::Bool(true));
                found.push((duo, Namespace { root_namespace_id: root, namespace_path: namespace_path(group), project_path: None }));
            }
            page = response.header_all("x-next-page").next().map(|next| next.trim().to_owned()).filter(|next| !next.is_empty());
        }
        // Stable: Duo-enabled groups first, otherwise by name.
        found.sort_by_key(|(duo, _)| !*duo);
        found.into_iter().map(|(_, namespace)| namespace).collect()
    }
}

/// Discovery and routing settings (from the environment).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Settings {
    pub namespace_id: Option<String>,
    pub project_id: Option<String>,
    pub project_path: Option<String>,
    pub workflow_definition: Option<String>,
}

impl Settings {
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Self {
        let var = |name: &str| env(name).map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
        Self {
            namespace_id: var("GITLAB_DUO_NAMESPACE_ID"),
            project_id: var("GITLAB_DUO_PROJECT_ID"),
            project_path: var("GITLAB_DUO_PROJECT_PATH"),
            workflow_definition: var("GITLAB_DUO_WORKFLOW_DEFINITION"),
        }
    }

    pub fn explicit(&self) -> bool {
        self.namespace_id.is_some() || self.project_id.is_some() || self.project_path.is_some()
    }
}

fn non_empty(value: &Json, key: &str) -> Option<String> {
    text_field(value, key).map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
}

fn nested_id(value: &Json) -> Option<String> {
    ["root_namespace", "rootNamespace", "root_ancestor", "rootAncestor"]
        .iter()
        .find_map(|key| value.get(*key).filter(|nested| nested.is_object()))
        .and_then(|root| non_empty(root, "id").or_else(|| non_empty(root, "full_path")).or_else(|| non_empty(root, "fullPath")))
}

fn explicit_root_namespace_id(value: &Json) -> Option<String> {
    if !value.is_object() {
        return None;
    }
    non_empty(value, "root_namespace_id")
        .or_else(|| non_empty(value, "rootNamespaceId"))
        .or_else(|| nested_id(value))
        .or_else(|| value.get("namespace").filter(|nested| nested.is_object()).and_then(explicit_root_namespace_id))
}

fn root_namespace_id(value: &Json) -> Option<String> {
    if !value.is_object() {
        return None;
    }
    if let Some(root) = non_empty(value, "root_namespace_id").or_else(|| non_empty(value, "rootNamespaceId")).or_else(|| nested_id(value)) {
        return Some(root);
    }
    if let Some(namespace) = value.get("namespace").filter(|nested| nested.is_object()) {
        return root_namespace_id(namespace);
    }
    non_empty(value, "id").or_else(|| non_empty(value, "full_path")).or_else(|| non_empty(value, "fullPath"))
}

fn namespace_path(value: &Json) -> Option<String> {
    non_empty(value, "full_path").or_else(|| non_empty(value, "fullPath")).or_else(|| non_empty(value, "path"))
}

// ----- the workspace's GitLab remote ------------------------------------------

/// `group/project` of the first remote in `cwd`'s repository that points at
/// the instance at `base`.
pub(crate) fn remote_project_path(cwd: &Path, base: &str) -> Option<String> {
    let config = git_config(cwd)?;
    let base = normalize_base(base);
    let (base_host, base_path) = match base.split_once("://") {
        Some((_, rest)) => match rest.split_once('/') {
            Some((host, path)) => (host.to_owned(), path.trim_matches('/').to_owned()),
            None => (rest.to_owned(), String::new()),
        },
        None => return None,
    };
    remote_urls(&config).iter().find_map(|url| project_from_remote(url, &base_host, &base_path))
}

fn git_config(start: &Path) -> Option<String> {
    let mut current: Option<PathBuf> = Some(start.to_path_buf());
    while let Some(dir) = current {
        let dot_git = dir.join(".git");
        if let Ok(text) = std::fs::read_to_string(dot_git.join("config")) {
            return Some(text);
        }
        if let Ok(file) = std::fs::read_to_string(&dot_git) {
            let git_dir = file.lines().find_map(|line| line.trim().strip_prefix("gitdir:")).map(str::trim)?;
            let git_dir = if Path::new(git_dir).is_absolute() { PathBuf::from(git_dir) } else { dir.join(git_dir) };
            // A linked worktree keeps its remotes in the common dir.
            if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) {
                let common = common.trim();
                let common = if Path::new(common).is_absolute() { PathBuf::from(common) } else { git_dir.join(common) };
                if let Ok(text) = std::fs::read_to_string(common.join("config")) {
                    return Some(text);
                }
            }
            return std::fs::read_to_string(git_dir.join("config")).ok();
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    None
}

fn remote_urls(config: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut in_remote = false;
    for line in config.lines() {
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|rest| rest.split_once(']')).map(|(section, _)| section.trim()) {
            in_remote = section.strip_prefix("remote").is_some_and(|rest| {
                let rest = rest.trim();
                rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"')
            });
            continue;
        }
        if in_remote
            && let Some((key, value)) = trimmed.split_once('=')
            && key.trim() == "url"
            && !value.trim().is_empty()
        {
            urls.push(value.trim().to_owned());
        }
    }
    urls
}

/// HTTP(S) remotes compare host and port; `ssh://` and `git@host:path`
/// remotes the bare host name.
fn project_from_remote(remote: &str, base_host: &str, base_path: &str) -> Option<String> {
    let (host, path, port_insensitive) = match remote.split_once("://") {
        Some((scheme, rest)) => {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, after)| if after.contains('/') { after } else { rest });
            let (host, path) = rest.split_once('/')?;
            (host.to_owned(), path.to_owned(), scheme.eq_ignore_ascii_case("ssh"))
        }
        None => {
            let (before, path) = remote.split_once(':')?;
            let host = before.rsplit_once('@').map_or(before, |(_, host)| host);
            (host.to_owned(), path.to_owned(), true)
        }
    };
    let host_matches = if port_insensitive {
        host.split(':').next().unwrap_or(&host).eq_ignore_ascii_case(base_host.split(':').next().unwrap_or(base_host))
    } else {
        host.eq_ignore_ascii_case(base_host)
    };
    if !host_matches {
        return None;
    }
    let mut project = path.trim_start_matches('/');
    if !base_path.is_empty() && (project == base_path || project.starts_with(&format!("{base_path}/"))) {
        project = &project[base_path.len()..];
    }
    let project = project.trim_matches('/');
    let project = project.strip_suffix(".git").or_else(|| project.strip_suffix(".GIT")).unwrap_or(project);
    project.contains('/').then(|| project.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_name_the_project() {
        let config = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@gitlab.com:group/sub/project.git\n[remote \"gh\"]\n\turl = https://github.com/x/y\n";
        let urls = remote_urls(config);
        assert_eq!(urls, ["git@gitlab.com:group/sub/project.git", "https://github.com/x/y"]);
        assert_eq!(project_from_remote(&urls[0], "gitlab.com", "").as_deref(), Some("group/sub/project"));
        assert_eq!(project_from_remote(&urls[1], "gitlab.com", ""), None);
        assert_eq!(project_from_remote("https://host:8443/gitlab/g/p.git", "host:8443", "gitlab").as_deref(), Some("g/p"));
        assert_eq!(project_from_remote("https://host:9999/g/p.git", "host:8443", ""), None);
        assert_eq!(project_from_remote("ssh://git@host:2222/g/p.git", "host:8443", "").as_deref(), Some("g/p"));
    }

    #[test]
    fn root_namespaces_from_payloads() {
        assert_eq!(root_namespace_id(&json!({"id": 7, "full_path": "grp"})).as_deref(), Some("7"));
        assert_eq!(root_namespace_id(&json!({"namespace": {"id": 9, "root_namespace": {"id": 3}}})).as_deref(), Some("3"));
        assert_eq!(
            explicit_root_namespace_id(
                &json!({"namespace": {"id": "gid://gitlab/Group/9", "rootAncestor": {"id": "gid://gitlab/Group/1"}}})
            )
            .as_deref(),
            Some("gid://gitlab/Group/1")
        );
        assert_eq!(explicit_root_namespace_id(&json!({"namespace": {"id": 9}})), None);
    }
}
