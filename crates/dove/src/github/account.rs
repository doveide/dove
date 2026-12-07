//! The GitHub account dove works as (Settings › Git and GitHub › GitHub
//! account): whoever `gh` is signed in as on github.com, what its token
//! lets dove do, and signing out. Signing in runs gh's own browser sign-in
//! in a terminal ([`super::login_command`]).

use std::process::{Command, Stdio};

/// Where gh stands on github.com.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Account {
    /// The GitHub CLI isn't installed.
    Missing,
    SignedOut,
    SignedIn {
        login: String,
        /// The token may read and write private repositories (its `repo`
        /// scope); without it dove sees public ones only.
        private_repos: bool,
    },
}

/// What `gh auth status` says, as an [`Account`]. gh prints it on stderr
/// (older versions) or stdout; pass both.
pub fn parse_status(text: &str) -> Account {
    let mut login = None;
    let mut scopes: Option<Vec<String>> = None;
    for line in text.lines().map(str::trim) {
        if login.is_none()
            && let Some((before, rest)) = line.split_once("Logged in to github.com")
            && !before.contains(['X', '✗', 'x'])
        {
            let rest = rest.trim_start();
            let name = rest.strip_prefix("account ").or_else(|| rest.strip_prefix("as ")).unwrap_or_default();
            let name = name.split_whitespace().next().unwrap_or_default().trim_end_matches(',');
            if !name.is_empty() {
                login = Some(name.to_owned());
            }
            continue;
        }
        // Only the active account's scopes: the first ones after its login.
        if login.is_some()
            && scopes.is_none()
            && let Some((_, list)) = line.split_once("Token scopes:")
        {
            scopes = Some(list.split(',').map(|scope| scope.trim().trim_matches(['\'', '"']).to_owned()).filter(|scope| !scope.is_empty()).collect());
        }
    }
    match login {
        // A token from GH_TOKEN or a fine-grained one lists no scopes: it
        // reaches what it was made for, private repositories included.
        Some(login) => Account::SignedIn { private_repos: scopes.is_none_or(|scopes| scopes.is_empty() || scopes.iter().any(|scope| scope == "repo")), login },
        None => Account::SignedOut,
    }
}

/// gh with prompts, colour and update checks off; (success, stdout and
/// stderr together).
fn run(args: &[&str]) -> Option<(bool, String)> {
    let program = crate::panes::flow::gh::program()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let out = command.output().ok()?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Some((out.status.success(), text))
}

/// The account gh is signed in to on github.com. Runs gh: call it off the
/// UI thread.
pub fn status() -> Account {
    match run(&["auth", "status", "--hostname", "github.com"]) {
        None => Account::Missing,
        Some((_, text)) => parse_status(&text),
    }
}

/// Sign gh out of github.com (`login`'s account). Runs gh: call it off the
/// UI thread.
pub fn sign_out(login: &str) -> Result<(), String> {
    let Some((ok, text)) = run(&["auth", "logout", "--hostname", "github.com", "--user", login]) else {
        return Err(super::GhError::Missing.to_string());
    };
    if ok {
        return Ok(());
    }
    // gh before 2.40 knows one account per host and no --user.
    if text.contains("unknown flag") {
        return match run(&["auth", "logout", "--hostname", "github.com"]) {
            Some((true, _)) => Ok(()),
            Some((false, text)) => Err(last_line(&text)),
            None => Err(super::GhError::Missing.to_string()),
        };
    }
    Err(last_line(&text))
}

fn last_line(text: &str) -> String {
    text.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("gh failed").to_owned()
}

/// "read and comment on 4 repositories": what dove does on GitHub with
/// this account, given how many of the open projects are on GitHub.
pub fn reach(private_repos: bool, github_projects: usize) -> String {
    match (private_repos, github_projects) {
        (false, _) => "public repositories only".to_owned(),
        (true, 0) => "read and comment on your repositories".to_owned(),
        (true, 1) => "read and comment on 1 repository".to_owned(),
        (true, n) => format!("read and comment on {n} repositories"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todays_gh_names_the_account_and_its_scopes() {
        let text = "github.com\n  ✓ Logged in to github.com account octocat (keyring)\n  - Active account: true\n  - Git operations protocol: https\n  - Token: gho_****\n  - Token scopes: 'gist', 'read:org', 'repo', 'workflow'\n\n  ✓ Logged in to github.com account other (keyring)\n  - Active account: false\n  - Token scopes: 'gist'\n";
        assert_eq!(parse_status(text), Account::SignedIn { login: "octocat".into(), private_repos: true });
    }

    #[test]
    fn older_gh_says_as_and_lists_scopes_bare() {
        let text = "github.com\n  ✓ Logged in to github.com as ana (oauth_token)\n  ✓ Git operations for github.com configured to use https protocol.\n  ✓ Token: *******************\n  ✓ Token scopes: gist, read:org\n";
        assert_eq!(parse_status(text), Account::SignedIn { login: "ana".into(), private_repos: false });
    }

    #[test]
    fn signed_out_or_a_broken_token_is_signed_out() {
        assert_eq!(parse_status("You are not logged into any GitHub hosts. To log in, run: gh auth login\n"), Account::SignedOut);
        let broken = "github.com\n  X Failed to log in to github.com account octocat (keyring)\n  - The token in keyring is invalid.\n";
        assert_eq!(parse_status(broken), Account::SignedOut);
    }

    #[test]
    fn a_token_without_scopes_reaches_private_repositories() {
        let text = "github.com\n  ✓ Logged in to github.com account bot (GH_TOKEN)\n  - Active account: true\n";
        assert_eq!(parse_status(text), Account::SignedIn { login: "bot".into(), private_repos: true });
    }

    #[test]
    fn reach_counts_the_projects_on_github() {
        assert_eq!(reach(true, 4), "read and comment on 4 repositories");
        assert_eq!(reach(true, 1), "read and comment on 1 repository");
        assert_eq!(reach(true, 0), "read and comment on your repositories");
        assert_eq!(reach(false, 3), "public repositories only");
    }
}
