use super::*;
use crate::app::{ImportSession, ImportState};
use std::sync::Arc;

fn scratch(prefix: &str) -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&root).expect("scratch root");
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(root)
        .expect("scratch directory")
}

fn row(id: &str, workspace: &Path) -> ImportSession {
    ImportSession {
        agent: AgentId::OpenCode,
        session_id: id.into(),
        workspace: workspace.to_path_buf(),
        title: Some(format!("Session {id}")),
        updated_at: None,
    }
}

fn listing(rows: Vec<ImportSession>) -> ImportState {
    ImportState {
        agent: Some(AgentId::OpenCode),
        listing_id: Some("listing".into()),
        sessions: rows,
        ..ImportState::default()
    }
}

#[test]
fn owner_batch_import_matches_single_authority_and_reports_rows() {
    let dir = scratch("server-import-batch-");
    let (a, c) = (dir.path().join("a"), dir.path().join("c"));
    let missing = dir.path().join("gone");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&c).unwrap();
    let rows = vec![row("one", &a), row("two", &missing), row("three", &c)];
    let mut server = ApiServer::start(&Profile::new(dir.path().join("profile"))).unwrap();
    let mut controller =
        Controller::load(None, Arc::new(|_| Err(agents::LaunchError::MissingCommand)));
    controller.set_import_state_for_test(listing(rows.clone()));
    let owner = Caller::Owner {
        client: "test-owner".into(),
    };
    let state = server
        .dispatch(&owner, "sessions.state", json!({}), &mut controller)
        .unwrap();
    let listing_id = state["listing_id"].as_str().unwrap().to_owned();

    let stale = server
        .dispatch(
            &owner,
            "sessions.import",
            json!({"listing_id": "other", "indexes": [0, 2]}),
            &mut controller,
        )
        .unwrap_err();
    assert_eq!(stale.machine, "conflict");
    assert!(controller.threads().is_empty());

    for indexes in [json!([]), json!([0, 0]), json!([0, 2, 0])] {
        let invalid = server
            .dispatch(
                &owner,
                "sessions.import",
                json!({"listing_id": listing_id, "indexes": indexes}),
                &mut controller,
            )
            .unwrap_err();
        assert_eq!(invalid.machine, "invalid_argument", "{indexes}");
        assert!(
            controller.threads().is_empty(),
            "nothing imported for {indexes}"
        );
    }

    let absent = server
        .dispatch(
            &owner,
            "sessions.import",
            json!({"listing_id": listing_id, "indexes": [0, 9]}),
            &mut controller,
        )
        .unwrap_err();
    assert_eq!(absent.machine, "not_found");
    assert!(controller.threads().is_empty());

    let value = server
        .dispatch(
            &owner,
            "sessions.import",
            json!({"listing_id": listing_id, "indexes": [2, 1, 0]}),
            &mut controller,
        )
        .unwrap();
    assert_eq!(value["imported"], 2);
    assert_eq!(value["failed"], 1);
    let results = value["results"].as_array().unwrap();
    assert_eq!(
        results
            .iter()
            .map(|result| result["index"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [2, 1, 0],
        "results follow request order"
    );
    assert_eq!(results[0]["ok"], true);
    assert!(results[0]["thread"]["id"].as_u64().is_some());
    assert_eq!(results[1]["ok"], false);
    assert!(
        results[1]["error"]
            .as_str()
            .is_some_and(|error| error.contains("Workspace folder not found"))
    );
    assert_eq!(results[2]["ok"], true);
    assert_eq!(
        controller.import_state().listing_id.as_deref(),
        Some(listing_id.as_str()),
        "a failed row keeps the listing for retry"
    );

    let retry = server
        .dispatch(
            &owner,
            "sessions.import",
            json!({"listing_id": listing_id, "indexes": [0, 2]}),
            &mut controller,
        )
        .unwrap();
    assert_eq!(retry["imported"], 2);
    assert_eq!(retry["failed"], 0);
    assert_eq!(
        controller.import_state().listing_id.as_deref(),
        Some(listing_id.as_str())
    );
    controller.close_completed_import(&ImportOwner::Owner, &listing_id);
    assert!(controller.import_state().sessions.is_empty());
    assert!(controller.import_state().listing_id.is_none());

    let closed = server
        .dispatch(
            &owner,
            "sessions.import",
            json!({"listing_id": listing_id, "indexes": [0]}),
            &mut controller,
        )
        .unwrap_err();
    assert_eq!(closed.machine, "conflict");

    controller.set_import_state_for_test(listing(vec![row("single", &a)]));
    let state = server
        .dispatch(&owner, "sessions.state", json!({}), &mut controller)
        .unwrap();
    let single_id = state["listing_id"].as_str().unwrap();
    let single = server
        .dispatch(
            &owner,
            "sessions.import",
            json!({"listing_id": single_id, "index": 0}),
            &mut controller,
        )
        .unwrap();
    assert!(single["thread"]["id"].as_u64().is_some());
    assert!(single.get("results").is_none());
    assert!(single.get("import").is_some());
    controller.shutdown();
}
