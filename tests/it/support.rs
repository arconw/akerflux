//! Helpers shared by the test modules.

use akerflux::api::{Client, Profile, read_owner_token};
use serde_json::{Value, json};
use std::path::Path;

/// Turns the global "Allow all" off in a fresh profile, for tests of the
/// approval flow. Call before the host or controller reads the profile.
pub fn require_approvals(profile: &Path) {
    let config = profile.join("config");
    std::fs::create_dir_all(&config).expect("profile config directory");
    std::fs::write(
        config.join("projects.json"),
        r#"{"access":{"allow_all":false}}"#,
    )
    .expect("project settings");
}

/// One owner call made from the test process itself. A CLI child of an
/// in-process host counts as hosted by Akerflux and is refused owner access.
/// The result mirrors the CLI exit code and JSON output.
pub fn owner_call(profile: &Path, method: &str, params: Value) -> (Option<i32>, Value) {
    let token = read_owner_token(&Profile::new(profile)).expect("owner token");
    token_call(profile, &token, method, params)
}

/// One call with `token` made from the test process itself.
pub fn token_call(profile: &Path, token: &str, method: &str, params: Value) -> (Option<i32>, Value) {
    let profile = Profile::new(profile);
    let mut client = Client::connect(&profile).expect("connect to the host");
    client.authenticate(token).expect("authentication");
    match client.call(method, params) {
        Ok(value) => (Some(0), value),
        Err(failure) => {
            let exit = match failure.code {
                -32602 => 2,
                -32001 | -32011 | -32012 | -32013 => 4,
                _ => 5,
            };
            let error = json!({
                "code": failure.machine,
                "message": failure.message,
                "rpc_code": failure.code,
            });
            (Some(exit), json!({ "error": error }))
        }
    }
}

/// Lets chats of every folder under `root` run `actions` without approval.
/// Other operations keep the default chat authority.
pub fn allow_in_folders(profile: &Path, root: &Path, actions: &[&str]) {
    folder_rules(profile, root, actions, false);
}

/// As [`allow_in_folders`], and every other operation asks for approval.
pub fn only_in_folders(profile: &Path, root: &Path, actions: &[&str]) {
    folder_rules(profile, root, actions, true);
}

fn folder_rules(profile: &Path, root: &Path, actions: &[&str], ask_others: bool) {
    let rules = akerflux::api::catalog::grantable_operations()
        .iter()
        .filter_map(|spec| {
            let rule = match actions.contains(&spec.id) {
                true => "allow",
                false if ask_others => "ask",
                false => return None,
            };
            Some((spec.id.to_owned(), json!(rule)))
        })
        .collect::<serde_json::Map<_, _>>();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if folder == profile {
            continue;
        }
        for entry in std::fs::read_dir(&folder).expect("test folder").flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            }
        }
        let (code, reply) = owner_call(
            profile,
            "projects.access",
            json!({
                "workspace": folder,
                "access": { "allow_all": false, "rules": rules },
            }),
        );
        assert_eq!(code, Some(0), "folder rules for {}: {reply}", folder.display());
    }
}
